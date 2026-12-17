//! Plusieurs interlocuteurs dans un même son (une visio mélange tous les
//! participants) : chaque phrase reçoit une empreinte de voix, regroupée au
//! fil de l'eau avec les voix déjà rencontrées. Règles mesurées au spike S-j
//! (3 à 8 voix, son direct ou passé par Opus : 97,3 à 99,2 % de la parole
//! attribuée à la bonne voix) :
//!
//! - même voix si le cosinus avec le centre d'une voix atteint [`THRESHOLD`] ;
//! - une phrase de moins de [`MIN_NEW_SECONDS`] ne crée jamais de voix et ne
//!   déplace pas le centre de celle qu'on lui donne (empreinte peu fiable) ;
//! - pas de fusion de voix (essayée : elle réunit parfois deux vraies voix) ;
//! - une voix n'est confirmée qu'après [`CONFIRM_SECONDS`] de parole : les
//!   voix « fantômes » des essais ne dépassaient pas 3 s.

use std::ops::Range;

use crate::stt::STT_RATE;

pub const THRESHOLD: f32 = 0.5;
pub const MIN_NEW_SECONDS: f64 = 1.0;
pub const CONFIRM_SECONDS: f64 = 5.0;
/// Poids maximal d'une phrase dans le centre d'une voix (s).
const WEIGHT_CAP: f64 = 4.0;

struct Centre {
    /// Somme des empreintes (normalisées), pondérées par la durée.
    sum: Vec<f32>,
    /// Parole attribuée à la voix (s).
    seconds: f64,
    confirmed: bool,
}

/// Voix attribuée à une phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assignment {
    /// Numéro interne de la voix (ordre d'apparition, fantômes compris).
    pub cluster: u32,
    /// La voix vient d'atteindre [`CONFIRM_SECONDS`].
    pub confirmed_now: bool,
}

#[derive(Default)]
pub struct Clusters {
    centres: Vec<Centre>,
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (norm(a) * norm(b))
}

impl Clusters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attribue une phrase de `seconds` secondes, d'empreinte `embedding`.
    pub fn assign(&mut self, embedding: &[f32], seconds: f64) -> Assignment {
        let best = self
            .centres
            .iter()
            .enumerate()
            .filter(|(_, c)| c.sum.iter().any(|x| *x != 0.0))
            .map(|(i, c)| (i, cosine(embedding, &c.sum)))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let pick = match best {
            Some((i, score)) if score >= THRESHOLD || seconds < MIN_NEW_SECONDS => i,
            _ => {
                self.centres.push(Centre {
                    sum: vec![0.0; embedding.len()],
                    seconds: 0.0,
                    confirmed: false,
                });
                self.centres.len() - 1
            }
        };
        let centre = &mut self.centres[pick];
        let empty = centre.sum.iter().all(|x| *x == 0.0);
        if seconds >= MIN_NEW_SECONDS || empty {
            let weight = seconds.min(WEIGHT_CAP) as f32;
            centre
                .sum
                .iter_mut()
                .zip(embedding)
                .for_each(|(c, x)| *c += x * weight);
        }
        centre.seconds += seconds;
        let confirmed_now = !centre.confirmed && centre.seconds >= CONFIRM_SECONDS;
        centre.confirmed |= confirmed_now;
        Assignment {
            cluster: pick as u32,
            confirmed_now,
        }
    }

    /// Voix confirmées.
    pub fn confirmed(&self) -> usize {
        self.centres.iter().filter(|c| c.confirmed).count()
    }
}

/// Pas du suivi des voix (échantillons) : 10 ms à 16 kHz.
const FRAME: usize = 160;
/// Parole d'une voix qui vaut une coupure du texte (échantillons) : 0,3 s.
const MIN_TURN: usize = 4800;

/// Tours de parole d'un modèle qui suit les voix en continu (Nemotron 3
/// Diarization). Quand deux voix se chevauchent, celle qui parlait déjà garde
/// la parole : un mot glissé par un autre ne coupe pas sa phrase en deux.
#[derive(Default)]
pub struct Turns {
    /// Parole à une seule voix, dans l'ordre.
    runs: Vec<(Range<usize>, u32)>,
    heard: usize,
    /// Parole de chaque voix (échantillons).
    spoken: Vec<usize>,
}

