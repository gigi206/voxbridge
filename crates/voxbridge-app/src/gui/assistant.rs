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
use voxbridge_core::config::{DecisionEndpoint, EndpointError, text_endpoint};
use voxbridge_core::local_decision;
use voxbridge_core::usages::Online;

use super::VoxApp;
use super::declared::Declared;
use super::footer::ASSISTANT_USAGES;
use super::job::Job;
use super::keys::KeyStore;
use super::text_models::{TrialOutcome, TrialRun};
use crate::assistant::runner::{
    AssistantRunner, AssistantView, RunnerOptions, SharedView, lock_view,
};
use crate::assistant::triage::{self, TriageClient};
use crate::assistant::{AssistantSettings, TextAccess, triage_key_ids};
use crate::guarded::guarded;
use crate::i18n::tr;
use crate::secrets::{self, KeyId, KeyRead};

/// Fin de la réplique citée au-dessus d'une réponse, en caractères.
const QUOTE_CHARS: usize = 90;

/// Verdict d'un essai du tri : probabilité, durée, phrase gardée ou non.
pub(super) type TriageVerdict = Result<(f64, Duration, bool), String>;

/// Essai du modèle de décision (probabilité, durée), vide tant qu'il tourne.
type TriageCheck = Job<Result<(f64, Duration), String>>;

/// L'assistant en marche, et les réglages de son départ : il les garde
/// jusqu'à son arrêt.
struct Launched {
    runner: AssistantRunner,
    settings: AssistantSettings,
    /// Clés lues au départ.
    keys: HashMap<KeyId, KeyRead>,
    /// Où part ce qu'il lit.
    online: Online,
}

/// Ce que devient un démarrage demandé.
#[derive(Debug, PartialEq, Eq)]
enum Start {
    Wait,
    Go,
    /// Ce qu'il devait lire a tourné, puis s'est arrêté.
    Forget,
    /// Ce qu'il devait lire n'a pas démarré.
    Fail,
}

/// Démarrage demandé, `reads` : il a de quoi lire ; `writing` : ou va
/// l'avoir ; `read` : l'a déjà eu depuis la demande ; `trial` : les modèles
/// s'essaient (leurs appels comptent dans ceux du jour comme les siens, il
/// part après).
fn start_order(reads: bool, writing: bool, read: bool, trial: bool) -> Start {
    match (reads, writing) {
        (true, _) if !trial => Start::Go,
        (true, _) | (_, true) => Start::Wait,
        _ if read => Start::Forget,
        _ => Start::Fail,
    }
}

/// Une clé lue au départ (`then`) n'est plus celle de `keys` ; pas encore
/// relue, on ne sait pas.
fn key_replaced(then: Option<&KeyRead>, keys: &KeyStore, id: &KeyId) -> bool {
    let then = then.and_then(|read| read.as_ref().ok()?.as_ref());
    match keys.known(id) {
        Some((now, _)) => then != Some(now),
        None => then.is_some() && !keys.may_exist(id),
    }
}

#[derive(Default)]
pub(super) struct AssistantUi {
    launched: Option<Launched>,
    /// Arrêt en arrière-plan du dernier assistant arrêté.
    stopping: Option<std::thread::JoinHandle<()>>,
    /// État du dernier assistant, gardé après l'arrêt.
    view: Option<SharedView>,
    /// Démarrage demandé : attend que la conversation tourne.
    pending: bool,
    /// … et elle a tourné depuis la demande.
    read: bool,
    error: Option<String>,
    /// Ouverture des Paramètres de GNOME ratée.
    pub(super) settings_error: Option<String>,
    /// Essai du tri, et le serveur essayé (montré tant qu'il est choisi).
    triage_check: Option<(DecisionEndpoint, TriageCheck)>,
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

    /// La clé, l'adresse ou un modèle de `of` a changé : l'essai et le réglage
    /// finis de ses modèles ne disent plus rien d'eux.
    pub(super) fn service_changed(&mut self, of: &Declared) {
        // Un serveur de décision sans service est à son adresse, pas à Google.
        let decides = |server: &DecisionEndpoint| match of {
            Declared::Gemini => false,
            Declared::Service(id) => server.service.as_ref() == Some(id),
        };
        self.triage_check.take_if(|(server, _)| decides(server));
        self.trial.take_if(|t| !t.running() && t.tries(of));
        self.calibration
            .take_if(|c| !c.running() && decides(&c.server));
    }

