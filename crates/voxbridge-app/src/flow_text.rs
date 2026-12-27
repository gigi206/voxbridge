//! Texte d'un flux traduit (« Traduire ma voix », « Traduire une appli »),
//! écrit dans sa piste de la séance, et en entier dans un texte à lui pour
//! l'écran ([`FlowText::own`]). Deux façons d'arriver :
//! - par fragments (Gemini) : rangés en phrases traduites avec leur texte
//!   d'origine, comme les sous-titres traduits de la Conversation
//!   ([`Pairing`]) ;
//! - numéroté et borné sur l'horloge de la séance (chaîne locale,
//!   `EngineEvent::Segment`) : écrit tel quel, réécritures comprises.
//!
//! Hibiki n'envoie pas de texte. Une voix, un texte : quand la Conversation
//! écoute le même son (le même micro, la même appli), c'est elle qui l'écrit.
//! La chaîne locale partage son écoute : celle-ci dit, phrase par phrase,
//! laquelle des deux pages l'écrit, et le flux ne reçoit que les siennes.
//! Gemini écoute seul : le flux se tait tant que la Conversation écoute
//! ([`Covered`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use voxbridge_core::config::{AppConfig, AppSelector, Side};
use voxbridge_core::engine::{EngineEvent, TranscriptKind};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::transcript::{Track, Voice};

use crate::seance::{Access, SharedTranscript, Writer};
use crate::subtitles::Source;
use crate::subtitles::translated::Pairing;

/// Comment le moteur envoie son texte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// Quelques mots à la fois (Gemini), l'entendu un peu avant sa traduction.
    Fragments,
    /// Chaque phrase numérotée et bornée (chaîne locale).
    Sentences,
}

/// Piste d'un sens de traduction : ma voix traduite, ou celle de l'appli.
pub fn track(side: Side) -> Track {
    Track::Flow(match side {
        Side::Outgoing => Voice::Me,
        Side::Incoming => Voice::Them,
    })
}

/// Son écouté par le sens `side` : le micro choisi (aucun : celui par
/// défaut), ou l'appli ; `None` sans appli choisie.
pub fn heard(cfg: &AppConfig, side: Side) -> Option<Source> {
    match side {
        Side::Outgoing => Some(Source::Mic(cfg.mic_of(&cfg.outgoing.mic))),
        Side::Incoming => cfg
            .incoming
            .app
            .as_ref()
            .map(|AppSelector::Name(name)| Source::App(name.clone())),
    }
}

/// La Conversation (ses voies en cours) écoute-t-elle le son du flux ? Même
/// clé ([`Source::key`], `default_mic` : le micro par défaut).
pub fn covered(conversation: &[(Voice, Source)], flow: &Source, default_mic: Option<&str>) -> bool {
    let Some(heard) = flow.key(default_mic) else {
        return false;
    };
    conversation
        .iter()
        .any(|(_, source)| source.key(default_mic).as_ref() == Some(&heard))
}

/// Vrai tant que la Conversation écoute le même son que le flux : le texte
/// est le sien, le flux n'écrit rien. Posé par l'interface, lu par le fil
/// du flux.
#[derive(Clone, Default)]
pub struct Covered(Arc<AtomicBool>);

impl Covered {
    pub fn set(&self, covered: bool) {
        self.0.store(covered, Ordering::Relaxed);
    }

