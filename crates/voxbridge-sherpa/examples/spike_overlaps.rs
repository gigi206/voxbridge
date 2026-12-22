//! Suite de l'essai S-j : réponses brèves et paroles simultanées (une vraie
//! visio ; conversations de scripts/conversation_voix_reponses.py). Vérité :
//! plages qui peuvent se chevaucher (`debut fin voix type`), mesure au temps
//! de parole de chaque plage, par type de réplique. Découpage et regroupement
//! du produit (Silero, pause 0,15 s ; `voxbridge_core::speakers::Clusters`),
//! puis variantes :
//!
//! - « ? » pour une phrase courte trop loin de toutes les voix ;
//! - fenêtres glissantes dans les phrases longues (changement de voix sans
//!   pause) ;
//! - avec un modèle pyannote : diarisation sherpa-onnx (segmentation
//!   pyannote 3.0 + TitaNet + regroupement) sur le fichier entier, ses
//!   segments renommés par le produit, puis en direct simulé (pyannote sur
//!   les 10 dernières secondes à chaque fin de phrase ; une voix par phrase
//!   Silero comme les sous-titres).
//!
//! `SK_LIVE=1` : seulement le direct simulé ; `SK_STEPS=1` : pyannote toutes
//! les 0,5 s et phrases recoupées où la voix change ; `SK_DETAIL=1` : scores
//! des phrases courtes.
//!
//! Usage : spike_overlaps <dossier titanet> <silero_vad.onnx> <conversation.wav> <verite.tsv> [pyannote.onnx]

use std::ops::Range;
use std::path::Path;

use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig,
    SpeakerEmbeddingExtractorConfig,
};
use voxbridge_core::speakers::{CONFIRM_SECONDS, Clusters, MIN_NEW_SECONDS, THRESHOLD};
use voxbridge_sherpa::asr::{Vad, VadEvent, read_wav_16k};
use voxbridge_sherpa::speakers::VoicePrint;

const RATE: f64 = 16_000.0;
const SILENCE: f32 = 0.15;
const MAX_SPEECH: f32 = 15.0;
const WEIGHT_CAP: f64 = 4.0;

struct Truth {
    start: f64,
    end: f64,
    voice: usize,
    kind: String,
}

struct Phrase {
    range: Range<usize>,
    embedding: Option<Vec<f32>>,
}

fn secs(r: &Range<usize>) -> f64 {
    r.len() as f64 / RATE
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (n(a) * n(b))
}

/// Copie des règles de `Clusters`, avec les scores (vérifiée identique).
#[derive(Default, Clone)]
struct Mirror {
    sums: Vec<Vec<f32>>,
    seconds: Vec<f64>,
}

impl Mirror {
    /// Meilleure voix et son score, puis le 2ᵉ score.
    fn scores(&self, e: &[f32]) -> (Option<(usize, f32)>, f32) {
        let mut s: Vec<(usize, f32)> = self
            .sums
            .iter()
            .enumerate()
            .filter(|(_, c)| c.iter().any(|x| *x != 0.0))
            .map(|(i, c)| (i, cosine(e, c)))
            .collect();
        s.sort_by(|a, b| b.1.total_cmp(&a.1));
        (s.first().copied(), s.get(1).map_or(f32::NAN, |x| x.1))
    }

    fn assign(&mut self, e: &[f32], seconds: f64) -> usize {
        self.assign_weighted(e, seconds, seconds)
    }

    /// `seconds` : son de l'empreinte (règles) ; `weight` : parole nouvelle.
    fn assign_weighted(&mut self, e: &[f32], seconds: f64, weight: f64) -> usize {
        let pick = match self.scores(e).0 {
            Some((i, score)) if score >= THRESHOLD || seconds < MIN_NEW_SECONDS => i,
            _ => {
                self.sums.push(vec![0.0; e.len()]);
                self.seconds.push(0.0);
                self.sums.len() - 1
            }
        };
        let empty = self.sums[pick].iter().all(|x| *x == 0.0);
        if seconds >= MIN_NEW_SECONDS || empty {
            let w = weight.min(WEIGHT_CAP) as f32;
            self.sums[pick]
                .iter_mut()
                .zip(e)
                .for_each(|(c, x)| *c += x * w);
        }
        self.seconds[pick] += weight;
        pick
    }

