//! Onglet « Conversation » (sous-titres) : ce que disent l'interlocuteur (son d'une
//! application) et moi (micro), écrit au fil de la conversation. La session
//! tourne dans ses propres fils (la fenêtre peut être cachée) ; l'onglet en
//! montre l'état et l'historique, et l'enregistre dans le dossier Documents.
//! La transcription reste en mémoire jusqu'au démarrage suivant.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Instant;

use eframe::egui::{self, Color32};
use voxbridge_core::config::TranslatedView;
use voxbridge_core::recap;
use voxbridge_core::transcript::{Entry, Partial, Track, Transcript, Voice, Wording};
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::local_models::LocalModel;
use super::recap::RecapUi;
use crate::seance::{Seance, lock_transcript};
use crate::subtitles::colors::speaker_color;
use crate::subtitles::{
    SOUND_HOLD, SOUND_PEAK, Source, SubtitleEvent, SubtitleSettings, Subtitles,
};
use crate::{secrets, theme};

/// Phrases affichées au plus (l'enregistrement reprend tout).
const SHOWN: usize = 200;
/// Phrases gardées au-dessus d'un passage cité.
const ABOVE_CITED: usize = 20;

enum Session {
    Idle,
    /// Captures en cours d'ouverture (hors du fil de la fenêtre : le fil
    /// PipeWire peut être occupé par l'arrêt d'une traduction).
    Starting(mpsc::Receiver<Result<Subtitles, String>>),
    Running(Subtitles),
    /// Arrêt en arrière-plan : fils des voies rejoints, captures fermées,
    /// derniers segments du moteur local écrits.
    Stopping(JoinHandle<()>),
}

/// État affiché d'une voie.
#[derive(Default)]
struct VoiceState {
    engine: Option<&'static str>,
    notice: Option<String>,
    failed: Option<String>,
    /// Dernière crête au-dessus de [`SOUND_PEAK`].
    heard: Option<Instant>,
}

pub(super) struct SubtitlesUi {
    session: Session,
    events: Option<mpsc::Receiver<SubtitleEvent>>,
    /// Résumés et questions sur la séance.
    pub(super) recap: RecapUi,
    /// Passage cité montré dans l'historique, au lieu des dernières phrases.
    cited: Option<recap::Line>,
    /// La liste doit se placer : sur le passage cité, sinon en bas.
    to_place: bool,
    /// Voies de la session et leur source.
    voices: Vec<(Voice, Source)>,
    states: [VoiceState; 2],
    error: Option<String>,
    /// Superposition impossible ou arrêtée.
    overlay: Option<String>,
    saved: Option<Result<PathBuf, String>>,
}

impl Default for SubtitlesUi {
    fn default() -> Self {
        Self {
            session: Session::Idle,
            events: None,
            recap: RecapUi::default(),
            cited: None,
            to_place: false,
            voices: Vec::new(),
            states: Default::default(),
            error: None,
            overlay: None,
            saved: None,
        }
    }
}

fn slot(voice: Voice) -> usize {
    match voice {
        Voice::Them => 0,
        Voice::Me => 1,
    }
}

/// Où en est la session, pour l'en-tête de la page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Idle,
    Starting,
    Running,
    Stopping,
}

impl SubtitlesUi {
    /// Voies de la session (en cours ou finie) et leur état.
    pub(super) fn voice_views(&self, seance: &Seance) -> Vec<VoiceView> {
        let session = self.session();
        let transcript = seance.transcript();
        self.voices
            .iter()
            .map(|(voice, source)| {
                let state = &self.states[slot(*voice)];
                let speakers = lock_transcript(&transcript).speakers(*voice);
                let db = session.map(|s| {
                    let peak = s.level(*voice);
                    if peak > 0.0 {
                        20.0 * peak.log10()
                    } else {
                        -200.0
                    }
                });
                VoiceView {
                    voice: *voice,
                    source: source.clone(),
                    engine: state.engine,
                    failed: state.failed.clone(),
                    notice: state.notice.clone(),
                    silent: state.heard.is_none_or(|t| t.elapsed() >= SOUND_HOLD),
                    speakers,
                    db,
                    no_stream: *voice == Voice::Them
                        && session.is_some_and(|s| s.app_streams() == Some(0)),
                }
            })
            .collect()
    }

