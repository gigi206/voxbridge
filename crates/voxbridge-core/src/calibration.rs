//! Réglage automatique du seuil d'un modèle de décision : le modèle juge un
//! jeu d'essai étiqueté (`data/calibration.tsv` : répliques à garder et
//! répliques courantes de nos dialogues écrits, jamais une conversation
//! réelle) ; le seuil retenu est le plus haut qui garde toutes les répliques
//! à garder (« seuil sûr »), avec une marge. C'est la règle qui a donné à la
//! main 0,30 pour d3-mini (seuil sûr 0,44 sur les essais E7).

use crate::assistant::triage_text;

const DATA: &str = include_str!("../data/calibration.tsv");

/// Seuil = seuil sûr × marge (0,44 × 0,7 → 0,30 pour d3-mini).
pub const MARGIN: f64 = 0.7;
/// Bornes du seuil (celles du réglage à la main).
pub const MIN_THRESHOLD: u8 = 5;
pub const MAX_THRESHOLD: u8 = 90;

/// Réplique du jeu d'essai.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// À garder (question, affirmation à vérifier) ; sinon échange courant.
    pub keep: bool,
    /// Texte envoyé au modèle, comme pendant le tri.
    pub state: String,
    /// La réplique seule (pour dire laquelle fixe le seuil).
    pub text: String,
}

/// Le jeu d'essai.
pub fn samples() -> Vec<Sample> {
    DATA.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let context: Vec<(&str, &str)> = f[3..].chunks(2).map(|c| (c[0], c[1])).collect();
            Sample {
                keep: f[0] == "1",
                state: triage_text(&context, f[1], f[2]),
                text: f[2].to_owned(),
            }
        })
        .collect()
}

/// Résultat d'un réglage.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    /// Plus basse probabilité d'une réplique à garder.
    pub safe: f64,
    /// Seuil retenu, en centièmes.
    pub threshold: u8,
    /// Réplique à garder la plus basse.
    pub lowest: String,
    /// Répliques courantes écartées au seuil retenu, sur le total.
    pub ordinary_skipped: usize,
    pub ordinary: usize,
    /// Répliques à garder que le seuil retenu écarterait (seuil plancher
    /// au-dessus du seuil sûr) : à ne pas appliquer.
    pub lost: usize,
}

impl Calibration {
    /// Le modèle sépare mal : il perdrait des répliques à garder, ou il
    /// écarte moins de la moitié des courantes (le tri économiserait peu).
    pub fn weak(&self) -> bool {
        self.lost > 0 || self.ordinary_skipped * 2 < self.ordinary
    }
}

/// Seuil d'après les probabilités `scores` données aux `samples` (même ordre).
pub fn calibrate(samples: &[Sample], scores: &[f64]) -> Calibration {
    let (lowest, safe) = samples
        .iter()
        .zip(scores)
        .filter(|(s, _)| s.keep)
        .map(|(s, &p)| (s.text.clone(), p))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or_default();
    let threshold = ((safe * MARGIN * 100.0).floor() as u8).clamp(MIN_THRESHOLD, MAX_THRESHOLD);
    let cut = f64::from(threshold) / 100.0;
    let lost = samples
        .iter()
        .zip(scores)
        .filter(|(s, p)| s.keep && **p < cut)
        .count();
    let ordinary: Vec<f64> = samples
        .iter()
        .zip(scores)
        .filter(|(s, _)| !s.keep)
        .map(|(_, &p)| p)
        .collect();
    Calibration {
        safe,
        threshold,
        lowest,
        ordinary_skipped: ordinary.iter().filter(|&&p| p < cut).count(),
        ordinary: ordinary.len(),
        lost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_set_is_labelled_and_worded_as_measured() {
        let s = samples();
        assert_eq!(s.len(), 93);
        assert_eq!(s.iter().filter(|x| x.keep).count(), 49);
        assert_eq!(
            s[0].state,
            "Conversation en cours (transcription automatique) :\n\
             Interlocuteur : On fait le point sur le projet du client, si tu as cinq minutes.\n\
             Moi : Oui, vas-y, je t'écoute.\n\
             \n\
             Nouvelle réplique, de Interlocuteur : « La tour Eiffel mesure cinq cents mètres. »"
        );
    }

    #[test]
    fn the_threshold_is_the_safe_one_with_a_margin() {
        let s = samples();
        // Toutes les à garder à 0,9 sauf une à 0,44 ; courantes à 0,05 sauf une à 0,5.
        let low = s.iter().position(|x| x.keep).unwrap();
        let high = s.iter().position(|x| !x.keep).unwrap();
        let scores: Vec<f64> = s
            .iter()
            .enumerate()
            .map(|(i, x)| match (i, x.keep) {
                (i, _) if i == low => 0.44,
                (i, _) if i == high => 0.5,
                (_, true) => 0.9,
                (_, false) => 0.05,
            })
            .collect();
        let c = calibrate(&s, &scores);
        assert_eq!((c.threshold, c.safe), (30, 0.44));
        assert_eq!(c.lowest, s[low].text);
        assert_eq!((c.ordinary_skipped, c.ordinary, c.lost), (43, 44, 0));
        assert!(!c.weak());
        // Un modèle qui ne sépare pas : le seuil plancher perdrait tout.
        let flat = calibrate(&s, &vec![0.02; s.len()]);
        assert_eq!((flat.threshold, flat.lost), (MIN_THRESHOLD, 49));
        assert!(flat.weak());
    }
}