    fn confirmed(&self, i: usize) -> bool {
        self.seconds[i] >= CONFIRM_SECONDS
    }
}

type Labeled = Vec<(Range<usize>, Option<usize>)>;

fn overlap(a: f64, b: f64, c: f64, d: f64) -> f64 {
    (b.min(d) - a.max(c)).max(0.0)
}

fn group(kind: &str) -> usize {
    if kind == "reponse" {
        2
    } else if kind == "interjection" {
        3
    } else if kind.ends_with("-chev") {
        1
    } else {
        0
    }
}
const GROUPS: [&str; 4] = [
    "répliques seules",
    "répliques qui chevauchent",
    "réponses brèves",
    "interjections",
];

fn evaluate(title: &str, labeled: &Labeled, truth: &[Truth], names: &[String]) {
    // Correspondance un à un voix trouvée ↔ vraie voix (temps commun).
    let found = labeled
        .iter()
        .filter_map(|l| l.1)
        .max()
        .map_or(0, |m| m + 1);
    let mut table = vec![vec![0.0f64; names.len()]; found];
    for (r, l) in labeled {
        let (a, b) = (r.start as f64 / RATE, r.end as f64 / RATE);
        if let Some(l) = l {
            for t in truth {
                table[*l][t.voice] += overlap(a, b, t.start, t.end);
            }
        }
    }
    let mut map = vec![None; found];
    let mut used = vec![false; names.len()];
    loop {
        let mut best: Option<(usize, usize, f64)> = None;
        for (l, row) in table.iter().enumerate() {
            for (t, &d) in row.iter().enumerate() {
                if map[l].is_none() && !used[t] && d > 0.0 && best.is_none_or(|x| d > x.2) {
                    best = Some((l, t, d));
                }
            }
        }
        let Some((l, t, _)) = best else { break };
        map[l] = Some(t);
        used[t] = true;
    }
    let mut stats = [(0.0f64, 0.0f64, 0usize, 0usize, 0usize, 0usize); 4];
    for t in truth {
        let g = group(&t.kind);
        let (mut right, mut unknown) = (0.0, 0.0);
        let mut alone = false;
        for (r, l) in labeled {
            let (a, b) = (r.start as f64 / RATE, r.end as f64 / RATE);
            let o = overlap(a, b, t.start, t.end);
            if o <= 0.0 {
                continue;
            }
            // Plage isolée : la voix y est majoritaire.
            if o >= 0.5 * (b - a) {
                alone = true;
            }
            match l {
                None => unknown += o,
                Some(l) if map[*l] == Some(t.voice) => right += o,
                _ => {}
            }
        }
        let dur = t.end - t.start;
        let s = &mut stats[g];
        s.0 += right;
        s.1 += dur;
        s.2 += 1;
        if right >= 0.5 * dur {
            s.3 += 1;
        } else if unknown >= 0.5 * dur {
            s.5 += 1;
        }
        if alone {
            s.4 += 1;
        }
    }
    let shown = map.iter().flatten().count();
    println!("{title} ({found} voix, {shown} associées)");
    for (g, s) in stats.iter().enumerate() {
        if s.2 == 0 {
            continue;
        }
        println!(
            "  {:26} {:3} : juste {:5.1} % du temps, {:3}/{} répliques (« ? » {}), isolées {}",
            GROUPS[g],
            s.2,
            100.0 * s.0 / s.1.max(1e-9),
            s.3,
            s.2,
            s.5,
            s.4
        );
    }
}