    pub fn get(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Écriture du texte d'un flux pendant qu'il tourne.
pub struct FlowText {
    writer: Writer,
    track: Track,
    /// Toutes les phrases du flux (son texte à lui), ou seulement celles
    /// qu'il écrit dans la séance.
    all: bool,
    covered: Covered,
    /// La Conversation a pris le texte : plus rien en cours ici.
    paused: bool,
    /// Début du flux : origine de son horloge à lui (celle de [`Pairing`]).
    began: Instant,
    /// Début du flux sur l'horloge de la séance (s).
    origin: f64,
    arrival: Arrival,
    pairing: Pairing,
}

impl FlowText {
    /// Texte du flux dans la séance : ses phrases, et rien tant que la
    /// Conversation écrit ce son à sa place.
    pub fn new(seance: &Access, side: Side, arrival: Arrival, covered: Covered) -> Self {
        let writer = seance.writer(track(side), true);
        Self::with(writer, seance, side, arrival, covered, false)
    }

    /// Texte à lui du flux, pour l'écran : toute sa traduction, phrases que
    /// la Conversation écrit dans la séance comprises (sur l'horloge de la
    /// séance).
    pub fn own(seance: &Access, side: Side, arrival: Arrival) -> (Self, SharedTranscript) {
        let text = SharedTranscript::default();
        let writer = Writer::new(text.clone(), track(side), true);
        let flow = Self::with(writer, seance, side, arrival, Covered::default(), true);
        (flow, text)
    }

    fn with(
        writer: Writer,
        seance: &Access,
        side: Side,
        arrival: Arrival,
        covered: Covered,
        all: bool,
    ) -> Self {
        let track = track(side);
        let origin = seance.now();
        // L'écoute de la chaîne locale borne ses phrases sur l'horloge de la
        // séance ; les autres moteurs, depuis le début du flux.
        let bounds = match arrival {
            Arrival::Sentences => 0.0,
            Arrival::Fragments => origin,
        };
        writer.lock().set_origin(track, bounds);
        Self {
            writer,
            track,
            all,
            covered,
            paused: false,
            began: Instant::now(),
            origin,
            arrival,
            pairing: Pairing::default(),
        }
    }

    /// Événement du moteur : son texte, s'il en porte.
    pub fn on_event(&mut self, event: &EngineEvent) {
        self.on_event_at(event, self.now());
    }

    /// À appeler régulièrement : une phrase se ferme aussi sur un silence.
    /// Vrai si la séance a changé.
    pub fn tick(&mut self) -> bool {
        self.tick_at(self.now())
    }

    fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    /// `now` : secondes depuis le début du flux.
    fn on_event_at(&mut self, event: &EngineEvent, now: f64) {
        if self.pause_if_covered(now) {
            return;
        }
        let events = match (self.arrival, event) {
            (Arrival::Fragments, EngineEvent::Transcript { kind, text, .. }) => match kind {
                TranscriptKind::Source => {
                    self.pairing.heard(text, now);
                    Vec::new()
                }
                TranscriptKind::Translation => self.pairing.translated(text, now),
            },
            (Arrival::Sentences, EngineEvent::Segment { event, own, .. }) if *own || self.all => {
                vec![event.clone()]
            }
            _ => Vec::new(),
        };
        self.write(&events, now);
    }

    fn tick_at(&mut self, now: f64) -> bool {
        if self.pause_if_covered(now) {
            return false;
        }
        let events = match self.arrival {
            Arrival::Fragments => self.pairing.tick(now),
            Arrival::Sentences => Vec::new(),
        };
        self.write(&events, now);
        if self.pairing.gives_up(now) {
            self.writer.lock().give_up_heard(self.track);
        }
        !events.is_empty()
    }

    /// La Conversation écoute le même son : la phrase en cours se termine,
    /// puis le flux se tait jusqu'à ce qu'elle s'arrête. Vrai s'il se tait.
    /// La chaîne locale ne reçoit que ses phrases : elle ne se tait pas.
    fn pause_if_covered(&mut self, now: f64) -> bool {
        let covered = self.arrival == Arrival::Fragments && self.covered.get();
        match (covered, self.paused) {
            (true, false) => {
                let events = self.pairing.finish();
                self.write(&events, now);
                self.writer.lock().close(self.track);
                self.pairing = Pairing::default();
            }
            // Le découpage repart de zéro : ses numéros suivent ceux d'avant,
            // comme pour un écrivain relancé (ceux de la chaîne locale ne
            // repartent pas, une réécriture garde sa ligne).
            (false, true) if self.arrival == Arrival::Fragments => {
                self.writer.lock().open(self.track, true);
            }
            _ => {}
        }
        self.paused = covered;
        covered
    }

    fn write(&self, events: &[SttEvent], now: f64) {
        if events.is_empty() {
            return;
        }
        let at = self.origin + now;
        let mut t = self.writer.lock();
        for event in events {
            t.apply(self.track, event, at);
        }
    }
}

impl Drop for FlowText {
    /// La phrase en cours se termine et les originaux se rattachent avant
    /// que l'écrivain ne lâche la piste.
    fn drop(&mut self) {
        if !self.paused {
            let events = self.pairing.finish();
            self.write(&events, self.now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seance::{Seance, lock_transcript};
    use voxbridge_core::engine::EngineStatus;
    use voxbridge_core::transcript::Transcript;

    const APP: Side = Side::Incoming;

    fn transcript(kind: TranscriptKind, text: &str) -> EngineEvent {
        EngineEvent::Transcript {
            side: APP,
            kind,
            text: text.into(),
            lang: None,
        }
    }

    fn segment(event: SttEvent) -> EngineEvent {
        EngineEvent::Segment {
            side: APP,
            event,
            own: true,
        }
    }

    fn ready() -> EngineEvent {
        EngineEvent::Status {
            side: APP,
            status: EngineStatus::Ready,
        }
    }

    /// Lignes de la séance : (piste, ce qui se lit, l'entendu).
    fn lines(t: &Transcript) -> Vec<(Track, String, Option<String>)> {
        t.entries()
            .iter()
            .map(|e| (e.track, e.text.clone(), e.original.clone()))
            .collect()
    }

    /// `en_fr.jsonl` (S-l, Gemini anglais → français, 2026-10) : (entendu ?,
    /// arrivée en s, fragment).
    const EN_FR: [(bool, f64, &str); 42] = [
        (true, 1.32, "to go on the"),
        (false, 1.5, "monter sur"),
        (true, 2.3, " stage,"),
        (false, 2.7, " scène,"),
        (true, 3.3, " but none of his friends"),
        (false, 3.7, " mais aucun de ses"),
        (true, 4.3, " could inform"),
        (false, 4.72, " amis ne pouvait"),
        (true, 5.32, " him of the"),
        (false, 5.7, " l'informer des"),
        (true, 6.3, " preliminary steps"),
        (false, 6.7, " démarches"),
        (true, 7.3, " necessary for getting"),
        (false, 7.7, " préliminaires"),
        (true, 8.3, " on the stage."),
        (false, 8.7, " nécessaires"),
        (true, 9.32, " It is"),
        (false, 9.7, " pour monter sur scène."),
        (true, 10.3, " true that the man in the"),
        (false, 10.7, " Il"),
        (true, 11.261, " boot shop,"),
        (false, 11.72, " est vrai que l'homme"),
        (true, 12.3, " whose second cousin"),
        (false, 12.781, " du magasin de chaussures,"),
        (true, 13.28, " was a scene"),
        (false, 13.7, " dont le cousin"),
        (true, 14.281, " shifter in a"),
        (false, 14.7, " germain était"),
        (true, 15.281, " provincial music"),
        (false, 15.7, " machiniste dans"),
        (true, 16.3, " hall, had"),
        (false, 16.7, " un music-hall de province,"),
        (true, 17.28, " promised to use his"),
        (false, 17.7, " avait"),
        (true, 18.28, " influence,"),
        (false, 18.7, " promis d'user de son"),
        (true, 19.26, " but when William was"),
        (false, 19.7, " influence,"),
        (true, 20.3, " told the next"),
        (false, 20.7, " mais quand on a dit à William"),
        (true, 21.26, " week,"),
        (false, 21.7, " la semaine suivante,"),
    ];

    /// Rejoue `EN_FR` comme le fil du flux, après une connexion de `ready`
    /// secondes : pas de 0,1 s, fragments arrivés puis `tick`, jusqu'à
    /// `until`.
    fn replay(text: &mut FlowText, ready: f64, until: f64) {
        let mut frags = EN_FR.iter().peekable();
        let mut connected = false;
        let mut now = 0.0;
        while now <= until {
            if !connected && now >= ready {
                connected = true;
                text.on_event_at(&self::ready(), now);
            }
            while let Some((heard, _, fragment)) = frags.next_if(|f| ready + f.1 <= now) {
                let kind = if *heard {
                    TranscriptKind::Source
                } else {
                    TranscriptKind::Translation
                };
                text.on_event_at(&transcript(kind, fragment), now);
            }
            text.tick_at(now);
            now += 0.1;
        }
    }

    fn texts(t: &SharedTranscript) -> Vec<String> {
        let t = lock_transcript(t);
        let partial = Track::ALL.iter().filter_map(|&k| t.partial(k));
        t.entries()
            .iter()
            .map(|e| e.text.clone())
            .chain(partial.map(|p| p.text.clone()))
            .collect()
    }

    /// L'écran montre toute la traduction du flux ; la séance n'a que ce
    /// qu'il écrit (le reste, la Conversation l'écrit).
    #[test]
    fn the_screen_text_has_every_phrase_and_the_seance_only_the_flows() {
        let mut seance = Seance::default();
        let access = seance.access();
        let mut text = FlowText::new(&access, APP, Arrival::Sentences, Covered::default());
        let (mut shown, own) = FlowText::own(&access, APP, Arrival::Sentences);
        let fin = |id, text: &str| SttEvent::Final {
            id,
            text: text.into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: false,
        };
        for (event, own) in [(fin(1, "Un."), true), (fin(2, "Deux."), false)] {
            let event = EngineEvent::Segment {
                side: APP,
                event,
                own,
            };
            text.on_event(&event);
            shown.on_event(&event);
        }
        assert_eq!(texts(&seance.transcript()), ["Un."]);
        assert_eq!(texts(&own), ["Un.", "Deux."]);
        // Gemini couvert par la Conversation : la séance se tait, l'écran
        // garde la traduction.
        let covered = Covered::default();
        let mut seance = Seance::default();
        let access = seance.access();
        let mut text = FlowText::new(&access, APP, Arrival::Fragments, covered.clone());
        let (mut shown, own) = FlowText::own(&access, APP, Arrival::Fragments);
        covered.set(true);
        for flow in [&mut text, &mut shown] {
            flow.on_event_at(&transcript(TranscriptKind::Source, "Hello."), 1.0);
            flow.on_event_at(&transcript(TranscriptKind::Translation, "Bonjour."), 1.2);
        }
        assert!(texts(&seance.transcript()).is_empty());
        assert_eq!(texts(&own), ["Bonjour."]);
    }

    #[test]
    fn only_the_same_sound_is_covered() {
        let conversation = [
            (Voice::Them, Source::App("Firefox".into())),
            (Voice::Me, Source::Mic(None)),
        ];
        let app = |name: &str| Source::App(name.into());
        let mic = |node: Option<&str>| Source::Mic(node.map(str::to_owned));
        assert!(covered(&conversation, &app("Firefox"), None));
        assert!(!covered(&conversation, &app("zoom"), None));
        // Le micro par défaut, qu'il soit nommé ou non.
        assert!(covered(&conversation, &mic(None), Some("usb")));
        assert!(covered(&conversation, &mic(Some("usb")), Some("usb")));
        assert!(!covered(&conversation, &mic(Some("casque")), Some("usb")));
        // Conversation sans micro : ma voix traduite écrit seule.
        assert!(!covered(&conversation[..1], &mic(None), None));
        assert!(!covered(&[], &app("Firefox"), None));
    }

    /// Lignes d'un rejeu complet d'`EN_FR` : (texte, original, (début, fin)
    /// depuis le début du flux).
    fn replayed(ready: f64) -> Vec<(String, Option<String>, (f64, f64))> {
        let mut seance = Seance::default();
        let access = seance.access();
        let them = Track::Flow(Voice::Them);
        let mut text = FlowText::new(&access, APP, Arrival::Fragments, Covered::default());
        replay(&mut text, ready, ready + 25.0);
        let shared = access.transcript();
        let t = lock_transcript(&shared);
        assert!(t.partial(them).is_none() && t.original_partial(them).is_none());
        t.entries()
            .iter()
            .map(|e| {
                let bounds = (e.at() - text.origin, e.end.unwrap() - text.origin);
                (e.text.clone(), e.original.clone(), bounds)
            })
            .collect()
    }

    #[test]
    fn gemini_fragments_make_the_recorded_pairs() {
        // Deux phrases, la seconde finie par le silence de la traduction :
        // mêmes paires que le rejeu F0b.
        let lines = replayed(0.0);
        let pairs: Vec<_> = lines
            .iter()
            .map(|(t, o, _)| (t.as_str(), o.as_deref()))
            .collect();
        assert_eq!(
            pairs,
            [
                (
                    "monter sur scène, mais aucun de ses amis ne pouvait l'informer des \
                     démarches préliminaires nécessaires pour monter sur scène.",
                    Some(
                        "to go on the stage, but none of his friends could inform him of \
                         the preliminary steps necessary for getting on the stage."
                    ),
                ),
                (
                    "Il est vrai que l'homme du magasin de chaussures, dont le cousin \
                     germain était machiniste dans un music-hall de province, avait promis \
                     d'user de son influence, mais quand on a dit à William la semaine \
                     suivante,",
                    Some(
                        "It is true that the man in the boot shop, whose second cousin was a \
                         scene shifter in a provincial music hall, had promised to use his \
                         influence, but when William was told the next week,"
                    ),
                ),
            ]
        );
        // Bornes estimées d'après l'arrivée du texte, dans l'ordre.
        assert!(
            lines[0].2.0 < 1.5 && lines[0].2.1 <= lines[1].2.0,
            "{lines:?}"
        );
        // Une connexion de 2 s retarde le texte de 2 s, pas davantage : le
        // `Ready` de Gemini ne déplace pas l'origine (fins comparées : un
        // début estimé avant celui du flux est ramené à 0).
        let late = replayed(2.0);
        for (a, b) in lines.iter().zip(&late) {
            assert!((b.2.1 - a.2.1 - 2.0).abs() < 1e-6, "{a:?} {b:?}");
        }
    }

    #[test]
    fn local_segments_keep_their_numbers_bounds_and_rewrites() {
        let mut seance = Seance::default();
        let access = seance.access();
        let mut text = FlowText::new(&access, APP, Arrival::Sentences, Covered::default());
        text.on_event_at(&ready(), 2.0);
        // Bornes de l'écoute, sur l'horloge de la séance.
        let fin = |text: &str, provisional| {
            segment(SttEvent::Final {
                id: 0,
                text: text.into(),
                start: Some(31.0),
                end: Some(32.5),
                provisional,
            })
        };
        text.on_event_at(&fin("Bonjour a tous.", true), 5.0);
        // Le texte brut, doublé, n'écrit rien.
        text.on_event_at(
            &transcript(TranscriptKind::Translation, "Bonjour à tous."),
            6.0,
        );
        text.on_event_at(&fin("Bonjour à tous.", false), 6.0);
        text.on_event_at(
            &segment(SttEvent::Original {
                id: 0,
                text: "Hello everyone.".into(),
            }),
            6.0,
        );
        let shared = access.transcript();
        let t = lock_transcript(&shared);
        assert_eq!(
            lines(&t),
            [(
                Track::Flow(Voice::Them),
                "Bonjour à tous.".into(),
                Some("Hello everyone.".into())
            )]
        );
        // Bornes de l'écoute, telles quelles.
        let start = t.entries()[0].start.unwrap();
        assert!((start - 31.0).abs() < 1e-9, "{start}");
        assert!(t.entries().iter().all(|e| e.translated));
    }

    /// « Oui, d'accord. », déjà dans la langue d'arrivée : Gemini l'entend et
    /// ne le traduira jamais. La réponse à la phrase d'avant revient.
    #[test]
    fn words_never_translated_do_not_hold_the_reply_for_ever() {
        use voxbridge_core::assistant::{Action, Anticipation, EarlyPress};
        let mut seance = Seance::default();
        let access = seance.access();
        let mut text = FlowText::new(&access, APP, Arrival::Fragments, Covered::default());
        text.on_event_at(&transcript(TranscriptKind::Source, "When is it due?"), 1.0);
        let said = transcript(TranscriptKind::Translation, "Pour quand est-ce ?");
        text.on_event_at(&said, 1.4);
        let shared = access.transcript();
        let mut reply = Anticipation::new(EarlyPress::Wait);
        let mut shown = None;
        let mut now = 1.5;
        let mut run = |text: &mut FlowText, now: &mut f64, until: f64| {
            while *now < until {
                text.tick_at(*now);
                let t = lock_transcript(&shared);
                if let Some(Action::Ask(ask)) = reply.poll(&t, *now) {
                    reply.answered(ask.id);
                    shown = Some(ask.id);
                }
                *now += 0.1;
            }
            let t = lock_transcript(&shared);
            (reply.press(&t, *now), shown)
        };
        let (action, first) = run(&mut text, &mut now, 6.0);
        assert_eq!(action, Action::Show(first.unwrap()));
        text.on_event_at(&transcript(TranscriptKind::Source, "Oui, d'accord."), now);
        // Sa traduction peut encore venir.
        let (action, _) = run(&mut text, &mut now, 10.0);
        assert_eq!(action, Action::Wait);
        // Elle ne viendra plus.
        let (action, last) = run(&mut text, &mut now, 17.0);
        assert_eq!(action, Action::Show(last.unwrap()));
    }

    #[test]
    fn the_conversation_on_the_same_sound_takes_the_text() {
        let mut seance = Seance::default();
        let access = seance.access();
        let covered = Covered::default();
        let mut text = FlowText::new(&access, APP, Arrival::Fragments, covered.clone());
        let them = Track::Flow(Voice::Them);
        text.on_event_at(&transcript(TranscriptKind::Source, "Hello to"), 0.8);
        text.on_event_at(&transcript(TranscriptKind::Translation, "Bonjour à"), 1.0);
        assert!(
            lock_transcript(&access.transcript())
                .partial(them)
                .is_some()
        );
        // La Conversation démarre sur la même appli : la phrase se termine.
        covered.set(true);
        assert!(!text.tick_at(1.1));
        text.on_event_at(&transcript(TranscriptKind::Translation, " tous."), 1.5);
        {
            let shared = access.transcript();
            let t = lock_transcript(&shared);
            assert_eq!(
                lines(&t),
                [(them, "Bonjour à".into(), Some("Hello to".into()))]
            );
            assert!(t.partial(them).is_none());
        }
        // Elle s'arrête : le flux reprend avec une phrase neuve.
        covered.set(false);
        text.on_event_at(&transcript(TranscriptKind::Source, "Thanks."), 2.8);
        text.on_event_at(&transcript(TranscriptKind::Translation, "Merci."), 3.0);
        assert!(text.tick_at(5.0));
        let shared = access.transcript();
        let t = lock_transcript(&shared);
        assert_eq!(
            lines(&t),
            [
                (them, "Bonjour à".into(), Some("Hello to".into())),
                (them, "Merci.".into(), Some("Thanks.".into()))
            ]
        );
    }
}
