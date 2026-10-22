//! Onglet « Assistant » : l'assistant lit les sous-titres en direct. Sur
//! demande (bouton), ce que je peux répondre à la dernière réplique s'affiche
//! à l'écran, au-dessus des sous-titres ; le mode auto ajoute une fiche après
//! chaque réplique. Démarrer l'assistant démarre les sous-titres (sources de
//! leur onglet) ; les arrêter l'arrête. L'assistant tourne dans son propre fil
//! (`crate::assistant::runner`) : la fenêtre peut être cachée.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use voxbridge_core::calibration::{self, Calibration};
use voxbridge_core::config::{
    Capability, DecisionEndpoint, DecisionRef, SubtitleEngine, TriageConfig, TriageProtocol,
};
use voxbridge_core::local_decision;
use voxbridge_core::offers::{self, Probe, State};
use voxbridge_core::usages::Sink;
use voxbridge_gemini::models::Family;

use super::VoxApp;
use super::models::model_combo;
use super::subtitles::overlay_checkbox;
use crate::assistant::local_server;
use crate::assistant::runner::{
    AssistantRunner, AssistantView, RunnerOptions, SharedView, lock_view,
};
use crate::assistant::screen::kind_label;
use crate::assistant::triage::{self, TriageClient};
use crate::assistant::{AssistantSettings, Source};
use crate::dictation::launcher;
use crate::overlay::{Answer, AnswerState};
use crate::secrets;
use crate::theme;

/// Fiches affichées au plus, les plus récentes d'abord.
const SHOWN_CARDS: usize = 30;
/// Réponses affichées au plus, les plus récentes d'abord.
const SHOWN_ANSWERS: usize = 30;
/// Fin de la réplique citée au-dessus d'une réponse, en caractères.
const QUOTE_CHARS: usize = 90;
/// Sonde d'un serveur du tri (liste de ses modèles), refaite au plus toutes
/// les 30 s, seulement quand l'onglet est affiché.
const PROBE_EVERY: Duration = Duration::from_secs(30);

/// Dernière sonde d'une adresse : lancée à, résultat, en cours.
type ProbeSlot = Arc<Mutex<(Option<Instant>, Probe, bool)>>;

/// Essai du modèle de décision : probabilité et durée, ou l'erreur ; vide
/// tant qu'il tourne.
type TriageCheck = Arc<Mutex<Option<Result<(f64, Duration, bool), String>>>>;

#[derive(Default)]
pub(super) struct AssistantUi {
    runner: Option<AssistantRunner>,
    /// État du dernier assistant, gardé après l'arrêt.
    view: Option<SharedView>,
    /// Démarrage demandé : attend que les sous-titres tournent.
    pending: bool,
    error: Option<String>,
    /// Ouverture des Paramètres de GNOME ratée.
    settings_error: Option<String>,
    triage_check: Option<TriageCheck>,
    /// Sondes des serveurs du tri, par adresse.
    probes: HashMap<String, ProbeSlot>,
    /// Clé trouvée, par serveur (trousseau lu une fois ; oublié quand une clé
    /// change dans les Options).
    keys: HashMap<String, bool>,
    /// Réglage automatique du seuil, en cours ou fini.
    calibration: Option<CalibrationRun>,
    /// d3-mini et llama.cpp trouvés sur cette machine (relu au plus toutes
    /// les 30 s).
    local_startable: Option<(Instant, bool)>,
}

impl AssistantUi {
    /// d3-mini ou llama.cpp téléchargé ou supprimé (Options).
    pub(super) fn local_files_changed(&mut self) {
        self.local_startable = None;
    }

    /// Une clé a changé (Options) : relire le trousseau, sonder de nouveau.
    pub(super) fn keys_changed(&mut self) {
        self.keys.clear();
        self.probes.clear();
        self.triage_check = None;
    }
}

impl AssistantUi {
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

    /// Arrêt en arrière-plan (l'arrêt du fil attend la fin de ses demandes
    /// annulées) : la fenêtre ne se fige pas.
    fn stop(&mut self) {
        self.pending = false;
        if let Some(runner) = self.runner.take() {
            std::thread::spawn(move || drop(runner));
        }
    }

    fn snapshot(&self) -> AssistantView {
        self.view
            .as_ref()
            .map(|v| lock_view(v).clone())
            .unwrap_or_default()
    }
}

/// Où trouver la clé d'un serveur de décision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum KeyRef {
    None,
    /// Service des Options (trousseau).
    Service(String),
    /// Passerelle donnée à la main (trousseau du tri, sinon variable).
    Typed,
}

impl KeyRef {
    fn of(ep: &DecisionEndpoint) -> Self {
        match (&ep.service, ep.protocol) {
            (Some(id), _) => KeyRef::Service(id.clone()),
            (None, TriageProtocol::Chat) => KeyRef::Typed,
            (None, TriageProtocol::SystemOne) => KeyRef::None,
        }
    }

