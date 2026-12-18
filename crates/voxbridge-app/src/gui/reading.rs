//! Onglet « Lecture » : lecture à voix haute d'un texte collé (Gemini TTS, ou
//! voix locale, qui prend aussi le relais de Gemini).

use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{LocalVoice, ReaderEngine};
use voxbridge_gemini::models::Family;
use voxbridge_gemini::tts::{self, MAX_CHUNK_CHARS, Voice};

use super::VoxApp;
use super::local_models::LocalModel;
use super::models::model_combo;
use crate::reader::{self, ReadSettings, ReaderEvent, ReaderHandle};
use crate::{local_voice, secrets, theme};

/// Phrase lue par « Écouter ».
const PREVIEW_TEXT: &str = "Bonjour ! Voici ma voix pour la lecture à voix haute.";
/// Langues des voix proposées.
const VOICE_LANGUAGES: &[&str] = &["fr-FR"];

/// Liste des voix, lue chez Google à la première ouverture de l'onglet.
pub(super) enum VoiceList {
    Idle,
    Loading(mpsc::Receiver<Result<Vec<Voice>, String>>),
    Ready(Vec<Voice>),
    Failed(String),
}

pub(super) struct ReadingUi {
    text: String,
    handle: Option<ReaderHandle>,
    rx: Option<mpsc::Receiver<ReaderEvent>>,
    /// La lecture en cours est l'essai d'une voix.
    preview: bool,
    status: Option<String>,
    notice: Option<String>,
    error: Option<String>,
    voices: VoiceList,
}

impl Default for ReadingUi {
    fn default() -> Self {
        Self {
            text: String::new(),
            handle: None,
            rx: None,
            preview: false,
            status: None,
            notice: None,
            error: None,
            voices: VoiceList::Idle,
        }
    }
}

impl ReadingUi {
    pub(super) fn running(&self) -> bool {
        self.handle.is_some()
    }

    /// Arrête la lecture en cours (le son se coupe tout de suite).
    pub(super) fn shutdown(&mut self) {
        self.stop();
    }

    /// Arrête la lecture en cours (le son se coupe tout de suite).
    pub(super) fn stop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.stop();
        }
        self.rx = None;
        self.status = None;
    }
}

fn gender_fr(gender: &str) -> &str {
    match gender {
        "female" => "femme",
        "male" => "homme",
        "neutral" => "neutre",
        other => other,
    }
}

fn pitch_fr(pitch: &str) -> &str {
    match pitch {
        "low" => "grave",
        "medium" => "médium",
        "high" => "aiguë",
        other => other,
    }
}

/// Âge en tête de la description (« 36-year-old Lawyer from Paris… »).
fn age(description: &str) -> Option<u32> {
    description.split_once("-year-old")?.0.trim().parse().ok()
}

/// « advisor-1 · femme, 36 ans · médium ».
fn voice_label(v: &Voice) -> String {
    let short = v.id.strip_prefix("fr-fr-").unwrap_or(&v.id);
    let who = match age(&v.description) {
        Some(age) => format!("{}, {age} ans", gender_fr(&v.gender)),
        None => gender_fr(&v.gender).to_owned(),
    };
    format!("{short} · {who} · {}", pitch_fr(&v.pitch))
}

