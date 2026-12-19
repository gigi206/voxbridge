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

use eframe::egui::{self, Color32, FontId, Margin, RichText, TextFormat};
use voxbridge_core::config::{Lang, LocalAsr, SpeakerEngine, SubtitleEngine, TranslatedView};
use voxbridge_core::recap;
use voxbridge_core::transcript::{Entry, Partial, Transcript, Voice, Wording};
use voxbridge_gemini::models::Family;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::VoxApp;
use super::languages::{speech_lang_combo, speech_lang_note};
use super::local_models::LocalModel;
use super::models::model_combo;
use super::recap::RecapUi;
use crate::subtitles::overlay::{speaker_color, speaker_colors, voice_color};
use crate::subtitles::{
    SOUND_HOLD, SOUND_PEAK, SharedTranscript, Source, SubtitleEvent, SubtitleSettings, Subtitles,
    lock_transcript,
};
use crate::{secrets, theme};

/// Phrases affichées au plus (l'enregistrement reprend tout).
const SHOWN: usize = 200;
/// Hauteur de l'historique : la place visible restante, au moins ceci
/// (la page défile alors pour le montrer en entier).
const HISTORY_MIN_HEIGHT: f32 = 260.0;
/// Phrases gardées au-dessus d'un passage cité.
const ABOVE_CITED: usize = 20;
/// Place gardée sous l'historique (boutons, indications, marges).
const BELOW_HISTORY: f32 = 110.0;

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
    /// Transcription de la dernière session, gardée après l'arrêt.
    pub(super) transcript: Option<SharedTranscript>,
    /// Résumés et questions sur cette transcription.
    pub(super) recap: RecapUi,
    /// Passage cité montré dans l'historique, au lieu des dernières phrases.
    cited: Option<recap::Line>,
    /// Le passage cité vient d'être choisi : la liste doit s'y placer.
    scroll_to_cited: bool,
    /// Voies de la session et leur source.
    voices: Vec<(Voice, Source)>,
    states: [VoiceState; 2],
    error: Option<String>,
    /// Superposition impossible ou arrêtée.
    overlay: Option<String>,
    saved: Option<Result<PathBuf, String>>,
    /// Démarrage de la session (heure locale) : nom des enregistrements.
    started: Option<chrono::DateTime<chrono::Local>>,
}

