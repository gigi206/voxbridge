//! Onglet « Assistant » : l'assistant lit les sous-titres en direct. Sur
//! demande (bouton), ce que je peux répondre à la dernière réplique s'affiche
//! à l'écran, au-dessus des sous-titres ; le mode auto ajoute une fiche après
//! chaque réplique. Démarrer l'assistant démarre les sous-titres (sources de
//! leur onglet) ; les arrêter l'arrête. L'assistant tourne dans son propre fil
//! (`crate::assistant::runner`) : la fenêtre peut être cachée.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{SubtitleEngine, TriageConfig, TriageProtocol};
use voxbridge_core::offers::{self, Probe, State};
use voxbridge_gemini::models::Family;

use super::VoxApp;
use super::models::model_combo;
use super::subtitles::overlay_checkbox;
use crate::assistant::runner::{
    AssistantRunner, AssistantView, RunnerOptions, SharedView, lock_view,
};
use crate::assistant::screen::kind_label;
use crate::assistant::triage::{self, TriageClient};
use crate::assistant::{AssistantSettings, Source};
use crate::dictation::launcher;
use crate::overlay::{Answer, AnswerState};
use crate::secrets::{self, KeySource};
use crate::theme;

/// Fiches affichées au plus, les plus récentes d'abord.
const SHOWN_CARDS: usize = 30;
/// Réponses affichées au plus, les plus récentes d'abord.
const SHOWN_ANSWERS: usize = 30;
/// Fin de la réplique citée au-dessus d'une réponse, en caractères.
const QUOTE_CHARS: usize = 90;
/// Phrase d'essai du tri (« Tester ») : à garder.
const TRIAGE_SAMPLE: &str =
    "Nouvelle réplique, de Interlocuteur : « La tour Eiffel mesure cinq cents mètres. »";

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
    /// Clé de la passerelle du tri (origine, 4 derniers caractères), lue une fois.
    triage_key: Option<Option<(KeySource, String)>>,
    triage_key_input: String,
    triage_key_message: Option<String>,
    triage_check: Option<TriageCheck>,
    /// Sondes des serveurs du tri, par adresse.
    probes: HashMap<String, ProbeSlot>,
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

