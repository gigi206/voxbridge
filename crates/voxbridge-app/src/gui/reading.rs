//! Lecture à voix haute : l'état de la lecture et la liste des voix Gemini
//! (la page : [`super::reading_page`]).

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;
use voxbridge_core::catalog::{Activity, EngineId, Pick, Place, Slot};
use voxbridge_core::config::Lang;
use voxbridge_core::usages::{self, Online, Sink};
use voxbridge_core::words::Word;
use voxbridge_gemini::tts::{self, MAX_CHUNK_CHARS, Voice};

use super::VoxApp;
use super::job::Job;
use super::shell::Page;
use crate::i18n::tr;
use crate::reader::{self, ReadSettings, ReaderEvent, ReaderHandle};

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

/// Les voix à proposer pour `lang` : celles de sa région, sinon de sa langue
/// (« es-US » : celles d'Espagne et d'Amérique latine) ; toutes tant que la
/// langue n'est pas connue. Leur région s'affiche.
pub(super) fn voices_in<'a>(voices: &'a [Voice], lang: &Lang) -> Vec<&'a Voice> {
    if lang.is_auto() {
        return voices.iter().collect();
    }
    let of =
        |lang: &Lang| -> Vec<&'a Voice> { voices.iter().filter(|v| speaks(v, lang)).collect() };
    let exact = of(lang);
    if exact.is_empty() {
        of(&Lang::new(lang.primary()))
    } else {
        exact
    }
}

/// La voix à prendre à la place de `current`, qui ne parle pas `lang` : la
/// première qui la parle. Aucune : garder `current`.
pub(super) fn voice_for<'a>(voices: &'a [Voice], lang: &Lang, current: &str) -> Option<&'a str> {
    let known = voices_in(voices, lang);
    let first = known.first()?;
    (!known.iter().any(|v| v.id == current)).then_some(first.id.as_str())
}

/// Voix Gemini de la langue `lang` (région comprise si elle est donnée).
fn speaks(v: &Voice, lang: &Lang) -> bool {
    if lang.as_str().contains(['-', '_']) {
        v.language_code.eq_ignore_ascii_case(lang.as_str())
    } else {
        Lang::new(&v.language_code).primary() == lang.primary()
    }
}

/// Liste des voix, lue chez Google à la première ouverture de la page.
pub(super) enum VoiceList {
    Idle,
    Loading(Job<Result<Vec<Voice>, String>>),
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
    /// Quota par minute atteint : l'heure de la reprise.
    Waiting(Instant),
}

pub(super) struct ReadingUi {
    pub(super) text: String,
    handle: Option<ReaderHandle>,
    /// Ce que la lecture envoie, tel qu'à son départ.
    online: Online,
    rx: Option<mpsc::Receiver<ReaderEvent>>,
    /// La lecture en cours est l'essai d'une voix.
    pub(super) preview: bool,
    pub(super) status: Option<Status>,
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
    pub(super) voices: VoiceList,
    /// La page montrée et les langues à y lire ([`Self::voices_for`]).
    shown: Option<(Page, Vec<Lang>)>,
    /// Lectures du quota Gemini que demande le texte.
    pub(super) reads: ReadCount,
}

impl Default for ReadingUi {
    fn default() -> Self {
        Self {
            text: String::new(),
            handle: None,
            online: Online::default(),
            rx: None,
            preview: false,
            status: None,
            notice: None,
            error: None,
            voices: VoiceList::Idle,
            shown: None,
            reads: ReadCount::default(),
        }
    }
}

/// Nombre de lectures Gemini d'un texte, mots remplacés : recompté quand l'un
/// ou les autres changent, et non à chaque image (un texte très long y prend
/// des millisecondes).
#[derive(Default)]
pub(super) struct ReadCount {
    text: String,
    words: Vec<Word>,
    reads: usize,
}

impl ReadCount {
    pub(super) fn of(&mut self, text: &str, words: &[Word]) -> usize {
        if self.reads == 0 || self.text != text || self.words != words {
            // Le texte tel qu'il sera lu, même découpe que la lecture.
            let said = voxbridge_core::words::replace(text, words);
            self.reads = tts::split_text(&said, MAX_CHUNK_CHARS).len().max(1);
            self.text = text.to_owned();
            self.words = words.to_vec();
        }
        self.reads
    }
}

impl ReadingUi {
    /// Les langues à lire sur la page montrée. Si elles changent, une liste de
    /// voix en échec est redemandée : elle choisit la voix de chaque langue.
    /// Pas sans raison : un refus se répéterait à chaque image.
    pub(super) fn voices_for(&mut self, page: Page, langs: Vec<Lang>) {
        let shown = Some((page, langs));
        if self.shown != shown {
            self.shown = shown;
            if matches!(self.voices, VoiceList::Failed(_)) {
                self.voices = VoiceList::Idle;
            }
        }
    }

    /// La clé Gemini a changé : la liste est redemandée, sauf déjà lue (elle
    /// est la même pour toutes les clés).
    pub(super) fn voices_with_another_key(&mut self) {
        if !matches!(self.voices, VoiceList::Ready(_)) {
            self.voices = VoiceList::Idle;
        }
    }

    pub(super) fn running(&self) -> bool {
        self.handle.is_some()
    }