    /// Erreur au démarrage de la session.
    pub(super) fn start_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Passage cité choisi dans une réponse ; `None` : les dernières phrases.
    pub(super) fn cite(&mut self, line: Option<recap::Line>) {
        self.cited = line;
        self.to_place = true;
    }

    /// La liste change d'endroit (page, fenêtre) : elle s'y place de même.
    pub(super) fn place_list(&mut self) {
        self.to_place = true;
    }

    /// La liste doit se placer (une fois) : sur le passage cité, sinon en
    /// bas.
    pub(super) fn take_place(&mut self) -> bool {
        std::mem::take(&mut self.to_place)
    }

    pub(super) fn cited(&self) -> bool {
        self.cited.is_some()
    }

    /// Dernier enregistrement : son chemin, ou pourquoi il a échoué.
    pub(super) fn saved(&self) -> Option<&Result<PathBuf, String>> {
        self.saved.as_ref()
    }

    /// Enregistre la séance (`ext` : srt ou txt).
    pub(super) fn save_as(&mut self, seance: &Seance, ext: &str, wording: Wording) {
        self.saved = Some(save(
            &lock_transcript(&seance.transcript()),
            &file_stem(seance.started_at()),
            ext,
            wording,
        ));
    }

    /// Toute la séance à montrer : les `SHOWN` dernières phrases, ou autour
    /// du passage cité.
    pub(super) fn history(
        &self,
        seance: &Seance,
        view: TranslatedView,
        p: theme::Pal,
    ) -> HistoryView {
        let t = seance.transcript();
        let t = lock_transcript(&t);
        history_of(&t, &Track::ALL, self.cited.as_ref(), view, p)
    }

    pub(super) fn phase(&self) -> Phase {
        match self.session {
            Session::Idle => Phase::Idle,
            Session::Starting(_) => Phase::Starting,
            Session::Running(_) => Phase::Running,
            Session::Stopping(_) => Phase::Stopping,
        }
    }

    /// Arrêt demandé depuis la page (en arrière-plan).
    pub(super) fn request_stop(&mut self) {
        self.stop();
    }

    /// Superposition impossible ou arrêtée : pourquoi.
    pub(super) fn overlay_error(&self) -> Option<&str> {
        self.overlay.as_deref()
    }

    /// Voies qui écrivent ce qu'elles entendent, et leur son : prêtes, pas
    /// en panne (une voie qui charge son modèle ou s'est arrêtée n'écrit
    /// rien) ; aucune quand la session est arrêtée.
    pub(super) fn listening(&self) -> Vec<(Voice, Source)> {
        if !self.busy() {
            return Vec::new();
        }
        self.voices
            .iter()
            .filter(|(voice, _)| {
                let state = &self.states[slot(*voice)];
                state.engine.is_some() && state.failed.is_none()
            })
            .cloned()
            .collect()
    }

    /// Session ouverte, en cours d'ouverture ou d'arrêt.
    pub(super) fn busy(&self) -> bool {
        !matches!(self.session, Session::Idle)
    }

    /// Session en cours (ouverte, pas en arrêt).
    pub(super) fn session(&self) -> Option<&Subtitles> {
        match &self.session {
            Session::Running(session) => Some(session),
            _ => None,
        }
    }

    /// Arrêt immédiat (fermeture de voxbridge) : attend la fin des captures.
    pub(super) fn shutdown(&mut self) {
        match std::mem::replace(&mut self.session, Session::Idle) {
            Session::Idle => {}
            Session::Starting(rx) => {
                if let Ok(Ok(session)) = rx.recv() {
                    drop(session);
                }
            }
            Session::Running(session) => drop(session),
            Session::Stopping(join) => {
                let _ = join.join();
            }
        }
    }