    /// La clé (trousseau : à lire hors du fil de la fenêtre si possible).
    fn resolve(&self) -> Option<String> {
        match self {
            KeyRef::None => None,
            KeyRef::Service(id) => secrets::service_key(id),
            KeyRef::Typed => secrets::triage_api_key().map(|(k, _)| k),
        }
    }
}

/// « Régler » : seuil choisi automatiquement par le jeu d'essai.
fn calibrate_button(ui: &mut egui::Ui, enabled: bool, on_demand: bool) -> bool {
    let button = ui
        .add_enabled(enabled && !on_demand, egui::Button::new("Régler").small())
        .on_hover_text(format!(
            "envoie au modèle {} phrases d'essai (jamais une conversation) et choisit le seuil \
             le plus haut qui garde toutes celles à garder, avec une marge ; sur une passerelle, \
             ce sont autant d'appels",
            calibration::samples().len()
        ));
    if on_demand {
        button.on_disabled_hover_text(NOT_STARTED).clicked()
    } else {
        button.clicked()
    }
}

/// Tester ou Régler un d3-mini que voxbridge n'a pas encore lancé.
const NOT_STARTED: &str = "d3-mini n'est lancé qu'avec l'assistant : à essayer pendant qu'il \
                           tourne (seuil validé : 0,30)";

/// Avancement d'un réglage du seuil (fil à part).
#[derive(Debug, Clone, Default)]
struct CalibrationState {
    done: usize,
    total: usize,
    result: Option<Result<Calibration, String>>,
}

/// Réglage du seuil du choix (`backup` faux) ou du secours, pour un modèle.
pub(super) struct CalibrationRun {
    backup: bool,
    model: String,
    service: Option<String>,
    slot: Arc<Mutex<CalibrationState>>,
    cancel: Arc<AtomicBool>,
    applied: bool,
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
        };
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let key = KeyRef::of(&ep).resolve();
            let mut progress = |done, total| {
                if let Ok(mut s) = slot.lock() {
                    (s.done, s.total) = (done, total);
                }
                ctx.request_repaint();
            };
            let result = triage::calibrate(&ep, key, &mut progress, &cancel);
            if let Ok(mut s) = slot.lock() {
                s.result = Some(result);
            }
            ctx.request_repaint();
        });
        run
    }

    fn running(&self) -> bool {
        self.slot.lock().is_ok_and(|s| s.result.is_none())
    }
}

/// Modèle de décision proposé pour le tri.
struct DecisionOffer {
    label: String,
    service: Option<String>,
    /// Serveur local : son adresse.
    base_url: String,
    model: String,
}

impl DecisionOffer {
    /// Ce modèle comme secours (seuil 0,30 de départ, à régler).
    fn as_ref(&self) -> DecisionRef {
        DecisionRef {
            service: self.service.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            threshold: 30,
        }
    }

    fn matches_ref(&self, r: &DecisionRef) -> bool {
        r.model.trim() == self.model && r.service == self.service
    }

    fn matches(&self, t: &TriageConfig) -> bool {
        t.model.trim() == self.model
            && match &self.service {
                Some(id) => t.service.as_ref() == Some(id),
                None => t.service.is_none() && t.protocol == TriageProtocol::SystemOne,
            }
    }
}

