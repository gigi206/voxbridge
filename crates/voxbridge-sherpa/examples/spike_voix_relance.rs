//! Essai : reconnaître une voix d'une relance à l'autre. Nemotron 3
//! Diarization ne livre pas ses voix (le flux de transcribe.cpp n'a que
//! `feed`, `flush` et `reset`) : chaque relance repart de zéro. Chaque
//! fichier donné est une relance : suivi des voix neuf (`Diarizer`, `Turns`
//! du produit), puis empreinte TitaNet de la parole de chaque voix suivie,
//! comparée aux voix des relances d'avant.
//!
//! Mesures : voix reconnue ou nouvelle selon la parole entendue (2 à 12 s),
//! scores du meilleur et du second, fusions fausses. Vérité : `debut fin voix
//! type` (scripts/conversation_voix.py).
//!
//! Usage : spike_voix_relance <dossier titanet> <diarizer.gguf> a.wav a.tsv [b.wav b.tsv …]
//!
//! `SK_SEUIL` : seuil de reconnaissance (0,5 par défaut) ; `SK_PRINT=dominant` :
//! empreinte apprise sur la seule personne majoritaire de la voix (chaque
//! morceau de parole ≥ 1 s a son empreinte, regroupées ; le plus gros
//! groupe gagne), au lieu des 30 premières secondes.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use voxbridge_core::speakers::{CONFIRM_SECONDS, THRESHOLD, Turns};
use voxbridge_sherpa::asr::read_wav_16k;
use voxbridge_sherpa::diarize::{Compute, Diarizer, Heard, Source};
use voxbridge_sherpa::speakers::VoicePrint;

const RATE: usize = 16_000;
/// Parole d'une voix à laquelle on essaie de la reconnaître (s).
const STEPS: [f64; 5] = [2.0, 3.0, 5.0, 8.0, 12.0];
/// Parole retenue pour l'empreinte apprise en fin de relance (s).
const KEEP: f64 = 30.0;

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() / (norm(a) * norm(b))
}

fn truth(path: &Path) -> Vec<(Range<usize>, String)> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let at = |s: &str| (s.parse::<f64>().unwrap() * RATE as f64) as usize;
            (at(f[0])..at(f[1]), f[2].to_owned())
        })
        .collect()
}

/// Vraie voix majoritaire de `ranges` et sa part du temps.
fn majority(ranges: &[Range<usize>], truth: &[(Range<usize>, String)]) -> (String, f64) {
    let mut by: Vec<(String, usize)> = Vec::new();
    let mut total = 0;
    for r in ranges {
        total += r.len();
        for (t, voice) in truth {
            let n = r.end.min(t.end).saturating_sub(r.start.max(t.start));
            if n == 0 {
                continue;
            }
            match by.iter_mut().find(|(v, _)| v == voice) {
                Some((_, m)) => *m += n,
                None => by.push((voice.clone(), n)),
            }
        }
    }
    by.into_iter()
        .max_by_key(|(_, n)| *n)
        .map_or(("silence".into(), 0.0), |(v, n)| {
            (v, n as f64 / total.max(1) as f64)
        })
}

/// Les `seconds` premières secondes de `ranges`.
fn first(ranges: &[Range<usize>], seconds: f64) -> Vec<Range<usize>> {
    let mut left = (seconds * RATE as f64) as usize;
    let mut out = Vec::new();
    for r in ranges {
        if left == 0 {
            break;
        }
        let n = r.len().min(left);
        out.push(r.start..r.start + n);
        left -= n;
    }
    out
}

fn audio(samples: &[f32], ranges: &[Range<usize>]) -> Vec<f32> {
    ranges
        .iter()
        .flat_map(|r| samples[r.start.min(samples.len())..r.end.min(samples.len())].iter())
        .copied()
        .collect()
}

/// Morceaux de parole d'une voix (plages qui se suivent à moins de 0,3 s
/// réunies).
fn segments(ranges: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(last) if r.start <= last.end + RATE * 3 / 10 => last.end = r.end,
            _ => out.push(r.clone()),
        }
    }
    out
}

