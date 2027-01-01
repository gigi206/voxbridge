//! Superposition de la séance : une seule fenêtre par-dessus les autres pour
//! tout ce qui s'affiche à l'écran pendant la séance. Les phrases des pages
//! qui le demandent (Conversation, « Traduire une appli », « Traduire ma
//! voix ») s'y suivent dans une seule zone, Moi et Eux alternés ; la réponse
//! de l'assistant s'y ajoute.
//!
//! Chaque page qui écrit s'inscrit tant qu'elle tourne ([`Screen::show`]) :
//! où lire ses phrases, ses pistes et le son de chacune, et son réglage « à
//! l'écran », modifiable en marche ([`ScreenSwitch`]). La Conversation lit
//! la séance ; un flux traduit a son propre texte, toute sa traduction, y
//! compris les phrases que la Conversation écrit dans la séance quand elle
//! entend le même son (sinon, l'écran montrerait sous « Traduction » un texte
//! que la Conversation n'a pas traduit). Un son ne s'affiche qu'une fois :
//! celui qu'un flux montre ne se montre plus par la Conversation.
//!
//! Un fil lit le tout toutes les 150 ms, indépendamment de la fenêtre de
//! voxbridge (cachée dans la barre du haut, elle n'est plus redessinée). La
//! fenêtre de la superposition s'arrête quand plus personne n'est inscrit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_core::config::OnScreen;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::transcript::{Track, Transcript, Voice, display_label, same_words};

use crate::overlay::{Line, Order, OverlayError, SharedOverlay};
use crate::seance::{SharedTranscript, lock_transcript};
use crate::subtitles::colors::speaker_color;
use crate::theme;

/// Lecture des textes.
const PERIOD: Duration = Duration::from_millis(150);
/// Une phrase plus vieille ne revient pas à l'écran ; la précédente n'est
/// montrée que si elle est arrivée au plus tant avant la plus récente.
const RECENT: f64 = 10.0;
/// Phrases examinées par piste, depuis la fin (rangées par début de parole,
/// pas par arrivée).
const SCAN: usize = 20;

/// Réglage « à l'écran » d'une page, modifiable pendant qu'elle tourne (lu
/// par le fil de la superposition). La Conversation n'a que Non et
/// Traduction (son texte, tel qu'il se lit).
#[derive(Clone)]
pub struct ScreenSwitch(Arc<AtomicU8>);

impl Default for ScreenSwitch {
    fn default() -> Self {
        Self::new(OnScreen::Off)
    }
}

impl ScreenSwitch {
    pub fn new(value: OnScreen) -> Self {
        let switch = Self(Arc::new(AtomicU8::new(0)));
        switch.set(value);
        switch
    }

