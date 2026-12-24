//! Qui parle quand : Nemotron 3 Diarization (Sortformer) par transcribe.cpp,
//! sur le processeur ou la carte graphique ; 8 voix au plus. Le réglage dépend
//! du son écouté ([`Source`]).
//!
//! En direct, mesuré le 2026-12-17 (conversations du spike S-j) : erreur 17 % à
//! 3 voix et 25 % à 6 voix, contre 26 % et 22 % avec une empreinte par phrase ;
//! 72 à 95 % du temps réel sur 4 fils, moins de 5 % sur une RTX 3050 Ti.
//! Sur un enregistrement, mesuré le 2026-12-23 (deux conversations de 3 min) :
//! même erreur qu'en direct, pour 10 à 20 fois moins de calcul.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use transcribe_cpp::{
    Backend, DiarizeExtension, DiarizeOptions, DiarizeSession, DiarizeSessionOptions, Model,
    ModelOptions, Nemotron3DiarDiarizeOptions, Nemotron3DiarPreset,
};
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::STT_RATE;

use crate::asr;
use crate::gate::{self, Gated};

const THREADS: i32 = 4;
const SAMPLES_PER_MS: usize = STT_RATE as usize / 1000;
/// Son donné au plus en une fois (l'arrêt n'attend pas davantage).
const BLOCK: usize = STT_RATE as usize;

/// Cette version sait utiliser une carte graphique NVIDIA.
pub const GPU_BUILD: bool = cfg!(feature = "cuda");

/// Où calculer le suivi des voix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compute {
    Processor,
    /// La carte graphique, à défaut le processeur.
    Card,
    /// La carte est demandée mais ne convient pas (pourquoi) : le processeur,
    /// et le dire.
    Unfit(String),
}

/// Ce que le suivi écoute, dont dépend son réglage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Son en direct : réponse en 1 s, au prix de bien plus de calcul (tranches
    /// de 0,72 s, le cache des voix réencodé à chacune).
    Live,
    /// Enregistrement entier : réglage par défaut du modèle, par tranches de
    /// 27 s.
    Recording,
}

impl Source {
    fn preset(self) -> Nemotron3DiarPreset {
        match self {
            Self::Live => Nemotron3DiarPreset::LowLatency,
            Self::Recording => Nemotron3DiarPreset::Default,
        }
    }
}

/// Nouvelle d'un [`Diarizer`] (positions : échantillons du flux).
#[derive(Debug)]
pub enum Heard {
    /// Plages de parole et leur voix qui touchent le son écouté depuis la
    /// dernière nouvelle ; elles peuvent se chevaucher. `upto` : son écouté.
    Voices {
        spans: Vec<(Range<usize>, u32)>,
        upto: usize,
    },
    Notice(String),
    /// Arrêté : plus rien ne viendra.
    Failed(String),
}

/// Délai entre deux questions « faut-il abandonner ? ».
const STOP_CHECK: Duration = Duration::from_millis(100);

/// Nemotron 3 Diarization dans son thread.
pub struct Diarizer {
    audio: Option<mpsc::Sender<Vec<f32>>>,
    heard: mpsc::Receiver<Heard>,
    cancel: Arc<AtomicBool>,
}

impl Diarizer {
    /// `file` : modèle GGUF, chargé dans le thread (le son donné entre-temps
    /// attend).
    pub fn spawn(file: PathBuf, compute: Compute, source: Source) -> std::io::Result<Self> {
        let (audio, input) = mpsc::channel();
        let (output, heard) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        std::thread::Builder::new()
            .name("voix".into())
            .spawn(move || {
                if let Err(e) = run(&file, compute, source, &input, &output, &cancelled) {
                    let _ = output.send(Heard::Failed(e));
                }
            })?;
        Ok(Self {
            audio: Some(audio),
            heard,
            cancel,
        })
    }

    pub fn audio(&self, samples: &[f32]) {
        if let Some(audio) = &self.audio {
            let _ = audio.send(samples.to_vec());
        }
    }

    /// Nouvelles arrivées (sans attendre).
    pub fn poll(&self) -> Vec<Heard> {
        self.heard.try_iter().collect()
    }

    /// Fin du flux : dernières nouvelles, attendues `limit` au plus.
    pub fn finish(&mut self, limit: Duration) -> Vec<Heard> {
        self.finish_unless(limit, || false).0
    }