    /// Arrêt immédiat (fermeture de voxbridge), avant celui des sous-titres.
    pub(super) fn shutdown(&mut self) {
        self.pending = false;
        drop(self.launched.take());
    }

    pub(super) fn busy(&self) -> bool {
        self.pending || self.launched.is_some()
    }

    /// En marche, il répond quand on demande (« Demander », raccourci) : le
    /// mode de son départ, pas celui coché depuis.
    pub(super) fn answers_requests(&self) -> bool {
        self.launched.as_ref().is_some_and(|l| l.settings.solicited)
    }

    /// En marche, il fait des fiches : même remarque.
    pub(super) fn gives_cards(&self) -> bool {
        self.launched.as_ref().is_some_and(|l| l.settings.auto)
    }

    /// Où part ce que lit l'assistant en marche.
    pub(super) fn online(&self) -> Option<&Online> {
        self.launched.as_ref().map(|l| &l.online)
    }

    /// L'assistant en marche trie par le d3-mini que voxbridge lance ;
    /// `None` : pas en marche.
    pub(super) fn runs_d3_mini(&self) -> Option<bool> {
        let triage = &self.launched.as_ref()?.settings.triage;
        Some(
            triage
                .iter()
                .any(|ep| local_decision::managed_port(ep).is_some()),
        )
    }

    /// Où le raccourci envoie ses appuis (assistant en marche).
    pub(super) fn presses(&self) -> Option<std::sync::mpsc::Sender<()>> {
        self.launched.as_ref().map(|l| l.runner.presses())
    }

    /// Arrêt en arrière-plan (le fil finit son tour et d3-mini s'arrête) : la
    /// fenêtre ne se fige pas.
    fn stop(&mut self) {
        self.pending = false;
        if let Some(launched) = self.launched.take() {
            self.stopping = Some(std::thread::spawn(move || drop(launched)));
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
        self.launched.is_some()
    }

    pub(super) fn starting(&self) -> bool {
        self.pending
    }

    /// Pourquoi il n'a pas démarré, ou s'est arrêté.
    pub(super) fn errors(&self) -> Vec<String> {
        self.error
            .iter()
            .cloned()
            .chain(self.read_view(|v| v.error.clone()))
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
        if let Some(launched) = &self.launched {
            launched.runner.press();
        }
    }

    /// Essai des modèles de texte en cours (il compte dans les appels du
    /// jour, comme l'assistant).
    pub(super) fn trial_running(&self) -> bool {
        self.trial.as_ref().is_some_and(TrialRun::running)
    }
}

/// Avancement d'un réglage du seuil (fil à part).
#[derive(Debug, Clone, Default)]
struct CalibrationState {
    done: usize,
    total: usize,
    result: Option<Result<Calibration, String>>,
}

/// Ce qu'est devenu le seuil trouvé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Applied {
    /// Écrit dans les réglages.
    Written,
    /// Il perdrait des répliques à garder.
    Unsafe,
    /// Un autre modèle a été choisi pendant le réglage.
    ModelChanged,
}

/// Réglage du seuil du choix (`backup` faux) ou du secours, pour un modèle.
struct CalibrationRun {
    backup: bool,
    server: DecisionEndpoint,
    slot: Arc<Mutex<CalibrationState>>,
    cancel: Arc<AtomicBool>,
    applied: Option<Applied>,
}