/// Empreinte de la personne majoritaire d'une voix, et les plages qui l'ont
/// faite.
fn dominant(
    prints: &VoicePrint,
    samples: &[f32],
    ranges: &[Range<usize>],
) -> Option<(Vec<f32>, Vec<Range<usize>>)> {
    // Groupes : (somme, secondes, plages).
    let mut groups: Vec<(Vec<f32>, f64, Vec<Range<usize>>)> = Vec::new();
    for seg in segments(ranges).into_iter().filter(|r| r.len() >= RATE) {
        let Some(e) = prints.embed(&samples[seg.start..seg.end.min(samples.len())]) else {
            continue;
        };
        let seconds = seg.len() as f64 / RATE as f64;
        let weight = seconds.min(4.0) as f32;
        let best = groups
            .iter()
            .enumerate()
            .map(|(i, g)| (i, cosine(&e, &g.0)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, c)| *c >= THRESHOLD)
            .map(|(i, _)| i);
        let i = best.unwrap_or_else(|| {
            groups.push((vec![0.0; e.len()], 0.0, Vec::new()));
            groups.len() - 1
        });
        let g = &mut groups[i];
        g.0.iter_mut().zip(&e).for_each(|(c, x)| *c += x * weight);
        g.1 += seconds;
        g.2.push(seg);
    }
    let (sum, _, used) = groups.into_iter().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    Some((sum.iter().map(|x| x / norm).collect(), used))
}

