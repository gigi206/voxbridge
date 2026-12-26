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
//!
//! Les voix d'une voie vivent dans la séance : une relance les retrouve
//! (même centre pour les empreintes par phrase ; [`Bridge`] pour un suivi en
//! continu, qui renumérote de zéro à chaque démarrage).

use std::ops::Range;

use crate::stt::STT_RATE;

pub const THRESHOLD: f32 = 0.5;
pub const MIN_NEW_SECONDS: f64 = 1.0;
pub const CONFIRM_SECONDS: f64 = 5.0;
/// Poids maximal d'une phrase dans le centre d'une voix (s).
const WEIGHT_CAP: f64 = 4.0;

#[derive(Debug, Default)]
struct Centre {
    /// Somme des empreintes (normalisées), pondérées par la durée ; vide :
    /// voix sans empreinte (suivi en continu sans modèle d'empreinte).
    sum: Vec<f32>,
    /// Parole attribuée à la voix (s).
    seconds: f64,
    confirmed: bool,
}

impl Centre {
    /// Ajoute l'empreinte de `seconds` de parole (poids plafonné).
    fn add(&mut self, print: &[f32], seconds: f64) {
        if self.sum.is_empty() {
            self.sum = vec![0.0; print.len()];
        }
        let weight = seconds.min(WEIGHT_CAP) as f32;
        self.sum
            .iter_mut()
            .zip(print)
            .for_each(|(c, x)| *c += x * weight);
    }

    /// La voix a une empreinte.
    fn heard(&self) -> bool {
        self.sum.iter().any(|x| *x != 0.0)
    }
}

/// Voix attribuée à une phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assignment {
    /// Numéro interne de la voix (ordre d'apparition, fantômes compris).
    pub cluster: u32,
    /// La voix vient d'atteindre [`CONFIRM_SECONDS`].
    pub confirmed_now: bool,
}

#[derive(Debug, Default)]
pub struct Clusters {
    centres: Vec<Centre>,
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (norm(a) * norm(b))
}

impl Clusters {
    /// Attribue une phrase de `seconds` secondes, d'empreinte `embedding`.
    pub fn assign(&mut self, embedding: &[f32], seconds: f64) -> Assignment {
        let best = self
            .centres
            .iter()
            .enumerate()
            .filter(|(_, c)| c.heard())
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
        if seconds >= MIN_NEW_SECONDS || !centre.heard() {
            centre.add(embedding, seconds);
        }
        centre.seconds += seconds;
        let confirmed_now = !centre.confirmed && centre.seconds >= CONFIRM_SECONDS;
        centre.confirmed |= confirmed_now;
        Assignment {
            cluster: pick as u32,
            confirmed_now,
        }
    }

    /// Voix confirmée la plus proche de l'empreinte `print`, hors `taken` :
    /// la même personne, entendue avant une relance.
    pub fn recognize(&self, print: &[f32], taken: &[u32]) -> Option<u32> {
        self.centres
            .iter()
            .enumerate()
            .filter(|(i, c)| c.confirmed && c.heard() && !taken.contains(&(*i as u32)))
            .map(|(i, c)| (i, cosine(print, &c.sum)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, score)| *score >= THRESHOLD)
            .map(|(i, _)| i as u32)
    }

    /// Voix provisoire, sans empreinte ni confirmation : la parole d'une voix
    /// suivie pas encore reconnue s'écrit sous elle (« ? »).
    pub fn provisional(&mut self) -> u32 {
        self.centres.push(Centre::default());
        (self.centres.len() - 1) as u32
    }

    /// La voix `cluster` est confirmée (par un suivi en continu).
    pub fn confirm(&mut self, cluster: u32) {
        if let Some(centre) = self.centres.get_mut(cluster as usize) {
            centre.confirmed = true;
        }
    }

    /// Voix nouvelle, confirmée par un suivi en continu ; sans empreinte tant
    /// que [`Self::remember`] ne lui en donne pas.
    pub fn fresh(&mut self) -> u32 {
        let cluster = self.provisional();
        self.confirm(cluster);
        cluster
    }

    /// Empreinte `print` de `seconds` de parole de la voix `cluster`.
    pub fn remember(&mut self, cluster: u32, print: &[f32], seconds: f64) {
        if let Some(centre) = self.centres.get_mut(cluster as usize) {
            centre.add(print, seconds);
            centre.seconds += seconds;
        }
    }

