//! Essai S-j : reconnaître plusieurs interlocuteurs dans un même son (une
//! visio mélange tous les participants). Silero découpe les phrases comme
//! dans les sous-titres ; chaque phrase reçoit une empreinte de voix
//! (sherpa-onnx), comparée aux voix déjà rencontrées (moyenne des empreintes
//! de chaque voix, similarité cosinus) : au-dessus du seuil, même voix ;
//! sinon, nouvelle voix. Comparaison avec la vérité (`debut fin voix`).
//!
//! Usage : spike_speakers <modèle.onnx> <silero_vad.onnx> <conversation.wav> <verite.tsv> [seuils…]

use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};
use voxbridge_sherpa::asr::{Vad, VadEvent, read_wav_16k};

const RATE: f64 = 16_000.0;
/// Pause qui termine une phrase (comme les sous-titres) et durée maximale.
const SILENCE: f32 = 0.3;
const MAX_SPEECH: f32 = 15.0;

struct Truth {
    start: f64,
    end: f64,
    voice: String,
}

struct Segment {
    range: Range<usize>,
    embedding: Option<Vec<f32>>,
    /// Voix majoritaire, et part de la phrase qu'elle occupe.
    voice: Option<String>,
    purity: f64,
}

impl Segment {
    fn seconds(&self) -> f64 {
        self.range.len() as f64 / RATE
    }
}

fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    v.iter_mut().for_each(|x| *x /= n);
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let n = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (n(a) * n(b))
}

/// Regroupement au fil de l'eau : numéro de voix par phrase. Une phrase plus
/// courte que `min_new` ne crée jamais de voix (empreinte peu fiable). Avec
/// `merge`, deux voix dont les centres se rapprochent au-dessus du seuil sont
/// réunies (et les phrases déjà attribuées renommées).
fn cluster(segments: &[Segment], threshold: f32, min_new: f64, merge: bool) -> Vec<Option<usize>> {
    // Seules les phrases d'au moins `min_new` s (ou 1 s) déplacent le centre
    // d'une voix : une phrase courte mal attribuée ne le pollue pas.
    let min_update = min_new.max(1.0);
    // Centres (sommes pondérées) ; `None` : voix réunie à une autre.
    let mut sums: Vec<Option<Vec<f32>>> = Vec::new();
    let mut out: Vec<Option<usize>> = Vec::new();
    for s in segments {
        let Some(e) = &s.embedding else {
            out.push(None);
            continue;
        };
        let best = sums
            .iter()
            .enumerate()
            .filter_map(|(i, c)| Some((i, cosine(e, c.as_ref()?))))
            .max_by(|a, b| a.1.total_cmp(&b.1));
        let pick = match best {
            Some((i, score)) if score >= threshold || s.seconds() < min_new => i,
            _ => {
                sums.push(Some(vec![0.0; e.len()]));
                sums.len() - 1
            }
        };
        out.push(Some(pick));
        let centre = sums[pick].as_mut().expect("voix active");
        // Moyenne des empreintes (normalisées) : les phrases courtes comptent moins.
        if s.seconds() >= min_update || centre.iter().all(|c| *c == 0.0) {
            let weight = s.seconds().min(4.0) as f32;
            for (c, x) in centre.iter_mut().zip(e) {
                *c += x * weight;
            }
        }
        if !merge {
            continue;
        }
        let centre = sums[pick].clone().expect("voix active");
        let close: Vec<usize> = sums
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                *i != pick && c.as_ref().is_some_and(|c| cosine(&centre, c) >= threshold)
            })
            .map(|(i, _)| i)
            .collect();
        for j in close {
            let other = sums[j].take().expect("voix active");
            let centre = sums[pick].as_mut().expect("voix active");
            centre.iter_mut().zip(&other).for_each(|(c, x)| *c += x);
            for l in out.iter_mut().flatten() {
                if *l == j {
                    *l = pick;
                }
            }
        }
    }
    out
}

/// Correspondance un à un voix trouvée ↔ vraie voix (la plus grande durée
/// commune d'abord) ; renvoie la vraie voix de chaque voix trouvée.
fn mapping(segments: &[Segment], labels: &[Option<usize>], names: &[String]) -> Vec<Option<usize>> {
    let found = labels.iter().flatten().max().map_or(0, |m| m + 1);
    let mut table = vec![vec![0.0f64; names.len()]; found];
    for (s, l) in segments.iter().zip(labels) {
        if let (Some(l), Some(v)) = (l, &s.voice) {
            let t = names.iter().position(|n| n == v).expect("voix connue");
            table[*l][t] += s.seconds();
        }
    }
    let mut map = vec![None; found];
    let mut used = vec![false; names.len()];
    loop {
        let mut best: Option<(usize, usize, f64)> = None;
        for (l, row) in table.iter().enumerate() {
            if map[l].is_some() {
                continue;
            }
            for (t, &d) in row.iter().enumerate() {
                if !used[t] && d > 0.0 && best.is_none_or(|b| d > b.2) {
                    best = Some((l, t, d));
                }
            }
        }
        let Some((l, t, _)) = best else { break };
        map[l] = Some(t);
        used[t] = true;
    }
    map
}