    /// Où part le texte de la lecture en cours.
    pub(super) fn online(&self) -> Option<&Online> {
        self.running().then_some(&self.online)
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
        "female" => tr!("reading.woman"),
        "male" => tr!("reading.man"),
        "neutral" => tr!("reading.neutral"),
        other => other,
    };
    let pitch = match v.pitch.as_str() {
        "low" => tr!("reading.low"),
        "medium" => tr!("reading.medium"),
        "high" => tr!("reading.high"),
        other => other,
    };
    let who = match age(&v.description) {
        Some(age) => tr!("reading.gender_and_age"),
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
        if let VoiceList::Loading(job) = &r.voices
            && let Some(result) = job.take()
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
                ReaderEvent::Waiting { seconds } => {
                    let until = Instant::now() + Duration::from_secs(seconds);
                    r.status = Some(Status::Waiting(until));
                }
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
        if !matches!(self.reading.voices, VoiceList::Idle) || self.gemini_source().is_none() {
            return;
        }
        let Some(key) = self.gemini_value() else {
            return;
        };
        self.reading.voices = VoiceList::Loading(Job::spawn(ctx, move || {
            tts::list_voices(&key, VOICE_LANGUAGES).map_err(|e| e.to_string())
        }));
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
            self.reading.error = Some(tr!("reading.a_workflow_is_about_to_say").to_owned());
            return;
        }
        let key = self.gemini_value();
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
                self.reading.online = self.reading_online(preview);
                self.reading.handle = Some(handle);
                self.reading.rx = Some(rx);
                self.reading.preview = preview.is_some();
                self.reading.status = Some(Status::Connecting);
            }
            Err(e) => self.reading.error = Some(format!("{e:#}")),
        }
    }

    /// Où part une lecture lancée maintenant ; l'essai d'une voix (`preview`)
    /// ne sert que celles de ce lieu.
    fn reading_online(&mut self, preview: Option<Place>) -> Online {
        let ready = self.engine_ready();
        let served = |e: &usages::Engine| match preview {
            None => true,
            Some(Place::Local) => false,
            Some(Place::Google) => e.sink == Sink::Google,
            Some(Place::Service) => e.service.is_some(),
        };
        usages::online(&self.cfg, &self.chains, &[usages::READING], |e| {
            ready(e) && served(e)
        })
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

    /// Une liste en échec repart quand la page, la langue ou la clé change,
    /// et pas à chaque image ; une liste lue reste.
    #[test]
    fn a_failed_voice_list_is_asked_again_when_something_changed() {
        let langs = |code: &str| vec![Lang::new(code)];
        let failed = || VoiceList::Failed("réseau".into());
        let asks = |r: &ReadingUi| matches!(r.voices, VoiceList::Idle);
        let mut r = ReadingUi::default();
        r.voices_for(Page::Reading, langs("fr"));
        r.voices = failed();
        r.voices_for(Page::Reading, langs("fr"));
        assert!(!asks(&r), "rien n'a changé");
        for (page, lang) in [
            (Page::Reading, "en"),
            (Page::Dictation, "en"),
            (Page::Reading, "en"),
        ] {
            r.voices = failed();
            r.voices_for(page, langs(lang));
            assert!(asks(&r), "{lang}");
        }
        r.voices = failed();
        r.voices_with_another_key();
        assert!(asks(&r));
        r.voices = VoiceList::Ready(Vec::new());
        r.voices_with_another_key();
        r.voices_for(Page::Reading, langs("fr"));
        assert!(!asks(&r));
    }

    #[test]
    fn the_read_count_follows_the_text_and_the_words() {
        let mut count = ReadCount::default();
        let long = "Une phrase assez longue pour remplir la demande. ".repeat(200);
        let reads = count.of(&long, &[]);
        assert!(reads > 1);
        assert_eq!(count.of(&long, &[]), reads);
        assert_eq!(count.of("Court.", &[]), 1);
        let grow = [Word {
            from: "Court".into(),
            to: long.clone(),
        }];
        assert!(count.of("Court.", &grow) > 1);
    }

    #[test]
    fn voice_labels_are_short_and_in_french() {
        let v = Voice {
            id: "fr-fr-advisor-1".into(),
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

    #[test]
    fn a_region_without_voices_gets_those_of_its_language() {
        let voice = |region: &str| Voice {
            id: region.into(),
            language_code: region.into(),
            gender: String::new(),
            pitch: String::new(),
            description: String::new(),
        };
        let voices = ["es-ES", "es-419", "pt-BR", "pt-PT"].map(voice);
        let ids = |lang: &str| -> Vec<&str> {
            let shown = voices_in(&voices, &Lang::new(lang));
            shown.into_iter().map(|v| v.id.as_str()).collect()
        };
        assert_eq!(ids("es-US"), ["es-ES", "es-419"]);
        assert_eq!(ids("pt-PT"), ["pt-PT"]);
        assert_eq!(ids("auto").len(), 4, "langue pas encore connue");
        assert!(ids("ja").is_empty());
        // Une voix qui ne parle pas la langue laisse la place à la première
        // qui la parle ; sans aucune, elle reste.
        let instead = |lang: &str, current| voice_for(&voices, &Lang::new(lang), current);
        assert_eq!(instead("pt-PT", "es-ES"), Some("pt-PT"));
        assert_eq!(instead("es", "es-419"), None);
        assert_eq!(instead("ja", "es-ES"), None);
        assert_eq!(instead("auto", "pt-BR"), None);
    }
}
