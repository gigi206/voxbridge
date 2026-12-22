//! Lecture à voix haute : l'état de la lecture et la liste des voix Gemini
//! (la page : [`super::reading_page`]).

use std::sync::{Arc, mpsc};

use eframe::egui;
use voxbridge_core::catalog::{Activity, EngineId, Pick, Place, Slot};
use voxbridge_core::config::Lang;
use voxbridge_gemini::tts::{self, Voice};

use super::VoxApp;
use crate::i18n::tr;
use crate::reader::{self, ReadSettings, ReaderEvent, ReaderHandle};
use crate::secrets;

/// Phrase lue par « Écouter », dans la langue choisie.
pub(super) fn preview_text(lang: &Lang) -> &'static str {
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
/// comprises ; le français : France seulement, comme avant).
const VOICE_LANGUAGES: &[&str] = &[
    "en-US", "en-GB", "en-AU", "en-CA", "en-IE", "en-IN", "en-KE", "en-NZ", "en-PH", "en-ZA",
    "fr-FR", "de-DE", "de-CH", "es-ES", "es-419", "it-IT", "nl-NL", "pt-BR", "pt-PT",
];

/// Voix Gemini de la langue `lang` (région comprise si elle est donnée).
pub(super) fn speaks(v: &Voice, lang: &Lang) -> bool {
    if lang.as_str().contains(['-', '_']) {
        v.language_code.eq_ignore_ascii_case(lang.as_str())
    } else {
        Lang::new(&v.language_code).primary() == lang.primary()
    }
}

/// Liste des voix, lue chez Google à la première ouverture de la page.
pub(super) enum VoiceList {
    Idle,
    Loading(mpsc::Receiver<Result<Vec<Voice>, String>>),
    Ready(Vec<Voice>),
    Failed(String),
}

/// Où en est la lecture en cours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Status {
    Connecting,
    /// Morceau `index` (à partir de 1) sur `total`.
    Reading {
        index: usize,
        total: usize,
    },
    /// Quota par minute atteint : reprise dans ce nombre de secondes.
    Waiting(u64),
}

