//! Onglet « Dictée » : maintenir Ctrl+Alt+Espace, parler, relâcher ; le texte
//! est tapé dans la fenêtre active. Le service tourne dans son propre thread
//! (la fenêtre peut être réduite) ; l'onglet en montre l'état et les réglages.

use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{DictationEngine, LocalAsr, OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};
use voxbridge_gemini::models::Family;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::languages::{speech_lang_combo, speech_lang_note};
use super::local_models::LocalModel;
use super::models::model_combo;
use crate::dictation::launcher;
use crate::dictation::portal::{self, PortalEvent};
use crate::dictation::service::{DictationService, ServiceEvent, ShortcutSink};
use crate::dictation::{CorrectionResult, DictationEvent, DictationSettings, Outcome};
use crate::{secrets, theme};

/// Bornes de l'attente de la correction (s).
const CORRECTION_TIMEOUT: std::ops::RangeInclusive<f32> = 1.0..=15.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Loading,
    Ready,
    Listening,
    Transcribing,
    Correcting,
    Unavailable,
}

pub(super) struct DictationUi {
    service: Option<DictationService>,
    rx: Option<mpsc::Receiver<ServiceEvent>>,
    /// Réglages et fin de clé du moteur en marche.
    applied: Option<(DictationSettings, Option<String>)>,
    phase: Phase,
    engine: Option<String>,
    level: f32,
    last: Option<Outcome>,
    typed: Option<String>,
    notice: Option<String>,
    error: Option<String>,
    launcher_message: Option<Result<String, String>>,
    trial_down: bool,
    /// Demande d'autorisation de frappe en cours, et sa réponse.
    authorizing: bool,
    authorization: Option<Result<(), String>>,
}

impl Default for DictationUi {
    fn default() -> Self {
        Self {
            service: None,
            rx: None,
            applied: None,
            phase: Phase::Loading,
            engine: None,
            level: 0.0,
            last: None,
            typed: None,
            notice: None,
            error: None,
            launcher_message: None,
            trial_down: false,
            authorizing: false,
            authorization: None,
        }
    }
}

impl DictationUi {
    pub(super) fn running(&self) -> bool {
        self.service.is_some()
    }

    /// Où le raccourci envoie ses appuis (service en marche).
    pub(super) fn shortcut_sink(&self) -> Option<ShortcutSink> {
        self.service.as_ref().map(DictationService::shortcut_sink)
    }

    pub(super) fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Loading | Phase::Listening | Phase::Transcribing | Phase::Correcting
        ) && self.running()
    }

    pub(super) fn shutdown(&mut self) {
        self.service = None;
        self.rx = None;
        self.applied = None;
    }

    fn on_event(&mut self, event: ServiceEvent) {
        match event {
            ServiceEvent::Dictation(event) => match event {
                DictationEvent::Ready { engine, .. } => {
                    self.phase = Phase::Ready;
                    self.engine = Some(engine);
                    self.error = None;
                }
                DictationEvent::Listening => {
                    self.phase = Phase::Listening;
                    self.level = 0.0;
                    self.error = None;
                    self.notice = None;
                }
                DictationEvent::Level(l) => self.level = l,
                DictationEvent::Transcribing => self.phase = Phase::Transcribing,
                DictationEvent::Correcting => self.phase = Phase::Correcting,
                DictationEvent::Done(outcome) => {
                    self.phase = Phase::Ready;
                    self.last = Some(outcome);
                    self.typed = None;
                }
                DictationEvent::Notice(n) => self.notice = Some(n),
                DictationEvent::Failed(e) => {
                    if self.phase == Phase::Loading {
                        self.phase = Phase::Unavailable;
                    } else if self.phase != Phase::Unavailable {
                        self.phase = Phase::Ready;
                    }
                    self.error = Some(e);
                }
            },
            ServiceEvent::Portal(event) => match event {
                // Portail de la frappe : ses propres échecs seulement (les
                // raccourcis sont déclarés par `crate::shortcuts`).
                PortalEvent::ShortcutUnavailable(e) => self.error = Some(e),
                PortalEvent::ShortcutsReady(_)
                | PortalEvent::ShortcutsChanged(_)
                | PortalEvent::AssistantPressed => {}
                PortalEvent::Typed {
                    keys,
                    missing,
                    took,
                } => {
                    let mut text = format!("tapé : {keys} touches en {:.1} s", took.as_secs_f32());
                    if !missing.is_empty() {
                        let chars: String = missing.iter().collect();
                        text.push_str(&format!(
                            " ; absents de la disposition, non tapés : {chars}"
                        ));
                    }
                    self.typed = Some(text);
                }
                PortalEvent::TypeFailed(e) => self.error = Some(e),
                PortalEvent::Authorization(result) => {
                    self.authorizing = false;
                    self.authorization = Some(result);
                }
                PortalEvent::Notice(n) => self.notice = Some(n),
                PortalEvent::Pressed | PortalEvent::Released => {}
            },
            ServiceEvent::NoBubble(e) => self.notice = Some(format!("bulle : {e}")),
        }
    }
}