/// `a` privé de `b`.
fn subtract(a: &Range<usize>, b: &Range<usize>) -> Vec<Range<usize>> {
    if b.end <= a.start || b.start >= a.end {
        return vec![a.clone()];
    }
    let mut out = Vec::new();
    if b.start > a.start {
        out.push(a.start..b.start);
    }
    if b.end < a.end {
        out.push(b.end..a.end);
    }
    out
}

/// Segments (de pyannote) renommés par le regroupement du produit, dans
/// l'ordre : empreinte de la partie où personne d'autre ne parle (au moins
/// 0,5 s), sinon du segment entier.
fn relabel(segs: &[Range<usize>], samples: &[f32], prints: &VoicePrint) -> Labeled {
    let mut m = Mirror::default();
    segs.iter()
        .enumerate()
        .map(|(i, r)| {
            let mut free = vec![r.clone()];
            for (j, o) in segs.iter().enumerate() {
                if j != i {
                    free = free.iter().flat_map(|f| subtract(f, o)).collect();
                }
            }
            let free_len: usize = free.iter().map(|f| f.len()).sum();
            let (audio, len): (Vec<f32>, usize) = if free_len as f64 / RATE >= 0.5 {
                (
                    free.iter()
                        .flat_map(|f| samples[f.clone()].iter().copied())
                        .collect(),
                    free_len,
                )
            } else {
                (samples[r.clone()].to_vec(), r.len())
            };
            let label = prints
                .embed(&audio)
                .map(|e| m.assign(&e, len as f64 / RATE));
            (r.clone(), label)
        })
        .collect()
}

/// En direct simulé : à chaque fin de phrase, diarisation des `window`
/// dernières secondes ; la parole nouvelle (depuis l'appel précédent) prend
/// le nom donné par le regroupement du produit à chaque segment (empreinte
/// de sa partie sans autre voix dans la fenêtre).
fn live(
    sd: &OfflineSpeakerDiarization,
    ends: &[usize],
    window: f64,
    samples: &[f32],
    prints: &VoicePrint,
) -> Result<Labeled, String> {
    let mut m = Mirror::default();
    let mut out: Labeled = Vec::new();
    let mut done = 0usize;
    for &end in ends {
        let start = end.saturating_sub((window * RATE) as usize);
        let Some(result) = sd.process(&samples[start..end]) else {
            continue;
        };
        let segs: Vec<Range<usize>> = result
            .sort_by_start_time()
            .iter()
            .map(|s| {
                start + (s.start as f64 * RATE) as usize..start + (s.end as f64 * RATE) as usize
            })
            .collect();
        for (i, r) in segs.iter().enumerate() {
            let new = r.start.max(done)..r.end.min(end);
            if new.is_empty() {
                continue;
            }
            let mut free = vec![r.clone()];
            for (j, o) in segs.iter().enumerate() {
                if j != i {
                    free = free.iter().flat_map(|f| subtract(f, o)).collect();
                }
            }
            let free_len: usize = free.iter().map(|f| f.len()).sum();
            let (audio, len): (Vec<f32>, usize) = if free_len as f64 / RATE >= 0.5 {
                (
                    free.iter()
                        .flat_map(|f| samples[f.clone()].iter().copied())
                        .collect(),
                    free_len,
                )
            } else {
                (samples[r.clone()].to_vec(), r.len())
            };
            let label = prints
                .embed(&audio)
                .map(|e| m.assign_weighted(&e, len as f64 / RATE, secs(&new)));
            out.push((new, label));
        }
        done = done.max(end);
    }
    Ok(out)
}