/// Scores entre phrases d'une même voix et de voix différentes, et
/// classement au plus proche centre « idéal » (centre de chaque vraie voix,
/// calculé sur ses phrases d'au moins 2 s) : la limite haute de ce que
/// l'empreinte permet, quel que soit le regroupement.
fn separability(segments: &[Segment], names: &[String]) {
    let usable: Vec<(&Segment, &Vec<f32>, &String)> = segments
        .iter()
        .filter(|s| s.purity >= 0.8)
        .filter_map(|s| Some((s, s.embedding.as_ref()?, s.voice.as_ref()?)))
        .collect();
    let pct = |v: &mut Vec<f32>, q: f64| {
        v.sort_by(f32::total_cmp);
        v.get(((v.len() as f64 - 1.0) * q).round() as usize)
            .copied()
            .unwrap_or(f32::NAN)
    };
    for min in [0.0, 1.0, 2.0] {
        let (mut same, mut diff) = (Vec::new(), Vec::new());
        for (i, a) in usable.iter().enumerate() {
            for b in &usable[i + 1..] {
                if a.0.seconds() < min || b.0.seconds() < min {
                    continue;
                }
                let c = cosine(a.1, b.1);
                if a.2 == b.2 {
                    same.push(c)
                } else {
                    diff.push(c)
                }
            }
        }
        println!(
            "  phrases ≥ {min} s : même voix médiane {:.2} (10 % sous {:.2}) ; voix différentes médiane {:.2} (10 % au-dessus de {:.2})",
            pct(&mut same, 0.5),
            pct(&mut same, 0.1),
            pct(&mut diff, 0.5),
            pct(&mut diff, 0.9)
        );
    }
    let centres: Vec<Vec<f32>> = names
        .iter()
        .map(|n| {
            let mut c = vec![0.0f32; usable.first().map_or(0, |u| u.1.len())];
            for (s, e, v) in &usable {
                if *v == n && s.seconds() >= 2.0 {
                    c.iter_mut().zip(e.iter()).for_each(|(c, x)| *c += x);
                }
            }
            c
        })
        .collect();
    let mut bins = [(0usize, 0usize); 3];
    for (s, e, v) in &usable {
        let best = centres
            .iter()
            .enumerate()
            .map(|(i, c)| (i, cosine(e, c)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|b| b.0);
        let bin = match s.seconds() {
            d if d < 1.0 => 0,
            d if d < 2.0 => 1,
            _ => 2,
        };
        bins[bin].1 += 1;
        if best.map(|b| &names[b]) == Some(*v) {
            bins[bin].0 += 1;
        }
    }
    let f = |(a, b): (usize, usize)| format!("{:.0} % ({b})", 100.0 * a as f64 / b.max(1) as f64);
    println!(
        "  centres idéaux : < 1 s {} ; 1-2 s {} ; ≥ 2 s {}",
        f(bins[0]),
        f(bins[1]),
        f(bins[2])
    );
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [model, silero, wav, truth_path, rest @ ..] = args.as_slice() else {
        return Err(
            "usage : spike_speakers <modèle.onnx> <silero.onnx> <wav> <verite.tsv> [seuils…]"
                .into(),
        );
    };
    let thresholds: Vec<f32> = if rest.is_empty() {
        vec![0.3, 0.4, 0.5, 0.6, 0.7]
    } else {
        rest.iter().map(|t| t.parse().expect("seuil")).collect()
    };
    let truth: Vec<Truth> = std::fs::read_to_string(truth_path)
        .map_err(|e| e.to_string())?
        .lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Truth {
                start: f[0].parse().expect("début"),
                end: f[1].parse().expect("fin"),
                voice: f[2].to_owned(),
            }
        })
        .collect();
    let mut names: Vec<String> = truth.iter().map(|t| t.voice.clone()).collect();
    names.sort();
    names.dedup();
    let samples = read_wav_16k(Path::new(wav))?;

    // Phrases découpées par Silero, au fil de l'eau (blocs de 100 ms).
    // Essai : pause de découpage plus courte (SJ_SILENCE=<s>).
    let silence = std::env::var("SJ_SILENCE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(SILENCE);
    let mut vad = Vad::load(Path::new(silero), silence, MAX_SPEECH)?;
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

    let t0 = Instant::now();
    let extractor = SpeakerEmbeddingExtractor::create(&SpeakerEmbeddingExtractorConfig {
        model: Some(model.clone()),
        num_threads: 2,
        ..Default::default()
    })
    .ok_or("modèle d'empreinte illisible")?;
    let load = t0.elapsed();
    let mut compute = std::time::Duration::ZERO;
    let mut segments = Vec::new();
    for range in ranges {
        let (a, b) = (range.start as f64 / RATE, range.end as f64 / RATE);
        // Voix majoritaire de la phrase et part qu'elle occupe.
        let mut overlap: Vec<(String, f64)> = Vec::new();
        for t in &truth {
            let d = b.min(t.end) - a.max(t.start);
            if d > 0.0 {
                match overlap.iter_mut().find(|(n, _)| *n == t.voice) {
                    Some(o) => o.1 += d,
                    None => overlap.push((t.voice.clone(), d)),
                }
            }
        }
        overlap.sort_by(|x, y| y.1.total_cmp(&x.1));
        let spoken: f64 = overlap.iter().map(|o| o.1).sum();
        let (voice, purity) = overlap.first().map_or((None, 0.0), |(n, d)| {
            (Some(n.clone()), d / spoken.max(1e-9))
        });
        let t = Instant::now();
        let stream = extractor.create_stream().ok_or("flux")?;
        stream.accept_waveform(RATE as i32, &samples[range.clone()]);
        stream.input_finished();
        let embedding = extractor
            .is_ready(&stream)
            .then(|| extractor.compute(&stream))
            .flatten()
            .map(|mut e| {
                normalize(&mut e);
                e
            });
        compute += t.elapsed();
        segments.push(Segment {
            range,
            embedding,
            voice,
            purity,
        });
    }
    let speech: f64 = segments.iter().map(Segment::seconds).sum();
    let mixed = segments.iter().filter(|s| s.purity < 0.8).count();
    let missing = segments.iter().filter(|s| s.embedding.is_none()).count();
    println!(
        "{} : {} voix, {} répliques ; Silero : {} phrases ({mixed} mêlant deux voix), {missing} sans empreinte",
        Path::new(wav).file_name().unwrap().to_string_lossy(),
        names.len(),
        truth.len(),
        segments.len()
    );
    println!(
        "modèle {} : chargement {} ms, empreinte {:.1} ms par phrase ({:.3} s de calcul par s de parole)",
        Path::new(model).file_stem().unwrap().to_string_lossy(),
        load.as_millis(),
        compute.as_secs_f64() * 1000.0 / segments.len().max(1) as f64,
        compute.as_secs_f64() / speech.max(1e-9)
    );
    separability(&segments, &names);
    println!("seuil  fusion  voix trouvées  juste (durée)  juste (phrases)  < 1 s  1-2 s  ≥ 2 s");
    for &threshold in &thresholds {
        for (min_new, merge) in [(1.0, false), (1.0, true)] {
            let labels = cluster(&segments, threshold, min_new, merge);
            let map = mapping(&segments, &labels, &names);
            let mut distinct: Vec<usize> = labels.iter().flatten().copied().collect();
            distinct.sort_unstable();
            distinct.dedup();
            let found = distinct.len();
            let (mut ok_d, mut all_d) = (0.0, 0.0);
            let mut bins = [(0usize, 0usize); 3];
            let (mut ok_n, mut all_n) = (0, 0);
            for (s, l) in segments.iter().zip(&labels) {
                let Some(v) = &s.voice else { continue };
                let t = names.iter().position(|n| n == v);
                let right = l.and_then(|l| map[l]) == t;
                let bin = match s.seconds() {
                    d if d < 1.0 => 0,
                    d if d < 2.0 => 1,
                    _ => 2,
                };
                bins[bin].1 += 1;
                all_n += 1;
                all_d += s.seconds();
                if right {
                    bins[bin].0 += 1;
                    ok_n += 1;
                    ok_d += s.seconds();
                }
            }
            if std::env::var_os("SJ_DETAIL").is_some() && !merge {
                // Durée de parole de chaque voix trouvée, et sa vraie voix.
                let mut sizes: Vec<(usize, f64, usize)> = distinct
                    .iter()
                    .map(|&d| {
                        let segs = segments.iter().zip(&labels).filter(|(_, l)| **l == Some(d));
                        let (n, t) = segs.fold((0, 0.0), |(n, t), (s, _)| (n + 1, t + s.seconds()));
                        (d, t, n)
                    })
                    .collect();
                sizes.sort_by(|a, b| b.1.total_cmp(&a.1));
                let text: Vec<String> = sizes
                    .iter()
                    .map(|(d, t, n)| {
                        let truth = map[*d].map_or("?", |t| names[t].as_str());
                        format!("{truth} {t:.0} s/{n}")
                    })
                    .collect();
                println!("    voix trouvées : {}", text.join(", "));
            }
            let pct = |(a, b): (usize, usize)| {
                if b == 0 {
                    "—".to_owned()
                } else {
                    format!("{:.0} % ({b})", 100.0 * a as f64 / b as f64)
                }
            };
            println!(
                "{threshold:5.2}  {:6}  {found:13}  {:12.1} %  {:14.1} %  {}  {}  {}",
                if merge { "oui" } else { "non" },
                100.0 * ok_d / all_d.max(1e-9),
                100.0 * ok_n as f64 / all_n.max(1) as f64,
                pct(bins[0]),
                pct(bins[1]),
                pct(bins[2])
            );
        }
    }
    Ok(())
}