    /// Empreinte (norme 1) et parole (s) de la voix la plus entendue.
    pub fn main(&self) -> Option<(Vec<f32>, f64)> {
        let centre = self
            .centres
            .iter()
            .filter(|c| c.heard())
            .max_by(|a, b| a.seconds.total_cmp(&b.seconds))?;
        let norm = centre.sum.iter().map(|x| x * x).sum::<f32>().sqrt();
        Some((
            centre.sum.iter().map(|x| x / norm).collect(),
            centre.seconds,
        ))
    }
}

const RATE: usize = STT_RATE as usize;
/// Pause qui sépare deux morceaux de parole d'une voix suivie : 0,3 s.
const JOIN: usize = RATE * 3 / 10;
/// Morceau de parole le plus long (une empreinte chacun) : 10 s.
const SEGMENT_MAX: usize = 10 * RATE;

/// Rattache les voix d'un suivi en continu (Nemotron 3 Diarization, qui
/// numérote de zéro à chaque démarrage) aux voix de la séance. Une voix
/// suivie confirmée est reconnue à l'empreinte de ses [`CONFIRM_SECONDS`]
/// premières secondes, ou devient une voix nouvelle ; en attendant, sa
/// parole s'écrit sous une voix provisoire (« ? », jamais sous une voisine),
/// qui passe ensuite sous la voix décidée. Deux voix d'une même relance ne
/// deviennent jamais une seule
/// (le suivi les a distinguées). En fin de relance, chaque voix laisse
/// l'empreinte de sa personne majoritaire (ses morceaux ≥ 1 s regroupés, le
/// plus gros groupe) : un suivi qui mêle deux personnes dans une voix n'en
/// salit pas la mémoire.
///
/// Essai `spike_voix_relance` (2026-12-19, conversations de 3, 6 et 8 voix
/// coupées en relances, son direct ou passé par Opus) : 74 décisions justes
/// sur 76 ; les 2 fausses suivent une voix que le suivi faisait glisser d'une
/// personne à l'autre.
#[derive(Debug, Default)]
pub struct Bridge {
    /// Empreintes possibles ; sinon une voix nouvelle par voix suivie, dès
    /// sa première parole.
    recognize: bool,
    /// Par numéro du suivi.
    voices: Vec<Followed>,
    /// Parole des voix rattachées, à écrire.
    out: Vec<(Range<usize>, Assignment)>,
}

/// Ce que les voix entendues font écrire dans la séance.
#[derive(Debug, Default)]
pub struct Settled {
    /// Parole et sa voix (confirmée à ce moment ou non).
    pub spans: Vec<(Range<usize>, Assignment)>,
    /// Voix provisoires reconnues, à remplacer : (provisoire, voix).
    pub same: Vec<(u32, u32)>,
}

impl Settled {
    pub fn extend(&mut self, other: Settled) {
        self.spans.extend(other.spans);
        self.same.extend(other.same);
    }
}

#[derive(Debug, Default)]
struct Followed {
    /// Voix de la séance, une fois reconnue ou déclarée nouvelle.
    id: Option<u32>,
    /// Voix provisoire de la séance d'ici là.
    provisional: Option<u32>,
    /// Parole pas encore écrite (et sa confirmation).
    held: Vec<(Range<usize>, bool)>,
    /// Son de ses premières secondes, pour la reconnaître.
    first: Vec<f32>,
    /// Empreinte de `first`, prise à la confirmation ; `Some(None)` :
    /// impossible.
    print: Option<Option<Vec<f32>>>,
    /// Morceau de parole en cours.
    segment: Option<Range<usize>>,
    /// Empreintes de ses morceaux finis.
    own: Clusters,
}

/// Morceau de parole fini : son empreinte rejoint celles de sa voix.
fn learn_from(
    own: &mut Clusters,
    segment: Range<usize>,
    audio: &impl Fn(Range<usize>) -> Vec<f32>,
    embed: &impl Fn(&[f32]) -> Option<Vec<f32>>,
) {
    let seconds = segment.len() as f64 / RATE as f64;
    if seconds >= MIN_NEW_SECONDS
        && let Some(print) = embed(&audio(segment))
    {
        own.assign(&print, seconds);
    }
}

