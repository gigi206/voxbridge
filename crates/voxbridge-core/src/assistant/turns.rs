//! Où en est la parole de chacun : qui parle, et si son texte est à jour.

use crate::transcript::{Track, Transcript, Voice};

/// Le dernier segment d'une voix couvre sa dernière fin de parole locale
/// s'il finit au plus tant avant (les fins des moteurs sont recalées sur
/// Silero, [`Transcript`]).
const END_TOLERANCE: f64 = 0.3;

/// Pistes d'une voix : sa voie de la Conversation et sa traduction (« Ma
/// voix », une appli).
pub(super) fn tracks_of(voice: Voice) -> [Track; 2] {
    [Track::Conversation(voice), Track::Flow(voice)]
}

/// La piste a une détection locale de la parole (Silero, voie de la
/// Conversation) : elle a signalé une prise de parole depuis que son
/// écrivain a commencé (un écrivain qui s'arrête l'efface). Sinon (un flux
/// traduit, Silero absent), sa parole se lit dans son texte.
pub(super) fn detects_speech(t: &Transcript, track: Track) -> bool {
    t.speaking(track).is_some() || t.last_speech_end(track).is_some()
}

/// Arrivée de la dernière phrase définitive de `track`.
pub(super) fn last_final(t: &Transcript, track: Track) -> Option<f64> {
    t.entries()
        .iter()
        .filter(|e| e.track == track && !e.provisional)
        .map(|e| e.arrived)
        .reduce(f64::max)
}

/// Texte en cours sur `track` : une phrase pas finie, de l'entendu, ou de
/// l'entendu fini dont la traduction n'est pas encore arrivée (la chaîne
/// locale efface l'entendu d'une phrase dès qu'elle est finie, sa traduction
/// suit). Une phrase provisoire attend sa réécriture, qui ne peut manquer
/// que jusqu'à la phrase définitive suivante.
pub(super) fn text_pending(t: &Transcript, track: Track) -> bool {
    let heard_since = t
        .last_heard(track)
        .is_some_and(|heard| last_final(t, track).is_none_or(|end| heard > end));
    heard_since
        || t.partial(track).is_some_and(|p| !p.text.trim().is_empty())
        || t.original_partial(track).is_some()
}

/// La transcription de `track` est à jour : elle ne parle pas, pas de texte
/// provisoire, et son dernier segment va jusqu'à sa dernière fin de parole.
/// Juste après la fin, le partiel du dernier segment peut ne pas être encore
/// là (1 à 2 s de retard en E1) : l'absence de partiel ne suffit pas.
pub(super) fn track_settled(t: &Transcript, track: Track) -> bool {
    if t.speaking(track).is_some() || t.partial(track).is_some() {
        return false;
    }
    let Some(end) = t.last_speech_end(track) else {
        // Sans détection locale de la parole : plus rien en cours.
        return !text_pending(t, track);
    };
    t.entries()
        .iter()
        .rev()
        .find(|e| e.track == track)
        .is_some_and(|e| e.end.map_or(e.arrived >= end, |x| x >= end - END_TOLERANCE))
}

/// La transcription de `voice` est à jour sur chacune de ses pistes.
pub(super) fn settled(t: &Transcript, voice: Voice) -> bool {
    tracks_of(voice)
        .into_iter()
        .all(|track| track_settled(t, track))
}

/// La dernière prise de parole de `track` a du texte. Les fins de parole
/// locales que son dernier segment ne couvre pas (segments vides compris :
/// toux, bruit) attendent leur transcription. S'il n'y en a qu'une, plus
/// éventuellement la parole en cours (le texte provisoire suit la parole de 1
/// à 2 s, E1), le texte provisoire en tient lieu ; s'il y en a davantage, la
/// transcription a du retard et son texte provisoire est celui d'une prise de
/// parole plus ancienne (essai de bout en bout du 2026-10-20 : Gemini muet
/// 80 s, puis tous les textes d'un coup). Sans détection locale : un texte en
/// cours, ou plus rien d'entendu depuis la dernière phrase (une piste qui n'a
/// rien entendu n'attend rien).
pub(super) fn track_current_text(t: &Transcript, track: Track) -> bool {
    let has_partial = || t.partial(track).is_some_and(|p| !p.text.trim().is_empty());
    if !detects_speech(t, track) {
        return t.last_heard(track).is_none_or(|heard| {
            let last = t.entries().iter().rev().find(|e| e.track == track);
            has_partial()
                || t.original_partial(track).is_none() && last.is_some_and(|e| e.arrived >= heard)
        });
    }
    let covered = t
        .entries()
        .iter()
        .rev()
        .find(|e| e.track == track)
        .map_or(f64::NEG_INFINITY, |e| e.end.unwrap_or(e.arrived));
    let uncovered = t
        .speech_ends(track)
        .iter()
        .filter(|&&end| end > covered + END_TOLERANCE)
        .count();
    let speaking = t.speaking(track).is_some();
    match (uncovered, speaking) {
        (0, false) => true,
        (0 | 1, _) => has_partial(),
        _ => false,
    }
}