impl Turns {
    /// Son écouté (échantillons du flux).
    pub fn heard(&self) -> usize {
        self.heard
    }

    /// `spans` : parole de chaque voix dans `self.heard()..upto`. Rend la
    /// parole nouvelle, une voix à la fois.
    pub fn update(
        &mut self,
        spans: &[(Range<usize>, u32)],
        upto: usize,
    ) -> Vec<(Range<usize>, Assignment)> {
        let mut current = self
            .runs
            .last()
            .filter(|(r, _)| r.end == self.heard)
            .map(|(_, voice)| *voice);
        let mut new: Vec<(Range<usize>, u32)> = Vec::new();
        while self.heard < upto {
            let end = (self.heard + FRAME).min(upto);
            let active = || spans.iter().filter(|(r, _)| r.contains(&self.heard));
            if !active().any(|(_, voice)| Some(*voice) == current) {
                current = active()
                    .min_by_key(|(r, _)| r.start)
                    .map(|(_, voice)| *voice);
            }
            if let Some(voice) = current {
                match new.last_mut() {
                    Some((r, v)) if *v == voice && r.end == self.heard => r.end = end,
                    _ => new.push((self.heard..end, voice)),
                }
            }
            self.heard = end;
        }
        let confirm = (CONFIRM_SECONDS * f64::from(STT_RATE)) as usize;
        new.into_iter()
            .map(|(range, voice)| {
                match self.runs.last_mut() {
                    Some((r, v)) if *v == voice && r.end == range.start => r.end = range.end,
                    _ => self.runs.push((range.clone(), voice)),
                }
                let i = voice as usize;
                if self.spoken.len() <= i {
                    self.spoken.resize(i + 1, 0);
                }
                let before = self.spoken[i];
                self.spoken[i] += range.len();
                let at = Assignment {
                    cluster: voice,
                    confirmed_now: before < confirm && self.spoken[i] >= confirm,
                };
                (range, at)
            })
            .collect()
    }