pub(super) struct ReadingUi {
    pub(super) text: String,
    handle: Option<ReaderHandle>,
    rx: Option<mpsc::Receiver<ReaderEvent>>,
    /// La lecture en cours est l'essai d'une voix.
    pub(super) preview: bool,
    pub(super) status: Option<Status>,
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
    pub(super) voices: VoiceList,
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

/// « femme, 36 ans · médium » : qui parle et à quelle hauteur.
pub(super) fn voice_traits(v: &Voice) -> String {
    let gender = match v.gender.as_str() {
        "female" => tr!("femme", "woman", "女声"),
        "male" => tr!("homme", "man", "男声"),
        "neutral" => tr!("neutre", "neutral", "中性"),
        other => other,
    };
    let pitch = match v.pitch.as_str() {
        "low" => tr!("grave", "low", "低音"),
        "medium" => tr!("médium", "medium", "中音"),
        "high" => tr!("aiguë", "high", "高音"),
        other => other,
    };
    let who = match age(&v.description) {
        Some(age) => tr!(
            format!("{gender}, {age} ans"),
            format!("{gender}, {age}"),
            format!("{gender}，{age} 岁"),
        ),
        None => gender.to_owned(),
    };
    if pitch.is_empty() {
        who
    } else {
        format!("{who} · {pitch}")
    }
}

/// Âge en tête de la description (« 36-year-old Lawyer from Paris… »).
fn age(description: &str) -> Option<u32> {
    description.split_once("-year-old")?.0.trim().parse().ok()
}

/// « advisor-1 » ; « advisor-1 · en-GB » si la langue en a plusieurs
/// variantes dans la liste (`regions`).
pub(super) fn voice_name(v: &Voice, regions: bool) -> String {
    let prefix = format!("{}-", v.language_code.to_ascii_lowercase());
    let short = v.id.strip_prefix(&prefix).unwrap_or(&v.id);
    if regions {
        format!("{short} · {}", v.language_code)
    } else {
        short.to_owned()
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
                ReaderEvent::Chunk { index, total } => {
                    r.status = Some(Status::Reading { index, total });
                }
                ReaderEvent::Waiting { seconds } => r.status = Some(Status::Waiting(seconds)),
                ReaderEvent::Notice(message) => r.notice = Some(message),
                // Prévu d'avance : la page le dit sous la chaîne.
                ReaderEvent::NoKey { .. } => {}
                ReaderEvent::Finished => done = true,
                // Ce qui a déjà été reçu est encore lu : `Finished` suit.
                ReaderEvent::Failed(message) => r.error = Some(message),
            }
        }
        if done {
            r.stop();
        }
    }

    pub(super) fn load_voices(&mut self, ctx: &egui::Context) {
        let Some((key, _)) = secrets::gemini_api_key() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(tts::list_voices(&key, VOICE_LANGUAGES).map_err(|e| e.to_string()));
            super::wake(&ctx);
        });
        self.reading.voices = VoiceList::Loading(rx);
    }

    /// Voix Pocket de la lecture (sa chaîne).
    pub(super) fn reading_pocket_voice(&self) -> String {
        reading_pocket_voice(&self.cfg, &self.chains)
    }

    /// Lit `text`. `preview` : l'essai d'une voix, avec les voix de ce lieu
    /// seulement (Gemini ne passe jamais à la voix locale : le message de
    /// quota s'affiche plutôt).
    pub(super) fn start_reading(
        &mut self,
        text: &str,
        preview: Option<Place>,
        ctx: &egui::Context,
    ) {
        self.reading.stop();
        self.reading.error = None;
        self.reading.notice = None;
        // Un seul flux de voix : une lecture couperait celle du workflow.
        if self.workflows.speaking() {
            self.reading.error = Some(
                tr!(
                    "Un workflow va dire son texte : attendez sa fin ou annulez-le.",
                    "A workflow is about to say its text: wait for it or cancel it.",
                    "工作流即将朗读文本：请等待结束或取消。",
                )
                .to_owned(),
            );
            return;
        }
        let key = secrets::gemini_api_key().map(|(key, _)| key);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let mut settings = ReadSettings::new(&self.cfg, &self.chain(Activity::Reading));
        if let Some(place) = preview {
            settings = settings.only(place);
        }
        match reader::start(
            self.pw.clone(),
            key,
            text,
            settings,
            tx,
            Arc::new(move || super::wake(&ctx)),
        ) {
            Ok(handle) => {
                self.reading.handle = Some(handle);
                self.reading.rx = Some(rx);
                self.reading.preview = preview.is_some();
                self.reading.status = Some(Status::Connecting);
            }
            Err(e) => self.reading.error = Some(format!("{e:#}")),
        }
    }
}

/// Voix Pocket de la lecture de ces réglages (sa chaîne).
pub(super) fn reading_pocket_voice(
    cfg: &voxbridge_core::config::AppConfig,
    chains: &voxbridge_core::catalog::Chains,
) -> String {
    voxbridge_core::catalog::chain_of(cfg, chains, Activity::Reading)
        .step(Slot::Voice)
        .and_then(|s| s.voice_or_default(&Pick::engine(EngineId::Pocket), &cfg.services))
        .unwrap_or_default()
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
        assert_eq!(voice_name(&v, false), "advisor-1");
        assert_eq!(voice_traits(&v), "femme, 36 ans · médium");
        let v = Voice {
            description: "Voice is relaxed.".into(),
            ..v
        };
        assert_eq!(voice_traits(&v), "femme · médium");
        let gb = Voice {
            id: "en-gb-advisor-1".into(),
            language_code: "en-GB".into(),
            ..v.clone()
        };
        assert_eq!(voice_name(&gb, true), "advisor-1 · en-GB");
        assert!(speaks(&gb, &Lang::new("en")));
        assert!(!speaks(&gb, &Lang::new("fr")));
        assert!(!speaks(&gb, &Lang::new("en-US")));
        assert!(speaks(&v, &Lang::new("fr")));
    }
}