impl Bridge {
    /// `recognize` : un modèle d'empreinte est là.
    pub fn new(recognize: bool) -> Self {
        Self {
            recognize,
            ..Self::default()
        }
    }

    /// Parole attribuée par le suivi, qui a écouté jusqu'à `upto`. `audio` :
    /// son d'une plage du flux ; `embed` : empreinte d'un son. Les empreintes
    /// se calculent ici, hors de la séance.
    pub fn listen(
        &mut self,
        heard: &[(Range<usize>, Assignment)],
        upto: usize,
        audio: impl Fn(Range<usize>) -> Vec<f32>,
        embed: impl Fn(&[f32]) -> Option<Vec<f32>>,
    ) {
        let first = (CONFIRM_SECONDS * RATE as f64) as usize;
        for (range, at) in heard {
            let i = at.cluster as usize;
            if self.voices.len() <= i {
                self.voices.resize_with(i + 1, Followed::default);
            }
            let voice = &mut self.voices[i];
            if self.recognize {
                if let Some(segment) = voice.segment.as_mut().filter(|s| {
                    range.start <= s.end + JOIN && range.end.saturating_sub(s.start) <= SEGMENT_MAX
                }) {
                    segment.end = range.end;
                } else if let Some(done) = voice.segment.replace(range.clone()) {
                    learn_from(&mut voice.own, done, &audio, &embed);
                }
                if voice.id.is_none() && voice.first.len() < first {
                    voice.first.extend(audio(range.clone()));
                    voice.first.truncate(first);
                }
                if at.confirmed_now && voice.id.is_none() {
                    voice.print = Some(embed(&voice.first));
                }
            }
            match voice.id {
                Some(cluster) => self.out.push((
                    range.clone(),
                    Assignment {
                        cluster,
                        confirmed_now: at.confirmed_now,
                    },
                )),
                None => voice.held.push((range.clone(), at.confirmed_now)),
            }
        }
        for voice in &mut self.voices {
            if let Some(done) = voice.segment.take_if(|s| s.end + JOIN < upto) {
                learn_from(&mut voice.own, done, &audio, &embed);
            }
        }
    }

    /// Fin du son : les morceaux en cours sont finis.
    pub fn end(
        &mut self,
        audio: impl Fn(Range<usize>) -> Vec<f32>,
        embed: impl Fn(&[f32]) -> Option<Vec<f32>>,
    ) {
        self.listen(&[], usize::MAX, audio, embed);
    }

    /// Décide des voix confirmées avec `known`, les voix de la séance ; rend
    /// la parole à écrire, avec les numéros de la séance.
    pub fn settle(&mut self, known: &mut Clusters) -> Settled {
        let recognize = self.recognize;
        let mut taken: Vec<u32> = self.voices.iter().filter_map(|v| v.id).collect();
        let mut settled = Settled {
            spans: std::mem::take(&mut self.out),
            same: Vec::new(),
        };
        for voice in &mut self.voices {
            if voice.id.is_some() || voice.held.is_empty() {
                continue;
            }
            let decided = match (recognize, voice.print.take()) {
                (false, _) => Some(known.fresh()),
                // Pas encore confirmée.
                (true, None) => None,
                (true, Some(print)) => Some(
                    match (
                        print.and_then(|p| known.recognize(&p, &taken)),
                        voice.provisional,
                    ) {
                        (Some(id), provisional) => {
                            settled.same.extend(provisional.map(|p| (p, id)));
                            id
                        }
                        (None, Some(p)) => {
                            known.confirm(p);
                            p
                        }
                        (None, None) => known.fresh(),
                    },
                ),
            };
            let cluster = match decided {
                Some(id) => {
                    taken.push(id);
                    voice.id = Some(id);
                    voice.first = Vec::new();
                    id
                }
                None => *voice.provisional.get_or_insert_with(|| known.provisional()),
            };
            settled
                .spans
                .extend(voice.held.drain(..).map(|(range, confirmed_now)| {
                    (
                        range,
                        Assignment {
                            cluster,
                            confirmed_now,
                        },
                    )
                }));
        }
        settled
    }