    /// `range` coupée là où la voix change, au milieu de la pause s'il y en a
    /// une ; moins de 0,3 s d'une voix ne compte pas.
    pub fn cut(&self, range: Range<usize>) -> Vec<Range<usize>> {
        let first = self.runs.partition_point(|(r, _)| r.end <= range.start);
        // Parole de suite d'une même voix : (étendue, parole, voix).
        let mut turns: Vec<(Range<usize>, usize, u32)> = Vec::new();
        let add = |r: Range<usize>, spoken: usize, voice: u32, turns: &mut Vec<_>| match turns
            .last_mut()
        {
            Some((t, s, v)) if *v == voice => {
                let t: &mut Range<usize> = t;
                t.end = r.end;
                *s += spoken;
            }
            _ => turns.push((r, spoken, voice)),
        };
        for (r, voice) in self.runs[first..]
            .iter()
            .take_while(|(r, _)| r.start < range.end)
        {
            let r = r.start.max(range.start)..r.end.min(range.end);
            let spoken = r.len();
            add(r, spoken, *voice, &mut turns);
        }
        let mut kept: Vec<(Range<usize>, usize, u32)> = Vec::new();
        for (r, spoken, voice) in turns {
            if spoken >= MIN_TURN {
                add(r, spoken, voice, &mut kept);
            }
        }
        let mut out = Vec::new();
        let mut start = range.start;
        for pair in kept.windows(2) {
            let at = pair[0].0.end.midpoint(pair[1].0.start);
            out.push(start..at);
            start = at;
        }
        out.push(start..range.end);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = STT_RATE as usize;

    #[test]
    fn the_voice_already_speaking_keeps_the_floor() {
        let mut t = Turns::default();
        // La voix 1 glisse un mot pendant que la voix 0 parle, puis répond.
        let spans = [(0..3 * S, 0), (S..S + S / 2, 1), (3 * S - S / 5..4 * S, 1)];
        let new = t.update(&spans, 4 * S);
        let runs: Vec<_> = new.iter().map(|(r, a)| (r.clone(), a.cluster)).collect();
        assert_eq!(runs, [(0..3 * S, 0), (3 * S..4 * S, 1)]);
        assert_eq!(t.cut(0..4 * S), [0..3 * S, 3 * S..4 * S]);
        assert_eq!(t.heard(), 4 * S);
    }

    #[test]
    fn turns_grow_from_one_update_to_the_next() {
        let mut t = Turns::default();
        t.update(&[(0..2 * S, 0)], 2 * S);
        // La plage ouverte continue ; une autre voix arrivée plus tard attend.
        let new = t.update(&[(0..4 * S, 0), (S..4 * S, 1)], 4 * S);
        assert_eq!(new.len(), 1);
        assert_eq!((new[0].0.clone(), new[0].1.cluster), (2 * S..4 * S, 0));
        assert!(!new[0].1.confirmed_now);
        assert!(t.update(&[(0..6 * S, 0)], 6 * S)[0].1.confirmed_now);
        assert!(!t.update(&[(0..7 * S, 0)], 7 * S)[0].1.confirmed_now);
        assert_eq!(t.cut(S..6 * S), std::slice::from_ref(&(S..6 * S)));
    }

    #[test]
    fn text_is_cut_in_the_pause_and_never_for_a_blip() {
        let mut t = Turns::default();
        let spans = [
            (0..S, 0),
            (S..S + S / 10, 1),
            (S + S / 10..2 * S, 0),
            (3 * S..4 * S, 1),
        ];
        t.update(&spans, 5 * S);
        assert_eq!(t.cut(0..5 * S), [0..2 * S + S / 2, 2 * S + S / 2..5 * S]);
        // Rien d'entendu : phrase entière.
        assert_eq!(t.cut(8 * S..9 * S), std::slice::from_ref(&(8 * S..9 * S)));
    }

    fn voice(axis: usize, noise: f32) -> Vec<f32> {
        let mut v = vec![noise; 4];
        v[axis] = 1.0;
        v
    }

    #[test]
    fn distinct_voices_get_distinct_clusters() {
        let mut c = Clusters::new();
        assert_eq!(c.assign(&voice(0, 0.1), 2.0).cluster, 0);
        assert_eq!(c.assign(&voice(1, 0.1), 2.0).cluster, 1);
        assert_eq!(c.assign(&voice(0, 0.2), 1.5).cluster, 0);
        assert_eq!(c.assign(&voice(1, 0.0), 3.0).cluster, 1);
        assert_eq!(c.assign(&voice(2, 0.1), 2.0).cluster, 2);
    }

    #[test]
    fn a_short_phrase_never_creates_a_voice_nor_moves_a_centre() {
        let mut c = Clusters::new();
        c.assign(&voice(0, 0.0), 2.0);
        // Voix inconnue mais phrase courte : donnée à la voix la plus proche.
        assert_eq!(c.assign(&voice(1, 0.0), 0.6).cluster, 0);
        // Le centre n'a pas bougé : une phrase longue de la voix 1 en crée une.
        assert_eq!(c.assign(&voice(1, 0.0), 1.2).cluster, 1);
        // Première phrase de la session, même courte : elle ouvre une voix.
        let mut c = Clusters::new();
        assert_eq!(c.assign(&voice(3, 0.0), 0.5).cluster, 0);
    }

    #[test]
    fn a_voice_is_confirmed_after_five_seconds() {
        let mut c = Clusters::new();
        assert!(!c.assign(&voice(0, 0.0), 2.0).confirmed_now);
        assert!(!c.assign(&voice(0, 0.0), 2.5).confirmed_now);
        assert_eq!(c.confirmed(), 0);
        assert!(c.assign(&voice(0, 0.0), 0.8).confirmed_now);
        assert!(!c.assign(&voice(0, 0.0), 3.0).confirmed_now);
        assert_eq!(c.confirmed(), 1);
    }
}
