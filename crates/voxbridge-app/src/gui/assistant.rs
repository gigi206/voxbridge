//! L'assistant de la conversation, côté fenêtre : son fil (lancé avec la
//! conversation, ou à part pendant qu'elle tourne), l'essai des modèles de
//! texte, l'essai et le réglage du seuil du tri. Ce qu'on en voit :
//! [`super::assistant_page`]. Le fil (`crate::assistant::runner`) tourne
//! fenêtre cachée.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use voxbridge_core::calibration::Calibration;
use voxbridge_core::config::{DecisionEndpoint, TriageProtocol, text_endpoint};

use super::VoxApp;
use super::job::{Crashed, Job, guarded};
use super::text_models::{TrialOutcome, TrialRun};
use crate::assistant::runner::{
    AssistantRunner, AssistantView, RunnerOptions, SharedView, lock_view,
};
use crate::assistant::triage::{self, TriageClient};
use crate::assistant::{AssistantSettings, TextAccess};
use crate::i18n::tr;
use crate::secrets::{self, KeyId};

/// Fin de la réplique citée au-dessus d'une réponse, en caractères.
const QUOTE_CHARS: usize = 90;

/// Verdict d'un essai du tri : probabilité, durée, phrase gardée ou non.
pub(super) type TriageVerdict = Result<(f64, Duration, bool), String>;

/// Essai du modèle de décision, vide tant qu'il tourne.
type TriageCheck = Job<TriageVerdict>;

#[derive(Default)]
pub(super) struct AssistantUi {
    runner: Option<AssistantRunner>,
    /// Arrêt en arrière-plan du dernier assistant arrêté.
    stopping: Option<std::thread::JoinHandle<()>>,
    /// État du dernier assistant, gardé après l'arrêt.
    view: Option<SharedView>,
    /// Démarrage demandé : attend que la conversation tourne.
    pending: bool,
    error: Option<String>,
    /// Ouverture des Paramètres de GNOME ratée.
    pub(super) settings_error: Option<String>,
    /// Essai du tri, et le modèle essayé (montré tant qu'il est choisi).
    triage_check: Option<((String, Option<String>), TriageCheck)>,
    /// Réglage automatique du seuil, en cours ou fini.
    calibration: Option<CalibrationRun>,
    /// Essai des modèles de texte, en cours ou fini.
    trial: Option<TrialRun>,
}

impl AssistantUi {
    /// Nouvelle séance : l'historique de l'assistant repart de zéro.
    pub(super) fn new_seance(&mut self) {
        self.view = None;
        self.error = None;
    }

    /// Une clé ou un service a changé : refaire l'essai du tri.
    pub(super) fn keys_changed(&mut self) {
        self.triage_check = None;
    }

    /// Arrêt immédiat (fermeture de voxbridge), avant celui des sous-titres.
    pub(super) fn shutdown(&mut self) {
        self.pending = false;
        drop(self.runner.take());
    }

    pub(super) fn busy(&self) -> bool {
        self.pending || self.runner.is_some()
    }

    /// Démarré ou en démarrage : le raccourci doit être déclaré.
    pub(super) fn wants_shortcut(&self) -> bool {
        self.busy()
    }

    /// Où le raccourci envoie ses appuis (assistant en marche).
    pub(super) fn presses(&self) -> Option<std::sync::mpsc::Sender<()>> {
        self.runner.as_ref().map(AssistantRunner::presses)
    }

    /// Arrêt en arrière-plan (le fil finit son tour et d3-mini s'arrête) : la
    /// fenêtre ne se fige pas.
    fn stop(&mut self) {
        self.pending = false;
        if let Some(runner) = self.runner.take() {
            self.stopping = Some(std::thread::spawn(move || drop(runner)));
        }
    }

    /// Copie de ce que l'assistant montre (vide s'il n'a jamais tourné).
    pub(super) fn view(&self) -> AssistantView {
        self.read_view(Clone::clone)
    }

    /// Lit ce que l'assistant montre sans le recopier.
    pub(super) fn read_view<T>(&self, f: impl FnOnce(&AssistantView) -> T) -> T {
        match &self.view {
            Some(view) => f(&lock_view(view)),
            None => f(&AssistantView::default()),
        }
    }

    /// Lancé (il lit la séance).
    pub(super) fn launched(&self) -> bool {
        self.runner.is_some()
    }

    pub(super) fn starting(&self) -> bool {
        self.pending
    }

    /// Pourquoi il n'a pas démarré, ou s'est arrêté.
    pub(super) fn errors(&self) -> Vec<String> {
        self.error
            .iter()
            .cloned()
            .chain(self.view().error)
            .collect()
    }