    /// Arrêt en arrière-plan : la fenêtre ne se fige pas.
    fn stop(&mut self) {
        let join = match std::mem::replace(&mut self.session, Session::Idle) {
            Session::Running(session) => std::thread::spawn(move || drop(session)),
            Session::Starting(rx) => std::thread::spawn(move || {
                if let Ok(Ok(session)) = rx.recv() {
                    drop(session);
                }
            }),
            other => {
                self.session = other;
                return;
            }
        };
        self.session = Session::Stopping(join);
    }

    fn on_event(&mut self, event: SubtitleEvent) {
        match event {
            SubtitleEvent::Ready { voice, engine } => {
                self.states[slot(voice)].engine = Some(engine);
            }
            SubtitleEvent::Notice { voice, message } => {
                self.states[slot(voice)].notice = Some(message);
            }
            SubtitleEvent::Failed { voice, message } => {
                self.states[slot(voice)].failed = Some(message);
            }
            SubtitleEvent::Overlay(message) => self.overlay = Some(message),
        }
    }
}

/// Heure de la session : 00:01:23.
pub(super) fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Dossier des enregistrements : Documents, sinon le dossier personnel.
fn export_dir() -> Option<PathBuf> {
    let dirs = directories::UserDirs::new()?;
    Some(
        dirs.document_dir()
            .filter(|d| d.is_dir())
            .unwrap_or(dirs.home_dir())
            .to_path_buf(),
    )
}

/// Nom d'un enregistrement : date et heure du démarrage de la session.
fn file_stem(started: Option<chrono::DateTime<chrono::Local>>) -> String {
    let stem = crate::i18n::tr("sous-titres", "subtitles", "字幕");
    started.map_or_else(
        || stem.to_owned(),
        |t| format!("{stem}-{}", t.format("%Y-%m-%d-%Hh%M")),
    )
}

/// Écrit `content` dans `dir` sous un nom libre (`stem`.srt, `stem`-2.srt…) :
/// jamais par-dessus un fichier existant.
fn save_new(dir: &Path, stem: &str, ext: &str, content: &str) -> Result<PathBuf, String> {
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                return file
                    .write_all(content.as_bytes())
                    .map(|()| path.clone())
                    .map_err(|e| format!("{} : {e}", path.display()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{} : {e}", path.display())),
        }
    }
    let dir = dir.display();
    Err(crate::i18n::tr(
        format!("trop de fichiers « {stem} » dans {dir}"),
        format!("too many “{stem}” files in {dir}"),
        format!("{dir} 中的“{stem}”文件过多"),
    ))
}

fn save(
    transcript: &Transcript,
    stem: &str,
    ext: &str,
    wording: Wording,
) -> Result<PathBuf, String> {
    let dir = export_dir().ok_or_else(crate::i18n::no_home)?;
    let content = match ext {
        "srt" => transcript.to_srt(wording),
        _ => transcript.to_text(wording),
    };
    save_new(&dir, stem, ext, &content)
}

/// Phrases de `tracks` à montrer : les `SHOWN` dernières, ou autour du
/// passage `cited` ; quand la vue est en bas, leurs phrases en cours (une
/// piste n'en a que tant que son écrivain tourne).
pub(super) fn history_of(
    t: &Transcript,
    tracks: &[Track],
    cited: Option<&recap::Line>,
    view: TranslatedView,
    p: theme::Pal,
) -> HistoryView {
    let translated = tracks.iter().any(|track| t.translated(*track));
    let all: Vec<Entry> = t
        .phrases()
        .into_iter()
        .filter(|e| tracks.contains(&e.track))
        .collect();
    let at = cited.and_then(|c| c.find(&all));
    let last = all.len().saturating_sub(SHOWN);
    let from = at.map_or(last, |i| last.min(i.saturating_sub(ABOVE_CITED)));
    let to = all.len().min(from + SHOWN);
    let lines = all[from..to]
        .iter()
        .enumerate()
        .map(|(i, e)| Line {
            cited: at == Some(from + i),
            entry: e.clone(),
            label: shown_label(t.label(e)),
            color: speaker_color(t, e.track, t.speaker(e), p),
        })
        .collect();
    let partials = tracks
        .iter()
        .filter(|_| to == all.len())
        .filter_map(|track| {
            let original = t.original_partial(*track);
            let (text, below) =
                partial_texts(t.partial(*track), original, view, t.translating(*track))?;
            Some(PartialLine {
                label: shown_label(t.partial_label(*track)),
                color: speaker_color(t, *track, t.partial_speaker(*track), p),
                text,
                below,
            })
        })
        .collect();
    HistoryView {
        lines,
        partials,
        before: from,
        total: all.len(),
        translated,
    }
}