    pub fn set(&self, value: OnScreen) {
        let code = OnScreen::ALL.iter().position(|v| *v == value).unwrap_or(0);
        self.0.store(code as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> OnScreen {
        OnScreen::ALL
            .get(usize::from(self.0.load(Ordering::Relaxed)))
            .copied()
            .unwrap_or_default()
    }
}

/// Ce qu'une page inscrit tant qu'elle tourne.
pub struct Shown {
    /// Où lire ses phrases (horloge de la séance).
    pub text: SharedTranscript,
    /// Texte à elle (un flux : toute sa traduction) : un son qu'elle montre
    /// ne se montre plus par la séance.
    pub own: bool,
    /// Ses pistes, et le son de chacune ([`crate::subtitles::Source::key`] ;
    /// rien : inconnu).
    pub tracks: Vec<(Track, Option<String>)>,
    pub switch: ScreenSwitch,
    /// Inscription, sur l'horloge de la séance : rien d'arrivé avant ne se
    /// montre (la séance garde les phrases d'un arrêt à l'autre).
    pub since: f64,
    /// Origine de cette horloge.
    pub t0: Instant,
    /// Dit l'échec de la superposition (une fois) à la page.
    pub report: Box<dyn Fn(String) + Send>,
}

/// Superposition de la séance, tenue par elle ; les pages s'y inscrivent.
#[derive(Clone, Default)]
pub struct Screen(Arc<Inner>);

#[derive(Default)]
struct Inner {
    overlay: SharedOverlay,
    state: Mutex<State>,
    /// Arrivées et départs l'un après l'autre : une page qui s'inscrit
    /// pendant que la dernière s'en va attend que la fenêtre soit arrêtée,
    /// puis en relance une (sinon l'arrêt tuerait la sienne).
    turns: Mutex<()>,
}

#[derive(Default)]
struct State {
    next: u64,
    shown: BTreeMap<u64, Shown>,
    /// Fil de lecture : drapeau d'arrêt et fil.
    feed: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

/// Inscription d'une page : lâchée, la page ne se montre plus (et la
/// fenêtre s'arrête si c'était la dernière).
pub struct ScreenHold {
    screen: Screen,
    id: u64,
}

impl Drop for ScreenHold {
    fn drop(&mut self) {
        self.screen.leave(self.id);
    }
}

/// Ce que montre une inscription, relevé à chaque passage.
struct Snap {
    id: u64,
    text: SharedTranscript,
    own: bool,
    tracks: Vec<(Track, Option<String>)>,
    mode: OnScreen,
    since: f64,
    /// Instant présent, sur la même horloge.
    now: f64,
}

impl Screen {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.locked()
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.0.turns.locked()
    }

    /// Inscrit une page jusqu'à ce que la garde rendue soit lâchée.
    pub fn show(&self, shown: Shown) -> ScreenHold {
        let _turn = self.turn();
        let mut state = self.state();
        let id = state.next;
        state.next += 1;
        state.shown.insert(id, shown);
        if state.feed.is_none() {
            let stop = Arc::new(AtomicBool::new(false));
            let screen = self.clone();
            let s = stop.clone();
            match std::thread::Builder::new()
                .name("superposition".into())
                .spawn(move || screen.feed(&s))
            {
                Ok(join) => state.feed = Some((stop, join)),
                Err(e) => {
                    if let Some(shown) = state.shown.get(&id) {
                        (shown.report)(e.to_string());
                    }
                }
            }
        }
        ScreenHold {
            screen: self.clone(),
            id,
        }
    }

    /// Tient la superposition sans rien y inscrire (l'assistant : ses
    /// réponses passent tant qu'il tourne, même quand plus aucune page n'en
    /// montre) ; la fenêtre ne s'ouvre qu'au premier ordre.
    pub fn keep(&self) -> ScreenHold {
        self.show(Shown {
            text: SharedTranscript::default(),
            own: false,
            tracks: Vec::new(),
            switch: ScreenSwitch::default(),
            since: 0.0,
            t0: Instant::now(),
            report: Box::new(|_| ()),
        })
    }

    /// Nouvel essai permis après un échec (l'assistant redémarre).
    pub fn retry(&self) {
        self.0.overlay.retry();
    }

    /// Ordre de l'assistant (sa réponse), tant qu'une page est inscrite.
    pub fn send(&self, order: &Order) -> Result<(), OverlayError> {
        if self.state().shown.is_empty() {
            return Err(OverlayError::Closed);
        }
        self.0.overlay.send(order)
    }

    fn leave(&self, id: u64) {
        let _turn = self.turn();
        let feed = {
            let mut state = self.state();
            state.shown.remove(&id);
            if !state.shown.is_empty() {
                return;
            }
            state.feed.take()
        };
        // Hors du verrou de l'état (le fil le prend à chaque passage) ; une
        // page qui s'inscrit attend son tour.
        if let Some((stop, join)) = feed {
            stop.store(true, Ordering::Relaxed);
            let _ = join.join();
        }
        self.0.overlay.stop();
    }

    fn snapshot(&self) -> Vec<Snap> {
        let now = Instant::now();
        self.state()
            .shown
            .iter()
            .map(|(id, s)| Snap {
                id: *id,
                text: s.text.clone(),
                own: s.own,
                tracks: s.tracks.clone(),
                mode: s.switch.get(),
                since: s.since,
                now: now.saturating_duration_since(s.t0).as_secs_f64(),
            })
            .collect()
    }

    /// Dit l'échec aux pages qui demandent l'écran et ne le savent pas
    /// encore.
    fn report(&self, to: &BTreeSet<u64>, why: &str) {
        let state = self.state();
        for id in to {
            if let Some(shown) = state.shown.get(id) {
                (shown.report)(why.to_owned());
            }
        }
    }

    /// Fil de lecture : jusqu'à `stop`, puis les sous-titres sont effacés.
    /// Après un échec, la superposition refuse tout ordre sans attendre ;
    /// une page qui demande l'écran (de nouveau) permet un nouvel essai.
    fn feed(&self, stop: &AtomicBool) {
        let overlay = &self.0.overlay;
        // Ce que montre la fenêtre en marche (rien de sûr après un échec).
        let mut sent: Option<(Vec<Line>, Option<Phrase>)> = None;
        let mut asking: BTreeSet<u64> = BTreeSet::new();
        let mut told: BTreeSet<u64> = BTreeSet::new();
        while !stop.load(Ordering::Relaxed) {
            let snaps = self.snapshot();
            let now: BTreeSet<u64> = snaps
                .iter()
                .filter(|s| s.mode != OnScreen::Off)
                .map(|s| s.id)
                .collect();
            // Une page demande l'écran (de nouveau) : nouvel essai, et elle
            // saura s'il échoue encore.
            let new: Vec<u64> = now.difference(&asking).copied().collect();
            if !new.is_empty() {
                overlay.retry();
                for id in &new {
                    told.remove(id);
                }
            }
            asking = now;
            let shown = lines_of(&snaps);
            let blank = sent.is_none() && shown.0.is_empty();
            if sent.as_ref() != Some(&shown) && !blank {
                match overlay.send(&Order::Lines(shown.0.clone())) {
                    Ok(()) => sent = Some(shown),
                    Err(OverlayError::Closed) => {}
                    Err(OverlayError::Failed(why)) => {
                        sent = None;
                        let new: BTreeSet<u64> = asking.difference(&told).copied().collect();
                        self.report(&new, &why);
                        told.extend(new);
                    }
                }
            }
            std::thread::sleep(PERIOD);
        }
        if sent.is_some() {
            let _ = overlay.send(&Order::Hide);
        }
    }
}

/// Pistes à montrer de chaque inscription : aucune si sa page ne demande
/// pas l'écran ; celles de la séance, sauf un son qu'un flux montre déjà
/// (sa traduction, phrases de la Conversation comprises).
fn shown_tracks(snaps: &[Snap]) -> Vec<Vec<Track>> {
    let by_flows: BTreeSet<&str> = snaps
        .iter()
        .filter(|s| s.own && s.mode != OnScreen::Off)
        .flat_map(|s| s.tracks.iter().filter_map(|(_, sound)| sound.as_deref()))
        .collect();
    snaps
        .iter()
        .map(|s| {
            if s.mode == OnScreen::Off {
                return Vec::new();
            }
            s.tracks
                .iter()
                .filter(|(_, sound)| {
                    s.own || sound.as_deref().is_none_or(|k| !by_flows.contains(k))
                })
                .map(|(track, _)| *track)
                .collect()
        })
        .collect()
}

/// Lignes à montrer : chaque texte verrouillé une fois (la séance peut
/// servir à plusieurs inscriptions) ; ce fil est le seul à en tenir
/// plusieurs à la fois. Avec elles, la phrase la plus récente.
fn lines_of(snaps: &[Snap]) -> (Vec<Line>, Option<Phrase>) {
    let tracks = shown_tracks(snaps);
    let mut texts: Vec<&SharedTranscript> = Vec::new();
    let mut index = Vec::with_capacity(snaps.len());
    for snap in snaps {
        let i = texts
            .iter()
            .position(|t| Arc::ptr_eq(t, &snap.text))
            .unwrap_or_else(|| {
                texts.push(&snap.text);
                texts.len() - 1
            });
        index.push(i);
    }
    let guards: Vec<MutexGuard<'_, Transcript>> =
        texts.iter().map(|t| lock_transcript(t)).collect();
    let views: Vec<View<'_>> = snaps
        .iter()
        .zip(tracks)
        .zip(index)
        .filter(|((_, tracks), _)| !tracks.is_empty())
        .map(|((snap, tracks), i)| View {
            id: snap.id,
            t: &guards[i],
            tracks,
            mode: snap.mode,
            since: snap.since,
            now: snap.now,
        })
        .collect();
    select(&views)
}

/// Une phrase, provisoire ou finie : inscription, piste, numéro.
type Phrase = (u64, Track, u64);

/// Pistes d'un texte à montrer, et comment.
struct View<'a> {
    /// Son inscription.
    id: u64,
    t: &'a Transcript,
    tracks: Vec<Track>,
    mode: OnScreen,
    since: f64,
    now: f64,
}

/// Les deux dernières phrases arrivées (texte provisoire compris), la plus
/// récente en dernier, et celles d'une même voie dans l'ordre où elles ont été
/// dites : un texte plus juste, arrivé pendant la suivante, n'y change rien. La
/// précédente seulement si elle l'est de peu, et rien
/// si toutes sont vieilles : un nom donné à leur voix, ou un flux qui
/// s'arrête, les ferait revenir longtemps après. Le nom
/// de la voix est donné quand les deux voix sont montrées ou que plusieurs
/// interlocuteurs sont distingués ; ce qui a été entendu, quand la page le
/// demande et qu'il diffère du texte. Avec elles, la phrase la plus récente :
/// la même réponse redite donne les mêmes lignes, et reste à montrer.
fn select(views: &[View<'_>]) -> (Vec<Line>, Option<Phrase>) {
    // La superposition reste sombre, quel que soit le thème de la fenêtre.
    let dark = theme::col::overlay();
    let voices: BTreeSet<Voice> = views
        .iter()
        .flat_map(|v| v.tracks.iter().map(|t| t.voice()))
        .collect();
    let named = voices.len() > 1
        || views
            .iter()
            .any(|v| v.tracks.iter().any(|&t| v.t.distinguished(t)));
    // Chaque ligne, l'âge de son premier texte, celui du dernier, et sa phrase.
    let mut items: Vec<(f64, f64, Phrase, Line)> = Vec::new();
    for v in views {
        let original = v.mode == OnScreen::WithOriginal;
        for &track in &v.tracks {
            let partial =
                v.t.partial(track)
                    .filter(|p| !p.text.is_empty() && p.arrived >= v.since);
            if let Some(p) = partial {
                items.push((
                    v.now - p.arrived,
                    v.now - p.arrived,
                    (v.id, track, p.id),
                    Line {
                        label: named.then(|| display_label(&v.t.partial_label(track), true)),
                        color: speaker_color(v.t, track, v.t.partial_speaker(track), dark),
                        text: p.text.clone(),
                        heard: original
                            .then(|| waiting(v.t, track, p.id, &p.text))
                            .flatten(),
                    },
                ));
            }
            // Jamais après celle qui la suit.
            let mut next = partial.map_or(f64::INFINITY, |p| p.arrived);
            let entries = v.t.entries().iter().rev().filter(|e| e.track == track);
            for (n, e) in entries.take(SCAN).enumerate() {
                if e.text.is_empty() || e.arrived < v.since {
                    continue;
                }
                // Phrase finie dont le texte d'origine n'est pas encore
                // rattaché : celui qui attend est le sien.
                let heard = match &e.original {
                    _ if !original => None,
                    Some(_) => e.distinct_original().map(str::to_owned),
                    None if n == 0 && partial.is_none() => waiting(v.t, track, e.id, &e.text),
                    None => None,
                };
                next = next.min(e.first);
                items.push((
                    v.now - next,
                    v.now - e.arrived,
                    (v.id, track, e.id),
                    Line {
                        label: named.then(|| display_label(&v.t.label(e), true)),
                        color: speaker_color(v.t, track, v.t.speaker(e), dark),
                        text: e.text.clone(),
                        heard,
                    },
                ));
            }
        }
    }
    let newest = items
        .iter()
        .map(|(_, age, ..)| *age)
        .fold(f64::INFINITY, f64::min);
    if newest > RECENT {
        return (Vec::new(), None);
    }
    items.retain(|(_, age, ..)| age - newest <= RECENT);
    // De la plus récente à la plus ancienne, comme celles d'une voie viennent
    // d'être rangées : à âge égal, leur ordre reste.
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items.truncate(2);
    let phrase = items.first().map(|(_, _, phrase, _)| *phrase);
    let lines = items.into_iter().rev().map(|(.., line)| line).collect();
    (lines, phrase)
}

/// Ce qui a été entendu de la phrase `id` de `track`, pas encore rattaché,
/// s'il diffère de `text`.
fn waiting(t: &Transcript, track: Track, id: u64, text: &str) -> Option<String> {
    t.original_of(track, id)
        .filter(|o| !o.trim().is_empty() && !same_words(o, text))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use voxbridge_core::stt::SttEvent;

    use super::*;

    fn final_text(t: &mut Transcript, track: Track, id: u64, text: &str, at: f64) {
        let event = SttEvent::Final {
            id,
            text: text.into(),
            start: Some(at - 2.0),
            end: Some(at - 1.0),
            provisional: false,
        };
        t.apply(track, &event, at);
    }

    fn texts(lines: &[Line]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    fn view<'a>(t: &'a Transcript, tracks: &[Track], mode: OnScreen) -> View<'a> {
        View {
            id: 0,
            t,
            tracks: tracks.to_vec(),
            mode,
            since: 0.0,
            now: 0.0,
        }
    }

    fn shown_lines(views: &[View<'_>]) -> Vec<Line> {
        select(views).0
    }

    const THEM: Track = Track::Conversation(Voice::Them);
    const ME: Track = Track::Conversation(Voice::Me);
    const APP: Track = Track::Flow(Voice::Them);
    const MY_VOICE: Track = Track::Flow(Voice::Me);

    #[test]
    fn the_two_latest_arrivals_are_shown_oldest_first() {
        let mut t = Transcript::default();
        let both = [THEM, ME];
        assert!(shown_lines(&[view(&t, &both, OnScreen::Translation)]).is_empty());
        final_text(&mut t, THEM, 1, "un", 3.0);
        final_text(&mut t, THEM, 2, "deux", 5.0);
        final_text(&mut t, THEM, 3, "trois", 7.0);
        let them = [THEM];
        assert_eq!(
            texts(&shown_lines(&[view(&t, &them, OnScreen::Translation)])),
            ["deux", "trois"]
        );
        // Texte provisoire de l'autre voie, plus récent.
        let partial = SttEvent::Partial {
            id: 9,
            text: "en cours".into(),
        };
        t.apply(Voice::Me, &partial, 8.0);
        let lines = shown_lines(&[view(&t, &both, OnScreen::Translation)]);
        assert_eq!(texts(&lines), ["trois", "en cours"]);
        // Deux voix montrées : noms donnés, tels qu'à l'écran (« Vous »).
        assert_eq!(lines[0].label.as_deref(), Some("Interlocuteur"));
        assert_eq!(lines[1].label.as_deref(), Some("Vous"));
        // Une voix : pas de nom.
        assert_eq!(
            shown_lines(&[view(&t, &them, OnScreen::Translation)])[0].label,
            None
        );
    }

    /// Le texte définitif d'une phrase arrive souvent pendant la suivante.
    #[test]
    fn a_better_text_does_not_move_its_sentence() {
        let mut t = Transcript::default();
        let finished = |id, provisional| SttEvent::Final {
            id,
            text: format!("phrase {id}"),
            start: Some(id as f64),
            end: Some(id as f64 + 1.0),
            provisional,
        };
        let going_on = |id| SttEvent::Partial {
            id,
            text: "en cours".into(),
        };
        let both = [THEM, ME];
        let shown = |t: &Transcript| {
            let (lines, last) = select(&[view(t, &both, OnScreen::Translation)]);
            let texts: Vec<_> = lines.into_iter().map(|l| l.text).collect();
            (texts.join(" / "), last.unwrap().1)
        };
        t.apply(THEM, &finished(1, true), 7.0);
        t.apply(THEM, &going_on(2), 8.0);
        t.apply(THEM, &finished(1, false), 8.2);
        assert_eq!(shown(&t), ("phrase 1 / en cours".into(), THEM));
        // Un premier texte venu après le début de la suivante.
        t.apply(THEM, &finished(2, true), 9.0);
        t.apply(THEM, &going_on(4), 9.5);
        t.apply(THEM, &finished(3, false), 9.8);
        assert_eq!(shown(&t), ("phrase 3 / en cours".into(), THEM));
        // Réécrite pendant que l'autre parle.
        t.apply(THEM, &finished(4, true), 10.0);
        t.apply(ME, &going_on(1), 10.2);
        t.apply(THEM, &finished(4, false), 11.0);
        assert_eq!(shown(&t), ("phrase 4 / en cours".into(), ME));
        // Finie pendant que l'autre a commencé.
        t.apply(THEM, &going_on(5), 12.0);
        t.apply(ME, &going_on(2), 12.2);
        t.apply(THEM, &finished(5, true), 12.7);
        assert_eq!(shown(&t), ("phrase 5 / en cours".into(), ME));
        // L'autre a fini une phrase entre-temps, et en commence une : celle-ci
        // se lit quand même.
        t.apply(THEM, &going_on(6), 14.0);
        t.apply(ME, &finished(3, true), 14.3);
        t.apply(ME, &going_on(4), 14.6);
        t.apply(THEM, &finished(6, true), 14.7);
        assert_eq!(shown(&t), ("en cours / phrase 6".into(), THEM));
    }

    #[test]
    fn sentences_written_together_stay_in_order() {
        let mut t = Transcript::default();
        for (id, text) in [(1, "Ça va ?"), (2, "Oui.")] {
            let event = SttEvent::Final {
                id,
                text: text.into(),
                start: Some(id as f64),
                end: Some(id as f64 + 1.0),
                provisional: false,
            };
            t.apply(THEM, &event, 4.0);
        }
        let lines = shown_lines(&[view(&t, &[THEM], OnScreen::Translation)]);
        assert_eq!(texts(&lines), ["Ça va ?", "Oui."]);
    }

    #[test]
    fn an_old_sentence_is_not_shown_with_a_new_one() {
        let mut t = Transcript::default();
        final_text(&mut t, THEM, 1, "ancienne", 3.0);
        final_text(&mut t, THEM, 2, "nouvelle", 3.0 + RECENT + 1.0);
        assert_eq!(
            texts(&shown_lines(&[view(&t, &[THEM], OnScreen::Translation)])),
            ["nouvelle"]
        );
    }

    /// Longtemps après, un nom donné à la voix ne ramène pas ses phrases.
    #[test]
    fn old_sentences_do_not_come_back() {
        let mut t = Transcript::default();
        final_text(&mut t, THEM, 1, "avant", 4.0);
        final_text(&mut t, THEM, 2, "dernière", 11.0);
        let shown = |t: &Transcript, now| {
            let v = View {
                now,
                ..view(t, &[THEM], OnScreen::Translation)
            };
            texts(&shown_lines(&[v])).join(" / ")
        };
        // L'âge de la précédente seule n'y change rien.
        assert_eq!(shown(&t, 13.0), "avant / dernière");
        assert_eq!(shown(&t, 20.0), "avant / dernière");
        assert_eq!(shown(&t, 22.0), "");
    }

    /// « Oui. » dit trois fois : mêmes lignes à la troisième, mais une autre
    /// phrase, à montrer aussi ; confirmée telle quelle, elle ne l'est pas deux
    /// fois.
    #[test]
    fn the_same_answer_said_again_is_another_sentence() {
        let mut t = Transcript::default();
        let mut shown = Vec::new();
        for (id, at) in [(1, 0.0), (2, 7.0), (3, 14.0)] {
            let partial = SttEvent::Partial {
                id,
                text: "Oui.".into(),
            };
            t.apply(THEM, &partial, at);
            let before = select(&[view(&t, &[THEM], OnScreen::Translation)]);
            final_text(&mut t, THEM, id, "Oui.", at + 0.5);
            let after = select(&[view(&t, &[THEM], OnScreen::Translation)]);
            assert!(before == after, "phrase {id}");
            shown.push(after);
        }
        assert!(shown[1].0 == shown[2].0 && shown[1].1 != shown[2].1);
    }

    #[test]
    fn a_final_text_replaces_its_partial() {
        let mut t = Transcript::default();
        let partial = SttEvent::Partial {
            id: 4,
            text: "bonjour à".into(),
        };
        t.apply(Voice::Them, &partial, 2.0);
        let shown = |t: &Transcript| shown_lines(&[view(t, &[THEM], OnScreen::Translation)]);
        assert_eq!(texts(&shown(&t)), ["bonjour à"]);
        final_text(&mut t, THEM, 4, "Bonjour à tous.", 3.0);
        assert_eq!(texts(&shown(&t)), ["Bonjour à tous."]);
    }

    #[test]
    fn nothing_from_before_the_page_started_is_shown() {
        // La séance garde les phrases d'un arrêt à l'autre.
        let mut t = Transcript::default();
        final_text(&mut t, THEM, 1, "avant l'arrêt", 3.0);
        let mut v = view(&t, &[THEM], OnScreen::Translation);
        v.since = 4.0;
        assert!(shown_lines(&[v]).is_empty());
        final_text(&mut t, THEM, 2, "après la reprise", 5.0);
        let mut v = view(&t, &[THEM], OnScreen::Translation);
        v.since = 4.0;
        assert_eq!(texts(&shown_lines(&[v])), ["après la reprise"]);
    }

    /// Texte d'un flux traduit : traduction puis texte d'origine.
    fn translated(t: &mut Transcript, track: Track, id: u64, text: &str, heard: &str, at: f64) {
        final_text(t, track, id, text, at);
        t.apply(
            track,
            &SttEvent::Original {
                id,
                text: heard.into(),
            },
            at,
        );
    }

    #[test]
    fn my_voice_and_the_app_alternate_in_one_place() {
        let mut mine = Transcript::default();
        mine.open(MY_VOICE, true);
        let mut app = Transcript::default();
        app.open(APP, true);
        translated(&mut app, APP, 0, "Bonjour.", "Hello.", 2.0);
        translated(
            &mut mine,
            MY_VOICE,
            0,
            "Hi, how are you?",
            "Salut, ça va ?",
            4.0,
        );
        let views = [
            view(&mine, &[MY_VOICE], OnScreen::Translation),
            view(&app, &[APP], OnScreen::WithOriginal),
        ];
        let lines = shown_lines(&views);
        assert_eq!(texts(&lines), ["Bonjour.", "Hi, how are you?"]);
        assert_eq!(lines[0].label.as_deref(), Some("Interlocuteur"));
        assert_eq!(lines[1].label.as_deref(), Some("Vous"));
        // L'original seulement pour la page qui le demande.
        assert_eq!(lines[0].heard.as_deref(), Some("Hello."));
        assert_eq!(lines[1].heard, None);
    }

    #[test]
    fn the_heard_text_waiting_for_its_sentence_shows_above_it() {
        let mut t = Transcript::default();
        t.open(APP, true);
        // Traduction finie, son texte d'origine pas encore rattaché.
        final_text(&mut t, APP, 0, "Il est vrai", 2.0);
        t.apply(
            APP,
            &SttEvent::OriginalPartial {
                id: None,
                text: "It is true".into(),
            },
            2.1,
        );
        let lines = shown_lines(&[view(&t, &[APP], OnScreen::WithOriginal)]);
        assert_eq!(lines[0].heard.as_deref(), Some("It is true"));
        assert_eq!(
            shown_lines(&[view(&t, &[APP], OnScreen::Translation)])[0].heard,
            None
        );
        // Déjà dans la langue de la traduction : écrit une fois.
        translated(&mut t, APP, 1, "D'accord.", "d'accord", 3.0);
        let lines = shown_lines(&[view(&t, &[APP], OnScreen::WithOriginal)]);
        assert_eq!(lines[1].heard, None);
        // Chaîne locale : la phrase suivante s'entend pendant que la 2 se
        // traduit ; son début ne se montre pas au-dessus de la 2.
        let heard = |id, text: &str| SttEvent::OriginalPartial {
            id: Some(id),
            text: text.into(),
        };
        t.apply(APP, &heard(2, "Then we left"), 4.0);
        let partial = SttEvent::Partial {
            id: 2,
            text: "Puis nous".into(),
        };
        t.apply(APP, &partial, 4.2);
        let newest = |t: &Transcript| {
            let lines = shown_lines(&[view(t, &[APP], OnScreen::WithOriginal)]);
            lines.last().and_then(|l| l.heard.clone())
        };
        assert_eq!(newest(&t).as_deref(), Some("Then we left"));
        t.apply(APP, &heard(3, "and came back"), 4.4);
        assert_eq!(newest(&t), None);
    }

    fn quiet(text: SharedTranscript) -> Shown {
        Shown {
            text,
            own: false,
            tracks: vec![(THEM, None)],
            switch: ScreenSwitch::default(),
            since: 0.0,
            t0: Instant::now(),
            report: Box::new(|_| {}),
        }
    }

    /// La dernière page s'en va pendant qu'une autre arrive : chacune son
    /// tour, et la nouvelle garde son fil de lecture.
    #[test]
    fn a_page_arriving_while_the_last_one_leaves_keeps_the_screen() {
        let screen = Screen::default();
        let text = SharedTranscript::default();
        for _ in 0..5 {
            let leaving = screen.show(quiet(text.clone()));
            let gone = std::thread::spawn(move || drop(leaving));
            let staying = screen.show(quiet(text.clone()));
            gone.join().unwrap();
            {
                let state = screen.state();
                assert_eq!(state.shown.len(), 1);
                assert!(state.feed.is_some());
            }
            drop(staying);
            assert!(screen.state().feed.is_none());
        }
    }

    /// L'assistant tient l'écran : une traduction relancée (sa page part,
    /// puis revient) ne le lui retire pas, et il n'y montre rien.
    #[test]
    fn the_assistant_keeps_the_screen_while_pages_come_and_go() {
        let screen = Screen::default();
        let kept = screen.keep();
        let page = screen.show(quiet(SharedTranscript::default()));
        drop(page);
        assert_eq!(screen.state().shown.len(), 1);
        assert!(screen.state().feed.is_some());
        assert!(lines_of(&screen.snapshot()).0.is_empty());
        drop(kept);
        assert!(screen.state().feed.is_none());
    }

    fn snap(own: bool, tracks: &[(Track, &str)], mode: OnScreen) -> Snap {
        Snap {
            id: 0,
            text: SharedTranscript::default(),
            own,
            tracks: tracks
                .iter()
                .map(|(t, k)| (*t, Some((*k).to_owned())))
                .collect(),
            mode,
            since: 0.0,
            now: 0.0,
        }
    }

    #[test]
    fn a_sound_shown_by_a_flow_is_not_shown_again_by_the_conversation() {
        let conversation = |mode| snap(false, &[(THEM, "app:zoom"), (ME, "micro:usb")], mode);
        let app = |mode| snap(true, &[(APP, "app:zoom")], mode);
        // La traduction de l'appli à l'écran : la Conversation ne montre
        // plus que le micro.
        assert_eq!(
            shown_tracks(&[
                conversation(OnScreen::Translation),
                app(OnScreen::Translation)
            ]),
            [vec![ME], vec![APP]]
        );
        // L'appli sans écran : la Conversation montre tout ce qu'elle écrit.
        assert_eq!(
            shown_tracks(&[conversation(OnScreen::Translation), app(OnScreen::Off)]),
            [vec![THEM, ME], vec![]]
        );
        // La Conversation sans écran : seulement l'appli.
        assert_eq!(
            shown_tracks(&[conversation(OnScreen::Off), app(OnScreen::WithOriginal)]),
            [vec![], vec![APP]]
        );
        // Une autre appli : chacune la sienne.
        let other = snap(true, &[(APP, "app:firefox")], OnScreen::Translation);
        assert_eq!(
            shown_tracks(&[conversation(OnScreen::Translation), other]),
            [vec![THEM, ME], vec![APP]]
        );
    }
}