/// En direct par pas réguliers : toutes les `step` s, pyannote sur les
/// `window` dernières secondes ; la parole nouvelle jusqu'à `lag` s avant
/// l'instant présent (recul : pyannote voit un peu de la suite) prend le nom
/// donné par le regroupement du produit.
fn live_steps(
    sd: &OfflineSpeakerDiarization,
    step: f64,
    lag: f64,
    window: f64,
    samples: &[f32],
    prints: &VoicePrint,
) -> Labeled {
    let mut m = Mirror::default();
    let mut out: Labeled = Vec::new();
    let mut done = 0usize;
    let (step, lag) = ((step * RATE) as usize, (lag * RATE) as usize);
    let mut now = step;
    while now < samples.len() + lag + step {
        let end = now.min(samples.len());
        let start = end.saturating_sub((window * RATE) as usize);
        let upto = now.saturating_sub(lag).min(samples.len());
        now += step;
        if upto <= done || end - start < RATE as usize {
            continue;
        }
        let Some(result) = sd.process(&samples[start..end]) else {
            continue;
        };
        let segs: Vec<Range<usize>> = result
            .sort_by_start_time()
            .iter()
            .map(|s| {
                start + (s.start as f64 * RATE) as usize..start + (s.end as f64 * RATE) as usize
            })
            .collect();
        for (i, r) in segs.iter().enumerate() {
            let new = r.start.max(done)..r.end.min(upto);
            if new.is_empty() {
                continue;
            }
            let mut free = vec![r.clone()];
            for (j, o) in segs.iter().enumerate() {
                if j != i {
                    free = free.iter().flat_map(|f| subtract(f, o)).collect();
                }
            }
            let free_len: usize = free.iter().map(|f| f.len()).sum();
            let (audio, len): (Vec<f32>, usize) = if free_len as f64 / RATE >= 0.5 {
                (
                    free.iter()
                        .flat_map(|f| samples[f.clone()].iter().copied())
                        .collect(),
                    free_len,
                )
            } else {
                (samples[r.clone()].to_vec(), r.len())
            };
            let label = prints
                .embed(&audio)
                .map(|e| m.assign_weighted(&e, len as f64 / RATE, secs(&new)));
            out.push((new, label));
        }
        done = upto;
    }
    out
}