/// La dernière prise de parole de l'interlocuteur a du texte, sur chacune
/// de ses pistes.
pub(super) fn current_text(t: &Transcript) -> bool {
    tracks_of(Voice::Them)
        .into_iter()
        .all(|track| track_current_text(t, track))
}

/// Fin de la dernière réplique de `track` : sa dernière fin de parole locale,
/// ou celle des phrases commencées depuis (un « Non. » trop court pour la
/// détection, que le moteur écrit). Segments vides compris : une phrase
/// provisoire, coupée ensuite entre deux voix, garde la même fin.
fn last_end(t: &Transcript, track: Track) -> Option<f64> {
    let heard = t.last_speech_end(track)?;
    let since = || {
        t.entries()
            .iter()
            .rev()
            .take_while(|e| e.at() > heard)
            .filter(|e| e.track == track && e.start.is_some())
    };
    if since().all(|e| e.text.trim().is_empty()) {
        return Some(heard);
    }
    since()
        .filter_map(|e| e.end)
        .reduce(f64::max)
        .or(Some(heard))
}

/// Où en est la parole d'une piste de l'interlocuteur.
#[derive(Debug, Clone, Copy)]
pub(super) struct Turn {
    pub(super) track: Track,
    speaking: bool,
    /// Fin de sa dernière réplique.
    end: Option<f64>,
    pub(super) readiness: Readiness,
}

impl Turn {
    /// `delay` : attente après la fin d'une réplique ([`ANTICIPATION_DELAY`]).
    pub(super) fn of(t: &Transcript, track: Track, delay: f64) -> Self {
        if detects_speech(t, track) {
            return Self {
                track,
                speaking: t.speaking(track).is_some(),
                end: last_end(t, track),
                readiness: if t.translating(track) {
                    Readiness::Settled
                } else {
                    Readiness::AfterEnd { delay }
                },
            };
        }
        // Sans détection : la réplique se termine à l'arrivée de sa dernière
        // phrase définitive (sa traduction), si rien ne suit dans le délai.
        Self {
            track,
            speaking: text_pending(t, track),
            end: last_final(t, track),
            readiness: Readiness::AfterEnd { delay },
        }
    }

    /// Texte assez sûr, à `now`, pour calculer la réponse d'avance.
    pub(super) fn ready(&self, t: &Transcript, now: f64) -> bool {
        match (self.readiness, self.end) {
            (_, None) => false,
            (Readiness::AfterEnd { delay }, Some(end)) => now >= end + delay && current_text(t),
            (Readiness::Settled, Some(_)) => track_settled(t, self.track),
        }
    }
}

/// La parole de l'interlocuteur, ses pistes réunies (la Conversation et la
/// traduction d'une appli se passent la main sur un même son, ou en écoutent
/// deux) : il parle si l'une parle ; sa réplique est celle de la piste qui
/// parle, sinon de celle qui a fini en dernier.
pub(super) struct Them {
    pub(super) speaking: bool,
    pub(super) current: Turn,
}

impl Them {
    pub(super) fn of(t: &Transcript, delay: f64) -> Self {
        let turns = tracks_of(Voice::Them).map(|track| Turn::of(t, track, delay));
        let rank = |turn: &Turn| {
            if turn.speaking {
                f64::INFINITY
            } else {
                turn.end.unwrap_or(f64::NEG_INFINITY)
            }
        };
        let [first, second] = turns;
        Self {
            speaking: first.speaking || second.speaking,
            current: if rank(&second) > rank(&first) {
                second
            } else {
                first
            },
        }
    }

    /// Fin de sa dernière réplique, et sa piste.
    pub(super) fn end(&self) -> Option<(Track, f64)> {
        self.current.end.map(|end| (self.current.track, end))
    }
}

/// Quand le texte de la dernière réplique d'une piste de l'interlocuteur
/// est assez sûr pour calculer la réponse d'avance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Readiness {
    /// Texte du moment (partiel compris), `delay` s après la fin de la
    /// réplique ([`ANTICIPATION_DELAY`]).
    AfterEnd { delay: f64 },
    /// Texte terminé ([`track_settled`]) : sous-titres traduits, dont le
    /// texte suit la parole de plusieurs secondes.
    Settled,
}