/// Voix de la mémoire : numéro, vraie voix (pour juger), centre.
struct Known {
    id: usize,
    voice: String,
    sum: Vec<f32>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    assert!(
        args.len() >= 4 && args.len().is_multiple_of(2),
        "usage : voir l'en-tête"
    );
    let prints = VoicePrint::load(Path::new(&args[0])).unwrap();
    let gguf = PathBuf::from(&args[1]);
    let threshold: f32 = std::env::var("SK_SEUIL").map_or(THRESHOLD, |s| s.parse().unwrap());
    let learn_dominant = std::env::var("SK_PRINT").is_ok_and(|v| v == "dominant");
    println!(
        "seuil {threshold}, empreinte apprise : {}",
        if learn_dominant {
            "personne majoritaire"
        } else {
            "30 premières secondes"
        }
    );
    let mut memory: Vec<Known> = Vec::new();
    let mut wrong = 0;
    for (run, pair) in args[2..].chunks(2).enumerate() {
        let samples = read_wav_16k(Path::new(&pair[0])).unwrap();
        let truth = truth(Path::new(&pair[1]));
        println!(
            "\n=== relance {} : {} ({:.0} s)",
            run + 1,
            pair[0],
            samples.len() as f64 / RATE as f64
        );
        let mut diarizer = Diarizer::spawn(gguf.clone(), Compute::Card, Source::Live).unwrap();
        for block in samples.chunks(RATE) {
            diarizer.audio(block);
        }
        let mut turns = Turns::default();
        // Parole de chaque voix suivie, dans l'ordre.
        let mut tracked: Vec<Vec<Range<usize>>> = Vec::new();
        for news in diarizer.finish(Duration::from_secs(900)) {
            match news {
                Heard::Voices { spans, upto } => {
                    for (r, at) in turns.update(&spans, upto) {
                        let i = at.cluster as usize;
                        if tracked.len() <= i {
                            tracked.resize(i + 1, Vec::new());
                        }
                        tracked[i].push(r);
                    }
                }
                Heard::Notice(m) => println!("  avis : {m}"),
                Heard::Failed(e) => panic!("{e}"),
            }
        }
        // Voix confirmées, dans l'ordre où elles atteignent CONFIRM_SECONDS.
        let confirm = (CONFIRM_SECONDS * RATE as f64) as usize;
        let mut order: Vec<(usize, usize)> = Vec::new();
        for (s, ranges) in tracked.iter().enumerate() {
            let total: usize = ranges.iter().map(Range::len).sum();
            let (voice, purity) = majority(ranges, &truth);
            if total < confirm {
                println!(
                    "  voix suivie {s} : {:.1} s seulement ({voice} {:.0} %), jamais confirmée",
                    total as f64 / RATE as f64,
                    purity * 100.0
                );
                continue;
            }
            let at = first(ranges, CONFIRM_SECONDS).last().unwrap().end;
            order.push((at, s));
        }
        order.sort();
        let mut taken: Vec<usize> = Vec::new();
        let mut learned: Vec<(usize, Vec<f32>, String)> = Vec::new();
        for (at, s) in order {
            let ranges = &tracked[s];
            let total: f64 = ranges.iter().map(Range::len).sum::<usize>() as f64 / RATE as f64;
            let (voice, purity) = majority(ranges, &truth);
            println!(
                "  voix suivie {s} (confirmée à {:.1} s) : {voice} {:.0} %, {total:.1} s de parole",
                at as f64 / RATE as f64,
                purity * 100.0
            );
            let mut decision = None;
            for step in STEPS.into_iter().filter(|t| *t <= total + 1e-9) {
                let part = first(ranges, step);
                let (v, p) = majority(&part, &truth);
                let Some(print) = prints.embed(&audio(&samples, &part)) else {
                    println!("    {step:>4.0} s : empreinte impossible");
                    continue;
                };
                let mut scores: Vec<(f32, &Known)> = memory
                    .iter()
                    .filter(|k| !taken.contains(&k.id))
                    .map(|k| (cosine(&print, &k.sum), k))
                    .collect();
                scores.sort_by(|a, b| b.0.total_cmp(&a.0));
                let shown: Vec<String> = scores
                    .iter()
                    .map(|(c, k)| format!("{}#{} {c:.2}", k.voice, k.id))
                    .collect();
                let pick = scores
                    .first()
                    .filter(|(c, _)| *c >= threshold)
                    .map(|(_, k)| (k.id, k.voice.clone()));
                let verdict = match &pick {
                    Some((_, known)) if *known == voice => "retrouvée",
                    Some(_) => "FUSION FAUSSE",
                    None if memory.iter().any(|k| k.voice == voice) => "NOUVELLE À TORT",
                    None => "nouvelle",
                };
                println!(
                    "    {step:>4.0} s ({v} {:.0} %) : [{}] → {verdict}",
                    p * 100.0,
                    shown.join(", ")
                );
                if (step - CONFIRM_SECONDS).abs() < 1e-9 {
                    decision = Some((pick, verdict));
                }
            }
            let (pick, verdict) = decision.unwrap();
            if verdict.chars().any(char::is_uppercase) {
                wrong += 1;
            }
            let id = match pick {
                Some((id, _)) => id,
                None => memory.len() + learned.iter().filter(|l| l.0 >= memory.len()).count(),
            };
            taken.push(id);
            if learn_dominant {
                if let Some((print, used)) = dominant(&prints, &samples, ranges) {
                    let (who, part) = majority(&used, &truth);
                    println!("    apprise : {who} {:.0} %", part * 100.0);
                    learned.push((id, print, who));
                }
            } else {
                let keep = first(ranges, KEEP);
                if let Some(print) = prints.embed(&audio(&samples, &keep)) {
                    learned.push((id, print, voice));
                }
            }
        }
        for (id, print, voice) in learned {
            match memory.iter_mut().find(|k| k.id == id) {
                Some(k) => k.sum.iter_mut().zip(&print).for_each(|(c, x)| *c += x),
                None => memory.push(Known {
                    id,
                    voice,
                    sum: print,
                }),
            }
        }
        let known: Vec<String> = memory
            .iter()
            .map(|k| format!("#{} {}", k.id, k.voice))
            .collect();
        println!("  mémoire : {}", known.join(", "));
    }
    println!("\ndécisions fausses à {CONFIRM_SECONDS} s : {wrong}");
}