impl VoxApp {
    /// Événements de la lecture et liste des voix (appelé à chaque image).
    pub(super) fn drain_reading(&mut self) {
        let r = &mut self.reading;
        if let VoiceList::Loading(rx) = &r.voices
            && let Ok(result) = rx.try_recv()
        {
            r.voices = match result {
                Ok(voices) => VoiceList::Ready(voices),
                Err(e) => VoiceList::Failed(e),
            };
        }
        let Some(rx) = &r.rx else {
            return;
        };
        let mut done = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                ReaderEvent::Chunk { index, total } if total > 1 => {
                    r.status = Some(format!("lecture du morceau {index}/{total}"));
                }
                ReaderEvent::Chunk { .. } => r.status = Some("lecture…".into()),
                ReaderEvent::Waiting { seconds } => {
                    r.status = Some(format!(
                        "quota par minute atteint : reprise dans {seconds} s"
                    ));
                }
                ReaderEvent::Notice(message) => r.notice = Some(message),
                ReaderEvent::Finished => done = true,
                // Ce qui a déjà été reçu est encore lu : `Finished` suit.
                ReaderEvent::Failed(message) => r.error = Some(message),
            }
        }
        if done {
            r.stop();
        }
    }

    fn load_voices(&mut self, ctx: &egui::Context) {
        let Some((key, _)) = secrets::gemini_api_key() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(tts::list_voices(&key, VOICE_LANGUAGES).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.reading.voices = VoiceList::Loading(rx);
    }

    /// Voix locale : choix, présence, Télécharger ou Supprimer.
    fn local_voice_row(&mut self, ui: &mut egui::Ui, running: bool) {
        ui.add_enabled_ui(!running, |ui| {
            theme::segmented(
                ui,
                &mut self.cfg.reader.local_voice,
                &[
                    (
                        LocalVoice::Pocket,
                        "Pocket · naturelle",
                        Some("Voix Estelle : intonation bien plus naturelle."),
                    ),
                    (
                        LocalVoice::Siwis,
                        "siwis · légère",
                        Some("Plus petite et moins gourmande, plus mécanique."),
                    ),
                ],
            );
        });
        let chosen = self.cfg.reader.local_voice;
        self.local_model_row(ui, LocalModel::Voice(chosen));
        let used = self.local_voice_used();
        if let Some(other) = used.filter(|v| *v != chosen) {
            ui.label(theme::hint(format!(
                "En attendant, la voix {} (déjà téléchargée) sert à sa place.",
                other.label()
            )));
        }
        let role = match self.cfg.reader.engine {
            ReaderEngine::Gemini => {
                "Prend le relais quand les quotas Gemini du jour sont épuisés ou sans réseau."
            }
            ReaderEngine::Local => {
                "Sur ton ordinateur : sans limite, sans connexion, rien n'est envoyé."
            }
        };
        let credit = match chosen {
            LocalVoice::Pocket => {
                "Voix Estelle, en français (modèle Pocket TTS de Kyutai, CC-BY 4.0)."
            }
            LocalVoice::Siwis => "Voix SIWIS (données SIWIS et Hi-Fi TTS, CC-BY 4.0).",
        };
        ui.label(theme::hint(format!("{role} {credit}")));
    }

    /// Voix locale qui lirait maintenant (même règle que
    /// [`local_voice::installed`], sans relire le disque à chaque image).
    fn local_voice_used(&mut self) -> Option<LocalVoice> {
        std::iter::once(self.cfg.reader.local_voice)
            .chain(LocalVoice::ALL)
            .find(|v| self.local_models.present(LocalModel::Voice(*v)))
    }

    /// Voix Gemini : liste (lue chez Google), essai, description.
    fn gemini_voice_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, running: bool) {
        theme::section(ui, "Voix Gemini");
        ui.horizontal(|ui| {
            let current = self.cfg.reader.gemini_voice.clone();
            match &self.reading.voices {
                VoiceList::Ready(voices) => {
                    let selected = voices
                        .iter()
                        .find(|v| v.id == current)
                        .map_or(current.clone(), voice_label);
                    egui::ComboBox::from_id_salt("voix_gemini")
                        .width(theme::field_width(ui))
                        .selected_text(selected)
                        .height(360.0)
                        .show_ui(ui, |ui| {
                            for v in voices {
                                ui.selectable_value(
                                    &mut self.cfg.reader.gemini_voice,
                                    v.id.clone(),
                                    voice_label(v),
                                )
                                .on_hover_text(&v.description);
                            }
                        });
                }
                VoiceList::Loading(_) | VoiceList::Idle => {
                    ui.label(theme::sub(&current));
                    ui.spinner();
                }
                VoiceList::Failed(e) => {
                    ui.label(theme::sub(&current));
                    ui.label(theme::hint(format!("liste des voix indisponible : {e}")));
                }
            }
            let can_preview = self.key.is_some() && !running;
            if ui
                .add_enabled(can_preview, egui::Button::new("▶ Écouter"))
                .on_hover_text("Lit une phrase d'essai (une lecture du quota du jour).")
                .clicked()
            {
                self.start_reading(PREVIEW_TEXT, true, ctx);
            }
        });
        if let VoiceList::Ready(voices) = &self.reading.voices
            && let Some(v) = voices.iter().find(|v| v.id == self.cfg.reader.gemini_voice)
        {
            ui.label(theme::hint(&v.description));
        }
    }

    /// Modèles Gemini TTS : principal, puis relais quand son quota du jour
    /// est épuisé (quotas séparés).
    fn gemini_model_rows(&mut self, ui: &mut egui::Ui, running: bool) {
        theme::section(ui, "Modèles Gemini");
        let chain = &mut self.cfg.gemini.tts_models;
        let mut main = chain
            .first()
            .cloned()
            .unwrap_or_else(|| Family::Speech.default_model().to_owned());
        let mut relay = chain.get(1).cloned().unwrap_or_default();
        ui.add_enabled_ui(!running, |ui| {
            egui::Grid::new("modeles_tts")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    ui.label(theme::sub("Modèle"));
                    model_combo(
                        ui,
                        "modele_tts",
                        Family::Speech,
                        &mut main,
                        &self.models,
                        None,
                    );
                    ui.end_row();
                    ui.label(theme::sub("Relais"));
                    model_combo(
                        ui,
                        "modele_tts_relais",
                        Family::Speech,
                        &mut relay,
                        &self.models,
                        Some("aucun"),
                    );
                    ui.end_row();
                });
        });
        for id in [&main, &relay] {
            if let Some(note) = self.models.missing_note(Family::Speech, id) {
                ui.label(theme::hint(note).color(theme::WARNING));
            }
        }
        // Vérifié le 2026-10-16 : `gemini-3.1-flash-tts-preview` refuse les voix
        // de la bibliothèque (« No matching speaker voice found »).
        let untried = [&main, &relay]
            .into_iter()
            .any(|id| !id.is_empty() && !Family::Speech.recommended().contains(&id.as_str()));
        if untried {
            ui.label(
                theme::hint(
                    "Modèle non conseillé : il peut refuser les voix de la bibliothèque \
                     (c'est le cas de la 3.1). La voix locale prend alors le relais si elle est \
                     téléchargée (pas pour « Écouter »).",
                )
                .color(theme::WARNING),
            );
        }
        let mut updated = vec![main];
        if !relay.is_empty() && relay != updated[0] {
            updated.push(relay);
        }
        if *chain != updated {
            *chain = updated;
        }
    }

    fn start_reading(&mut self, text: &str, preview: bool, ctx: &egui::Context) {
        self.reading.stop();
        self.reading.error = None;
        self.reading.notice = None;
        let key = secrets::gemini_api_key().map(|(key, _)| key);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let settings = ReadSettings {
            engine: self.cfg.reader.engine,
            models: self.cfg.gemini.tts_models.clone(),
            voice: self.cfg.reader.gemini_voice.clone(),
            // L'essai d'une voix Gemini ne bascule jamais sur la voix locale :
            // le message de quota s'affiche plutôt.
            local_voice: if preview {
                None
            } else {
                local_voice::installed(self.cfg.reader.local_voice)
            },
            output: None,
            chunk_chars: MAX_CHUNK_CHARS,
        };
        match reader::start(
            self.pw.clone(),
            key,
            text,
            settings,
            tx,
            Arc::new(move || ctx.request_repaint()),
        ) {
            Ok(handle) => {
                self.reading.handle = Some(handle);
                self.reading.rx = Some(rx);
                self.reading.preview = preview;
                self.reading.status = Some("connexion…".into());
            }
            Err(e) => self.reading.error = Some(format!("{e:#}")),
        }
    }

    pub(super) fn reading_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        if matches!(self.reading.voices, VoiceList::Idle) && self.key.is_some() {
            self.load_voices(ctx);
        }
        let running = self.reading.running();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Lecture à voix haute")
                    .font(theme::semibold(17.0))
                    .color(theme::TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if running {
                    theme::pill(ui, theme::SUCCESS, "lecture");
                } else {
                    theme::pill(ui, theme::TEXT_FAINT, "prêt");
                }
            });
        });
        let engine = self.cfg.reader.engine;
        ui.label(theme::hint(match engine {
            ReaderEngine::Gemini => {
                "Gemini : le texte est envoyé à Google. Gratuit : chaque modèle a son quota du \
                 jour (10 lectures pour les modèles 3.8) ; le relais prend la suite, puis la \
                 voix locale."
            }
            ReaderEngine::Local => "Voix locale : rien n'est envoyé.",
        }));
        ui.add_space(2.0);

        theme::section(ui, "Moteur");
        ui.add_enabled_ui(!running, |ui| {
            theme::segmented(
                ui,
                &mut self.cfg.reader.engine,
                &[
                    (
                        ReaderEngine::Gemini,
                        "Gemini · cloud",
                        Some("Voix Google, très naturelles ; quota gratuit limité."),
                    ),
                    (
                        ReaderEngine::Local,
                        "Voix locale",
                        Some("Sur ton ordinateur, sans limite ni connexion."),
                    ),
                ],
            );
        });

        theme::section(ui, "Voix locale");
        self.local_voice_row(ui, running);

        if engine == ReaderEngine::Gemini {
            self.gemini_voice_row(ui, ctx, running);
            self.gemini_model_rows(ui, running);
        }

        let local_ready = self.local_voice_used().is_some();
        theme::section(ui, "Texte");
        let chars = self.reading.text.chars().count();
        theme::sunken(ui, egui::Margin::same(8), |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.reading.text)
                    .hint_text("Colle ici le texte à lire…")
                    .desired_rows(8)
                    .desired_width(f32::INFINITY)
                    .frame(egui::Frame::NONE),
            );
        });
        // Même découpe que la lecture : un morceau = une lecture du quota.
        let requests = if engine == ReaderEngine::Gemini && chars > MAX_CHUNK_CHARS {
            tts::split_text(&self.reading.text, MAX_CHUNK_CHARS).len()
        } else {
            1
        };
        ui.label(theme::hint(match (engine, requests) {
            (ReaderEngine::Gemini, n) if n > 1 => {
                format!("{chars} caractères : {n} lectures du quota Gemini")
            }
            _ => format!("{chars} caractères"),
        }));

        ui.horizontal(|ui| {
            if running {
                if theme::danger_button(ui, true, "⏹  Arrêter").clicked() {
                    self.reading.stop();
                }
            } else {
                let ready = match engine {
                    ReaderEngine::Gemini => self.key.is_some() || local_ready,
                    ReaderEngine::Local => local_ready,
                };
                let enabled = ready && !self.reading.text.trim().is_empty();
                if theme::primary_button(ui, enabled, "▶  Lire").clicked() {
                    let text = self.reading.text.clone();
                    self.start_reading(&text, false, ctx);
                }
            }
            let status = match (&self.reading.status, self.reading.preview) {
                (Some(s), true) => Some(format!("essai de la voix : {s}")),
                (Some(s), false) => Some(s.clone()),
                (None, _) => None,
            };
            if let Some(status) = status {
                ui.add(egui::Label::new(theme::hint(status)).wrap());
            }
        });
        match engine {
            ReaderEngine::Gemini if self.key.is_none() => theme::callout(
                ui,
                theme::WARNING,
                if local_ready {
                    "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut (sinon, \
                     lecture avec la voix locale)"
                } else {
                    "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut, ou \
                     télécharger une voix locale ci-dessus"
                },
            ),
            ReaderEngine::Local if !local_ready => theme::callout(
                ui,
                theme::WARNING,
                "voix locale absente : la télécharger ci-dessus",
            ),
            _ => {}
        }
        if let Some(notice) = &self.reading.notice {
            theme::callout(ui, theme::WARNING, notice);
        }
        if let Some(e) = &self.reading.error {
            theme::callout(ui, theme::ERROR, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_labels_are_short_and_in_french() {
        let v = Voice {
            id: "fr-fr-advisor-1".into(),
            display_name: String::new(),
            language_code: "fr-FR".into(),
            gender: "female".into(),
            pitch: "medium".into(),
            description: "36-year-old Financial Advisor from Paris. Speaks Paris French.".into(),
        };
        assert_eq!(voice_label(&v), "advisor-1 · femme, 36 ans · médium");
        let v = Voice {
            description: "Voice is relaxed.".into(),
            ..v
        };
        assert_eq!(voice_label(&v), "advisor-1 · femme · médium");
    }
}
