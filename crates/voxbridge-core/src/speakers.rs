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

#[cfg(test)]
mod tests {
    use super::*;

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