/// Point et libellé de l'état d'une offre.
fn state_label(ui: &mut egui::Ui, state: &State) {
    let color = match state {
        State::Ready => theme::SUCCESS,
        s if s.unavailable() => theme::WARNING,
        _ => theme::TEXT_FAINT,
    };
    ui.label(
        RichText::new(format!("● {}", state.label()))
            .size(12.5)
            .color(color),
    );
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

/// Réponses de la session, la plus récente d'abord ; avant elles, l'attente
/// en cours à l'écran.
fn answers(ui: &mut egui::Ui, view: &AssistantView) {
    if let Some(a) = &view.answer
        && matches!(
            a.state,
            AnswerState::Waiting | AnswerState::TextPending | AnswerState::NoText
        )
    {
        answer_rows(ui, a);
        ui.add_space(4.0);
    }
    if view.given.is_empty() {
        ui.label(theme::hint("aucune réponse pour l'instant"));
    }
    for (i, given) in view.given.iter().enumerate().rev().take(SHOWN_ANSWERS) {
        ui.horizontal_wrapped(|ui| {
            if view.given_on_screen == Some(i) {
                theme::pill(ui, theme::SUCCESS, "à l'écran");
            }
            let mut head: Vec<String> = view
                .clock
                .zip(chrono::TimeDelta::from_std(Duration::from_secs_f64(given.at.max(0.0))).ok())
                .map(|(clock, at)| (clock + at).format("%H:%M:%S").to_string())
                .into_iter()
                .collect();
            if let Some(r) = &given.about {
                head.push(format!(
                    "réplique {} de {} : « {} »",
                    r.number,
                    r.name,
                    quote_tail(&r.text)
                ));
            }
            if !head.is_empty() {
                ui.label(theme::hint(head.join(" · ")));
            }
        });
        answer_rows(ui, &given.answer);
        ui.add_space(4.0);
    }
}

/// Réponse telle qu'à l'écran : état, puis texte.
fn answer_rows(ui: &mut egui::Ui, answer: &Answer) {
    if let Some(status) = answer.status() {
        let color = match answer.state {
            AnswerState::Failed | AnswerState::Incomplete => theme::WARNING,
            _ => theme::TEXT_SUB,
        };
        ui.label(theme::hint(status).color(color));
    }
    if !answer.text.trim().is_empty() {
        ui.add(egui::Label::new(RichText::new(&answer.text).color(theme::TEXT)).wrap());
    }
}

impl VoxApp {
    /// Démarrage (sous-titres d'abord s'il le faut) et arrêt de l'assistant
    /// avec les sous-titres (appelé à chaque image).
    pub(super) fn drain_assistant(&mut self, ctx: &egui::Context) {
        let session = self.subtitles.session();
        let a = &mut self.assistant;
        if session.is_none() && a.runner.is_some() {
            a.stop();
        }
        if !a.pending {
            return;
        }
        match session {
            Some(session) => {
                a.pending = false;
                let ctx = ctx.clone();
                let options = RunnerOptions {
                    key: None,
                    screen: true,
                    forward: None,
                    notify: Arc::new(move || ctx.request_repaint()),
                };
                let settings =
                    AssistantSettings::from_config(&self.cfg.assistant, &self.cfg.services);
                match AssistantRunner::start(Source::of(session), settings, options) {
                    Ok(runner) => {
                        a.view = Some(runner.view());
                        a.runner = Some(runner);
                    }
                    Err(e) => a.error = Some(e),
                }
            }
            // Sous-titres pas démarrés (raison dans leur onglet).
            None if !self.subtitles.busy() => {
                a.pending = false;
                a.error = Some("les sous-titres n'ont pas démarré (voir leur onglet)".into());
            }
            None => {}
        }
    }

    pub(super) fn start_assistant(&mut self, ctx: &egui::Context) {
        let a = &mut self.assistant;
        a.error = None;
        a.view = None;
        a.pending = true;
        if !self.subtitles.busy() {
            self.start_subtitles(ctx);
        }
    }

    pub(super) fn assistant_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let view = self.assistant.snapshot();
        let running = self.assistant.runner.is_some();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Assistant")
                    .font(theme::semibold(17.0))
                    .color(theme::TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (color, text) = if self.assistant.pending
                    || (running && !view.running && view.error.is_none())
                {
                    (theme::WARNING, "démarrage…")
                } else if running && view.running {
                    (theme::SUCCESS, "en cours")
                } else if running {
                    (theme::ERROR, "en échec")
                } else {
                    (theme::TEXT_FAINT, "arrêté")
                };
                theme::pill(ui, color, text);
            });
        });
        ui.label(theme::hint(
            "Lit les sous-titres en direct. « Demander » affiche à l'écran, au-dessus des \
             sous-titres, ce que tu peux répondre à la dernière réplique ; redemander sans \
             que rien n'ait été dit depuis la cache. Le mode auto ajoute une fiche après \
             chaque réplique (question, erreur, terme).",
        ));
        ui.add_space(2.0);
        if !self.assistant.busy() {
            self.assistant_settings(ui);
            self.assistant_subtitles(ui);
            ui.add_space(4.0);
        }
        self.assistant_start_stop(ui, ctx, &view);
        if self.subtitles.session().is_some() {
            overlay_checkbox(ui, &mut self.cfg.subtitles.overlay);
        }
        for e in self.assistant.error.iter().chain(view.error.iter()) {
            theme::callout(ui, theme::ERROR, e);
        }
        if self.cfg.assistant.solicited {
            theme::section(ui, "Raccourci");
            self.assistant_shortcut(ui);
        }
        if self.cfg.assistant.solicited || !view.given.is_empty() {
            theme::section(ui, "Réponses");
            answers(ui, &view);
        }
        if self.cfg.assistant.auto || !view.cards.is_empty() {
            theme::section(ui, "Fiches");
            if let Some(e) = &view.cards_error {
                ui.label(
                    theme::hint(format!("dernière demande en échec : {e}")).color(theme::WARNING),
                );
            }
            if let Some(t) = &view.triage {
                ui.label(theme::hint(format!(
                    "tri : {} répliques gardées, {} écartées",
                    t.kept, t.skipped
                )));
                if let Some(server) = &t.server {
                    ui.label(theme::hint(server));
                }
                if let Some(e) = &t.error {
                    ui.label(
                        theme::hint(format!("tri en échec, réplique envoyée : {e}"))
                            .color(theme::WARNING),
                    );
                }
            }
            if view.cards.is_empty() {
                ui.label(theme::hint("aucune fiche pour l'instant"));
            }
            for card in view.cards.iter().rev().take(SHOWN_CARDS) {
                ui.horizontal_wrapped(|ui| {
                    theme::pill(ui, theme::ACCENT, kind_label(card.kind));
                    ui.label(theme::hint(format!(
                        "réplique {} de {}",
                        card.reply, card.name
                    )));
                });
                ui.add(egui::Label::new(RichText::new(&card.text).color(theme::TEXT)).wrap());
                ui.add_space(4.0);
            }
        }
        if let Some((model, today)) = &view.calls {
            ui.add_space(4.0);
            ui.label(theme::hint(format!("{today} appels aujourd'hui à {model}")));
        }
    }

    fn assistant_settings(&mut self, ui: &mut egui::Ui) {
        theme::section(ui, "Modes");
        let a = &mut self.cfg.assistant;
        ui.checkbox(
            &mut a.solicited,
            "Sur demande : ce que je peux répondre, à l'écran",
        );
        ui.checkbox(&mut a.auto, "Auto : une fiche après chaque réplique");
        if a.auto {
            ui.indent("assistant_fiches", |ui| {
                ui.checkbox(
                    &mut a.cards_on_screen,
                    "Fiches aussi à l'écran, au-dessus des sous-titres",
                )
                .on_hover_text("Une réponse demandée passe avant : une fiche ne la remplace pas.");
                ui.checkbox(
                    &mut a.triage.enabled,
                    "Tri : n'envoyer que les répliques utiles",
                )
                .on_hover_text(
                    "Un modèle de décision juge chaque réplique ; celles qu'il écarte \
                     partent avec la suivante gardée, jamais seules.",
                );
                ui.label(theme::hint(if a.triage.enabled {
                    "Sans tri, ≈ 600 appels par heure de conversation ; avec, 45 à 70 % de \
                     moins dans les essais."
                } else {
                    "Une demande par réplique, soit ≈ 600 appels par heure de conversation."
                }));
            });
            if self.cfg.assistant.triage.enabled {
                ui.indent("assistant_tri", |ui| self.triage_settings(ui));
            }
        }
        theme::section(ui, "Modèle");
        let listed = self.models.ids(Family::Text);
        let key = self.key.is_some();
        let offer = |model: &str| offers::gemini_text(model, key, listed.as_deref());
        let mut choice = offer(&self.cfg.assistant.model);
        let mut backup_offer = None;
        egui::Grid::new("assistant_modeles")
            .num_columns(3)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Modèle"));
                model_combo(
                    ui,
                    "assistant_modele",
                    Family::Text,
                    &mut self.cfg.assistant.model,
                    &self.models,
                    None,
                );
                choice = offer(&self.cfg.assistant.model);
                state_label(ui, &choice.state);
                ui.end_row();
                ui.label(theme::sub("Secours"));
                let mut backup = self.cfg.assistant.backup_model.clone().unwrap_or_default();
                model_combo(
                    ui,
                    "assistant_secours",
                    Family::Text,
                    &mut backup,
                    &self.models,
                    Some("aucun"),
                );
                if !backup.is_empty() {
                    let b = offer(&backup);
                    state_label(ui, &b.state);
                    backup_offer = Some(b);
                }
                self.cfg.assistant.backup_model = (!backup.is_empty()).then_some(backup);
                ui.end_row();
            });
        if let Some(note) = offers::text_consequence(&choice, backup_offer.as_ref()) {
            theme::callout(ui, theme::WARNING, &note);
        }
        ui.label(theme::hint(
            "Secours : pris quand le modèle choisi refuse (quota, serveur saturé, délai dépassé).",
        ));
    }

    /// Dernier résultat de la sonde de `base_url` ; une nouvelle part si la
    /// précédente a plus de 30 s (clé lue dans son fil).
    fn probe(&mut self, base_url: &str, key: KeyRef, ctx: &egui::Context) -> Probe {
        let slot = self
            .assistant
            .probes
            .entry(base_url.trim().to_owned())
            .or_insert_with(|| Arc::new(Mutex::new((None, Probe::Pending, false))))
            .clone();
        let mut state = slot.lock().unwrap_or_else(|e| e.into_inner());
        if !state.2 && state.0.is_none_or(|at| at.elapsed() >= PROBE_EVERY) {
            state.0 = Some(Instant::now());
            state.2 = true;
            let (out, ctx, url) = (slot.clone(), ctx.clone(), base_url.trim().to_owned());
            std::thread::spawn(move || {
                let result = match triage::list_models(&url, key.resolve().as_deref()) {
                    Ok(ids) => Probe::Answered(ids),
                    Err(e) => Probe::Failed(e),
                };
                let mut s = out.lock().unwrap_or_else(|e| e.into_inner());
                s.1 = result;
                s.2 = false;
                ctx.request_repaint();
            });
        }
        state.1.clone()
    }

    /// Avancement ou résultat du réglage du seuil ; un résultat sûr est
    /// appliqué une fois, au modèle réglé s'il est toujours choisi.
    fn calibration_line(&mut self, ui: &mut egui::Ui) {
        let Some(run) = self.assistant.calibration.as_mut() else {
            return;
        };
        let state = run.slot.lock().map(|s| s.clone()).unwrap_or_default();
        let which = if run.backup { " du secours" } else { "" };
        match &state.result {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(theme::sub(format!(
                        "réglage du seuil{which} : {} / {} phrases d'essai",
                        state.done, state.total
                    )));
                    if ui.small_button("arrêter").clicked() {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                });
            }
            Some(Err(e)) => {
                ui.label(theme::hint(format!("réglage impossible : {e}")).color(theme::WARNING));
            }
            Some(Ok(c)) => {
                if !run.applied && c.lost == 0 {
                    run.applied = true;
                    let t = &mut self.cfg.assistant.triage;
                    let target = if run.backup {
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
                    }
                }
                let lowest: String = c.lowest.chars().take(60).collect();
                let decimal = |v: f64| format!("{v:.2}").replace('.', ",");
                let text = format!(
                    "Seuil{which} réglé : {} (la plus basse des répliques à garder : {}, \
                     « {lowest}… ») ; répliques courantes écartées : {} sur {}.",
                    decimal(f64::from(c.threshold) / 100.0),
                    decimal(c.safe),
                    c.ordinary_skipped,
                    c.ordinary
                );
                ui.label(theme::hint(text).color(theme::SUCCESS));
                if c.lost > 0 {
                    ui.label(
                        theme::hint(format!(
                            "Ce modèle sépare mal : même au plus bas, le seuil perdrait {} \
                             répliques à garder. Seuil non appliqué ; ce modèle n'est pas fait \
                             pour le tri.",
                            c.lost
                        ))
                        .color(theme::WARNING),
                    );
                } else if c.weak() {
                    ui.label(
                        theme::hint(
                            "Ce modèle écarte moins de la moitié des répliques courantes : le tri \
                             économisera peu.",
                        )
                        .color(theme::WARNING),
                    );
                }
            }
        }
    }

    /// Une clé existe pour ce serveur (trousseau lu une fois par clé).
    fn key_present(&mut self, key: &KeyRef) -> bool {
        let id = match key {
            KeyRef::None => return true,
            KeyRef::Service(id) => format!("service-{id}"),
            KeyRef::Typed => "tri".to_owned(),
        };
        *self
            .assistant
            .keys
            .entry(id)
            .or_insert_with(|| key.resolve().is_some())
    }

    /// voxbridge peut lancer d3-mini lui-même (modèle et llama.cpp trouvés).
    fn local_startable(&mut self) -> bool {
        match self.assistant.local_startable {
            Some((at, startable)) if at.elapsed() < PROBE_EVERY => startable,
            _ => {
                let startable = local_server::startable();
                self.assistant.local_startable = Some((Instant::now(), startable));
                startable
            }
        }
    }

    /// Modèles de décision proposés : d3-mini local s'il répond, si voxbridge
    /// peut le lancer, ou s'il est déjà choisi ; puis ceux des services des
    /// Options.
    fn decision_offers(&mut self, ctx: &egui::Context) -> Vec<DecisionOffer> {
        let mut offers = Vec::new();
        let startable = self.local_startable();
        let t = &self.cfg.assistant.triage;
        let local = TriageConfig::local();
        let current_local = t.service.is_none() && t.protocol == TriageProtocol::SystemOne;
        let found = self.probe(&local.base_url, KeyRef::None, ctx);
        if current_local || startable || offers::local_decision_found(Some(&found)) {
            let t = &self.cfg.assistant.triage;
            offers.push(DecisionOffer {
                label: format!("{} — cette machine", local.model),
                service: None,
                base_url: if current_local {
                    t.base_url.clone()
                } else {
                    local.base_url.clone()
                },
                model: local.model.clone(),
            });
        }
        for service in &self.cfg.services {
            for m in &service.models {
                if m.capability == Capability::Decision {
                    offers.push(DecisionOffer {
                        label: format!("{} — {}", m.id, service.name),
                        service: Some(service.id.clone()),
                        base_url: String::new(),
                        model: m.id.clone(),
                    });
                }
            }
        }
        offers
    }

    /// Modèle de décision, seuil, état, essai.
    fn triage_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let offers = self.decision_offers(&ctx);
        let services = self.cfg.services.clone();
        let t = self.cfg.assistant.triage.clone();
        let current = offers.iter().position(|o| o.matches(&t));
        let selected = match current {
            Some(i) => offers[i].label.clone(),
            None => match &t.service {
                Some(id) => match services.iter().find(|s| &s.id == id) {
                    Some(s) => format!("{} — {}", t.model.trim(), s.name),
                    None => format!("{} — service retiré", t.model.trim()),
                },
                None if t.model.trim().is_empty() => "aucun".to_owned(),
                None => format!("{} — {}", t.model.trim(), t.base_url.trim()),
            },
        };
        let endpoint = t.endpoint(&services).ok();
        let key = endpoint.as_ref().map_or(KeyRef::None, KeyRef::of);
        let key_ok = self.key_present(&key);
        let probe = endpoint
            .as_ref()
            .filter(|ep| offers::probed(ep))
            .map(|ep| self.probe(&ep.base_url, key.clone(), &ctx));
        let startable = self.local_startable();
        let offer = offers::triage(&t, &services, key_ok, probe.as_ref());
        let offer = match &endpoint {
            Some(ep) => offers::on_demand(offer, ep, startable),
            None => offer,
        };
        // Secours : autre modèle, essayé quand le premier ne répond pas.
        let backup_ep = t.backup_endpoint(&services).and_then(Result::ok);
        let backup_key = backup_ep.as_ref().map_or(KeyRef::None, KeyRef::of);
        let backup_key_ok = self.key_present(&backup_key);
        let backup_probe = backup_ep
            .as_ref()
            .filter(|ep| offers::probed(ep))
            .map(|ep| self.probe(&ep.base_url, backup_key, &ctx));
        let backup_offer =
            offers::triage_backup(&t, &services, backup_key_ok, backup_probe.as_ref()).map(|o| {
                match &backup_ep {
                    Some(ep) => offers::on_demand(o, ep, startable),
                    None => o,
                }
            });
        let backup_current = t
            .backup
            .as_ref()
            .and_then(|b| offers.iter().position(|o| o.matches_ref(b)));
        let backup_selected = match (&t.backup, backup_current) {
            (None, _) => "aucun".to_owned(),
            (Some(_), Some(i)) => offers[i].label.clone(),
            (Some(b), None) => match &b.service {
                Some(id) => match services.iter().find(|s| &s.id == id) {
                    Some(s) => format!("{} — {}", b.model.trim(), s.name),
                    None => format!("{} — service retiré", b.model.trim()),
                },
                None => format!("{} — {}", b.model.trim(), b.base_url.trim()),
            },
        };
        let mut picked = None;
        let mut backup_picked: Option<Option<usize>> = None;
        let mut calibrate: Option<bool> = None;
        let can_calibrate = !self
            .assistant
            .calibration
            .as_ref()
            .is_some_and(|c| c.running());
        let t = &mut self.cfg.assistant.triage;
        egui::Grid::new("assistant_tri_grille")
            .num_columns(3)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Modèle"));
                egui::ComboBox::from_id_salt("assistant_tri_modele")
                    .width(theme::field_width(ui))
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        if offers.is_empty() {
                            ui.label(theme::hint("aucun modèle de décision configuré"));
                        }
                        for (i, o) in offers.iter().enumerate() {
                            if ui.selectable_label(current == Some(i), &o.label).clicked() {
                                picked = Some(i);
                            }
                        }
                    });
                state_label(ui, &offer.state);
                ui.end_row();
                ui.label(theme::sub("Seuil"));
                ui.add(
                    egui::Slider::new(&mut t.threshold, 5..=90)
                        .custom_formatter(|v, _| format!("{:.2}", v / 100.0)),
                )
                .on_hover_text(
                    "Au-dessous, la réplique n'est pas envoyée seule. Propre à chaque modèle : \
                     0,30 pour d3-mini (validé) ; pour un autre, « Régler ».",
                );
                if calibrate_button(
                    ui,
                    can_calibrate && endpoint.is_some(),
                    offer.state == State::OnDemand,
                ) {
                    calibrate = Some(false);
                }
                ui.end_row();
                if t.service.is_none() && t.protocol == TriageProtocol::SystemOne {
                    ui.label(theme::sub("Adresse"));
                    ui.add(
                        egui::TextEdit::singleline(&mut t.base_url)
                            .hint_text("http://127.0.0.1:8899/v1")
                            .desired_width(260.0),
                    );
                    ui.end_row();
                }
                ui.label(theme::sub("Secours"));
                egui::ComboBox::from_id_salt("assistant_tri_secours")
                    .width(theme::field_width(ui))
                    .selected_text(backup_selected)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(t.backup.is_none(), "aucun").clicked() {
                            backup_picked = Some(None);
                        }
                        for (i, o) in offers.iter().enumerate() {
                            // Le choix lui-même n'est pas son propre secours.
                            if Some(i) == current {
                                continue;
                            }
                            if ui
                                .selectable_label(backup_current == Some(i), &o.label)
                                .clicked()
                            {
                                backup_picked = Some(Some(i));
                            }
                        }
                    })
                    .response
                    .on_hover_text("essayé quand le premier ne répond pas ; aucun d'office");
                if let Some(b) = &backup_offer {
                    state_label(ui, &b.state);
                }
                ui.end_row();
                if let Some(b) = t.backup.as_mut() {
                    ui.label(theme::sub("Seuil du secours"));
                    ui.add(
                        egui::Slider::new(&mut b.threshold, 5..=90)
                            .custom_formatter(|v, _| format!("{:.2}", v / 100.0)),
                    )
                    .on_hover_text("propre au modèle du secours");
                    if calibrate_button(
                        ui,
                        can_calibrate && backup_ep.is_some(),
                        backup_offer
                            .as_ref()
                            .is_some_and(|b| b.state == State::OnDemand),
                    ) {
                        calibrate = Some(true);
                    }
                    ui.end_row();
                }
            });
        if let Some(choice) = backup_picked {
            t.backup = choice.map(|i| offers[i].as_ref());
            self.assistant.triage_check = None;
        }
        // Autre modèle : son seuil est à régler (0,30 de départ ; validé pour d3-mini).
        if let Some(i) = picked.filter(|&i| Some(i) != current) {
            let o = &offers[i];
            *t = TriageConfig {
                enabled: true,
                service: o.service.clone(),
                protocol: TriageProtocol::SystemOne,
                base_url: o.base_url.clone(),
                model: o.model.clone(),
                threshold: 30,
                // Le secours reste, sauf s'il devient le choix lui-même.
                backup: t.backup.take().filter(|b| !o.matches_ref(b)),
            };
            self.assistant.triage_check = None;
        }
        let managed = endpoint
            .as_ref()
            .is_some_and(|ep| local_decision::managed_port(ep).is_some());
        ui.label(theme::hint(match &offer.sink {
            Sink::Local if managed => "Le tri se fait sur cette machine. Si rien ne répond à \
                                       cette adresse, voxbridge lance d3-mini avec l'assistant \
                                       et l'arrête avec lui : 3,6 Go de la carte graphique \
                                       pendant ce temps (Hibiki ne peut pas traduire en même \
                                       temps)."
                .to_owned(),
            Sink::Local => "Le tri se fait sur cette machine.".to_owned(),
            Sink::Remote(host) => format!("Le texte de chaque réplique jugée part vers {host}."),
            _ => "Ajoute un service dans Options, ou lance un serveur local d3-mini.".to_owned(),
        }));
        if let Some(note) = offers::triage_consequence(&offer, backup_offer.as_ref()) {
            theme::callout(ui, theme::WARNING, &note);
        }
        if let Some(backup) = calibrate {
            let ep = if backup {
                backup_ep.clone()
            } else {
                endpoint.clone()
            };
            if let Some(ep) = ep {
                self.assistant.calibration = Some(CalibrationRun::start(backup, ep, &ctx));
            }
        }
        self.calibration_line(ui);
        if ui.link("Gérer les services (Options)").clicked() {
            self.tab = super::Tab::Options;
        }
        let ui_state = &mut self.assistant;
        let running = ui_state
            .triage_check
            .as_ref()
            .is_some_and(|c| c.lock().map(|r| r.is_none()).unwrap_or(false));
        let on_demand = offer.state == State::OnDemand;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !running && endpoint.is_some() && !on_demand,
                    egui::Button::new("Tester"),
                )
                .on_hover_text("envoie une phrase d'essai au modèle de décision")
                .on_disabled_hover_text(if on_demand { NOT_STARTED } else { "" })
                .clicked()
                && let Some(ep) = endpoint.clone()
            {
                let slot = TriageCheck::default();
                let (out, ctx) = (slot.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let client = TriageClient::new(&ep, KeyRef::of(&ep).resolve());
                    let started = Instant::now();
                    let result = client
                        .judge(triage::SAMPLE)
                        .map(|p| (p, started.elapsed(), client.keeps(p)));
                    if let Ok(mut r) = out.lock() {
                        *r = Some(result);
                    }
                    ctx.request_repaint();
                });
                ui_state.triage_check = Some(slot);
            }
            let result = ui_state
                .triage_check
                .as_ref()
                .and_then(|c| c.lock().ok().map(|r| r.clone()));
            match result {
                Some(None) => {
                    ui.spinner();
                }
                Some(Some(Ok((p, took, keep)))) => {
                    let verdict = if keep {
                        "gardée"
                    } else {
                        "écartée : seuil trop haut ?"
                    };
                    ui.label(
                        RichText::new(format!(
                            "✓ réponse en {:.2} s, phrase d'essai {verdict} ({p:.2})",
                            took.as_secs_f32()
                        ))
                        .color(if keep {
                            theme::SUCCESS
                        } else {
                            theme::WARNING
                        }),
                    );
                }
                Some(Some(Err(e))) => {
                    ui.label(RichText::new(format!("échec : {e}")).color(theme::ERROR));
                }
                None => {}
            }
        });
        ui.label(theme::hint(
            "Si le modèle ne répond pas, la réplique est envoyée comme sans tri.",
        ));
    }

    /// Touches du raccourci, ou pourquoi il manque ; où les changer.
    fn assistant_shortcut(&mut self, ui: &mut egui::Ui) {
        let state = self.shortcut_state();
        let keys = state
            .triggers
            .as_ref()
            .and_then(|t| t.assistant.clone())
            .filter(|k| !k.is_empty());
        let warning = |ui: &mut egui::Ui, text: &str| {
            ui.label(theme::hint(text).color(theme::WARNING));
        };
        if !launcher::installed() {
            warning(
                ui,
                "GNOME ne transmet le raccourci qu'à une appli lancée depuis son lanceur : \
                 « Installer le lanceur » dans l'onglet Dictée.",
            );
        } else if !launcher::in_app_scope() {
            warning(
                ui,
                "voxbridge n'a pas été ouvert depuis le menu des applications : le raccourci \
                 n'y serait pas transmis. Le fermer et le rouvrir depuis le menu.",
            );
        } else if let Some(e) = &state.error {
            warning(ui, e);
        } else if let Some(keys) = &keys {
            ui.label(theme::hint(format!(
                "{keys} : même effet que « Demander », depuis n'importe quelle fenêtre."
            )));
        } else if state.triggers.is_some() {
            warning(ui, "raccourci de l'assistant refusé");
        } else {
            ui.label(theme::hint(
                "Ctrl+Alt+A par défaut, actif pendant que l'assistant tourne (GNOME demande \
                 l'accord la première fois).",
            ));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::hint(
                "Touches à changer dans Paramètres → Applications → voxbridge → Raccourcis \
                 globaux.",
            ));
            if ui.small_button("Ouvrir les Paramètres").clicked() {
                self.assistant.settings_error = std::process::Command::new("gnome-control-center")
                    .arg("applications")
                    .spawn()
                    .err()
                    .map(|e| format!("Paramètres de GNOME : {e}"));
            }
        });
        if let Some(e) = &self.assistant.settings_error {
            warning(ui, e);
        }
    }

    /// Réglages des sous-titres que lit l'assistant (les mêmes que dans leur
    /// onglet), tant qu'ils ne tournent pas.
    fn assistant_subtitles(&mut self, ui: &mut egui::Ui) {
        if self.subtitles.busy() {
            theme::section(ui, "Sous-titres");
            ui.label(theme::hint(
                "Sous-titres déjà en cours : l'assistant lira cette session (réglages \
                 modifiables après leur arrêt).",
            ));
            return;
        }
        theme::section(ui, "Sources");
        ui.label(theme::hint(
            "Ce que l'assistant écoute : réglages des sous-titres, communs avec leur onglet.",
        ));
        self.subtitle_sources(ui);
        theme::section(ui, "Transcription");
        self.subtitle_engine(ui);
        overlay_checkbox(ui, &mut self.cfg.subtitles.overlay);
    }

    fn assistant_start_stop(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        view: &AssistantView,
    ) {
        let a = &self.cfg.assistant;
        let s = &self.cfg.subtitles;
        let can_start = (a.solicited || a.auto) && (s.app.is_some() || s.mic_enabled);
        let solicited = a.solicited;
        let (start, stop, ask) = ui
            .horizontal(|ui| {
                if self.assistant.pending {
                    theme::primary_button(ui, false, "Démarrage…");
                    (false, false, false)
                } else if self.assistant.runner.is_some() {
                    let ask =
                        solicited && theme::primary_button(ui, view.running, "Demander").clicked();
                    let stop = theme::danger_button(ui, true, "Arrêter").clicked();
                    (false, stop, ask)
                } else {
                    let start = theme::primary_button(ui, can_start, "Démarrer")
                        .on_disabled_hover_text(
                            "choisir un mode, et une source dans l'onglet Sous-titres",
                        )
                        .clicked();
                    if !self.subtitles.busy() {
                        ui.label(theme::hint("démarre aussi les sous-titres"));
                    }
                    (start, false, false)
                }
            })
            .inner;
        if start {
            self.start_assistant(ctx);
        }
        if stop {
            self.assistant.stop();
        }
        if ask && let Some(runner) = &self.assistant.runner {
            runner.press();
        }
    }

    pub(super) fn assistant_footer(&self) -> &'static str {
        match self.cfg.subtitles.engine {
            SubtitleEngine::Gemini => {
                "Le son des sources (transcription Gemini) et la transcription (assistant) \
                 sont envoyés à Google."
            }
            _ => "Transcription locale ; l'assistant envoie la transcription à Google.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