fn engine_label(engine: DictationEngine) -> &'static str {
    match engine {
        DictationEngine::Gemini => "Gemini",
        DictationEngine::Cohere => "Cohere",
        DictationEngine::Nemotron => "Nemotron",
    }
}

fn outcome_details(o: &Outcome) -> String {
    let mut details = format!(
        "{} · {:.1} s de parole · texte {:.2} s après le relâchement",
        o.engine,
        o.speech.as_secs_f32(),
        o.after_release.as_secs_f32()
    );
    match &o.correction {
        CorrectionResult::NotAsked => {}
        CorrectionResult::Applied { took, .. } => {
            details.push_str(&format!(" · corrigé en {:.1} s", took.as_secs_f32()));
        }
        CorrectionResult::Skipped(why) => details.push_str(&format!(" · non corrigé : {why}")),
    }
    details
}

impl VoxApp {
    /// Démarre, met à jour ou arrête le service selon les réglages, puis lit
    /// ses événements (appelé à chaque image).
    pub(super) fn drain_dictation(&mut self, ctx: &egui::Context) {
        let wanted = self.cfg.dictation.enabled;
        let settings = DictationSettings::from_config(&self.cfg);
        let tail = self.key_tail.clone();
        let d = &mut self.dictation;
        match (&d.service, wanted) {
            (None, true) => {
                let key = secrets::gemini_api_key().map(|(key, _)| key);
                let (tx, rx) = mpsc::channel();
                let ctx = ctx.clone();
                d.service = Some(DictationService::spawn(
                    self.pw.clone(),
                    settings.clone(),
                    key,
                    tx,
                    Arc::new(move || ctx.request_repaint()),
                ));
                d.rx = Some(rx);
                d.applied = Some((settings, tail));
                d.phase = Phase::Loading;
                d.engine = None;
                d.error = None;
                d.notice = None;
            }
            (Some(_), false) => {
                // Arrêt en arrière-plan : une transcription ou une fenêtre
                // d'autorisation en cours ne fige pas la fenêtre.
                if let Some(service) = d.service.take() {
                    std::thread::spawn(move || drop(service));
                }
                d.shutdown();
                d.phase = Phase::Loading;
            }
            (Some(service), true) => {
                if d.applied.as_ref() != Some(&(settings.clone(), tail.clone())) {
                    let key = secrets::gemini_api_key().map(|(key, _)| key);
                    let reload = d.applied.as_ref().is_none_or(|(old, old_tail)| {
                        old.engine != settings.engine
                            || old.language != settings.language
                            || old.smart != settings.smart
                            || old.transcribe_model != settings.transcribe_model
                            || *old_tail != tail
                    });
                    service.reconfigure(settings.clone(), key);
                    if reload {
                        d.phase = Phase::Loading;
                    }
                    d.applied = Some((settings, tail));
                }
            }
            (None, false) => {}
        }
        if let Some(rx) = &d.rx {
            let events: Vec<ServiceEvent> = rx.try_iter().collect();
            for event in events {
                d.on_event(event);
            }
        }
    }