/// Une phrase de l'historique, avec le nom et la couleur de sa voix.
pub(super) struct Line {
    pub(super) entry: Entry,
    pub(super) label: String,
    pub(super) color: Color32,
    /// Passage cité à montrer.
    pub(super) cited: bool,
}

/// Nom d'une voix à l'écran de voxbridge : « Moi » (des enregistrements)
/// devient « Vous », comme dans le reste de la page.
pub(super) fn shown_label(label: String) -> String {
    voxbridge_core::transcript::display_label(&label, true)
}

/// Phrase en cours d'une voie : nom, couleur, texte, traduction dessous.
pub(super) struct PartialLine {
    pub(super) label: String,
    pub(super) color: Color32,
    pub(super) text: String,
    pub(super) below: Option<String>,
}

/// Ce que montre la conversation : copie des dernières phrases (ou du
/// passage cité), verrou relâché.
#[derive(Default)]
pub(super) struct HistoryView {
    pub(super) lines: Vec<Line>,
    pub(super) partials: Vec<PartialLine>,
    /// Phrases plus anciennes, non montrées.
    pub(super) before: usize,
    pub(super) total: usize,
    /// Des phrases ont un texte d'origine (sous-titres traduits).
    pub(super) translated: bool,
}

/// État affiché d'une voie, pour la page.
pub(super) struct VoiceView {
    pub(super) voice: Voice,
    pub(super) source: Source,
    pub(super) engine: Option<&'static str>,
    pub(super) failed: Option<String>,
    pub(super) notice: Option<String>,
    /// Rien entendu depuis un moment.
    pub(super) silent: bool,
    /// Voix reconnues (interlocuteurs distingués).
    pub(super) speakers: usize,
    /// Crête en dBFS (session en cours).
    pub(super) db: Option<f32>,
    /// Plus aucun flux de l'appli.
    pub(super) no_stream: bool,
}

/// Textes d'une phrase à montrer : le principal, et la traduction en dessous
/// (« Les deux ») ; rien : original couvert par la phrase précédente.
pub(super) fn shown_texts(e: &Entry, view: TranslatedView) -> Option<(&str, Option<&str>)> {
    match view {
        // Ma voix traduite l'est dans leur langue : ce que j'ai dit se lit
        // dans la mienne (rien tant que l'original n'est pas arrivé).
        TranslatedView::Translated if e.voice() == Voice::Me && e.translated => {
            e.mine().map(|mine| (mine, None))
        }
        TranslatedView::Translated => Some((&e.text, None)),
        TranslatedView::Original => e.wording(Wording::Original).map(|o| (o, None)),
        // Suite de la traduction d'une phrase déjà écrite : en dessous seulement.
        TranslatedView::Both if e.original.as_deref() == Some("") => Some(("", Some(&e.text))),
        TranslatedView::Both => Some(match e.distinct_original() {
            Some(original) => (original, Some(e.text.as_str())),
            None => (&e.text, None),
        }),
    }
}