    /// Conversation démarrée sans l'assistant : ses erreurs d'avant ne la
    /// concernent pas ; ce qu'il a produit dans la séance reste.
    pub(super) fn forget_errors(&mut self) {
        self.error = None;
        if let Some(view) = &self.view {
            let mut view = lock_view(view);
            view.error = None;
            view.cards_error = None;
        }
    }

    /// Arrêt de l'assistant seul : la conversation continue.
    pub(super) fn request_stop(&mut self) {
        self.stop();
    }

    /// « Demander » : même effet que le raccourci.
    pub(super) fn ask(&self) {
        if let Some(runner) = &self.runner {
            runner.press();
        }
    }

    /// Essai des modèles de texte en cours (il compte dans les appels du
    /// jour, comme l'assistant).
    pub(super) fn trial_running(&self) -> bool {
        self.trial.as_ref().is_some_and(TrialRun::running)
    }
}

/// Où trouver la clé d'un serveur de décision.
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeyRef {
    None,
    /// Service de « Modèles et services » (trousseau).
    Service(String),
    /// Passerelle donnée à la main (trousseau du tri, sinon variable).
    Typed,
}

impl KeyRef {
    fn of(ep: &DecisionEndpoint) -> Self {
        match (&ep.service, ep.protocol) {
            (Some(_), _) if ep.keyless => KeyRef::None,
            (Some(id), _) => KeyRef::Service(id.clone()),
            (None, TriageProtocol::Chat | TriageProtocol::Anthropic) => KeyRef::Typed,
            (None, TriageProtocol::SystemOne) => KeyRef::None,
        }
    }

    /// La clé (trousseau : à lire hors du fil de la fenêtre si possible).
    fn resolve(&self) -> Option<String> {
        match self {
            KeyRef::None => None,
            KeyRef::Service(id) => secrets::service_key(id),
            KeyRef::Typed => secrets::value(&KeyId::Triage),
        }
    }
}

/// Avancement d'un réglage du seuil (fil à part).
#[derive(Debug, Clone, Default)]
struct CalibrationState {
    done: usize,
    total: usize,
    result: Option<Result<Calibration, String>>,
}

/// Réglage du seuil du choix (`backup` faux) ou du secours, pour un modèle.
struct CalibrationRun {
    backup: bool,
    model: String,
    service: Option<String>,
    slot: Arc<Mutex<CalibrationState>>,
    cancel: Arc<AtomicBool>,
    applied: bool,
    /// Le seuil trouvé a été écrit dans les réglages.
    written: bool,
}

impl CalibrationRun {
    fn start(backup: bool, ep: DecisionEndpoint, ctx: &egui::Context) -> Self {
        let slot = Arc::new(Mutex::new(CalibrationState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let run = Self {
            backup,
            model: ep.model.clone(),
            service: ep.service.clone(),
            slot: slot.clone(),
            cancel: cancel.clone(),
            applied: false,
            written: false,
        };
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let key = KeyRef::of(&ep).resolve();
            let mut progress = |done, total| {
                if let Ok(mut s) = slot.lock() {
                    (s.done, s.total) = (done, total);
                }
                super::wake(&ctx);
            };
            let result = guarded(Result::crashed, || {
                triage::calibrate(&ep, key, &mut progress, &cancel)
            });
            if let Ok(mut s) = slot.lock() {
                s.result = Some(result);
            }
            super::wake(&ctx);
        });
        run
    }

    fn running(&self) -> bool {
        self.slot.lock().is_ok_and(|s| s.result.is_none())
    }
}

/// Où en est le réglage du seuil, du choix ou de son secours (`backup`).
pub(super) enum Tuning {
    Running {
        backup: bool,
        done: usize,
        total: usize,
    },
    Failed {
        backup: bool,
        error: String,
    },
    Done {
        backup: bool,
        /// Écrit dans les réglages ; sinon, le modèle a changé pendant le
        /// réglage ou il perdrait des répliques à garder.
        written: bool,
        result: Calibration,
    },
}

/// « Nom : « fin de la réplique » » au-dessus d'une réponse, à l'écran et
/// dans le compte rendu, dans la langue de l'interface.
pub(super) fn about_reply(name: &str, text: &str) -> String {
    let tail = quote_tail(text);
    tr!("gui_assistant.quoted_tail")
}

