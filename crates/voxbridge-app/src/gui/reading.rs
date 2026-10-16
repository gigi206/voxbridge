//! Onglet « Lecture » : lecture à voix haute d'un texte collé (Gemini TTS).

use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_gemini::tts::{self, MAX_CHUNK_CHARS, Voice};

use super::VoxApp;
use crate::reader::{self, ReadSettings, ReaderEvent, ReaderHandle};
use crate::{secrets, theme};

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

    fn start_reading(&mut self, text: &str, preview: bool, ctx: &egui::Context) {
        self.reading.stop();
        self.reading.error = None;
        self.reading.notice = None;
        let Some((key, _)) = secrets::gemini_api_key() else {
            self.reading.error = Some("clé Gemini absente".into());
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let settings = ReadSettings {
            models: reader::GEMINI_TTS_MODELS.map(str::to_owned).to_vec(),
            voice: self.cfg.reader.gemini_voice.clone(),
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
        ui.label(theme::hint(
            "Gemini : le texte est envoyé à Google. Gratuit : Flash-Lite, 10 lectures par jour, \
             puis Flash, qui a son propre quota.",
        ));
        ui.add_space(2.0);

        theme::section(ui, "Voix");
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

        theme::section(ui, "Texte");
        let chars = self.reading.text.chars().count();
        theme::sunken(ui, egui::Margin::same(8), |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.reading.text)
                    .hint_text("Colle ici le texte à lire…")
                    .desired_rows(12)
                    .desired_width(f32::INFINITY)
                    .frame(egui::Frame::NONE),
            );
        });
        let requests = chars.div_ceil(MAX_CHUNK_CHARS);
        ui.label(theme::hint(match requests {
            0 | 1 => format!("{chars} caractères"),
            n => format!("{chars} caractères : {n} lectures du quota"),
        }));

        ui.horizontal(|ui| {
            if running {
                if ui.add(theme::danger_button("⏹  Arrêter")).clicked() {
                    self.reading.stop();
                }
            } else {
                let enabled = self.key.is_some() && !self.reading.text.trim().is_empty();
                if ui
                    .add_enabled(enabled, theme::primary_button("▶  Lire"))
                    .clicked()
                {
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
        if self.key.is_none() {
            theme::callout(
                ui,
                theme::WARNING,
                "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut",
            );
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
