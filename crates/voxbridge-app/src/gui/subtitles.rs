//! La session des sous-titres de la Conversation, côté fenêtre : ce que
//! disent l'interlocuteur (son d'une application) et moi (micro), écrit au fil
//! de la conversation. Elle tourne dans ses propres fils (la fenêtre peut être
//! cachée) ; ici, son démarrage, son arrêt, son état et son historique. Les
//! lignes restent dans la séance jusqu'à « Nouvelle séance » ; les
//! enregistrer : [`super::keep`]. La page : [`super::conversation_page`].

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Instant;

use eframe::egui::{self, Color32};
use voxbridge_core::config::TranslatedView;
use voxbridge_core::recap;
use voxbridge_core::transcript::{Entry, Partial, Track, Transcript, Voice, same_words};
use voxbridge_core::usages::Online;

use super::VoxApp;
use super::footer::CONVERSATION_USAGES;
use super::recap::RecapUi;
use crate::i18n::stopped_unexpectedly;
use crate::seance::{Seance, lock_transcript};
use crate::subtitles::colors::speaker_color;
use crate::subtitles::{
    SOUND_HOLD, SOUND_PEAK, Source, SubtitleEvent, SubtitleSettings, Subtitles,
};
use crate::theme;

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
    /// Pourquoi un modèle de cet ordinateur a pris la suite.
    relay: Option<String>,
    notice: Option<String>,
    /// Dit par le moteur pendant l'arrêt.
    late: Vec<String>,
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
    /// Ce que la session envoie, tel qu'à son départ.
    online: Online,
    states: [VoiceState; 2],
    error: Option<String>,
    /// Superposition impossible ou arrêtée.
    overlay: Option<String>,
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
            online: Online::default(),
            states: Default::default(),
            error: None,
            overlay: None,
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
                    relay: state.relay.clone(),
                    notice: state.notice.clone(),
                    late: state.late.clone(),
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

    /// Oublie la séance d'avant, rien ne tournant : résumé, passage cité, et
    /// ce qu'elle disait d'une voie, d'un démarrage ou de la superposition.
    fn new_seance(&mut self) {
        self.recap = RecapUi::default();
        self.cited = None;
        self.voices = Vec::new();
        self.states = Default::default();
        self.error = None;
        self.overlay = None;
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

    /// Sons que la session écoute, ou va écouter (modèle en chargement
    /// compris) ; aucun quand elle est arrêtée.
    pub(super) fn heard(&self) -> Vec<Source> {
        if !self.busy() {
            return Vec::new();
        }
        self.voices
            .iter()
            .filter(|(voice, _)| self.states[slot(*voice)].failed.is_none())
            .map(|(_, source)| source.clone())
            .collect()
    }

    /// Session ouverte, en cours d'ouverture ou d'arrêt.
    pub(super) fn busy(&self) -> bool {
        !matches!(self.session, Session::Idle)
    }

    /// Où part ce qu'écoute la session en marche.
    pub(super) fn online(&self) -> Option<&Online> {
        self.busy().then_some(&self.online)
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
            SubtitleEvent::Relay { voice, message } => {
                self.states[slot(voice)].relay = Some(message);
            }
            SubtitleEvent::Notice { voice, message } => {
                self.states[slot(voice)].notice = Some(message);
            }
            SubtitleEvent::Late { voice, message } => {
                let late = &mut self.states[slot(voice)].late;
                if !late.contains(&message) {
                    late.push(message);
                }
            }
            SubtitleEvent::Failed { voice, message } => {
                self.states[slot(voice)].failed = Some(message);
            }
            SubtitleEvent::Overlay(message) => self.overlay = Some(message),
        }
    }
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
    let phrases = t.phrases();
    let all: Vec<&Entry> = phrases
        .iter()
        .filter(|e| tracks.contains(&e.track))
        .collect();
    // Un original peut couvrir plusieurs traductions : c'est sous la première
    // qu'il se lit.
    let shown = |i: usize| {
        let same = |k: &usize| all[*k].track == all[i].track && all[*k].reading(view).is_some();
        (0..=i).rev().find(same).unwrap_or(i)
    };
    let at = cited.and_then(|c| c.find(&all)).map(shown);
    let last = all.len().saturating_sub(SHOWN);
    let from = at.map_or(last, |i| last.min(i.saturating_sub(ABOVE_CITED)));
    let to = all.len().min(from + SHOWN);
    let lines = all[from..to]
        .iter()
        .enumerate()
        .map(|(i, e)| Line {
            cited: at == Some(from + i),
            entry: (*e).clone(),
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
    /// Pourquoi un modèle de cet ordinateur a pris la suite.
    pub(super) relay: Option<String>,
    pub(super) notice: Option<String>,
    /// Dit par le moteur pendant l'arrêt : la dernière phrase peut manquer.
    pub(super) late: Vec<String>,
    /// Rien entendu depuis un moment.
    pub(super) silent: bool,
    /// Voix reconnues (interlocuteurs distingués).
    pub(super) speakers: usize,
    /// Crête en dBFS (session en cours).
    pub(super) db: Option<f32>,
    /// Plus aucun flux de l'appli.
    pub(super) no_stream: bool,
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
        // Laissée telle quelle : une ligne suffit, comme une phrase finie.
        (TranslatedView::Both, Some(o), translated) => {
            let translated = translated.filter(|t| !same_words(t, &o));
            Some((o, translated))
        }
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
                // Le fil d'ouverture est mort sans rien dire.
                Err(mpsc::TryRecvError::Disconnected) => {
                    s.error = Some(stopped_unexpectedly().to_owned());
                    s.session = Session::Idle;
                }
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
        self.refresh_nodes_now();
        let mut settings = SubtitleSettings::from_config(&self.cfg);
        for (_, source, _) in &mut settings.voices {
            *source = source.clone().named(self.default_source.as_deref());
        }
        // La séance continue : lignes, résumé et passage cité restent.
        let seance = self.seance.access();
        let key = self.gemini_value();
        let online = self.online(CONVERSATION_USAGES);
        let s = &mut self.subtitles;
        s.online = online;
        s.voices = settings
            .voices
            .iter()
            .map(|(voice, source, _)| (*voice, source.clone()))
            .collect();
        s.states = Default::default();
        s.error = None;
        s.overlay = None;
        let (events, rx) = mpsc::channel();
        let (done, started) = mpsc::channel();
        let pw = self.pw.clone();
        let ctx = ctx.clone();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || super::wake(&ctx));
        std::thread::spawn(move || {
            let session = Subtitles::start(pw, settings, seance, key, events, notify.clone());
            let _ = done.send(session);
            notify();
        });
        s.events = Some(rx);
        s.session = Session::Starting(started);
    }

    /// Nouvelle séance (rien n'y écrit) : lignes, résumé, réponses de
    /// l'assistant et horloge repartent de zéro.
    pub(super) fn new_seance(&mut self) {
        debug_assert!(!self.seance_written(), "séance en cours d'écriture");
        // Avant d'effacer : après, il n'y a plus rien à comparer.
        let saved = !self.seance_unsaved();
        self.end_recording_of_seance();
        self.seance = Seance::default();
        self.analysis.forget_outcome();
        self.subtitles.new_seance();
        self.assistant.new_seance();
        self.keep.new_seance(saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La raison du relais reste à l'écran quand le chargement de la
    /// traduction s'annonce, et la voie nomme le moteur qui écoute.
    #[test]
    fn a_relay_keeps_its_reason_and_its_name_on_screen() {
        let voice = Voice::Them;
        let mut s = SubtitlesUi::default();
        for event in [
            SubtitleEvent::Ready {
                voice,
                engine: "Gemini",
            },
            SubtitleEvent::Relay {
                voice,
                message: "clé refusée".into(),
            },
            SubtitleEvent::Ready {
                voice,
                engine: "Cohere",
            },
            SubtitleEvent::Notice {
                voice,
                message: "chargement".into(),
            },
            // Pendant l'arrêt : montré une fois la voie partie de l'écran.
            SubtitleEvent::Late {
                voice,
                message: "connexion perdue".into(),
            },
            SubtitleEvent::Late {
                voice,
                message: "phrase laissée telle quelle".into(),
            },
        ] {
            s.on_event(event);
        }
        let state = &s.states[slot(voice)];
        assert_eq!(state.engine, Some("Cohere"));
        assert_eq!(state.relay.as_deref(), Some("clé refusée"));
        assert_eq!(state.notice.as_deref(), Some("chargement"));
        assert_eq!(
            state.late,
            ["connexion perdue", "phrase laissée telle quelle"]
        );
    }

    /// Une phrase rendue en deux traductions, la seconde citée : dans la vue
    /// de l'original, le passage montré est celui qui le porte.
    #[test]
    fn a_quote_covered_by_the_previous_original_is_shown_there() {
        use voxbridge_core::stt::SttEvent;
        let mut t = Transcript::default();
        let texts = [
            ("I wanted to sum up.", "Je voulais faire le point."),
            ("So here we go.", ""),
        ];
        for (id, (text, original)) in (0..).zip(texts) {
            let said = SttEvent::Final {
                id,
                text: text.into(),
                start: Some(id as f64),
                end: Some(id as f64 + 1.0),
                provisional: false,
            };
            let text = original.into();
            t.apply(Voice::Them, &said, 5.0);
            t.apply(Voice::Them, &SttEvent::Original { id, text }, 5.0);
        }
        let quote = recap::Line {
            track: Voice::Them.into(),
            id: 1,
            at: 1.0,
        };
        let cited = |view| {
            let h = history_of(&t, &Track::ALL, Some(&quote), view, theme::pal());
            h.lines.iter().position(|line| line.cited)
        };
        assert_eq!(cited(TranslatedView::Original), Some(0));
        assert_eq!(cited(TranslatedView::Both), Some(1));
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

    /// Un échec de la Conversation n'est pas montré au-dessus du texte de la
    /// séance suivante (un fichier analysé).
    #[test]
    fn a_new_seance_forgets_the_errors_of_the_previous_one() {
        let mut s = SubtitlesUi {
            voices: vec![(Voice::Me, Source::Mic(None))],
            error: Some("aucun micro".into()),
            overlay: Some("superposition arrêtée".into()),
            ..SubtitlesUi::default()
        };
        s.on_event(SubtitleEvent::Failed {
            voice: Voice::Me,
            message: "plus de son".into(),
        });
        s.new_seance();
        assert_eq!((s.start_error(), s.overlay.as_deref()), (None, None));
        assert!(s.voice_views(&Seance::default()).is_empty());
        assert!(s.states.iter().all(|state| state.failed.is_none()));
    }
}