/// Fin d'une réplique (la question y est le plus souvent), à un mot près.
fn quote_tail(text: &str) -> String {
    let text = text.trim();
    let n = text.chars().count();
    if n <= QUOTE_CHARS {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(n - QUOTE_CHARS).collect();
    let tail = tail.split_once(' ').map_or(tail.as_str(), |(_, rest)| rest);
    format!("…{tail}")
}

impl VoxApp {
    /// Branche l'assistant demandé sur la séance dès que quelque chose y
    /// écrit (la Conversation, une traduction) ; l'arrête quand plus rien
    /// n'y écrit (une traduction relancée ne l'arrête pas).
    pub(super) fn drain_assistant(&mut self, ctx: &egui::Context) {
        // Un seuil réglé s'écrit dès qu'il est trouvé, liste fermée ou non.
        let _ = self.tuning();
        let reads = self.assistant_reads();
        let writing = self.subtitles.busy() || self.flow_writes(true);
        if !writing && self.assistant.runner.is_some() {
            self.assistant.stop();
        }
        if !self.assistant.pending {
            return;
        }
        if reads {
            let ctx = ctx.clone();
            // Le fil de l'assistant reçoit les clés lues : il n'attend pas le
            // trousseau, que la fermeture attendrait avec lui.
            self.request_keys();
            let settings = AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services);
            self.keys.ensure(&triage_key_ids(&settings.triage));
            let known = self.keys.snapshot();
            let options = RunnerOptions {
                keys: Box::new(move |id| known.get(id).cloned()),
                screen: true,
                forward: None,
                notify: Arc::new(move || super::wake(&ctx)),
                after: self.assistant.stopping.take(),
            };
            let seance = self.seance.access();
            let a = &mut self.assistant;
            a.pending = false;
            // L'historique de la séance continue d'un lancement à l'autre.
            let view = a.view.get_or_insert_with(SharedView::default).clone();
            match AssistantRunner::start(seance, settings, options, view) {
                Ok(runner) => a.runner = Some(runner),
                Err(e) => a.error = Some(e),
            }
        } else if !writing {
            // Conversation pas démarrée (la raison est dite avec elle).
            let a = &mut self.assistant;
            a.pending = false;
            a.error = Some(tr!("gui_assistant.the_conversation_didnt_start_neither_did").into());
        }
    }

    /// Lance l'assistant sur la séance : il part dès que quelque chose y
    /// écrit.
    pub(super) fn start_assistant(&mut self) {
        let a = &mut self.assistant;
        a.error = None;
        a.pending = true;
    }

    /// Une clé de service vient d'être enregistrée ou retirée : sa présence
    /// est relue, et ce qui en garde une la relit (la dictée).
    pub(super) fn service_key_changed(&mut self) {
        self.assistant.keys_changed();
        self.service_key_changes += 1;
    }

    /// Chaque service a ce qu'il lui faut : sa clé est lue, ou il est déclaré
    /// sans.
    pub(super) fn service_keys(&mut self) -> HashMap<String, bool> {
        self.request_keys();
        self.cfg
            .services
            .iter()
            .map(|s| {
                let id = KeyId::Service(s.id.clone());
                (s.id.clone(), s.keyless || self.keys.known(&id).is_some())
            })
            .collect()
    }

    /// Pourquoi l'assistant ne démarrerait pas, décidé comme au lancement
    /// (`TextAccess::resolve`, clés d'après leur présence seulement).
    pub(super) fn text_blocked(&mut self) -> Option<String> {
        let keys = self.service_keys();
        let settings = AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services);
        TextAccess::resolve(&settings, self.gemini_source().map(|_| ""), |id| {
            keys.get(id).copied().unwrap_or(false).then(String::new)
        })
        .err()
    }

    // ---- Essai des modèles de texte ----

    /// Modèles essayés : celui des fiches et celui de « à dire ».
    fn text_pair(&self) -> ((String, Option<String>), (String, Option<String>)) {
        let a = &self.cfg.assistant;
        let cards = (a.model.clone(), a.service.clone());
        let ask = if a.per_mode {
            (a.ask_model.clone(), a.ask_service.clone())
        } else {
            cards.clone()
        };
        (cards, ask)
    }

    /// Une conversation d'essai fixe (jamais la vôtre) : une demande de
    /// fiches et une « à dire ».
    pub(super) fn test_text_models(&mut self, ctx: &egui::Context) {
        let (cards, ask) = self.text_pair();
        let services = &self.cfg.services;
        let cards_ep = text_endpoint(&cards.0, cards.1.as_ref(), services);
        let ask_ep = text_endpoint(&ask.0, ask.1.as_ref(), services);
        if let (Ok(cards_ep), Ok(ask_ep)) = (cards_ep, ask_ep) {
            self.assistant.trial = Some(TrialRun::start(cards_ep, ask_ep, (cards, ask), ctx));
        }
    }

    /// Avancement ou résultat de l'essai, s'il porte sur les modèles choisis.
    pub(super) fn text_trial(&self) -> Option<TrialOutcome> {
        self.assistant.trial.as_ref()?.outcome(&self.text_pair())
    }

    // ---- Tri : essai et réglage du seuil ----

    /// Envoie une phrase d'essai au modèle de décision choisi.
    pub(super) fn try_triage(&mut self, ctx: &egui::Context) {
        let Ok(ep) = self.cfg.assistant.triage.endpoint(&self.cfg.services) else {
            return;
        };
        let tried = (ep.model.clone(), ep.service.clone());
        let check = Job::spawn(ctx, move || {
            let client = TriageClient::new(&ep, KeyRef::of(&ep).resolve());
            let started = Instant::now();
            client
                .judge(triage::SAMPLE)
                .map(|p| (p, started.elapsed(), client.keeps(p)))
        });
        self.assistant.triage_check = Some((tried, check));
    }

    /// Essai du tri, s'il porte sur le modèle choisi : `Some(None)` tant
    /// qu'il tourne.
    pub(super) fn triage_tried(&self) -> Option<Option<TriageVerdict>> {
        let (tried, check) = self.assistant.triage_check.as_ref()?;
        let t = &self.cfg.assistant.triage;
        if tried.0 != t.model.trim() || tried.1 != t.service {
            return None;
        }
        Some(check.result())
    }

    /// Règle le seuil du choix, ou de son secours.
    pub(super) fn tune_threshold(&mut self, backup: bool, ctx: &egui::Context) {
        let t = &self.cfg.assistant.triage;
        let ep = if backup {
            t.backup_endpoint(&self.cfg.services).and_then(Result::ok)
        } else {
            t.endpoint(&self.cfg.services).ok()
        };
        if let Some(ep) = ep {
            self.assistant.calibration = Some(CalibrationRun::start(backup, ep, ctx));
        }
    }

    pub(super) fn tuning_busy(&self) -> bool {
        self.assistant
            .calibration
            .as_ref()
            .is_some_and(CalibrationRun::running)
    }

    pub(super) fn stop_tuning(&mut self) {
        if let Some(run) = &self.assistant.calibration {
            run.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Avancement ou résultat du réglage ; un résultat sûr est écrit une
    /// fois, au modèle réglé s'il est toujours choisi.
    pub(super) fn tuning(&mut self) -> Option<Tuning> {
        let run = self.assistant.calibration.as_mut()?;
        let state = run.slot.lock().map(|s| s.clone()).unwrap_or_default();
        let backup = run.backup;
        Some(match state.result {
            None => Tuning::Running {
                backup,
                done: state.done,
                total: state.total,
            },
            Some(Err(error)) => Tuning::Failed { backup, error },
            Some(Ok(c)) => {
                if !run.applied && c.lost == 0 {
                    run.applied = true;
                    let t = &mut self.cfg.assistant.triage;
                    let target = if backup {
                        t.backup
                            .as_mut()
                            .filter(|b| b.model.trim() == run.model && b.service == run.service)
                            .map(|b| &mut b.threshold)
                    } else {
                        (t.model.trim() == run.model && t.service == run.service)
                            .then_some(&mut t.threshold)
                    };
                    if let Some(threshold) = target {
                        *threshold = c.threshold;
                        run.written = true;
                    }
                }
                Tuning::Done {
                    backup,
                    written: run.written,
                    result: c,
                }
            }
        })
    }
}

/// Clés dont le tri se sert, à lire avant de lancer l'assistant : celles de
/// ses services aussi quand ils s'en passent au besoin (System One), que
/// [`VoxApp::request_keys`] ne demande pas.
fn triage_key_ids(servers: &[DecisionEndpoint]) -> Vec<KeyId> {
    let services = servers
        .iter()
        .filter(|s| !s.keyless)
        .filter_map(|s| s.service.clone())
        .map(KeyId::Service);
    std::iter::once(KeyId::Triage).chain(services).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La clé facultative d'un serveur System One est lue comme les autres ;
    /// un service déclaré sans clé n'en fait rien lire.
    #[test]
    fn every_triage_service_key_is_read() {
        let server = |service: Option<&str>, keyless| DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: String::new(),
            model: String::new(),
            threshold: 50,
            service: service.map(str::to_owned),
            keyless,
        };
        let servers = [
            server(Some("un"), false),
            server(Some("sans"), true),
            server(None, false),
        ];
        assert_eq!(
            triage_key_ids(&servers),
            [KeyId::Triage, KeyId::Service("un".into())]
        );
    }

    #[test]
    fn a_long_reply_is_quoted_by_its_end_at_a_word() {
        assert_eq!(quote_tail("  Et UDP ? "), "Et UDP ?");
        let long = format!(
            "{} Tu sais ce que ça veut dire exactement ?",
            "é".repeat(100)
        );
        let quoted = quote_tail(&long);
        assert_eq!(quoted, "…Tu sais ce que ça veut dire exactement ?");
        let words = "mot ".repeat(40) + "écrit à la fin ?";
        let quoted = quote_tail(&words);
        assert!(quoted.starts_with("…mot ") && quoted.ends_with("écrit à la fin ?"));
        assert!(quoted.chars().count() <= QUOTE_CHARS + 1);
    }
}