    /// Fin de la relance : chaque voix rattachée laisse à `known`
    /// l'empreinte de sa personne majoritaire.
    pub fn learn(self, known: &mut Clusters) {
        for voice in self.voices {
            if let (Some(id), Some((print, seconds))) = (voice.id, voice.own.main()) {
                known.remember(id, &print, seconds);
            }
        }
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

    impl Clusters {
        /// Voix confirmées.
        fn confirmed(&self) -> usize {
            self.centres.iter().filter(|c| c.confirmed).count()
        }
    }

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
        let mut c = Clusters::default();
        assert_eq!(c.assign(&voice(0, 0.1), 2.0).cluster, 0);
        assert_eq!(c.assign(&voice(1, 0.1), 2.0).cluster, 1);
        assert_eq!(c.assign(&voice(0, 0.2), 1.5).cluster, 0);
        assert_eq!(c.assign(&voice(1, 0.0), 3.0).cluster, 1);
        assert_eq!(c.assign(&voice(2, 0.1), 2.0).cluster, 2);
    }

    #[test]
    fn a_short_phrase_never_creates_a_voice_nor_moves_a_centre() {
        let mut c = Clusters::default();
        c.assign(&voice(0, 0.0), 2.0);
        // Voix inconnue mais phrase courte : donnée à la voix la plus proche.
        assert_eq!(c.assign(&voice(1, 0.0), 0.6).cluster, 0);
        // Le centre n'a pas bougé : une phrase longue de la voix 1 en crée une.
        assert_eq!(c.assign(&voice(1, 0.0), 1.2).cluster, 1);
        // Première phrase de la session, même courte : elle ouvre une voix.
        let mut c = Clusters::default();
        assert_eq!(c.assign(&voice(3, 0.0), 0.5).cluster, 0);
        assert_eq!(c.assign(&voice(3, 0.0), 2.0).cluster, 0);
    }

    /// Le centre suit une voix qui change : loin de sa première phrase, une
    /// autre lui revient encore.
    #[test]
    fn a_long_phrase_moves_its_centre() {
        let at = |degrees: f32| vec![degrees.to_radians().cos(), degrees.to_radians().sin()];
        let mut c = Clusters::default();
        for degrees in [0.0, 50.0, 80.0] {
            assert_eq!(c.assign(&at(degrees), 2.0).cluster, 0, "{degrees}");
        }
    }

    #[test]
    fn a_remembered_voice_is_recognized_but_never_twice() {
        let mut c = Clusters::default();
        let a = c.fresh();
        let b = c.fresh();
        // Sans empreinte, personne n'est reconnu.
        assert_eq!(c.recognize(&voice(0, 0.1), &[]), None);
        c.remember(a, &voice(0, 0.0), 20.0);
        c.remember(b, &voice(1, 0.0), 20.0);
        assert_eq!(c.recognize(&voice(0, 0.2), &[]), Some(a));
        assert_eq!(c.recognize(&voice(1, 0.2), &[]), Some(b));
        // Une voix inconnue n'est rattachée à personne ; une voix déjà prise
        // dans la relance non plus.
        assert_eq!(c.recognize(&voice(2, 0.1), &[]), None);
        assert_eq!(c.recognize(&voice(0, 0.2), &[a]), None);
        // Une voix pas encore confirmée (empreintes par phrase) n'est pas
        // une voix connue.
        let ghost = c.assign(&voice(3, 0.0), 2.0).cluster;
        assert_eq!(c.recognize(&voice(3, 0.0), &[]), None);
        assert_eq!(c.assign(&voice(3, 0.0), 3.5).cluster, ghost);
        assert_eq!(c.recognize(&voice(3, 0.0), &[]), Some(ghost));
    }

    #[test]
    fn the_main_print_is_the_most_heard_voice() {
        let mut c = Clusters::default();
        assert!(c.main().is_none());
        c.assign(&voice(0, 0.0), 2.0);
        c.assign(&voice(1, 0.0), 4.0);
        c.assign(&voice(1, 0.0), 3.0);
        let (print, seconds) = c.main().unwrap();
        assert_eq!(seconds, 7.0);
        assert!(cosine(&print, &voice(1, 0.0)) > 0.99);
    }