    pub(super) fn dictation_card(&mut self, ui: &mut egui::Ui) {
        let d = &self.dictation;
        let enabled = self.cfg.dictation.enabled;
        let trigger = self
            .shortcut_state()
            .triggers
            .and_then(|t| t.dictation)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "Ctrl+Alt+Espace".to_owned());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Dictée")
                    .font(theme::semibold(17.0))
                    .color(theme::TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (color, text) = match (enabled, d.phase) {
                    (false, _) => (theme::TEXT_FAINT, "désactivée"),
                    (true, Phase::Loading) => (theme::WARNING, "chargement…"),
                    (true, Phase::Ready) => (theme::SUCCESS, "prête"),
                    (true, Phase::Listening) => (theme::ERROR, "écoute"),
                    (true, Phase::Transcribing) => (theme::ACCENT, "transcription…"),
                    (true, Phase::Correcting) => (theme::ACCENT, "correction…"),
                    (true, Phase::Unavailable) => (theme::ERROR, "indisponible"),
                };
                theme::pill(ui, color, text);
            });
        });
        ui.label(theme::hint(format!(
            "Maintenir {trigger}, parler, relâcher : le texte est tapé dans la fenêtre active."
        )));
        ui.add_space(2.0);

        theme::section(ui, "Raccourci");
        ui.checkbox(
            &mut self.cfg.dictation.enabled,
            format!("Activer la dictée ({trigger})"),
        );
        self.shortcut_status(ui);

        theme::section(ui, "Moteur");
        self.engine_rows(ui);

        theme::section(ui, "Correction");
        self.correction_rows(ui);

        theme::section(ui, "Micro et langue");
        self.mic_and_language_rows(ui);

        theme::section(ui, "Essai sans frappe");
        self.trial_rows(ui);

        let d = &self.dictation;
        if let Some(notice) = &d.notice {
            theme::callout(ui, theme::WARNING, notice);
        }
        if let Some(e) = &d.error {
            theme::callout(ui, theme::ERROR, e);
        }
    }

    fn shortcut_status(&mut self, ui: &mut egui::Ui) {
        let installed = launcher::installed();
        if !installed {
            ui.label(theme::hint(
                "GNOME ne transmet le raccourci qu'à une appli lancée depuis son lanceur. \
                 « Installer le lanceur » ajoute voxbridge au menu des applications (2 fichiers \
                 dans ~/.local/share : le lanceur et son icône).",
            ));
            if ui.button("Installer le lanceur").clicked() {
                self.dictation.launcher_message = Some(launcher::install().map(|path| {
                    format!(
                        "lanceur installé ({}) : ferme voxbridge et rouvre-le depuis le menu \
                         des applications",
                        path.display()
                    )
                }));
            }
        } else {
            if !launcher::up_to_date() {
                ui.label(
                    theme::hint(
                        "Le lanceur n'ouvre pas ce programme-ci (autre emplacement, \
                         programme recompilé depuis) ou son icône a changé : le mettre à jour.",
                    )
                    .color(theme::WARNING),
                );
                if ui.button("Mettre à jour le lanceur").clicked() {
                    self.dictation.launcher_message = Some(launcher::install().map(|path| {
                        format!(
                            "lanceur mis à jour ({}) : ferme voxbridge et rouvre-le depuis le \
                             menu des applications",
                            path.display()
                        )
                    }));
                }
            }
            let state = self.shortcut_state();
            let shortcut = match (&state.error, &state.triggers) {
                (Some(e), _) => Some(Err(e.clone())),
                (None, Some(t)) => Some(
                    t.dictation
                        .clone()
                        .ok_or_else(|| "raccourci de la dictée refusé".to_owned()),
                ),
                (None, None) => None,
            };
            match (&shortcut, launcher::in_app_scope()) {
                (_, false) => {
                    ui.label(
                        theme::hint(
                            "voxbridge n'a pas été ouvert depuis le menu des applications : \
                             le raccourci n'y serait pas transmis. Le fermer et le rouvrir \
                             depuis le menu.",
                        )
                        .color(theme::WARNING),
                    );
                }
                (Some(Ok(trigger)), true) => {
                    ui.label(theme::hint(format!("raccourci prêt : {trigger}")));
                }
                (Some(Err(e)), true) => {
                    ui.label(theme::hint(e).color(theme::WARNING));
                }
                (None, true) => {}
            }
            if ui
                .small_button("Retirer le lanceur")
                .on_hover_text("retire voxbridge du menu des applications")
                .clicked()
            {
                self.dictation.launcher_message =
                    Some(launcher::remove().map(|()| "lanceur retiré".to_owned()));
            }
        }
        self.typing_permission(ui);
        match &self.dictation.launcher_message {
            Some(Ok(m)) => {
                ui.label(theme::hint(m));
            }
            Some(Err(e)) => theme::callout(ui, theme::ERROR, e),
            None => {}
        }
    }

    /// Autorisation de frappe : à donner avant la première dictée (sinon la
    /// fenêtre de GNOME s'ouvre au moment de taper et prend le clavier).
    fn typing_permission(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.dictation;
        ui.horizontal(|ui| {
            let granted = portal::authorized();
            if granted {
                theme::pill(ui, theme::SUCCESS, "frappe autorisée");
            } else {
                theme::pill(ui, theme::WARNING, "frappe pas encore autorisée");
            }
            let label = if granted {
                "Autoriser de nouveau"
            } else {
                "Autoriser la frappe"
            };
            let button = ui
                .add_enabled(
                    d.service.is_some() && !d.authorizing,
                    egui::Button::new(label),
                )
                .on_hover_text(
                    "GNOME demande une fois l'autorisation de contrôler le clavier ; voxbridge \
                     ne s'en sert que pour taper le texte dicté.",
                )
                .on_disabled_hover_text("activer la dictée d'abord");
            if button.clicked()
                && let Some(service) = &d.service
            {
                d.authorizing = true;
                d.authorization = None;
                service.authorize();
            }
            if d.authorizing {
                ui.spinner();
                ui.label(theme::hint("répondre à la fenêtre de GNOME"));
            }
        });
        if let Some(Err(e)) = &d.authorization {
            ui.label(theme::hint(e).color(theme::WARNING));
        }
    }

    fn engine_rows(&mut self, ui: &mut egui::Ui) {
        let busy = self.dictation.busy() && self.dictation.phase != Phase::Loading;
        ui.add_enabled_ui(!busy, |ui| {
            theme::segmented(
                ui,
                &mut self.cfg.dictation.engine,
                &[
                    (
                        DictationEngine::Gemini,
                        "Gemini · cloud",
                        Some("Le plus juste (1,3 % d'erreurs aux essais) ; l'audio est envoyé à Google."),
                    ),
                    (
                        DictationEngine::Cohere,
                        "Cohere · local",
                        Some(
                            "Plus juste que Nemotron, mais plus lent et plus gourmand : 1,5 Go de \
                             mémoire pendant que la dictée est active.",
                        ),
                    ),
                    (
                        DictationEngine::Nemotron,
                        "Nemotron · local",
                        Some("Le plus rapide et le plus léger ; 8,3 % d'erreurs."),
                    ),
                ],
            );
        });
        match self.cfg.dictation.engine {
            DictationEngine::Gemini => {
                ui.label(theme::hint(
                    "Gratuit et sans limite de requêtes ; texte ≈ 0,5 s après le relâchement, selon \
                     la connexion.",
                ));
                egui::Grid::new("dictee_gemini")
                    .num_columns(2)
                    .spacing([16.0, 10.0])
                    .show(ui, |ui| {
                        ui.label(theme::sub("Modèle"));
                        model_combo(
                            ui,
                            "modele_transcription",
                            Family::Transcribe,
                            &mut self.cfg.gemini.transcribe_model,
                            &self.models,
                            None,
                        );
                        ui.end_row();
                        ui.label(theme::sub("Mise en forme"));
                        theme::segmented(
                            ui,
                            &mut self.cfg.dictation.smart,
                            &[
                                (false, "mot à mot", Some("VERBATIM : ce qui est dit, tel quel.")),
                                (
                                    true,
                                    "mise en forme",
                                    Some("SMART : hésitations retirées, ponctuation et nombres soignés."),
                                ),
                            ],
                        );
                        ui.end_row();
                        ui.label(theme::sub("Si Gemini échoue"));
                        let fallback = &mut self.cfg.dictation.fallback;
                        let label = |f: Option<LocalAsr>| match f {
                            None => "rien (message d'erreur)",
                            Some(LocalAsr::Nemotron) => "Nemotron (local)",
                            Some(LocalAsr::Cohere) => "Cohere (local)",
                        };
                        egui::ComboBox::from_id_salt("dictee_relais")
                            .width(theme::field_width(ui))
                            .selected_text(label(*fallback))
                            .show_ui(ui, |ui| {
                                for f in [Some(LocalAsr::Nemotron), Some(LocalAsr::Cohere), None] {
                                    ui.selectable_value(fallback, f, label(f));
                                }
                            });
                        ui.end_row();
                    });
                if let Some(note) = self
                    .models
                    .missing_note(Family::Transcribe, &self.cfg.gemini.transcribe_model)
                {
                    ui.label(theme::hint(note).color(theme::WARNING));
                }
                if let Some(kind) = self.cfg.dictation.fallback {
                    ui.label(theme::hint(
                        "Relais local (chargé au premier échec, ou dès le départ sans clé \
                         Gemini) :",
                    ));
                    self.asr_rows(ui, kind);
                }
                if self.key.is_none() {
                    theme::callout(
                        ui,
                        theme::WARNING,
                        if self.cfg.dictation.fallback.is_some() {
                            "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut \
                             (sinon, dictée avec le relais local)"
                        } else {
                            "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut, \
                             ou choisir un relais local"
                        },
                    );
                }
            }
            DictationEngine::Cohere => {
                ui.label(theme::hint(
                    // Mesuré (S-h §17) : 0,75 s contre 0,07 s pour Nemotron ; les
                    // durées dépendent de l'ordinateur, le texte ne les donne pas.
                    "Sur ton ordinateur : rien n'est envoyé. Plus lent que Nemotron : le texte \
                     arrive un moment après le relâchement, d'autant plus tard que la phrase \
                     est longue et l'ordinateur modeste.",
                ));
                self.asr_rows(ui, LocalAsr::Cohere);
            }
            DictationEngine::Nemotron => {
                ui.label(theme::hint(
                    "Sur ton ordinateur : rien n'est envoyé. Le plus rapide : texte presque \
                     aussitôt après le relâchement. Commencer à parler un instant après l'appui (premier mot parfois perdu).",
                ));
                self.asr_rows(ui, LocalAsr::Nemotron);
            }
        }
    }

    /// Lignes Télécharger/Supprimer d'un moteur local (Cohere a besoin de Silero).
    fn asr_rows(&mut self, ui: &mut egui::Ui, kind: LocalAsr) {
        let models: &[AsrModel] = match kind {
            LocalAsr::Nemotron => &[AsrModel::Nemotron],
            LocalAsr::Cohere => &[AsrModel::Cohere, AsrModel::Silero],
        };
        for &m in models {
            ui.horizontal(|ui| {
                ui.label(theme::sub(match m {
                    AsrModel::Nemotron => "Nemotron",
                    AsrModel::Cohere => "Cohere",
                    AsrModel::CohereNano => "Cohere Nano",
                    AsrModel::Silero => "Silero (découpage)",
                    AsrModel::Speakers => "TitaNet (voix)",
                    AsrModel::Diarizer => "Nemotron 3 Diarization (voix)",
                }));
                self.local_model_row(ui, LocalModel::Asr(m));
            });
        }
    }

    fn correction_rows(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.cfg.dictation;
        ui.checkbox(
            &mut d.correction,
            "Corriger le texte avec un modèle Gemini (orthographe, accords, ponctuation)",
        );
        if !d.correction {
            return;
        }
        egui::Grid::new("dictee_correction")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Modèle"));
                model_combo(
                    ui,
                    "modele_correction",
                    Family::Text,
                    &mut self.cfg.gemini.text_model,
                    &self.models,
                    None,
                );
                ui.end_row();
                ui.label(theme::sub("Attente maximale"));
                let mut seconds = self.cfg.dictation.correction_timeout_ms as f32 / 1000.0;
                if ui
                    .add(
                        egui::Slider::new(&mut seconds, CORRECTION_TIMEOUT)
                            .step_by(0.5)
                            .suffix(" s"),
                    )
                    .changed()
                {
                    self.cfg.dictation.correction_timeout_ms = (seconds * 1000.0).round() as u32;
                }
                ui.end_row();
            });
        ui.label(theme::hint(
            "Le texte est envoyé à Google. Au-delà de l'attente, le texte brut est tapé. \
             Gratuit : 500 corrections par jour avec 3.5 Flash Lite. Un mot mal reconnu peut \
             être remplacé par un autre mot plausible : à relire.",
        ));
        if self.key.is_none() {
            ui.label(theme::hint("clé Gemini absente : pas de correction").color(theme::WARNING));
        }
    }

    /// Micros proposés (`node.name`, description) et intitulé du choix
    /// « par défaut ».
    pub(super) fn mic_choices(&self) -> (Vec<(String, String)>, String) {
        let mics: Vec<(String, String)> = self
            .nodes
            .iter()
            .filter(|n| {
                n.class.starts_with("Audio/Source")
                    && n.name != VIRTUAL_MIC_NODE_NAME
                    && n.app != OWN_APP_NAME
            })
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect();
        let default_label = self
            .default_source
            .as_ref()
            .and_then(|d| mics.iter().find(|(n, _)| n == d))
            .map_or("micro par défaut".to_owned(), |(_, desc)| {
                format!("par défaut : {desc}")
            });
        (mics, default_label)
    }

    fn mic_and_language_rows(&mut self, ui: &mut egui::Ui) {
        let (mics, default_label) = self.mic_choices();
        let d = &mut self.cfg.dictation;
        let local = d.engine.local();
        let engines = local.as_slice();
        egui::Grid::new("dictee_micro")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Micro"));
                let selected = d
                    .mic
                    .as_ref()
                    .and_then(|m| mics.iter().find(|(n, _)| n == m))
                    .map_or(default_label.clone(), |(_, desc)| desc.clone());
                egui::ComboBox::from_id_salt("dictee_micro_choix")
                    .width(theme::field_width(ui))
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut d.mic, None, default_label.clone());
                        for (name, desc) in &mics {
                            ui.selectable_value(&mut d.mic, Some(name.clone()), desc);
                        }
                    });
                ui.end_row();
                ui.label(theme::sub("Je parle"));
                speech_lang_combo(ui, "dictee_langue", &mut d.language, engines);
                ui.end_row();
            });
        let relay = d.fallback.filter(|_| local.is_none());
        speech_lang_note(ui, &d.language, engines, relay.as_slice());
        ui.label(theme::hint(
            "Le micro n'est ouvert que pendant l'appui. On peut dicter pendant une traduction.",
        ));
    }

    fn trial_rows(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.dictation;
        let ready =
            d.service.is_some() && d.phase != Phase::Loading && d.phase != Phase::Unavailable;
        ui.horizontal(|ui| {
            let button = ui.add_enabled(
                ready || d.trial_down,
                egui::Button::new(if d.trial_down {
                    "Parle… (relâcher pour finir)"
                } else {
                    "Maintenir pour parler"
                })
                .sense(egui::Sense::drag()),
            );
            let down = button.is_pointer_button_down_on();
            if let Some(service) = &d.service {
                if down && !d.trial_down {
                    service.trial_press();
                } else if !down && d.trial_down {
                    service.trial_release();
                }
            }
            d.trial_down = down && d.service.is_some();
            if d.phase == Phase::Listening {
                ui.add(
                    egui::ProgressBar::new(d.level)
                        .desired_width(120.0)
                        .fill(theme::ACCENT),
                );
            }
        });
        if !ready && !self.cfg.dictation.enabled {
            ui.label(theme::hint("Activer la dictée pour l'essayer."));
        }
        let d = &self.dictation;
        if let Some(o) = &d.last {
            theme::sunken(ui, egui::Margin::same(8), |ui| {
                let text = if o.text.is_empty() {
                    "(rien entendu)".to_owned()
                } else {
                    o.text.clone()
                };
                ui.add(egui::Label::new(RichText::new(text).color(theme::TEXT)).wrap());
            });
            ui.label(theme::hint(outcome_details(o)));
            if let CorrectionResult::Applied { raw, .. } = &o.correction {
                ui.label(theme::hint(format!("avant correction : {raw}")));
            }
        }
        if let Some(typed) = &d.typed {
            ui.label(theme::hint(typed));
        }
        if let Some(engine) = &d.engine
            && engine != engine_label(self.cfg.dictation.engine)
            && self.cfg.dictation.enabled
        {
            ui.label(theme::hint(format!("moteur en marche : {engine}")));
        }
    }

    /// Pied de page de l'onglet.
    pub(super) fn dictation_footer(&self) -> &'static str {
        match self.cfg.dictation.engine {
            DictationEngine::Gemini => "Avec Gemini, l'audio de la dictée est envoyé à Google.",
            _ if self.cfg.dictation.correction => {
                "Moteur local ; la correction envoie le texte à Google."
            }
            _ => "Moteur local : rien n'est envoyé.",
        }
    }
}