/// Phrase en cours d'une voie à montrer : (texte, traduction en dessous).
/// `translating` : la voie a des textes d'origine (sous-titres traduits).
fn partial_texts(
    partial: Option<&Partial>,
    original: Option<&str>,
    view: TranslatedView,
    translating: bool,
) -> Option<(String, Option<String>)> {
    let translated = partial.map(|p| p.text.clone()).filter(|t| !t.is_empty());
    let original = original.map(str::to_owned);
    if !translating {
        return translated.map(|t| (t, None));
    }
    match (view, original, translated) {
        (TranslatedView::Translated, _, translated) => translated.map(|t| (t, None)),
        (TranslatedView::Original, original, _) => original.map(|o| (o, None)),
        (TranslatedView::Both, Some(o), translated) => Some((o, translated)),
        (TranslatedView::Both, None, translated) => translated.map(|t| (t, None)),
    }
}

impl VoxApp {
    /// Ouverture, arrêt et événements de la session (appelé à chaque image).
    pub(super) fn drain_subtitles(&mut self) {
        let overlay = self.cfg.subtitles.overlay;
        let s = &mut self.subtitles;
        match &s.session {
            Session::Starting(rx) => match rx.try_recv() {
                Ok(Ok(session)) => s.session = Session::Running(session),
                Ok(Err(e)) => {
                    s.error = Some(e);
                    s.session = Session::Idle;
                }
                Err(mpsc::TryRecvError::Disconnected) => s.session = Session::Idle,
                Err(mpsc::TryRecvError::Empty) => {}
            },
            Session::Stopping(join) if join.is_finished() => {
                if let Session::Stopping(join) = std::mem::replace(&mut s.session, Session::Idle) {
                    let _ = join.join();
                }
            }
            _ => {}
        }
        if let Some(rx) = &s.events {
            let events: Vec<SubtitleEvent> = rx.try_iter().collect();
            for event in events {
                s.on_event(event);
            }
        }
        // La case de la superposition reste modifiable pendant la session.
        if let Session::Running(session) = &mut s.session
            && session.overlay() != overlay
        {
            if overlay {
                s.overlay = None;
            }
            session.set_overlay(overlay);
        }
        if let Session::Running(session) = &s.session {
            for (voice, _) in &s.voices {
                if session.level(*voice) > SOUND_PEAK {
                    s.states[slot(*voice)].heard = Some(Instant::now());
                }
            }
            // Toutes les voies arrêtées sur une erreur : rien ne viendra plus.
            if !s.voices.is_empty()
                && s.voices
                    .iter()
                    .all(|(v, _)| s.states[slot(*v)].failed.is_some())
            {
                s.stop();
            }
        }
    }

