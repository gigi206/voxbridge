//! Onglet « Lecture » : lecture à voix haute d'un texte collé (Gemini TTS, ou
//! voix locale, qui prend aussi le relais de Gemini).

use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{Lang, LocalVoice, ReaderEngine};
use voxbridge_gemini::models::Family;
use voxbridge_gemini::tts::{self, MAX_CHUNK_CHARS, Voice};

use super::VoxApp;
use super::local_models::{LocalModel, PocketChoice};
use super::models::model_combo;
use crate::local_voice::{self, Speaker};
use crate::reader::{self, ReadSettings, ReaderEvent, ReaderHandle};
use crate::{secrets, theme};

/// Phrase lue par « Écouter », dans la langue choisie.
fn preview_text(lang: &Lang) -> &'static str {
    match lang.primary().as_str() {
        "en" => "Hello! This is my voice for reading aloud.",
        "de" => "Hallo! Das ist meine Stimme zum Vorlesen.",
        "es" => "¡Hola! Esta es mi voz para la lectura en voz alta.",
        "it" => "Ciao! Questa è la mia voce per la lettura ad alta voce.",
        "pt" => "Olá! Esta é a minha voz para a leitura em voz alta.",
        "nl" => "Hallo! Dit is mijn stem om voor te lezen.",
        _ => "Bonjour ! Voici ma voix pour la lecture à voix haute.",
    }
}

/// Langues des voix Gemini demandées (celles de Pocket, variantes régionales
/// comprises ; le français : France seulement, comme avant). Relevé le
/// 2026-12-18 : 2 150 voix, de 22 (es-ES) à 217 (en-US) par langue.
const VOICE_LANGUAGES: &[&str] = &[
    "en-US", "en-GB", "en-AU", "en-CA", "en-IE", "en-IN", "en-KE", "en-NZ", "en-PH", "en-ZA",
    "fr-FR", "de-DE", "de-CH", "es-ES", "es-419", "it-IT", "nl-NL", "pt-BR", "pt-PT",
];

/// Voix Gemini de la langue `lang` (région comprise si elle est donnée).
fn speaks(v: &Voice, lang: &Lang) -> bool {
    if lang.as_str().contains(['-', '_']) {
        v.language_code.eq_ignore_ascii_case(lang.as_str())
    } else {
        Lang::new(&v.language_code).primary() == lang.primary()
    }
}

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