    /// Son de synthèse : chaque échantillon porte le numéro de la vraie
    /// voix ; l'empreinte d'un son est l'axe de sa voix majoritaire.
    struct World(Vec<f32>);

    impl World {
        /// Tours de parole (secondes, vraie voix), dans l'ordre.
        fn new(turns: &[(f64, f64, usize)]) -> Self {
            let end = turns.last().unwrap().1;
            let mut samples = vec![-1.0; (end * RATE as f64) as usize];
            for &(a, b, who) in turns {
                let (a, b) = ((a * RATE as f64) as usize, (b * RATE as f64) as usize);
                samples[a..b].fill(who as f32);
            }
            Self(samples)
        }

        fn audio(&self, r: Range<usize>) -> Vec<f32> {
            self.0[r.start.min(self.0.len())..r.end.min(self.0.len())].to_vec()
        }

        fn embed(samples: &[f32]) -> Option<Vec<f32>> {
            let mut count = [0usize; 4];
            samples
                .iter()
                .filter(|s| **s >= 0.0)
                .for_each(|s| count[*s as usize] += 1);
            let who = (0..4).max_by_key(|i| count[*i])?;
            (count[who] > 0).then(|| voice(who, 0.05))
        }
    }

    /// Une relance : `turns` (secondes, voix suivie, vraie voix) passés par
    /// `Turns` et le pont ; rend la voix de la séance de chaque vraie voix.
    fn run(
        known: &mut Clusters,
        turns: &[(f64, f64, u32, usize)],
        recognize: bool,
    ) -> Vec<(usize, u32)> {
        let world = World::new(&turns.iter().map(|t| (t.0, t.1, t.3)).collect::<Vec<_>>());
        let mut tracker = Turns::default();
        let mut bridge = Bridge::new(recognize);
        let mut written: Vec<(Range<usize>, Assignment)> = Vec::new();
        let mut write = |s: Settled| {
            written.extend(s.spans);
            for (from, into) in s.same {
                written
                    .iter_mut()
                    .filter(|w| w.1.cluster == from)
                    .for_each(|w| w.1.cluster = into);
            }
        };
        let at = |s: f64| (s * RATE as f64) as usize;
        let spans: Vec<(Range<usize>, u32)> =
            turns.iter().map(|t| (at(t.0)..at(t.1), t.2)).collect();
        // Le suivi rend sa parole par pas de 1 s.
        let end = at(turns.last().unwrap().1);
        for upto in (RATE..=end).step_by(RATE).chain([end]) {
            let heard = tracker.update(&spans, upto);
            bridge.listen(&heard, upto, |r| world.audio(r), World::embed);
            write(bridge.settle(known));
        }
        bridge.end(|r| world.audio(r), World::embed);
        write(bridge.settle(known));
        bridge.learn(known);
        // Voix de la séance de chaque vraie voix.
        let mut out: Vec<(usize, u32)> = Vec::new();
        for (r, a) in &written {
            let who = World::embed(&world.audio(r.clone()))
                .map(|v| v.iter().position(|x| *x == 1.0).unwrap())
                .unwrap();
            if !out.contains(&(who, a.cluster)) {
                out.push((who, a.cluster));
            }
        }
        out.sort();
        out
    }

    /// Voix de la séance de la vraie voix `who`.
    fn of(run: &[(usize, u32)], who: usize) -> Vec<u32> {
        run.iter().filter(|r| r.0 == who).map(|r| r.1).collect()
    }