fn protocol_label(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::SystemOne => "local (System One)",
        TriageProtocol::Chat => "passerelle (compatible OpenAI)",
    }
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
                let settings = AssistantSettings::from_config(&self.cfg.assistant);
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
    /// précédente a plus de 30 s (clé de la passerelle lue dans son fil).
    fn probe(&mut self, base_url: &str, with_key: bool, ctx: &egui::Context) -> Probe {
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
                let key = with_key
                    .then(|| secrets::triage_api_key().map(|(k, _)| k))
                    .flatten();
                let result = match triage::list_models(&url, key.as_deref()) {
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

    /// État du serveur du tri, ce qui se passe s'il ne peut pas servir, et un
    /// d3-mini local qui répond, s'il y en a un et qu'il n'est pas déjà choisi.
    fn triage_state(&mut self, ui: &mut egui::Ui) {
        let t = self.cfg.assistant.triage.clone();
        let ctx = ui.ctx().clone();
        let gateway = t.protocol == TriageProtocol::Chat;
        let key = gateway && self.triage_key_found().is_some();
        let probe = offers::probed(&t).then(|| self.probe(&t.base_url, gateway, &ctx));
        let offer = offers::triage(&t, key, probe.as_ref());
        if offer.state != State::Incomplete {
            ui.horizontal(|ui| {
                ui.label(theme::sub("État"));
                state_label(ui, &offer.state);
            });
        }
        if let Some(note) = offers::triage_consequence(&offer) {
            theme::callout(ui, theme::WARNING, &note);
        }
        let local = TriageConfig::local();
        let already = !gateway && t.base_url.trim() == local.base_url;
        if !already {
            let found = self.probe(&local.base_url, false, &ctx);
            if offers::local_decision_found(Some(&found)) {
                ui.horizontal(|ui| {
                    ui.label(theme::hint(format!(
                        "{} répond sur cette machine ({}).",
                        offers::LOCAL_DECISION_MODEL,
                        local.base_url
                    )));
                    if ui.button("Utiliser").clicked() {
                        self.cfg.assistant.triage = TriageConfig {
                            enabled: true,
                            ..local
                        };
                        self.assistant.triage_check = None;
                    }
                });
            }
        }
    }

    /// Clé de la passerelle (origine, 4 derniers caractères), lue une fois.
    fn triage_key_found(&mut self) -> Option<(KeySource, String)> {
        self.assistant
            .triage_key
            .get_or_insert_with(|| {
                secrets::triage_api_key().map(|(key, source)| (source, secrets::key_tail(&key)))
            })
            .clone()
    }

    /// Serveur du tri, seuil, clé de la passerelle, essai.
    fn triage_settings(&mut self, ui: &mut egui::Ui) {
        let t = &mut self.cfg.assistant.triage;
        let before = t.protocol;
        egui::Grid::new("assistant_tri_grille")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Serveur"));
                egui::ComboBox::from_id_salt("assistant_tri_serveur")
                    .selected_text(protocol_label(t.protocol))
                    .show_ui(ui, |ui| {
                        for p in [TriageProtocol::SystemOne, TriageProtocol::Chat] {
                            ui.selectable_value(&mut t.protocol, p, protocol_label(p));
                        }
                    });
                ui.end_row();
                ui.label(theme::sub("Adresse"));
                ui.add(
                    egui::TextEdit::singleline(&mut t.base_url)
                        .hint_text("https://…/v1")
                        .desired_width(260.0),
                );
                ui.end_row();
                ui.label(theme::sub("Modèle"));
                ui.add(
                    egui::TextEdit::singleline(&mut t.model)
                        .hint_text("nom du modèle de décision")
                        .desired_width(260.0),
                );
                ui.end_row();
                ui.label(theme::sub("Seuil"));
                ui.add(
                    egui::Slider::new(&mut t.threshold, 5..=90)
                        .custom_formatter(|v, _| format!("{:.2}", v / 100.0)),
                )
                .on_hover_text(
                    "Au-dessous, la réplique n'est pas envoyée seule. Propre à chaque modèle : \
                     0,30 pour d3-mini (validé) ; pour un autre, à régler par des essais.",
                );
                ui.end_row();
            });
        // Autre serveur : ses réglages d'origine.
        if t.protocol != before {
            *t = TriageConfig {
                enabled: true,
                ..match t.protocol {
                    TriageProtocol::SystemOne => TriageConfig::local(),
                    TriageProtocol::Chat => TriageConfig::gateway(),
                }
            };
            self.assistant.triage_check = None;
        }
        let gateway = t.protocol == TriageProtocol::Chat;
        let complete = t.is_complete();
        ui.label(theme::hint(if gateway {
            "Le texte de chaque réplique part vers cette passerelle."
        } else {
            "llama-server avec d3-mini, sur cette machine (≈ 3,6 Go de mémoire graphique)."
        }));
        if !complete {
            ui.label(
                theme::hint("Adresse et modèle à renseigner : sans eux, pas de tri.")
                    .color(theme::WARNING),
            );
        }
        if gateway {
            self.triage_key(ui);
        }
        self.triage_state(ui);
        let ui_state = &mut self.assistant;
        let running = ui_state
            .triage_check
            .as_ref()
            .is_some_and(|c| c.lock().map(|r| r.is_none()).unwrap_or(false));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!running && complete, egui::Button::new("Tester"))
                .on_hover_text("envoie une phrase d'essai au modèle de décision")
                .clicked()
            {
                let cfg = self.cfg.assistant.triage.clone();
                let slot = TriageCheck::default();
                let (out, ctx) = (slot.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let key = (cfg.protocol == TriageProtocol::Chat)
                        .then(|| secrets::triage_api_key().map(|(k, _)| k))
                        .flatten();
                    let client = TriageClient::new(&cfg, key);
                    let started = Instant::now();
                    let result = client
                        .judge(TRIAGE_SAMPLE)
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

    /// Clé de la passerelle : origine, saisie.
    fn triage_key(&mut self, ui: &mut egui::Ui) {
        let a = &mut self.assistant;
        let found = a.triage_key.get_or_insert_with(|| {
            secrets::triage_api_key().map(|(key, source)| (source, secrets::key_tail(&key)))
        });
        ui.label(theme::sub(match found {
            Some((KeySource::Keyring, tail)) => {
                format!("Clé : trousseau système, se termine par « {tail} ».")
            }
            Some((KeySource::Environment, tail)) => {
                format!("Clé : variable VOXBRIDGE_TRIAGE_API_KEY, se termine par « {tail} ».")
            }
            None => "Aucune clé : colle celle de la passerelle.".to_owned(),
        }));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut a.triage_key_input)
                    .password(true)
                    .hint_text("coller la clé")
                    .desired_width(220.0),
            );
            let typed = !a.triage_key_input.trim().is_empty();
            if theme::primary_button(ui, typed, "Enregistrer").clicked() {
                a.triage_key_message = secrets::save_triage_api_key(&a.triage_key_input).err();
                if a.triage_key_message.is_none() {
                    a.triage_key_input.clear();
                }
                a.triage_key = None;
                a.triage_check = None;
                // Nouvelle clé : la passerelle est sondée de nouveau tout de suite.
                a.probes.clear();
            }
        });
        if let Some(message) = &a.triage_key_message {
            theme::callout(ui, theme::ERROR, &format!("trousseau : {message}"));
        }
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