impl Default for SubtitlesUi {
    fn default() -> Self {
        Self {
            session: Session::Idle,
            events: None,
            transcript: None,
            recap: RecapUi::default(),
            cited: None,
            scroll_to_cited: false,
            voices: Vec::new(),
            states: Default::default(),
            error: None,
            overlay: None,
            saved: None,
            started: None,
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
    pub(super) fn voice_views(&self) -> Vec<VoiceView> {
        let session = self.session();
        self.voices
            .iter()
            .map(|(voice, source)| {
                let state = &self.states[slot(*voice)];
                let speakers = self
                    .transcript
                    .as_ref()
                    .map_or(0, |t| lock_transcript(t).speakers(*voice));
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
        self.scroll_to_cited = line.is_some();
        self.cited = line;
    }

    /// Le passage cité vient d'être choisi : la liste s'y place (une fois).
    pub(super) fn take_cited_scroll(&mut self) -> bool {
        std::mem::take(&mut self.scroll_to_cited)
    }

    pub(super) fn cited(&self) -> bool {
        self.cited.is_some()
    }

    /// Dernier enregistrement : son chemin, ou pourquoi il a échoué.
    pub(super) fn saved(&self) -> Option<&Result<PathBuf, String>> {
        self.saved.as_ref()
    }

    /// Enregistre la conversation (`ext` : srt ou txt).
    pub(super) fn save_as(&mut self, ext: &str, wording: Wording) {
        if let Some(t) = &self.transcript {
            self.saved = Some(save(
                &lock_transcript(t),
                &file_stem(self.started),
                ext,
                wording,
            ));
        }
    }

    /// Phrases à montrer : les `SHOWN` dernières, ou autour du passage
    /// cité ; phrases en cours si la session tourne et que la vue est en bas.
    pub(super) fn history(&self, view: TranslatedView, p: theme::Pal) -> HistoryView {
        let Some(t) = &self.transcript else {
            return HistoryView::default();
        };
        let running = matches!(self.session, Session::Running(_));
        let t = lock_transcript(t);
        let translated = Voice::ALL.iter().any(|v| t.translated(*v));
        let all = t.phrases();
        let at = self.cited.and_then(|c| c.find(&all));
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
                color: speaker_color(&t, e.voice, t.speaker(e), p),
            })
            .collect();
        let partials = Voice::ALL
            .iter()
            .filter(|_| running && to == all.len())
            .filter_map(|v| {
                let original = t.original_partial(*v);
                let (text, below) = partial_texts(t.partial(*v), original, view, t.translated(*v))?;
                Some(PartialLine {
                    label: shown_label(t.partial_label(*v)),
                    color: speaker_color(&t, *v, t.partial_speaker(*v), p),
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

/// Superposition : réglage modifiable aussi pendant la session.
pub(super) fn overlay_checkbox(ui: &mut egui::Ui, overlay: &mut bool) {
    ui.checkbox(overlay, "Aussi en bas de l'écran, par-dessus les fenêtres")
        .on_hover_text(
            "La dernière phrase, et la précédente si elle a moins de 10 s, même par-dessus \
             une vidéo en plein écran ; les clics passent au travers. Modifiable pendant la \
             session.",
        );
}

/// Langue de la traduction (langues cibles de l'onglet Traduction), ou
/// « pas de traduction ».
fn translation_combo(ui: &mut egui::Ui, on: &mut bool, lang: &mut Lang) {
    let mut choice = on.then(|| lang.clone());
    super::languages::optional_lang_combo(
        ui,
        "sous_titres_traduction",
        &mut choice,
        "pas de traduction",
    )
    .on_hover_text(
        "Sous-titres de l'interlocuteur traduits : par Gemini avec lui, sur ton ordinateur \
         (Hy-MT3, carte NVIDIA) avec Nemotron ou Cohere. S'il parle déjà cette langue, ses \
         phrases sont écrites telles quelles.",
    );
    *on = choice.is_some();
    if let Some(choice) = choice {
        *lang = choice;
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
    started.map_or_else(
        || "sous-titres".to_owned(),
        |t| format!("sous-titres-{}", t.format("%Y-%m-%d-%Hh%M")),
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
    Err(format!(
        "trop de fichiers « sous-titres » dans {}",
        dir.display()
    ))
}

fn save(
    transcript: &Transcript,
    stem: &str,
    ext: &str,
    wording: Wording,
) -> Result<PathBuf, String> {
    let dir = export_dir().ok_or("dossier personnel introuvable")?;
    let content = match ext {
        "srt" => transcript.to_srt(wording),
        _ => transcript.to_text(wording),
    };
    save_new(&dir, stem, ext, &content)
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
fn shown_label(label: String) -> String {
    if label == Voice::Me.label() {
        crate::i18n::tr("Vous", "You", "您").to_owned()
    } else if label == Voice::Them.label() {
        crate::i18n::tr("Interlocuteur", "Other side", "对方").to_owned()
    } else {
        label
    }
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

/// Une phrase de l'historique : heure, voie, texte (et sa traduction).
fn entry_line(ui: &mut egui::Ui, line: &Line, view: TranslatedView) -> Option<egui::Response> {
    let e = &line.entry;
    let (text, translation) = shown_texts(e, view)?;
    theme::note_text(ui.ctx(), text);
    if let Some(t) = translation {
        theme::note_text(ui.ctx(), t);
    }
    let mut job = egui::text::LayoutJob::default();
    let background = if line.cited {
        theme::tint(theme::col::warning(), 0.22)
    } else {
        Color32::TRANSPARENT
    };
    job.append(
        &clock(e.at()),
        0.0,
        TextFormat::simple(FontId::monospace(11.0), theme::col::text_faint()),
    );
    job.append(
        &line.label,
        8.0,
        TextFormat::simple(theme::semibold(13.0), line.color),
    );
    // Texte provisoire (Cohere) : plus pâle jusqu'à sa réécriture.
    let color = if e.provisional {
        theme::col::text_sub()
    } else {
        theme::col::text()
    };
    job.append(
        text,
        8.0,
        TextFormat {
            background,
            ..TextFormat::simple(FontId::proportional(14.0), color)
        },
    );
    if let Some(translation) = translation {
        // Sous le texte d'origine, ou seule après le nom de la voix.
        let (before, space) = if text.is_empty() {
            ("", 8.0)
        } else {
            ("\n", 0.0)
        };
        job.append(
            &format!("{before}{translation}"),
            space,
            TextFormat::simple(FontId::proportional(13.0), theme::col::accent()),
        );
    }
    Some(ui.add(egui::Label::new(job).wrap()))
}

/// Phrase en cours d'une voie, en italique ; `below` : sa traduction en
/// cours, en dessous (« Les deux »).
fn partial_line(ui: &mut egui::Ui, label: &str, color: Color32, text: &str, below: Option<&str>) {
    theme::note_text(ui.ctx(), text);
    if let Some(t) = below {
        theme::note_text(ui.ctx(), t);
    }
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "en cours",
        0.0,
        TextFormat::simple(FontId::monospace(11.0), theme::col::text_faint()),
    );
    job.append(label, 8.0, TextFormat::simple(theme::semibold(13.0), color));
    let italic = |size: f32, color: Color32| TextFormat {
        font_id: FontId::proportional(size),
        color,
        italics: true,
        ..Default::default()
    };
    job.append(
        &format!("{text}…"),
        8.0,
        italic(14.0, theme::col::text_sub()),
    );
    if let Some(below) = below {
        job.append(
            &format!("\n{below}…"),
            0.0,
            italic(13.0, theme::col::accent()),
        );
    }
    ui.add(egui::Label::new(job).wrap());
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

/// Modèle qui distingue les interlocuteurs.
fn speaker_model(engine: SpeakerEngine) -> AsrModel {
    match engine {
        SpeakerEngine::Light => AsrModel::Speakers,
        SpeakerEngine::Precise => AsrModel::Diarizer,
    }
}

/// Distinction des interlocuteurs et, pour la précise, où elle se calcule.
fn speaker_engine(ui: &mut egui::Ui, engine: &mut SpeakerEngine, gpu: &mut bool) {
    theme::segmented(
        ui,
        engine,
        &[
            (
                SpeakerEngine::Light,
                "Légère",
                Some("Une voix par phrase (TitaNet) ; presque rien à calculer."),
            ),
            (
                SpeakerEngine::Precise,
                "Précise",
                Some(
                    "Voix suivies en continu (Nemotron 3 Diarization) : réponses brèves et \
                     répliques qui se chevauchent.",
                ),
            ),
        ],
    );
    if *engine != SpeakerEngine::Precise {
        return;
    }
    if GPU_BUILD {
        theme::segmented(
            ui,
            gpu,
            &[
                (false, "Processeur", None),
                (
                    true,
                    "Carte graphique",
                    // Mesuré le 2026-12-18 : 230 Mio (RTX 3050 Ti, 90 s de vidéo).
                    Some("NVIDIA ; ≈ 250 Mo de sa mémoire."),
                ),
            ],
        );
    }
    if !(GPU_BUILD && *gpu) {
        ui.add(
            egui::Label::new(
                theme::hint(
                    "Occupe 4 cœurs du processeur en plus de la transcription. Avec Cohere, \
                     les textes peuvent arriver plusieurs secondes plus tard.",
                )
                .color(theme::col::warning()),
            )
            .wrap(),
        );
    }
}

impl VoxApp {
    /// Ouverture, arrêt et événements de la session (appelé à chaque image).
    pub(super) fn drain_subtitles(&mut self) {
        let overlay = self.cfg.subtitles.overlay;
        let s = &mut self.subtitles;
        match &s.session {
            Session::Starting(rx) => match rx.try_recv() {
                Ok(Ok(session)) => {
                    s.transcript = Some(session.transcript());
                    s.session = Session::Running(session);
                }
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
            if let Err(e) = session.set_overlay(overlay) {
                s.overlay = Some(e);
            }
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
        s.started = Some(chrono::Local::now());
        s.transcript = None;
        s.recap = RecapUi::default();
        s.cited = None;
        let (events, rx) = mpsc::channel();
        let (done, started) = mpsc::channel();
        let pw = self.pw.clone();
        let ctx = ctx.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        std::thread::spawn(move || {
            let key = secrets::gemini_api_key().map(|(key, _)| key);
            let session = Subtitles::start(pw, settings, key, events, notify.clone());
            let _ = done.send(session);
            notify();
        });
        s.events = Some(rx);
        s.session = Session::Starting(started);
    }

    pub(super) fn subtitles_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let failed = self
            .subtitles
            .voices
            .iter()
            .any(|(v, _)| self.subtitles.states[slot(*v)].failed.is_some());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Conversation")
                    .font(theme::semibold(17.0))
                    .color(theme::col::text()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (color, text) = match &self.subtitles.session {
                    Session::Idle => (theme::col::text_faint(), "arrêtée"),
                    Session::Starting(_) => (theme::col::warning(), "démarrage…"),
                    Session::Running(_) if failed => (theme::col::warning(), "en partie arrêtée"),
                    Session::Running(_) => (theme::col::success(), "en cours"),
                    Session::Stopping(_) => (theme::col::warning(), "arrêt…"),
                };
                theme::pill(ui, color, text);
            });
        });
        ui.label(theme::hint(
            "Ce que disent ton interlocuteur (le son d'une application) et toi (ton micro), \
             écrit au fil de la conversation.",
        ));
        ui.add_space(2.0);

        // Pendant la session, les réglages (figés) laissent la place à
        // l'historique.
        if !self.subtitles.busy() {
            theme::section(ui, "Sources");
            self.subtitle_sources(ui);
            theme::section(ui, "Moteur");
            self.subtitle_engine(ui);
            ui.add_space(4.0);
        }
        self.subtitle_start_stop(ui, ctx);
        if let Some(e) = &self.subtitles.error {
            theme::callout(ui, theme::col::error(), e);
        }
        if matches!(self.subtitles.session, Session::Running(_)) {
            theme::section(ui, "En direct");
            self.subtitle_live(ui);
            overlay_checkbox(ui, &mut self.cfg.subtitles.overlay);
            if let Some(m) = &self.subtitles.overlay {
                ui.label(theme::hint(m).color(theme::col::warning()));
            }
        } else {
            // Session arrêtée (par l'utilisateur, ou toutes les voies en
            // échec) : pourquoi une voie s'est arrêtée.
            let s = &self.subtitles;
            for (voice, _) in &s.voices {
                if let Some(e) = &s.states[slot(*voice)].failed {
                    theme::callout(ui, theme::col::error(), &format!("{} : {e}", voice.label()));
                }
            }
        }
        let ready = matches!(self.subtitles.session, Session::Idle | Session::Running(_));
        let clicked = self.recap_panel(ui, ready);
        theme::section(ui, "Historique");
        self.speaker_names(ui);
        self.subtitle_history(ui, clicked);
    }

    pub(super) fn subtitle_sources(&mut self, ui: &mut egui::Ui) {
        let mut apps: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.is_foreign_app_stream())
            .map(|n| n.app.clone())
            .collect();
        apps.sort();
        apps.dedup();
        let (mics, default_label) = self.mic_choices();
        let engines = self.cfg.subtitles.engine.local();
        let gemini = self.cfg.subtitles.engine == SubtitleEngine::Gemini;
        let s = &mut self.cfg.subtitles;
        egui::Grid::new("sous_titres_sources")
            .num_columns(2)
            .spacing([16.0, 10.0])
            .show(ui, |ui| {
                ui.label(theme::sub("Interlocuteur"));
                let current = s.app.clone();
                egui::ComboBox::from_id_salt("sous_titres_appli")
                    .width(theme::field_width(ui))
                    .selected_text(current.clone().unwrap_or_else(|| "aucune".to_owned()))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut s.app, None, "aucune");
                        if apps.is_empty() {
                            ui.label("aucune appli ne joue de son");
                        }
                        if let Some(app) = &current
                            && !apps.contains(app)
                        {
                            ui.label(format!("{app} (silencieuse)"));
                        }
                        for app in &apps {
                            ui.selectable_value(&mut s.app, Some(app.clone()), app);
                        }
                    });
                ui.end_row();
                ui.label(theme::sub("Sa langue"));
                ui.add_enabled_ui(s.app.is_some(), |ui| {
                    speech_lang_combo(ui, "sous_titres_langue_appli", &mut s.app_language, engines);
                });
                ui.end_row();
                ui.label(theme::sub("Traduire en"));
                // Gemini, ou Hy-MT3 sur cette machine avec un moteur local.
                ui.add_enabled_ui(s.app.is_some(), |ui| {
                    translation_combo(ui, &mut s.translate, &mut s.translate_language);
                });
                ui.end_row();
                ui.label("");
                ui.add_enabled_ui(s.app.is_some(), |ui| {
                    ui.vertical(|ui| {
                        ui.checkbox(&mut s.speakers, "Plusieurs interlocuteurs")
                            .on_hover_text(
                                "Visio à plusieurs : les voix sont distinguées (« Interlocuteur 1 », \
                                 « Interlocuteur 2 »…), sur ton ordinateur. Une voix apparaît après 5 s de parole.",
                            );
                        // Limite mesurée (spike S-j) : une phrase = une voix ; avec la
                        // traduction, 21 phrases sur 29 mêlaient deux voix (D4d).
                        if s.speakers && s.app.is_some() {
                            ui.set_max_width(theme::field_width(ui));
                            speaker_engine(ui, &mut s.speaker_engine, &mut s.speakers_gpu);
                            let precise = s.speaker_engine == SpeakerEngine::Precise;
                            let note = if s.translate && gemini {
                                theme::hint(
                                    "Avec la traduction, les répliques de plusieurs personnes \
                                     sont souvent réunies en une phrase, sous un seul nom.",
                                )
                                .color(theme::col::warning())
                            } else if precise && !gemini {
                                theme::hint(
                                    "Le texte est coupé là où la voix change, ≈ 1 s plus tard. \
                                     8 voix au plus.",
                                )
                            } else if precise {
                                theme::hint(
                                    "Une phrase garde une seule voix : le texte n'est coupé aux \
                                     changements de voix qu'avec les moteurs locaux.",
                                )
                            } else {
                                theme::hint(
                                    "Juste quand chacun parle à son tour. Une réponse brève sans \
                                     pause, ou dite pendant qu'un autre parle, va souvent à la \
                                     mauvaise personne.",
                                )
                            };
                            ui.add(egui::Label::new(note).wrap());
                        }
                    });
                });
                ui.end_row();

                ui.checkbox(&mut s.mic_enabled, theme::sub("Moi"))
                    .on_hover_text("sous-titrer aussi ce que je dis au micro");
                ui.add_enabled_ui(s.mic_enabled, |ui| {
                    let selected = s
                        .mic
                        .as_ref()
                        .and_then(|m| mics.iter().find(|(n, _)| n == m))
                        .map_or(default_label.clone(), |(_, desc)| desc.clone());
                    egui::ComboBox::from_id_salt("sous_titres_micro")
                        .width(theme::field_width(ui))
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut s.mic, None, default_label.clone());
                            for (name, desc) in &mics {
                                ui.selectable_value(&mut s.mic, Some(name.clone()), desc);
                            }
                        });
                });
                ui.end_row();
                ui.label(theme::sub("Ma langue"));
                ui.add_enabled_ui(s.mic_enabled, |ui| {
                    speech_lang_combo(ui, "sous_titres_langue_micro", &mut s.mic_language, engines);
                });
                ui.end_row();
            });
        let s = &self.cfg.subtitles;
        if s.app.is_some() && s.translate {
            if gemini {
                // Mesuré le 2026-12-18 (Gemini 4, vidéo anglaise de 5 min) :
                // phrase complète 3,2 s après la fin de la parole.
                let relay = if s.fallback {
                    " Si Gemini échoue, le relais local traduit sur ton ordinateur (Hy-MT3) \
                     s'il est installé, sinon il écrit sans traduire."
                } else {
                    ""
                };
                ui.label(theme::hint(format!(
                    "Traduction ≈ 3 s après la fin de chaque phrase.{relay}"
                )));
            } else if voxbridge_core::local_translation::target_name(&s.translate_language)
                .is_none()
            {
                ui.label(
                    theme::hint(
                        "Hy-MT3 ne connaît pas cette langue : choisir Gemini (ci-dessous) ou \
                         une autre langue.",
                    )
                    .color(theme::col::warning()),
                );
            } else if s.app_language.primary() == s.translate_language.primary() {
                // Rien à traduire : la voie parle déjà la langue d'arrivée.
            } else if s.engine == SubtitleEngine::Cohere {
                // Mesuré le 2026-12-18 (vidéo anglaise de 5 min, RTX 3050 Ti) :
                // médiane 5,2 s, 21 s au pire, 15 réécritures par minute contre
                // 4 avec Nemotron (1,9 s) ; mémoire 2 242 Mio contre 1 085.
                // Le texte ne donne que des comparaisons : les durées dépendent
                // de l'ordinateur.
                ui.label(
                    theme::hint(
                        "Avec Cohere, la traduction est plus juste mais plus lente : la phrase \
                         complète arrive plus de deux fois plus tard qu'avec Nemotron, avec \
                         des retards plus longs par moments, et le texte change plus souvent \
                         pendant la parole. Cohere demande aussi deux fois plus de mémoire. \
                         Nemotron est plus rapide, plus stable et plus léger.",
                    )
                    .color(theme::col::warning()),
                );
            } else {
                ui.label(theme::hint(
                    // Mesuré (RTX 3050 Ti) : ≈ 1 s après la parole, phrase complète
                    // 1,9 s après sa fin ; durées propres à l'ordinateur.
                    "Traduit sur ton ordinateur par Hy-MT3 (carte NVIDIA nécessaire) : le texte \
                     traduit s'écrit pendant la parole et se complète au fil de la phrase ; la \
                     phrase complète arrive peu après sa fin. Essayé de l'anglais vers le \
                     français seulement.",
                ));
            }
        }
        if s.app.is_none() && !s.mic_enabled {
            ui.label(theme::hint(
                "Choisir une application, le micro, ou les deux.",
            ));
        }
        if s.app.is_some() && s.mic_enabled {
            ui.label(
                theme::hint(
                    "Casque nécessaire avec le micro : sinon il entend aussi l'interlocuteur, \
                     dont les phrases s'écrivent en double sous « Moi ».",
                )
                .color(theme::col::warning()),
            );
        }
        let relay: &[LocalAsr] = if gemini && s.fallback {
            &[LocalAsr::Cohere, LocalAsr::Nemotron]
        } else {
            &[]
        };
        let mut spoken = Vec::new();
        if s.app.is_some() {
            spoken.push(&s.app_language);
        }
        if s.mic_enabled && !spoken.contains(&&s.mic_language) {
            spoken.push(&s.mic_language);
        }
        for lang in spoken {
            speech_lang_note(ui, lang, engines, relay);
        }
        ui.label(theme::hint(
            "Le son de l'application est lu sans changer sa sortie. On peut sous-titrer \
             pendant une traduction ou une dictée.",
        ));
        overlay_checkbox(ui, &mut self.cfg.subtitles.overlay);
    }

    pub(super) fn subtitle_engine(&mut self, ui: &mut egui::Ui) {
        theme::segmented(
            ui,
            &mut self.cfg.subtitles.engine,
            &[
                (
                    SubtitleEngine::Gemini,
                    "Gemini · cloud",
                    Some("Le plus juste aux essais ; l'audio est envoyé à Google."),
                ),
                (
                    SubtitleEngine::Nemotron,
                    "Nemotron · local",
                    Some("Rapide et léger, un peu moins juste ; le son n'est pas envoyé."),
                ),
                // 2,2 Go : mémoire du processus mesurée le 2026-12-18 (2 242 Mio,
                // contre 1 085 avec Nemotron).
                (
                    SubtitleEngine::Cohere,
                    "Cohere · local",
                    Some(
                        "Le petit Cohere en direct, réécrit par le grand à la fin de chaque \
                         phrase. Plus juste que Nemotron et premier texte plus tôt, mais il \
                         change davantage pendant la parole et la phrase définitive arrive \
                         plus tard. Plus gourmand : 2,2 Go de mémoire, deux fois Nemotron.",
                    ),
                ),
            ],
        );
        let engine = self.cfg.subtitles.engine;
        let translating = self.cfg.subtitles.translate && self.cfg.subtitles.app.is_some();
        match engine {
            SubtitleEngine::Gemini => {
                ui.label(theme::hint(if translating {
                    // Page des tarifs (2026-10-19) : niveau gratuit ; tarif payant
                    // 0,0053 $/min en entrée et 0,0315 $/min de son en sortie.
                    "Niveau gratuit de Google : gratuit. Au tarif payant, la traduction coûte \
                     ≈ 2,2 $ de l'heure (l'audio qu'elle renvoie est facturé, même jeté)."
                } else {
                    "Gratuit et sans limite de requêtes ; chaque phrase s'écrit ≈ 1 s après \
                     sa fin."
                }));
                egui::Grid::new("sous_titres_gemini")
                    .num_columns(2)
                    .spacing([16.0, 10.0])
                    .show(ui, |ui| {
                        ui.label(theme::sub("Modèle"));
                        model_combo(
                            ui,
                            "sous_titres_modele",
                            Family::Transcribe,
                            &mut self.cfg.gemini.transcribe_model,
                            &self.models,
                            None,
                        );
                        ui.end_row();
                        if translating {
                            ui.label(theme::sub("Traduction"));
                            model_combo(
                                ui,
                                "sous_titres_modele_traduction",
                                Family::Translate,
                                &mut self.cfg.gemini.subtitles_model,
                                &self.models,
                                None,
                            );
                            ui.end_row();
                        }
                    });
                let mut notes = vec![
                    self.models
                        .missing_note(Family::Transcribe, &self.cfg.gemini.transcribe_model),
                ];
                if translating {
                    notes.push(
                        self.models
                            .missing_note(Family::Translate, &self.cfg.gemini.subtitles_model),
                    );
                }
                for note in notes.into_iter().flatten() {
                    ui.label(theme::hint(note).color(theme::col::warning()));
                }
                ui.checkbox(
                    &mut self.cfg.subtitles.fallback,
                    "Si Gemini échoue, le moteur local prend le relais",
                )
                .on_hover_text(
                    "Cohere (presque aussi juste que Gemini) si ses deux modèles sont installés \
                     et qu'il connaît la langue ; sinon Nemotron, moins juste.",
                );
                if self.key.is_none() {
                    theme::callout(
                        ui,
                        theme::col::warning(),
                        if self.cfg.subtitles.fallback {
                            "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut \
                             (sinon, sous-titres avec le relais local)"
                        } else {
                            "clé Gemini absente : l'ajouter avec le bouton de la clé, en haut, \
                             cocher le relais local ou choisir un moteur local"
                        },
                    );
                }
            }
            SubtitleEngine::Nemotron | SubtitleEngine::Cohere => {
                ui.label(theme::hint(
                    "Sur ton ordinateur : le son n'est pas envoyé. Le texte s'écrit pendant que \
                     la personne parle.",
                ));
            }
        }
        let fallback = engine == SubtitleEngine::Gemini && self.cfg.subtitles.fallback;
        let mut models = vec![AsrModel::Silero];
        if engine == SubtitleEngine::Cohere || fallback {
            models.extend([AsrModel::CohereNano, AsrModel::Cohere]);
        }
        if engine == SubtitleEngine::Nemotron || fallback {
            models.push(AsrModel::Nemotron);
        }
        let speakers = self.cfg.subtitles.speakers && self.cfg.subtitles.app.is_some();
        if speakers {
            models.push(speaker_model(self.cfg.subtitles.speaker_engine));
        }
        let local_translation = engine != SubtitleEngine::Gemini && translating;
        egui::Grid::new("sous_titres_modeles")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                if local_translation {
                    ui.label(theme::sub("Hy-MT3 (traduction)"));
                    self.local_model_row(ui, LocalModel::HyMt3);
                    ui.end_row();
                    ui.label(theme::sub("llama.cpp (serveur)"));
                    self.local_model_row(ui, LocalModel::LlamaCpp);
                    ui.end_row();
                }
                for m in models {
                    ui.label(theme::sub(match m {
                        AsrModel::Silero => "Silero (découpage)",
                        AsrModel::Nemotron if fallback => "Nemotron (relais, autres langues)",
                        AsrModel::Nemotron => "Nemotron",
                        AsrModel::Cohere if fallback => "Cohere (relais)",
                        AsrModel::Cohere => "Cohere",
                        AsrModel::CohereNano if fallback => "Cohere Nano (relais, direct)",
                        AsrModel::CohereNano => "Cohere Nano (direct)",
                        AsrModel::Speakers => "TitaNet (voix)",
                        AsrModel::Diarizer => "Nemotron 3 Diarization (voix)",
                    }));
                    self.local_model_row(ui, LocalModel::Asr(m));
                    ui.end_row();
                }
            });
        if speakers
            && speaker_model(self.cfg.subtitles.speaker_engine)
                .local_dir()
                .is_none()
        {
            ui.label(
                theme::hint("Sans le modèle des voix, les interlocuteurs ne sont pas distingués.")
                    .color(theme::col::warning()),
            );
        }
        if engine == SubtitleEngine::Gemini && AsrModel::Silero.local_dir().is_none() {
            // Avec la traduction, Gemini ne découpe pas en tours (Silero ne sert
            // qu'à finir les phrases) ; le relais local exige Silero.
            let note = match (translating, self.cfg.subtitles.fallback) {
                (false, true) => Some(
                    "Sans Silero, Gemini découpe lui-même la parole et peut ne rien écrire \
                     quand on parle longtemps sans pause ; le relais local ne marche pas sans \
                     lui.",
                ),
                (false, false) => Some(
                    "Sans Silero, Gemini découpe lui-même la parole et peut ne rien écrire \
                     quand on parle longtemps sans pause.",
                ),
                (true, true) => Some("Sans Silero, le relais local ne marche pas."),
                (true, false) => None,
            };
            if let Some(note) = note {
                ui.label(theme::hint(note).color(theme::col::warning()));
            }
        }
    }

    fn subtitle_start_stop(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let s = &self.cfg.subtitles;
        let has_source = s.app.is_some() || s.mic_enabled;
        let (start, stop) = ui
            .horizontal(|ui| match &self.subtitles.session {
                Session::Idle => {
                    let start = theme::primary_button(ui, has_source, "Démarrer")
                        .on_disabled_hover_text("choisir une application ou le micro");
                    (start.clicked(), false)
                }
                Session::Starting(_) => {
                    theme::primary_button(ui, false, "Démarrage…");
                    (false, false)
                }
                Session::Running(_) => {
                    let stop = theme::danger_button(ui, true, "Arrêter").clicked();
                    ui.label(theme::hint("réglages modifiables après l'arrêt"));
                    (false, stop)
                }
                Session::Stopping(_) => {
                    theme::danger_button(ui, false, "Arrêt…");
                    (false, false)
                }
            })
            .inner;
        if start {
            self.start_subtitles(ctx);
        }
        if stop {
            self.subtitles.stop();
        }
    }

    fn subtitle_live(&mut self, ui: &mut egui::Ui) {
        let s = &self.subtitles;
        let Session::Running(session) = &s.session else {
            return;
        };
        // Une ligne par voie, niveaux alignés ; indications sous le niveau.
        egui::Grid::new("sous_titres_direct")
            .num_columns(3)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                for (voice, source) in &s.voices {
                    let state = &s.states[slot(*voice)];
                    let what = match source {
                        Source::App(app) if self.cfg.subtitles.speakers => {
                            let n = s
                                .transcript
                                .as_ref()
                                .map_or(0, |t| lock_transcript(t).speakers(Voice::Them));
                            let voices = match n {
                                0 => "aucune voix reconnue pour l'instant".to_owned(),
                                1 => "1 voix reconnue".to_owned(),
                                n => format!("{n} voix reconnues"),
                            };
                            format!("« {app} » · {voices}")
                        }
                        Source::App(app) => format!("« {app} »"),
                        Source::Mic(Some(mic)) => self
                            .nodes
                            .iter()
                            .find(|n| &n.name == mic)
                            .map_or_else(|| mic.clone(), |n| n.description.clone()),
                        Source::Mic(None) => "micro par défaut".to_owned(),
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(voice.label())
                                .font(theme::semibold(13.5))
                                .color(voice_color(*voice, theme::pal())),
                        );
                        ui.label(theme::sub(what));
                    });
                    let (color, text) = match (&state.failed, state.engine) {
                        (Some(_), _) => (theme::col::error(), "arrêtée"),
                        (None, Some(engine)) => (theme::col::success(), engine),
                        (None, None) => (theme::col::warning(), "chargement…"),
                    };
                    theme::pill(ui, color, text);
                    let peak = session.level(*voice);
                    let db = if peak > 0.0 {
                        20.0 * peak.log10()
                    } else {
                        -200.0
                    };
                    theme::meter(ui, "son", db);
                    ui.end_row();
                    let mut hints: Vec<RichText> = Vec::new();
                    if let Some(e) = &state.failed {
                        hints.push(theme::hint(e).color(theme::col::error()));
                    } else if *voice == Voice::Them && session.app_streams() == Some(0) {
                        hints.push(
                            theme::hint(
                                "aucun son de cette application pour l'instant (lecture \
                                 arrêtée, ou application fermée)",
                            )
                            .color(theme::col::warning()),
                        );
                    } else if state.heard.is_none_or(|t| t.elapsed() >= SOUND_HOLD) {
                        hints.push(theme::hint("silence"));
                    }
                    if let Some(notice) = &state.notice {
                        hints.push(theme::hint(notice));
                    }
                    for hint in hints {
                        ui.label("");
                        ui.label("");
                        ui.add(egui::Label::new(hint).wrap());
                        ui.end_row();
                    }
                }
            });
    }

    /// Un champ par voix reconnue, pour lui donner un nom : il remplace
    /// « Interlocuteur 1 » partout, phrases déjà écrites comprises.
    fn speaker_names(&mut self, ui: &mut egui::Ui) {
        let Some(t) = &self.subtitles.transcript else {
            return;
        };
        let mut names: Vec<String> = {
            let t = lock_transcript(t);
            (1..=t.speakers(Voice::Them))
                .map(|n| t.speaker_name(Voice::Them, n).to_owned())
                .collect()
        };
        if names.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::sub("Noms")).on_hover_text(
                "Le nom remplace « Interlocuteur 1 » partout : ici, en bas de l'écran, dans \
                 l'enregistrement et sur les fiches de l'assistant. Il n'est jamais envoyé \
                 en ligne. Donner le même nom à deux voix les \
                 réunit. Les noms valent pour cette conversation.",
            );
            for (i, name) in names.iter_mut().enumerate() {
                // Couleur de la voix dans l'historique, nom donné ou non.
                let colors = speaker_colors(theme::pal());
                let color = colors[i % colors.len()];
                // egui dessine l'indication dans cette couleur, quoi qu'elle demande.
                let visuals = ui.visuals_mut();
                visuals.weak_text_color = Some(color);
                // Cadre du champ : survolé, cliqué, puis pendant la saisie.
                visuals.widgets.hovered.bg_stroke.color = color;
                visuals.widgets.active.bg_stroke.color = color;
                visuals.selection.stroke.color = color;
                visuals.selection.bg_fill = theme::tint(color, 0.22);
                let field = egui::TextEdit::singleline(name)
                    .id_salt(("sous_titres_nom", i))
                    .hint_text(format!("Interlocuteur {}", i + 1))
                    .char_limit(40)
                    .desired_width(130.0)
                    .text_color(color);
                if ui.add(field).changed() {
                    lock_transcript(t).name_speaker(Voice::Them, i + 1, name);
                }
            }
        });
    }

    /// `clicked` : passage cité à montrer, choisi à l'instant.
    fn subtitle_history(&mut self, ui: &mut egui::Ui, clicked: Option<recap::Line>) {
        if clicked.is_some() {
            self.subtitles.cited = clicked;
        }
        let mut back = false;
        if self.subtitles.cited.is_some() {
            ui.horizontal(|ui| {
                ui.label(theme::hint("Passage cité."));
                back = ui.small_button("Revenir aux dernières phrases").clicked();
            });
            if back {
                self.subtitles.cited = None;
            }
        }
        let cited = self.subtitles.cited;
        let running = matches!(self.subtitles.session, Session::Running(_));
        let view = self.cfg.subtitles.translated_view;
        // Copie des dernières phrases avec le nom de leur voix (il change
        // quand une voix est confirmée), verrou relâché avant l'affichage.
        let (lines, partials, before, total, translated) = match &self.subtitles.transcript {
            Some(t) => {
                let t = lock_transcript(t);
                let translated = Voice::ALL.iter().any(|v| t.translated(*v));
                let all = t.phrases();
                let at = cited.and_then(|c| c.find(&all));
                let last = all.len().saturating_sub(SHOWN);
                let from = at.map_or(last, |i| last.min(i.saturating_sub(ABOVE_CITED)));
                let to = all.len().min(from + SHOWN);
                let lines: Vec<Line> = all[from..to]
                    .iter()
                    .enumerate()
                    .map(|(i, e)| Line {
                        cited: at == Some(from + i),
                        entry: e.clone(),
                        label: t.label(e),
                        color: speaker_color(&t, e.voice, t.speaker(e), theme::pal()),
                    })
                    .collect();
                let partials: Vec<(String, Color32, String, Option<String>)> = Voice::ALL
                    .iter()
                    .filter(|_| running && to == all.len())
                    .filter_map(|v| {
                        let original = t.original_partial(*v);
                        let (text, below) =
                            partial_texts(t.partial(*v), original, view, t.translated(*v))?;
                        let color = speaker_color(&t, *v, t.partial_speaker(*v), theme::pal());
                        Some((t.partial_label(*v), color, text, below))
                    })
                    .collect();
                let total = all.len();
                (lines, partials, from, total, translated)
            }
            None => (Vec::new(), Vec::new(), 0, 0, false),
        };
        if translated {
            ui.horizontal(|ui| {
                ui.label(theme::sub("Phrases traduites")).on_hover_text(
                    "Texte montré ici pour les phrases traduites : celui d'origine, la \
                     traduction, ou les deux l'un sous l'autre. S'il parle déjà la langue \
                     d'arrivée, sa phrase n'est écrite qu'une fois.",
                );
                theme::segmented(
                    ui,
                    &mut self.cfg.subtitles.translated_view,
                    &[
                        (TranslatedView::Original, "Original", None),
                        (TranslatedView::Translated, "Traduit", None),
                        (TranslatedView::Both, "Les deux", None),
                    ],
                );
            });
        }
        // Dernières phrases toujours visibles sans faire défiler la fenêtre :
        // l'historique s'arrête au bas de la partie visible.
        let top = ui.cursor().top();
        let room = ui.clip_rect().bottom() - ui.cursor().top() - BELOW_HISTORY;
        theme::sunken(ui, Margin::same(10), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("sous_titres_historique")
                .max_height(room.max(HISTORY_MIN_HEIGHT))
                // Dans la page qui défile, la place offerte s'arrête au bas
                // de la fenêtre : sans ce plancher, l'historique tombe à 64 px.
                .min_scrolled_height(HISTORY_MIN_HEIGHT)
                .stick_to_bottom(cited.is_none())
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if before > 0 {
                        ui.label(theme::hint(format!(
                            "{before} phrases plus anciennes : dans l'enregistrement"
                        )));
                    }
                    if lines.is_empty() && partials.is_empty() {
                        ui.label(theme::hint("(les phrases s'écrivent ici)"));
                    }
                    for line in &lines {
                        let shown = entry_line(ui, line, view);
                        if let Some(shown) = shown
                            && line.cited
                            && clicked.is_some()
                        {
                            shown.scroll_to_me(Some(egui::Align::Center));
                        }
                    }
                    let after = total - before - lines.len();
                    if after > 0 {
                        ui.label(theme::hint(format!("{after} phrases plus récentes")));
                    }
                    for (label, color, text, below) in &partials {
                        partial_line(ui, label, *color, text, below.as_deref());
                    }
                    if back {
                        ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                    }
                });
        });
        if clicked.is_some() {
            // La page aussi se déplace : l'historique peut être plus bas.
            let mut shown = ui.min_rect();
            shown.min.y = top;
            ui.scroll_to_rect(shown, None);
        }
        let s = &mut self.subtitles;
        // Pendant l'ouverture ou l'arrêt, la transcription n'est pas complète.
        let can_save = total > 0 && matches!(s.session, Session::Idle | Session::Running(_));
        let mut wanted = None;
        ui.horizontal(|ui| {
            for (ext, label) in [
                ("srt", "Enregistrer en .srt"),
                ("txt", "Enregistrer en .txt"),
            ] {
                let help = if ext == "srt" {
                    "sous-titres horodatés (lecteurs vidéo), dans Documents (sinon le dossier \
                     personnel)"
                } else {
                    "texte brut, une ligne par phrase, dans Documents (sinon le dossier \
                     personnel)"
                };
                if ui
                    .add_enabled(can_save, egui::Button::new(label))
                    .on_hover_text(help)
                    .clicked()
                {
                    wanted = Some(ext);
                }
            }
            if translated {
                theme::segmented(
                    ui,
                    &mut self.cfg.subtitles.export_translated,
                    &[
                        (
                            false,
                            "Original",
                            Some("Phrases traduites enregistrées dans leur texte d'origine."),
                        ),
                        (
                            true,
                            "Traduit",
                            Some("Phrases traduites enregistrées dans leur traduction."),
                        ),
                    ],
                );
            }
            match total {
                0 => {}
                1 => {
                    ui.label(theme::hint("1 phrase"));
                }
                n => {
                    ui.label(theme::hint(format!("{n} phrases")));
                }
            }
        });
        let wording = if self.cfg.subtitles.export_translated {
            Wording::Translated
        } else {
            Wording::Original
        };
        let s = &mut self.subtitles;
        if let (Some(ext), Some(t)) = (wanted, &s.transcript) {
            s.saved = Some(save(
                &lock_transcript(t),
                &file_stem(s.started),
                ext,
                wording,
            ));
        }
        match &s.saved {
            Some(Ok(path)) => {
                ui.label(theme::hint(format!("enregistré : {}", path.display())));
            }
            Some(Err(e)) => theme::callout(ui, theme::col::error(), e),
            None => {}
        }
        if !running && total > 0 {
            ui.label(theme::hint(
                "Sous-titres gardés en mémoire jusqu'au prochain démarrage ; rien n'est écrit \
                 sur le disque sans « Enregistrer ».",
            ));
        }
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
    fn session_clock_is_hours_minutes_seconds() {
        assert_eq!(clock(83.7), "00:01:23");
        assert_eq!(clock(3725.0), "01:02:05");
        assert_eq!(clock(-1.0), "00:00:00");
    }
}