/// Phrases Silero recoupées aux changements de voix (la voix qui a commencé
/// le plus récemment l'emporte) ; morceaux de moins de `min` s rattachés au
/// précédent. Chaque morceau serait un tour Gemini.
fn split_phrases(phrases: &[Phrase], spans: &Labeled, min: f64) -> Labeled {
    let frame = (RATE / 100.0) as usize;
    let mut out: Labeled = Vec::new();
    for p in phrases {
        let mut runs: Vec<(Range<usize>, Option<usize>)> = Vec::new();
        let mut at = p.range.start;
        while at < p.range.end {
            let to = (at + frame).min(p.range.end);
            let label = spans
                .iter()
                .filter(|(r, l)| l.is_some() && r.start < to && r.end > at)
                .max_by_key(|(r, _)| r.start)
                .and_then(|(_, l)| *l);
            match runs.last_mut() {
                Some(r) if r.1 == label || label.is_none() => r.0.end = to,
                _ => runs.push((at..to, label)),
            }
            at = to;
        }
        let mut merged: Vec<(Range<usize>, Option<usize>)> = Vec::new();
        for r in runs {
            match merged.last_mut() {
                Some(m) if secs(&r.0) < min || m.1 == r.1 => m.0.end = r.0.end,
                _ => merged.push(r),
            }
        }
        // Premier morceau trop court : rattaché au suivant.
        if merged.len() > 1 && secs(&merged[0].0) < min {
            let first = merged.remove(0);
            merged[0].0.start = first.0.start;
        }
        out.extend(merged);
    }
    out
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (titanet, silero, wav, truth_path, pyannote) = match args.as_slice() {
        [t, s, w, v] => (t, s, w, v, None),
        [t, s, w, v, p] => (t, s, w, v, Some(p)),
        _ => {
            return Err(
                "usage : spike_overlaps <dossier titanet> <silero.onnx> <wav> <verite.tsv> [pyannote.onnx]"
                    .into(),
            );
        }
    };
    let mut names: Vec<String> = Vec::new();
    let mut truth = Vec::new();
    for l in std::fs::read_to_string(truth_path)
        .map_err(|e| e.to_string())?
        .lines()
        .skip(1)
    {
        let f: Vec<&str> = l.split('\t').collect();
        let voice = match names.iter().position(|n| n == f[2]) {
            Some(i) => i,
            None => {
                names.push(f[2].to_owned());
                names.len() - 1
            }
        };
        truth.push(Truth {
            start: f[0].parse().expect("début"),
            end: f[1].parse().expect("fin"),
            voice,
            kind: f[3].to_owned(),
        });
    }
    let samples = read_wav_16k(Path::new(wav))?;
    let mut vad = Vad::load(Path::new(silero), SILENCE, MAX_SPEECH)?;
    let mut ranges = Vec::new();
    for block in samples.chunks(1600) {
        vad.accept(block, |_, events| {
            for e in events {
                if let VadEvent::Segment(r) = e {
                    ranges.push(r.clone());
                }
            }
        });
    }
    for e in vad.flush() {
        if let VadEvent::Segment(r) = e {
            ranges.push(r);
        }
    }
    let prints = VoicePrint::load(Path::new(titanet))?;
    let phrases: Vec<Phrase> = ranges
        .into_iter()
        .map(|range| Phrase {
            embedding: prints.embed(&samples[range.clone()]),
            range,
        })
        .collect();
    println!(
        "{} : {} voix, {} plages ; Silero (0,15 s) : {} phrases",
        Path::new(wav).file_name().unwrap().to_string_lossy(),
        names.len(),
        truth.len(),
        phrases.len()
    );

    // Produit : Clusters du cœur, vérifié identique à la copie.
    let mut product = Clusters::default();
    let mut mirror = Mirror::default();
    let mut base: Labeled = Vec::new();
    let mut detail = Vec::new();
    for p in &phrases {
        let Some(e) = &p.embedding else {
            base.push((p.range.clone(), None));
            continue;
        };
        let (best, second) = mirror.scores(e);
        let m = mirror.assign(e, secs(&p.range));
        let c = product.assign(e, secs(&p.range)).cluster as usize;
        assert_eq!(m, c, "copie différente du produit");
        base.push((p.range.clone(), Some(c)));
        detail.push((p.range.clone(), c, best.map_or(f32::NAN, |b| b.1), second));
    }
    evaluate("produit", &base, &truth, &names);

    // Diagnostic : phrases courtes, score de la meilleure voix et du 2ᵉ,
    // selon que la phrase est attribuée juste ou non (voix majoritaire).
    if std::env::var_os("SK_DETAIL").is_some() {
        for (r, c, best, second) in &detail {
            if secs(r) >= 1.0 {
                continue;
            }
            let (a, b) = (r.start as f64 / RATE, r.end as f64 / RATE);
            let mut cover = vec![0.0; names.len()];
            for t in &truth {
                cover[t.voice] += overlap(a, b, t.start, t.end);
            }
            let major = (0..names.len()).max_by(|x, y| cover[*x].total_cmp(&cover[*y]));
            println!(
                "    {a:7.2}-{b:7.2} ({:.2} s) voix {c} ; vraie {} ; scores {best:.2} / {second:.2}",
                b - a,
                major.map_or("?", |m| names[m].as_str())
            );
        }
    }

    // Variante 1 : « ? » pour une phrase courte dont la meilleure voix est loin.
    for unknown in [0.3f32, 0.4] {
        let mut m = Mirror::default();
        let labeled: Labeled = phrases
            .iter()
            .map(|p| {
                let Some(e) = &p.embedding else {
                    return (p.range.clone(), None);
                };
                let s = secs(&p.range);
                let best = m.scores(e).0;
                let c = m.assign(e, s);
                let doubtful = s < MIN_NEW_SECONDS && best.is_some_and(|b| b.1 < unknown);
                (p.range.clone(), (!doubtful).then_some(c))
            })
            .collect();
        evaluate(
            &format!("« ? » sous {unknown} (phrases < 1 s)"),
            &labeled,
            &truth,
            &names,
        );
    }

    // Variante 2 : fenêtres glissantes dans les phrases d'au moins 1,5 s ;
    // chaque pas prend la voix confirmée la plus proche de sa fenêtre (au
    // moins le seuil), sinon la voix de la phrase ; changements de moins de
    // `min_run` pas ignorés.
    for (window, hop, min_run) in [(1.0f64, 0.25f64, 2usize), (1.5, 0.25, 2), (1.0, 0.25, 3)] {
        let mut m = Mirror::default();
        let mut labeled: Labeled = Vec::new();
        for p in &phrases {
            let Some(e) = &p.embedding else {
                labeled.push((p.range.clone(), None));
                continue;
            };
            let c = m.assign(e, secs(&p.range));
            if secs(&p.range) < 1.5 {
                labeled.push((p.range.clone(), Some(c)));
                continue;
            }
            let (w, h) = ((window * RATE) as usize, (hop * RATE) as usize);
            let mut steps = Vec::new();
            let mut at = p.range.start;
            while at + w <= p.range.end {
                let label = prints
                    .embed(&samples[at..at + w])
                    .and_then(|we| {
                        m.sums
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| m.confirmed(*i))
                            .map(|(i, s)| (i, cosine(&we, s)))
                            .max_by(|a, b| a.1.total_cmp(&b.1))
                    })
                    .filter(|b| b.1 >= THRESHOLD)
                    .map_or(c, |b| b.0);
                steps.push(label);
                at += h;
            }
            // Courts changements ignorés.
            let mut runs: Vec<(usize, usize)> = Vec::new(); // (voix, pas)
            for s in steps {
                match runs.last_mut() {
                    Some(r) if r.0 == s => r.1 += 1,
                    _ => runs.push((s, 1)),
                }
            }
            let mut smooth: Vec<(usize, usize)> = Vec::new();
            for r in runs {
                let keep = r.1 >= min_run || smooth.is_empty();
                match smooth.last_mut() {
                    Some(l) if l.0 == r.0 || !keep => l.1 += r.1,
                    _ => smooth.push(r),
                }
            }
            // Pas i ↔ centre de sa fenêtre ; bornes au milieu entre deux pas.
            let total: usize = smooth.iter().map(|r| r.1).sum();
            let mut start = p.range.start;
            let mut done = 0;
            for (k, (voice, n)) in smooth.iter().enumerate() {
                done += n;
                let end = if k + 1 == smooth.len() || done >= total {
                    p.range.end
                } else {
                    (p.range.start + w / 2 + done * h - h / 2).min(p.range.end)
                };
                labeled.push((start..end, Some(*voice)));
                start = end;
            }
        }
        evaluate(
            &format!("fenêtres {window} s, pas {hop} s, changement ≥ {min_run} pas"),
            &labeled,
            &truth,
            &names,
        );
    }

    // Diarisation du fichier entier : nombre de voix donné, puis seuils.
    if let Some(pyannote) = pyannote {
        let titanet_model = Path::new(titanet).join("nemo_en_titanet_small.onnx");
        let mut runs: Vec<(String, i32, f32)> = vec![(
            format!("pyannote, {} voix données", names.len()),
            names.len() as i32,
            0.5,
        )];
        for t in [0.5f32, 0.7, 0.9] {
            runs.push((format!("pyannote, seuil {t}"), -1, t));
        }
        // SK_LIVE : seulement le direct simulé (fenêtre de 10 s).
        let live_only = std::env::var_os("SK_LIVE").is_some();
        if live_only {
            runs.retain(|r| r.1 < 0 && r.2 <= 0.5);
        }
        for (title, num_clusters, threshold) in runs {
            let config = OfflineSpeakerDiarizationConfig {
                segmentation: OfflineSpeakerSegmentationModelConfig {
                    pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                        model: Some(pyannote.clone()),
                        ..Default::default()
                    },
                    num_threads: 2,
                    ..Default::default()
                },
                embedding: SpeakerEmbeddingExtractorConfig {
                    model: Some(titanet_model.to_string_lossy().into_owned()),
                    num_threads: 2,
                    ..Default::default()
                },
                clustering: FastClusteringConfig {
                    num_clusters,
                    threshold,
                    ..Default::default()
                },
                ..Default::default()
            };
            let sd = OfflineSpeakerDiarization::create(&config).ok_or("diarisation illisible")?;
            let finest = num_clusters < 0 && threshold <= 0.5;
            if !live_only {
                let t0 = std::time::Instant::now();
                let result = sd.process(&samples).ok_or("diarisation échouée")?;
                let took = t0.elapsed().as_secs_f64();
                let labeled: Labeled = result
                    .sort_by_start_time()
                    .iter()
                    .map(|s| {
                        let a = (s.start as f64 * RATE) as usize;
                        let b = (s.end as f64 * RATE) as usize;
                        (a..b, Some(s.speaker.max(0) as usize))
                    })
                    .collect();
                evaluate(
                    &format!(
                        "{title} — {took:.1} s de calcul pour {:.0} s, {} segments",
                        samples.len() as f64 / RATE,
                        labeled.len()
                    ),
                    &labeled,
                    &truth,
                    &names,
                );
                if finest {
                    let segs: Vec<Range<usize>> = labeled.iter().map(|l| l.0.clone()).collect();
                    evaluate(
                        &format!("segments pyannote (seuil {threshold}) + regroupement du produit"),
                        &relabel(&segs, &samples, &prints),
                        &truth,
                        &names,
                    );
                }
            }
            if !finest {
                continue;
            }
            if std::env::var_os("SK_STEPS").is_some() {
                for lag in [0.5f64, 1.0, 1.5] {
                    let t0 = std::time::Instant::now();
                    let spans = live_steps(&sd, 0.5, lag, 10.0, &samples, &prints);
                    let took = t0.elapsed().as_secs_f64();
                    let split = split_phrases(&phrases, &spans, 0.3);
                    evaluate(
                        &format!(
                            "pas 0,5 s, recul {lag} s — {took:.1} s de calcul ; phrases recoupées : {} tours pour {} phrases",
                            split.len(),
                            phrases.len()
                        ),
                        &split,
                        &truth,
                        &names,
                    );
                }
                continue;
            }
            let windows: &[f64] = if live_only { &[10.0] } else { &[10.0, 15.0] };
            for &window in windows {
                let ends: Vec<usize> = phrases.iter().map(|p| p.range.end).collect();
                let t0 = std::time::Instant::now();
                let labeled = live(&sd, &ends, window, &samples, &prints)?;
                evaluate(
                    &format!(
                        "en direct : pyannote sur les {window} dernières s à chaque fin de phrase — {:.1} s de calcul",
                        t0.elapsed().as_secs_f64()
                    ),
                    &labeled,
                    &truth,
                    &names,
                );
                // Comme le produit : une voix par phrase Silero (celle des
                // segments qui la couvrent le plus).
                let per_phrase: Labeled = phrases
                    .iter()
                    .map(|p| {
                        let mut cover: Vec<(usize, usize)> = Vec::new();
                        for (r, l) in &labeled {
                            let Some(l) = l else { continue };
                            let o = r
                                .end
                                .min(p.range.end)
                                .saturating_sub(r.start.max(p.range.start));
                            if o == 0 {
                                continue;
                            }
                            match cover.iter_mut().find(|c| c.0 == *l) {
                                Some(c) => c.1 += o,
                                None => cover.push((*l, o)),
                            }
                        }
                        (
                            p.range.clone(),
                            cover.iter().max_by_key(|c| c.1).map(|c| c.0),
                        )
                    })
                    .collect();
                evaluate(
                    &format!("  → une voix par phrase Silero (fenêtre {window} s)"),
                    &per_phrase,
                    &truth,
                    &names,
                );
            }
        }
    }
    Ok(())
}