/// « advisor-1 · femme, 36 ans · médium » ; « · en-GB » si la langue en a
/// plusieurs variantes dans la liste (`regions`).
fn voice_label(v: &Voice, regions: bool) -> String {
    let prefix = format!("{}-", v.language_code.to_ascii_lowercase());
    let short = v.id.strip_prefix(&prefix).unwrap_or(&v.id);
    let who = match age(&v.description) {
        Some(age) => format!("{}, {age} ans", gender_fr(&v.gender)),
        None => gender_fr(&v.gender).to_owned(),
    };
    let label = format!("{short} · {who} · {}", pitch_fr(&v.pitch));
    if regions {
        format!("{label} · {}", v.language_code)
    } else {
        label
    }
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

    /// Langue du texte, puis voix locale : choix, présence, Télécharger ou
    /// Supprimer (Pocket : langue et voix ; siwis : français seulement).
    fn local_voice_row(&mut self, ui: &mut egui::Ui, running: bool) {
        let french = self.cfg.reader.language.primary() == "fr";
        ui.add_enabled_ui(!running, |ui| {
            egui::Grid::new("lecture_langue_voix")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    ui.label(theme::sub("Langue"));
                    self.pocket_language_cell(ui, PocketChoice::Reader, "langue_lecture");
                    ui.end_row();
                    ui.label(theme::sub("Voix locale"));
                    theme::segmented(
                        ui,
                        &mut self.cfg.reader.local_voice,
                        &[
                            (
                                LocalVoice::Pocket,
                                "Pocket · naturelle",
                                Some("Sept langues, 27 voix : intonation bien plus naturelle."),
                            ),
                            (
                                LocalVoice::Siwis,
                                "siwis · légère",
                                Some(
                                    "Français seulement ; plus petite et moins gourmande, \
                                     plus mécanique.",
                                ),
                            ),
                        ],
                    );
                    ui.end_row();
                    match self.cfg.reader.preferred_local_voice() {
                        LocalVoice::Pocket => {
                            ui.label(theme::sub("Voix Pocket"));
                            self.pocket_voice_cell(ui, PocketChoice::Reader, "voix_pocket_lecture");
                        }
                        LocalVoice::Siwis => {
                            ui.label("");
                            self.local_model_row(ui, LocalModel::Voice(LocalVoice::Siwis));
                        }
                    }
                    ui.end_row();
                });
        });
        if self.cfg.reader.local_voice == LocalVoice::Siwis && !french {
            ui.label(theme::hint(
                "siwis ne lit que le français : la voix Pocket lit à sa place.",
            ));
        }
        let chosen = local_voice::chosen(
            self.cfg.reader.local_voice,
            &self.cfg.reader.language,
            &self.cfg.reader.pocket_voice,
        );
        let role = match self.cfg.reader.engine {
            ReaderEngine::Gemini => {
                "Prend le relais quand les quotas Gemini du jour sont épuisés ou sans réseau."
            }
            ReaderEngine::Local => {
                "Sur ton ordinateur : sans limite, sans connexion, rien n'est envoyé."
            }
        };
        let credit = match chosen {
            Some(Speaker::Siwis) => {
                "Voix SIWIS (données SIWIS et Hi-Fi TTS, CC-BY 4.0).".to_owned()
            }
            Some(Speaker::Pocket(language, voice)) => format!(
                "Voix {}, en {} (modèle Pocket TTS de Kyutai, CC-BY 4.0).",
                voxbridge_pocket::voice_label(voice),
                language.label()
            ),
            None => String::new(),
        };
        ui.label(theme::hint(format!("{role} {credit}")));
    }

    /// Voix locale choisie si elle est téléchargée (même règle que
    /// [`local_voice::installed`], sans relire le disque à chaque image) ;
    /// sinon son nom, pour le dire.
    fn local_voice_used(&mut self) -> Result<Speaker, String> {
        let reader = &self.cfg.reader;
        let Some(speaker) =
            local_voice::chosen(reader.local_voice, &reader.language, &reader.pocket_voice)
        else {
            return Err("voix locale".into());
        };
        let model = match speaker {
            Speaker::Pocket(language, voice) => LocalModel::PocketVoice(language, voice),
            Speaker::Siwis => LocalModel::Voice(LocalVoice::Siwis),
        };
        if self.local_models.present(model) {
            Ok(speaker)
        } else {
            Err(format!("voix {}", speaker.label()))
        }
    }

    /// Voix Gemini : liste (lue chez Google), essai, description.
    fn gemini_voice_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, running: bool) {
        theme::section(ui, "Voix Gemini");
        ui.horizontal(|ui| {
            let current = self.cfg.reader.gemini_voice.clone();
            match &self.reading.voices {
                VoiceList::Ready(voices) => {
                    let lang = &self.cfg.reader.language;
                    let shown: Vec<&Voice> = voices.iter().filter(|v| speaks(v, lang)).collect();
                    let regions = shown
                        .iter()
                        .any(|v| v.language_code != shown[0].language_code);
                    // Langue changée : première voix de la nouvelle langue.
                    if !shown.is_empty() && !shown.iter().any(|v| v.id == current) {
                        self.cfg.reader.gemini_voice = shown[0].id.clone();
                    }
                    let current = self.cfg.reader.gemini_voice.clone();
                    let selected = shown
                        .iter()
                        .find(|v| v.id == current)
                        .map_or(current.clone(), |v| voice_label(v, regions));
                    egui::ComboBox::from_id_salt("voix_gemini")
                        .width(theme::field_width(ui))
                        .selected_text(selected)
                        .height(360.0)
                        .show_ui(ui, |ui| {
                            if shown.is_empty() {
                                ui.label("aucune voix Gemini dans cette langue");
                            }
                            for v in &shown {
                                ui.selectable_value(
                                    &mut self.cfg.reader.gemini_voice,
                                    v.id.clone(),
                                    voice_label(v, regions),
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
                let text = preview_text(&self.cfg.reader.language);
                self.start_reading(text, true, ctx);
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
                ui.label(theme::hint(note).color(theme::col::warning()));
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
                .color(theme::col::warning()),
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
                let reader = &self.cfg.reader;
                local_voice::installed(reader.local_voice, &reader.language, &reader.pocket_voice)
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
                    .color(theme::col::text()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if running {
                    theme::pill(ui, theme::col::success(), "lecture");
                } else {
                    theme::pill(ui, theme::col::text_faint(), "prêt");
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

        theme::section(
            ui,
            match engine {
                ReaderEngine::Gemini => "Langue et voix locale (relais de Gemini)",
                ReaderEngine::Local => "Langue et voix locale",
            },
        );
        self.local_voice_row(ui, running);

        if engine == ReaderEngine::Gemini {
            self.gemini_voice_row(ui, ctx, running);
            self.gemini_model_rows(ui, running);
        }

        let local = self.local_voice_used();
        let local_ready = local.is_ok();
        let missing = local.err().unwrap_or_default();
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
                let button = theme::primary_button(ui, enabled, "▶  Lire");
                let button = if engine == ReaderEngine::Local && !local_ready {
                    button.on_disabled_hover_text(format!(
                        "{missing} pas encore téléchargée : « Télécharger » ci-dessus"
                    ))
                } else {
                    button
                };
                if button.clicked() {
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
                theme::col::warning(),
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
                theme::col::warning(),
                &format!("{missing} pas encore téléchargée : « Télécharger » ci-dessus"),
            ),
            ReaderEngine::Gemini if !local_ready => {
                ui.label(theme::hint(format!(
                    "Relais local indisponible tant que la {missing} n'est pas téléchargée."
                )));
            }
            _ => {}
        }
        if let Some(notice) = &self.reading.notice {
            theme::callout(ui, theme::col::warning(), notice);
        }
        if let Some(e) = &self.reading.error {
            theme::callout(ui, theme::col::error(), e);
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
        assert_eq!(voice_label(&v, false), "advisor-1 · femme, 36 ans · médium");
        let v = Voice {
            description: "Voice is relaxed.".into(),
            ..v
        };
        assert_eq!(voice_label(&v, false), "advisor-1 · femme · médium");
        let gb = Voice {
            id: "en-gb-advisor-1".into(),
            language_code: "en-GB".into(),
            ..v.clone()
        };
        assert_eq!(voice_label(&gb, true), "advisor-1 · femme · médium · en-GB");
        assert!(speaks(&gb, &Lang::new("en")));
        assert!(!speaks(&gb, &Lang::new("fr")));
        assert!(!speaks(&gb, &Lang::new("en-US")));
        assert!(speaks(&v, &Lang::new("fr")));
    }
}