    /// Comme [`Self::finish`], abandonné dès que `stop` le dit (le thread
    /// s'arrête quand `self` est lâché). `false` : abandonné ou délai passé,
    /// la fin du flux n'a pas été suivie.
    pub fn finish_unless(
        &mut self,
        limit: Duration,
        stop: impl Fn() -> bool,
    ) -> (Vec<Heard>, bool) {
        self.audio = None;
        collect(&self.heard, limit, stop)
    }
}

/// Nouvelles jusqu'à la fin du thread (`true`), au plus `limit`.
fn collect(
    heard: &mpsc::Receiver<Heard>,
    limit: Duration,
    stop: impl Fn() -> bool,
) -> (Vec<Heard>, bool) {
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    while !stop() {
        let left = deadline.saturating_duration_since(Instant::now());
        match heard.recv_timeout(left.min(STOP_CHECK)) {
            Ok(news) => out.push(news),
            Err(mpsc::RecvTimeoutError::Disconnected) => return (out, true),
            Err(mpsc::RecvTimeoutError::Timeout) if !left.is_zero() => {}
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    (out, false)
}

impl Drop for Diarizer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn load(file: &Path, backend: Backend) -> Result<DiarizeSession, String> {
    let _busy = gate::enter();
    transcribe_cpp::disable_logging();
    let options = ModelOptions {
        backend,
        ..Default::default()
    };
    let session = DiarizeSessionOptions { n_threads: THREADS };
    Model::load_with(file, &options)
        .and_then(|model| model.diarize_session_with(&session))
        .map_err(|e| e.to_string())
}

fn run(
    file: &Path,
    compute: Compute,
    source: Source,
    input: &mpsc::Receiver<Vec<f32>>,
    output: &mpsc::Sender<Heard>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    asr::cpu_supported()?;
    let on_gpu = match compute {
        Compute::Card => Some(load(file, Backend::Cuda)),
        Compute::Unfit(why) => Some(Err(why)),
        Compute::Processor => None,
    };
    let mut session = Gated::new(match on_gpu {
        Some(Ok(session)) => session,
        other => {
            if let Some(Err(e)) = other {
                let _ = output.send(Heard::Notice(tr!(
                    "sherpa_diarize.graphics_card_unavailable_voices_told_apart"
                )));
            }
            load(file, Backend::Cpu)?
        }
    });
    let options = DiarizeOptions {
        family: Some(DiarizeExtension::Nemotron3Diar(
            Nemotron3DiarDiarizeOptions {
                preset: Some(source.preset()),
            },
        )),
    };
    let mut stream = Gated::new({
        let _busy = gate::enter();
        session.stream(&options).map_err(|e| e.to_string())?
    });
    let mut upto = 0usize;
    loop {
        let first = input.recv();
        let ended = first.is_err();
        let mut audio = first.unwrap_or_default();
        audio.extend(input.try_iter().flatten());
        let mut blocks: Vec<&[f32]> = audio.chunks(BLOCK).collect();
        if ended {
            blocks.push(&[]);
        }
        for block in blocks {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let update = {
                let _busy = gate::enter();
                if ended {
                    stream.flush()
                } else {
                    stream.feed(block)
                }
            }
            .map_err(|e| e.to_string())?;
            let samples = |ms: i64| ms.max(0) as usize * SAMPLES_PER_MS;
            let now = samples(update.processed_ms);
            if now <= upto {
                continue;
            }
            let spans = update
                .segments
                .iter()
                .filter(|s| samples(s.t1_ms) > upto)
                .map(|s| {
                    (
                        samples(s.t0_ms)..samples(s.t1_ms),
                        s.speaker_id.max(0) as u32,
                    )
                })
                .collect();
            upto = now;
            if output.send(Heard::Voices { spans, upto }).is_err() {
                return Ok(());
            }
        }
        if ended {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un suivi qui n'a pas fini dans le temps le dit.
    #[test]
    fn news_cut_short_is_told_apart_from_the_end() {
        let (tx, rx) = mpsc::channel();
        tx.send(Heard::Notice("a".into())).unwrap();
        let (got, whole) = collect(&rx, Duration::from_millis(20), || false);
        assert_eq!((got.len(), whole), (1, false));
        drop(tx);
        assert!(collect(&rx, Duration::from_millis(20), || false).1);
    }
}