    #[test]
    fn a_tracked_voice_keeps_its_number_from_one_restart_to_the_next() {
        let mut known = Clusters::default();
        // Relance 1 : A (voix suivie 0) puis B (1), 6 s chacune.
        let first = run(
            &mut known,
            &[
                (0.0, 3.0, 0, 0),
                (3.5, 6.5, 1, 1),
                (7.0, 10.0, 0, 0),
                (10.5, 13.5, 1, 1),
            ],
            true,
        );
        let (a, b) = (of(&first, 0), of(&first, 1));
        assert!(a.len() == 1 && b.len() == 1 && a != b, "{first:?}");
        // Relance 2 : le suivi renumérote ; B parle d'abord, puis C, nouvelle,
        // puis A revient après eux.
        let second = run(
            &mut known,
            &[
                (0.0, 3.0, 0, 1),
                (3.5, 6.5, 1, 2),
                (7.0, 10.0, 0, 1),
                (10.5, 13.5, 1, 2),
                (14.0, 17.0, 2, 0),
                (17.5, 20.5, 2, 0),
            ],
            true,
        );
        let c = of(&second, 2);
        assert_eq!((of(&second, 0), of(&second, 1)), (a.clone(), b.clone()));
        assert!(c.len() == 1 && c != a && c != b, "{second:?}");
        // Le suivi compte A deux fois dans une relance : deux voix, jamais
        // une seule.
        let third = run(&mut known, &[(0.0, 6.0, 0, 0), (6.5, 12.5, 1, 0)], true);
        let twice = of(&third, 0);
        assert_eq!(twice.len(), 2, "{third:?}");
        assert!(twice.contains(&a[0]) && !twice.contains(&b[0]) && !twice.contains(&c[0]));
    }

    #[test]
    fn an_undecided_voice_is_written_as_unknown_never_as_its_neighbour() {
        let mut known = Clusters::default();
        // A parle 6 s (reconnue) ; B ne dit qu'une réponse brève de 2 s.
        let done = run(&mut known, &[(0.0, 6.0, 0, 0), (6.0, 8.0, 1, 1)], true);
        let (a, b) = (of(&done, 0), of(&done, 1));
        assert!(a.len() == 1 && b.len() == 1 && a != b, "{done:?}");
        // B reste une voix provisoire, jamais confirmée : « ? ».
        assert_eq!(known.confirmed(), 1);
    }

    /// Des bouts de parole trop courts pour une empreinte, sans pause entre
    /// eux, en font une ensemble.
    #[test]
    fn speech_that_comes_in_bits_is_learned_whole() {
        let world = World::new(&[(0.0, 3.0, 0)]);
        let mut bridge = Bridge::new(true);
        for bit in 0..5 {
            let range = bit * RATE * 6 / 10..(bit + 1) * RATE * 6 / 10;
            let upto = range.end;
            let at = Assignment {
                cluster: 0,
                confirmed_now: false,
            };
            bridge.listen(&[(range, at)], upto, |r| world.audio(r), World::embed);
        }
        assert!(bridge.voices[0].own.main().is_none(), "encore en cours");
        bridge.end(|r| world.audio(r), World::embed);
        let (print, seconds) = bridge.voices[0].own.main().unwrap();
        assert!(cosine(&print, &voice(0, 0.0)) > 0.9);
        assert_eq!(seconds, 3.0);
    }

    #[test]
    fn a_voice_waits_under_a_provisional_number() {
        let mut known = Clusters::default();
        let world = World::new(&[(0.0, 4.0, 0)]);
        let mut tracker = Turns::default();
        let mut bridge = Bridge::new(true);
        // 4 s : pas encore confirmée, écrite sous une voix provisoire.
        let heard = tracker.update(&[(0..4 * RATE, 0)], 4 * RATE);
        bridge.listen(&heard, 4 * RATE, |r| world.audio(r), World::embed);
        let waiting = bridge.settle(&mut known);
        assert_eq!(waiting.spans.len(), 1);
        assert!(waiting.same.is_empty() && !waiting.spans[0].1.confirmed_now);
        assert_eq!(known.confirmed(), 0);
        // Sans modèle d'empreinte : une voix nouvelle dès sa première parole,
        // confirmée par le suivi comme avant.
        let mut bridge = Bridge::new(false);
        bridge.listen(&heard, 4 * RATE, |r| world.audio(r), |_| None);
        let written = bridge.settle(&mut known).spans;
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].1.cluster, 1);
        assert!(!written[0].1.confirmed_now);
    }

    #[test]
    fn a_voice_is_confirmed_after_five_seconds() {
        let mut c = Clusters::default();
        assert!(!c.assign(&voice(0, 0.0), 2.0).confirmed_now);
        assert!(!c.assign(&voice(0, 0.0), 2.5).confirmed_now);
        assert_eq!(c.confirmed(), 0);
        assert!(c.assign(&voice(0, 0.0), 0.8).confirmed_now);
        assert!(!c.assign(&voice(0, 0.0), 3.0).confirmed_now);
        assert_eq!(c.confirmed(), 1);
    }
}