    pub(super) fn start_subtitles(&mut self, ctx: &egui::Context) {
        let settings = SubtitleSettings::from_config(&self.cfg);
        // La séance continue : lignes, résumé et passage cité restent.
        let seance = self.seance.access();
        let s = &mut self.subtitles;
        s.voices = settings
            .voices
            .iter()
            .map(|(voice, source, _)| (*voice, source.clone()))
            .collect();
        s.states = Default::default();
        s.error = None;
        s.overlay = None;
        s.saved = None;
        let (events, rx) = mpsc::channel();
        let (done, started) = mpsc::channel();
        let pw = self.pw.clone();
        let ctx = ctx.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || super::wake(&ctx));
        std::thread::spawn(move || {
            let key = secrets::gemini_api_key().map(|(key, _)| key);
            let session = Subtitles::start(pw, settings, seance, key, events, notify.clone());
            let _ = done.send(session);
            notify();
        });
        s.events = Some(rx);
        s.session = Session::Starting(started);
    }

    /// Nouvelle séance (rien ne tourne) : lignes, résumé, réponses de
    /// l'assistant et horloge repartent de zéro.
    pub(super) fn new_seance(&mut self) {
        debug_assert!(!self.seance_busy(), "séance en cours d'écriture");
        self.seance = Seance::default();
        let s = &mut self.subtitles;
        s.recap = RecapUi::default();
        s.cited = None;
        s.saved = None;
        self.assistant.new_seance();
    }

    /// Le modèle local sert aux sous-titres en cours (arrêt compris : le
    /// moteur local écrit ses dernières phrases).
    /// Les sous-titres en cours traduisent sur cette machine (Hy-MT3).
    pub(super) fn subtitles_translate_locally(&self) -> bool {
        self.subtitles.busy()
            && voxbridge_core::usages::subtitles_parts(&self.cfg.subtitles)
                .contains(&voxbridge_core::usages::LocalPart::HyMt3)
    }

    pub(super) fn subtitles_use(&self, model: AsrModel) -> bool {
        self.subtitles.busy()
            && voxbridge_core::usages::subtitles_parts(&self.cfg.subtitles)
                .contains(&LocalModel::Asr(model).part())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("voxbridge-st-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = save_new(&dir, "sous-titres", "srt", "un").unwrap();
        let second = save_new(&dir, "sous-titres", "srt", "deux").unwrap();
        assert_eq!(first.file_name().unwrap(), "sous-titres.srt");
        assert_eq!(second.file_name().unwrap(), "sous-titres-2.srt");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "un");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "deux");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_names_carry_the_session_start() {
        use chrono::TimeZone as _;
        let t = chrono::Local
            .with_ymd_and_hms(2026, 10, 19, 23, 5, 0)
            .unwrap();
        assert_eq!(file_stem(Some(t)), "sous-titres-2026-10-19-23h05");
        assert_eq!(file_stem(None), "sous-titres");
    }

    #[test]
    fn my_translated_voice_reads_in_my_language() {
        let line = |track, text: &str, original: Option<&str>| Entry {
            track,
            id: 0,
            start: Some(1.0),
            end: Some(2.0),
            text: text.into(),
            provisional: false,
            arrived: 3.0,
            original: original.map(str::to_owned),
            translated: true,
        };
        let me = line(Track::Flow(Voice::Me), "Hello.", Some("Bonjour."));
        let them = line(Track::Flow(Voice::Them), "Merci.", Some("Thanks."));
        let waiting = line(Track::Flow(Voice::Me), "Hello.", None);
        use TranslatedView::{Both, Original, Translated};
        assert_eq!(shown_texts(&me, Translated), Some(("Bonjour.", None)));
        assert_eq!(shown_texts(&me, Original), Some(("Bonjour.", None)));
        assert_eq!(shown_texts(&me, Both), Some(("Bonjour.", Some("Hello."))));
        assert_eq!(shown_texts(&them, Translated), Some(("Merci.", None)));
        // Original pas encore là : rien de faux sous « Vous ».
        assert_eq!(shown_texts(&waiting, Translated), None);
    }

    #[test]
    fn only_voices_that_write_are_listening() {
        let (_done, started) = mpsc::channel();
        let mut s = SubtitlesUi {
            voices: vec![
                (Voice::Them, Source::App("Firefox".into())),
                (Voice::Me, Source::Mic(None)),
            ],
            ..SubtitlesUi::default()
        };
        // Arrêtée : rien n'écoute.
        assert!(s.listening().is_empty());
        s.session = Session::Starting(started);
        // Modèles en chargement : rien n'est encore écrit.
        assert!(s.listening().is_empty());
        s.states[slot(Voice::Them)].engine = Some("Nemotron");
        s.states[slot(Voice::Me)].engine = Some("Nemotron");
        // La voie de l'appli tombe en panne, le micro continue : la
        // traduction de l'appli doit écrire son texte elle-même.
        s.states[slot(Voice::Them)].failed = Some("plus de son".into());
        assert_eq!(s.listening(), [(Voice::Me, Source::Mic(None))]);
    }

    #[test]
    fn session_clock_is_hours_minutes_seconds() {
        assert_eq!(clock(83.7), "00:01:23");
        assert_eq!(clock(3725.0), "01:02:05");
        assert_eq!(clock(-1.0), "00:00:00");
    }
}
