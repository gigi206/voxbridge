//! Moteur Hibiki derrière l'interface commune : un thread dédié possède le
//! GPU, le modèle et l'état ; il traduit l'audio du ring d'entrée au rythme
//! où il arrive.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use moshi::candle::Device;
use voxbridge_core::config::EngineKind;
use voxbridge_core::engine::{
    EngineError, EngineEvent, EngineIo, EngineStatus, SessionControl, TranslationEngine,
};
use voxbridge_core::gapfill::InputGapFiller;
use voxbridge_core::i18n::tr;
use voxbridge_core::latency::LatencyTap;

use crate::model::{FRAME, HibikiFiles, SAMPLE_RATE, Translator, TranslatorOptions};
use crate::scheduler::{ResetPolicy, ResetScheduler};

/// Attente quand moins de 80 ms d'audio sont disponibles.
const POLL: Duration = Duration::from_millis(2);
/// Entrée muette depuis ce délai (micro débranché) : des trames de silence
/// la remplacent, sinon la traduction en cours resterait bloquée.
const INPUT_GRACE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceChoice {
    Cuda(usize),
    /// Environ 3 fois trop lent pour le temps réel (spike S-b1) : tests seulement.
    Cpu,
}

pub struct HibikiEngine {
    pub files: HibikiFiles,
    pub device: DeviceChoice,
    pub options: TranslatorOptions,
}

impl TranslationEngine for HibikiEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Hibiki
    }

    fn start(
        self: Box<Self>,
        io: EngineIo,
        events: Sender<EngineEvent>,
    ) -> Result<Box<dyn SessionControl>, EngineError> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let join = std::thread::Builder::new()
            .name("hibiki".into())
            .spawn(move || run(*self, io, events, s))
            .map_err(|e| EngineError::Start(e.to_string()))?;
        Ok(Box::new(HibikiSession {
            stop,
            join: Some(join),
        }))
    }
}

struct HibikiSession {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SessionControl for HibikiSession {
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run(engine: HibikiEngine, mut io: EngineIo, events: Sender<EngineEvent>, stop: Arc<AtomicBool>) {
    let side = io.side;
    let emit = |e| {
        let _ = events.send(e);
    };
    let fail = |message: String| {
        emit(EngineEvent::Error {
            side,
            message,
            fatal: true,
        });
        emit(EngineEvent::Status {
            side,
            status: EngineStatus::Stopped,
        });
    };
    emit(EngineEvent::Status {
        side,
        status: EngineStatus::Connecting,
    });

    // Le contexte CUDA reste dans ce thread : chargement ici, pas ailleurs.
    let device = match engine.device {
        DeviceChoice::Cuda(i) => match Device::new_cuda(i) {
            Ok(d) => d,
            Err(e) => return fail(format!("GPU CUDA {i} indisponible : {e}")),
        },
        DeviceChoice::Cpu => Device::Cpu,
    };
    let mut translator = match Translator::load(&engine.files, &device, engine.options) {
        Ok(t) => t,
        Err(e) => return fail(format!("chargement d'Hibiki : {e}")),
    };
    emit(EngineEvent::Status {
        side,
        status: EngineStatus::Ready,
    });
    // L'audio capté pendant le chargement est périmé : le traduire ajouterait
    // son retard à toute la session.
    let stale = io.input.slots();
    if let Ok(chunk) = io.input.read_chunk(stale) {
        chunk.commit_all();
    }

    let mut scheduler = ResetScheduler::new(ResetPolicy::default());
    let mut tap = LatencyTap::new(side, SAMPLE_RATE, SAMPLE_RATE);
    let mut frame = [0.0f32; FRAME];
    let mut silence = [0.0f32; FRAME];
    let mut gap = InputGapFiller::new(SAMPLE_RATE, INPUT_GRACE, Instant::now());
    // Silence dû mais pas encore traduit (en échantillons).
    let mut gap_due = 0usize;
    // Avant le premier audio (branchement du micro en cours), rien d'anormal.
    let mut input_seen = false;
    while !stop.load(Ordering::Relaxed) {
        if io.input.slots() >= FRAME {
            let chunk = io.input.read_chunk(FRAME).expect("slots() >= FRAME");
            let (a, b) = chunk.as_slices();
            frame[..a.len()].copy_from_slice(a);
            frame[a.len()..].copy_from_slice(b);
            chunk.commit_all();
            if gap.is_filling() && input_seen {
                emit(EngineEvent::Notice {
                    side,
                    message: tr!("entrée rétablie", "input back", "输入已恢复").into(),
                });
            }
            gap.on_input(Instant::now());
            gap_due = 0;
            input_seen = true;
        } else {
            let was_filling = gap.is_filling();
            gap_due += gap.due(Instant::now());
            if !was_filling && gap.is_filling() && input_seen {
                emit(EngineEvent::Notice {
                    side,
                    message: tr!(
                        "entrée muette : du silence est traduit à sa place",
                        "input silent: silence is translated in its place",
                        "输入无声：改为翻译静音",
                    )
                    .into(),
                });
            }
            if gap_due < FRAME {
                std::thread::sleep(POLL);
                continue;
            }
            gap_due -= FRAME;
            frame.fill(0.0);
        }

        let now = Instant::now();
        tap.input(&frame, now);
        let started = Instant::now();
        let mut out = match translator.step(&frame) {
            Ok(out) => out,
            Err(e) => return fail(format!("pas Hibiki : {e}")),
        };
        emit(EngineEvent::StepTime {
            side,
            duration: started.elapsed(),
        });
        if let Some(event) = tap.output(&out.audio, Instant::now()) {
            emit(event);
        }
        if scheduler
            .after_step(&frame, &out.audio, translator.steps_left())
            .is_some()
        {
            translator.reset();
        }
        if out.audio.is_empty() {
            // Les 2 premiers pas après une réinitialisation ne produisent pas
            // d'audio : du silence garde la sortie au rythme de l'entrée (sinon
            // 160 ms manquent et le tampon de sortie se vide, vu en endurance J1).
            silence.fill(0.0);
            io.output.write(&mut silence);
        } else {
            io.output.write(&mut out.audio);
        }
        if let Some(event) = tap.levels(Instant::now()) {
            emit(event);
        }
    }
    emit(EngineEvent::Status {
        side,
        status: EngineStatus::Stopped,
    });
}

/// Refuse le CPU pour le temps réel (temps par pas ≈ 3 × le budget de 80 ms).
pub fn check_realtime_device(device: DeviceChoice) -> Result<(), String> {
    match device {
        DeviceChoice::Cuda(_) => Ok(()),
        DeviceChoice::Cpu => Err(
            "Hibiki sur CPU est environ 3 fois trop lent pour le temps réel (234 ms par pas pour \
             un budget de 80 ms, spike S-b1) : GPU CUDA requis"
                .into(),
        ),
    }
}