impl CalibrationRun {
    fn start(backup: bool, ep: DecisionEndpoint, ctx: &egui::Context) -> Self {
        let slot = Arc::new(Mutex::new(CalibrationState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let run = Self {
            backup,
            server: ep.clone(),
            slot: slot.clone(),
            cancel: cancel.clone(),
            applied: None,
        };
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut progress = |done, total| {
                if let Ok(mut s) = slot.lock() {
                    (s.done, s.total) = (done, total);
                }
                super::wake(&ctx);
            };
            let result = guarded(|| {
                let key = triage::server_key(&ep, secrets::reader())?;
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

    fn state(&self) -> CalibrationState {
        self.slot.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Ce qu'il y a à en dire ; `current` : le modèle réglé est toujours
    /// choisi (un résultat ne dit rien d'un autre modèle).
    fn tuning(&self, current: bool) -> Option<Tuning> {
        let CalibrationState {
            done,
            total,
            result,
        } = self.state();
        match (result, self.applied) {
            // Arrêté par l'utilisateur : rien n'a échoué.
            (Some(Err(_)), _) if self.cancel.load(Ordering::Relaxed) => None,
            (Some(Err(error)), _) => current.then_some(Tuning::Failed(error)),
            (Some(Ok(result)), Some(applied)) => (current || applied == Applied::ModelChanged)
                .then_some(Tuning::Done { applied, result }),
            (None, _) | (Some(Ok(_)), None) => Some(Tuning::Running { done, total }),
        }
    }
}

/// Où en est le réglage du seuil.
#[derive(Debug, PartialEq)]
pub(super) enum Tuning {
    Running {
        done: usize,
        total: usize,
    },
    Failed(String),
    Done {
        applied: Applied,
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
        self.apply_tuning();
        let reads = self.assistant_reads();
        let writing = self.subtitles.busy() || self.flow_writes(true);
        if !writing && self.assistant.launched() {
            self.assistant.stop();
        }
        let trial = self.assistant.trial_running();
        let a = &mut self.assistant;
        if !a.pending {
            return;
        }
        a.read |= reads;
        match start_order(reads, writing, a.read, trial) {
            Start::Wait => {}
            Start::Go => self.launch_assistant(ctx),
            Start::Forget => a.pending = false,
            // La raison est dite avec la conversation.
            Start::Fail => {
                a.pending = false;
                a.error =
                    Some(tr!("gui_assistant.the_conversation_didnt_start_neither_did").into());
            }
        }
    }

    fn launch_assistant(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        // Le fil de l'assistant reçoit les clés lues : il n'attend pas le
        // trousseau, que la fermeture attendrait avec lui.
        self.request_keys();
        let settings = AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services);
        self.keys.ensure(&triage_key_ids(&settings.triage));
        let keys = self.keys.snapshot();
        let online = self.online(ASSISTANT_USAGES);
        let known = keys.clone();
        let options = RunnerOptions {
            keys: Box::new(move |id| known.get(id).cloned().unwrap_or(Ok(None))),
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
        match AssistantRunner::start(seance, settings.clone(), options, view) {
            Ok(runner) => {
                a.launched = Some(Launched {
                    runner,
                    settings,
                    keys,
                    online,
                });
            }
            Err(e) => a.error = Some(e),
        }
    }

    /// Lance l'assistant sur la séance : il part dès que quelque chose y
    /// écrit.
    pub(super) fn start_assistant(&mut self) {
        let a = &mut self.assistant;
        a.error = None;
        a.pending = true;
        a.read = false;
    }

    /// Les réglages, ou une clé dont il se sert, ont changé depuis le départ
    /// de l'assistant : il garde les siens.
    pub(super) fn assistant_outdated(&self) -> bool {
        self.assistant.launched.as_ref().is_some_and(|l| {
            l.settings != AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services)
                || l.settings
                    .key_ids()
                    .iter()
                    .any(|id| key_replaced(l.keys.get(id), &self.keys, id))
        })
    }

    /// Arrête l'assistant et le relance avec les réglages d'aujourd'hui.
    pub(super) fn restart_assistant(&mut self) {
        self.assistant.stop();
        self.start_assistant();
    }

    /// Une clé de service vient d'être enregistrée ou retirée : sa présence
    /// est relue, et ce qui en garde une la relit (la dictée).
    pub(super) fn service_key_changed(&mut self, of: &Declared) {
        self.assistant.service_changed(of);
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
    /// (`TextAccess::resolve`).
    pub(super) fn text_blocked(&mut self) -> Option<String> {
        self.request_keys();
        let settings = AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services);
        TextAccess::resolve(&settings, &|id: &KeyId| self.keys.read(id)).err()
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

    /// Serveur du choix, ou du secours s'il y en a un.
    pub(super) fn triage_server(
        &self,
        backup: bool,
    ) -> Option<Result<DecisionEndpoint, EndpointError>> {
        let t = &self.cfg.assistant.triage;
        if backup {
            t.backup_endpoint(&self.cfg.services)
        } else {
            Some(t.endpoint(&self.cfg.services))
        }
    }

    /// `server` est encore le choix, ou le secours : le seuil à part.
    fn still_chosen(&self, backup: bool, server: &DecisionEndpoint) -> bool {
        self.triage_server(backup)
            .is_some_and(|now| now.is_ok_and(|now| now.same_server(server)))
    }

    /// Envoie une phrase d'essai au modèle de décision choisi.
    pub(super) fn try_triage(&mut self, ctx: &egui::Context) {
        let Some(Ok(server)) = self.triage_server(false) else {
            return;
        };
        let ep = server.clone();
        let check = Job::spawn(ctx, move || {
            let key = triage::server_key(&ep, secrets::reader())?;
            let client = TriageClient::new(&ep, key);
            let started = Instant::now();
            client.judge(triage::SAMPLE).map(|p| (p, started.elapsed()))
        });
        self.assistant.triage_check = Some((server, check));
    }

    /// Essai du tri, s'il porte sur le modèle choisi : `Some(None)` tant
    /// qu'il tourne. Jugé au seuil d'aujourd'hui.
    pub(super) fn triage_tried(&self) -> Option<Option<TriageVerdict>> {
        let (tried, check) = self.assistant.triage_check.as_ref()?;
        let now = self.triage_server(false)?.ok()?;
        now.same_server(tried).then(|| {
            check
                .result()
                .map(|r| r.map(|(p, took)| (p, took, now.keeps(p))))
        })
    }

    /// Règle le seuil du choix, ou de son secours.
    pub(super) fn tune_threshold(&mut self, backup: bool, ctx: &egui::Context) {
        if let Some(Ok(ep)) = self.triage_server(backup) {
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

    /// Écrit une fois le seuil trouvé, liste fermée ou non, s'il est sûr et
    /// si le modèle réglé est toujours choisi.
    fn apply_tuning(&mut self) {
        let Some(run) = &self.assistant.calibration else {
            return;
        };
        if run.applied.is_some() {
            return;
        }
        let Some(Ok(found)) = run.state().result else {
            return;
        };
        let backup = run.backup;
        let applied = if found.lost > 0 {
            Applied::Unsafe
        } else if self.still_chosen(backup, &run.server) {
            Applied::Written
        } else {
            Applied::ModelChanged
        };
        if applied == Applied::Written {
            let t = &mut self.cfg.assistant.triage;
            match &mut t.backup {
                Some(b) if backup => b.threshold = found.threshold,
                _ => t.threshold = found.threshold,
            }
        }
        if let Some(run) = &mut self.assistant.calibration {
            run.applied = Some(applied);
        }
    }

    /// Avancement ou résultat du réglage du choix, ou de son secours.
    pub(super) fn tuning(&self, backup: bool) -> Option<Tuning> {
        let run = self.assistant.calibration.as_ref()?;
        if run.backup != backup {
            return None;
        }
        run.tuning(self.still_chosen(backup, &run.server))
    }
}

#[cfg(test)]
mod tests {
    use voxbridge_core::config::TriageProtocol;

    use super::*;

    /// Écrit aussi dans le compte rendu : « Paul : » s'y cherche au clavier.
    #[test]
    fn a_quoted_reply_has_plain_spaces() {
        assert_eq!(
            about_reply("Paul", "On part lundi."),
            "Paul : « On part lundi. »"
        );
    }

    /// Un service qui change efface l'essai de ses modèles, pas des autres.
    #[test]
    fn a_result_goes_away_with_its_own_service_only() {
        let of = |id: &str| Declared::Service(id.into());
        let server = DecisionEndpoint {
            protocol: TriageProtocol::Chat,
            base_url: "https://h.example/v1".into(),
            model: "tri".into(),
            threshold: 30,
            service: Some("b".into()),
            keyless: false,
        };
        let shown = |changed: &Declared| {
            let mut ui = AssistantUi::default();
            let gemini = ("gemini-x".to_owned(), None);
            let texts = (gemini, ("texte".to_owned(), Some("b".to_owned())));
            ui.trial = Some(TrialRun::done(texts));
            let tried = TriageCheck::done(Some(Ok((0.5, Duration::ZERO))));
            ui.triage_check = Some((server.clone(), tried));
            ui.service_changed(changed);
            (ui.trial.is_some(), ui.triage_check.is_some())
        };
        assert_eq!(shown(&of("a")), (true, true));
        assert_eq!(shown(&of("b")), (false, false));
        assert_eq!(shown(&Declared::Gemini), (false, true));
    }

    /// Arrêtée pendant l'essai des modèles, la conversation avait démarré :
    /// l'assistant s'oublie sans accuser personne.
    #[test]
    fn the_assistant_starts_with_what_it_reads() {
        // Rien ne démarre.
        assert_eq!(start_order(false, false, false, false), Start::Fail);
        assert_eq!(start_order(false, false, false, true), Start::Fail);
        // Elle démarre, puis tourne.
        assert_eq!(start_order(false, true, false, false), Start::Wait);
        assert_eq!(start_order(true, true, true, false), Start::Go);
        // Les modèles s'essaient : après eux.
        assert_eq!(start_order(true, true, true, true), Start::Wait);
        assert_eq!(start_order(false, false, true, true), Start::Forget);
        assert_eq!(start_order(false, false, true, false), Start::Forget);
        // Une traduction se relance : elle écrira de nouveau.
        assert_eq!(start_order(false, true, true, false), Start::Wait);
    }

    #[test]
    fn a_replaced_key_is_noticed_once_read_again() {
        let id = KeyId::Service("un".into());
        let mut keys = KeyStore::new(|_, _| Ok(None), || {});
        let then: KeyRead = Ok(Some("ancienne".into()));
        // Pas encore relue.
        assert!(!key_replaced(Some(&then), &keys, &id));
        keys.saved(id.clone(), "ancienne");
        assert!(!key_replaced(Some(&then), &keys, &id));
        keys.saved(id.clone(), "nouvelle");
        assert!(key_replaced(Some(&then), &keys, &id));
        // Partie sans elle (absente, ou trousseau illisible) : trouvée depuis.
        assert!(key_replaced(None, &keys, &id));
        assert!(key_replaced(Some(&Err("verrouillé".into())), &keys, &id));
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

    fn server(threshold: u8) -> DecisionEndpoint {
        DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: "http://127.0.0.1:1/v1".into(),
            model: "m".into(),
            threshold,
            service: None,
            keyless: false,
        }
    }

    /// Un résultat ne se montre que sous le modèle réglé ; seul « le modèle
    /// a changé pendant le réglage » se dit sous un autre.
    #[test]
    fn a_tuning_result_is_shown_under_its_model_only() {
        let found = Calibration {
            threshold: 30,
            ordinary_skipped: 9,
            ordinary: 10,
            lost: 0,
        };
        let run = |result, applied| CalibrationRun {
            backup: false,
            server: server(50),
            slot: Arc::new(Mutex::new(CalibrationState {
                done: 3,
                total: 9,
                result,
            })),
            cancel: Arc::default(),
            applied,
        };
        let failed = run(Some(Err("panne".into())), None);
        assert_eq!(failed.tuning(true), Some(Tuning::Failed("panne".into())));
        assert_eq!(failed.tuning(false), None);
        failed.cancel.store(true, Ordering::Relaxed);
        assert_eq!(failed.tuning(true), None);
        let written = run(Some(Ok(found.clone())), Some(Applied::Written));
        assert!(written.tuning(true).is_some() && written.tuning(false).is_none());
        let changed = run(Some(Ok(found)), Some(Applied::ModelChanged));
        assert!(changed.tuning(false).is_some());
        assert!(matches!(
            run(None, None).tuning(false),
            Some(Tuning::Running { done: 3, total: 9 })
        ));
    }

    /// Le verdict d'un essai suit le seuil ; il ne vaut que pour l'adresse
    /// essayée.
    #[test]
    fn a_verdict_follows_the_threshold_not_the_address() {
        assert!(!server(30).keeps(0.25) && server(20).keeps(0.25));
        assert!(server(30).same_server(&server(20)));
        let moved = DecisionEndpoint {
            base_url: "http://127.0.0.1:2/v1".into(),
            ..server(30)
        };
        assert!(!server(30).same_server(&moved));
    }
}
