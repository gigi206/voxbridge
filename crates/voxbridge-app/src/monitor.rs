//! Partie commune aux deux sens : validation, attente du moteur, suivi des
//! événements et état périodique.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use voxbridge_audio_pw::PlayoutCounters;
use voxbridge_core::config::AppConfig;
use voxbridge_core::engine::{EngineEvent, EngineStatus, TranscriptKind};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::validate::{Severity, ValidationContext, validate};

const STATS_PERIOD: Duration = Duration::from_secs(5);
/// Chargement d'Hibiki : 1 à 13 s mesurées ; connexion Gemini : quelques secondes.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// Affiche les problèmes de configuration ; échoue s'il y a une erreur.
pub fn check_config(cfg: &AppConfig, ctx: &ValidationContext) -> Result<()> {
    let issues = validate(cfg, ctx);
    for issue in &issues {
        let label = match issue.severity() {
            Severity::Error => "erreur",
            Severity::Warning => "attention",
        };
        eprintln!("{label} : {issue}");
    }
    if issues.iter().any(|i| i.severity() == Severity::Error) {
        bail!("configuration invalide");
    }
    Ok(())
}

/// Drapeau levé par Ctrl+C (gestionnaire installé une seule fois).
pub fn stop_flag() -> Result<Arc<AtomicBool>> {
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    if let Some(flag) = FLAG.get() {
        return Ok(flag.clone());
    }
    let flag = Arc::new(AtomicBool::new(false));
    let f = flag.clone();
    ctrlc::set_handler(move || f.store(true, Ordering::Relaxed))?;
    Ok(FLAG.get_or_init(|| flag).clone())
}

/// Ligne d'état d'un tampon de sortie.
pub fn playout_line(label: &str, counters: &PlayoutCounters, rate: u32) -> String {
    let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
    format!(
        "{label} : tampon {} ms, trous {}, jetés {}, vidages {}",
        load(&counters.fill) * 1000 / u64::from(rate),
        load(&counters.underruns),
        load(&counters.discarded),
        load(&counters.flushes),
    )
}

/// Agrège les événements des moteurs et affiche un état périodique.
pub struct Monitor {
    step_times: Percentiles,
    end_offsets: Percentiles,
    prompt_tokens: u64,
    response_tokens: u64,
    levels: (f32, f32),
    last_report: Instant,
}

impl Monitor {
    pub fn new() -> Self {
        Self {
            step_times: Percentiles::new(10_000),
            end_offsets: Percentiles::new(1_000),
            prompt_tokens: 0,
            response_tokens: 0,
            levels: (-200.0, -200.0),
            last_report: Instant::now(),
        }
    }

    pub fn on_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => println!("état : {status:?}"),
            EngineEvent::Transcript {
                kind, text, lang, ..
            } => {
                let label = match kind {
                    TranscriptKind::Source => "entendu",
                    TranscriptKind::Translation => "traduit",
                };
                let lang = lang.map_or_else(|| "?".to_owned(), |l| l.to_string());
                println!("[{label} {lang}] {text}");
            }
            EngineEvent::StepTime { duration, .. } => self.step_times.record(duration),
            EngineEvent::Usage {
                prompt_tokens,
                response_tokens,
                ..
            } => {
                self.prompt_tokens += prompt_tokens;
                self.response_tokens += response_tokens;
            }
            EngineEvent::Levels {
                input_dbfs,
                output_dbfs,
                ..
            } => self.levels = (input_dbfs, output_dbfs),
            EngineEvent::EndOffset { duration, .. } => {
                self.end_offsets.record(duration);
                println!("latence de fin de phrase : {:.1} s", duration.as_secs_f32());
            }
            EngineEvent::Error { message, fatal, .. } => {
                let label = if fatal { "ERREUR" } else { "incident" };
                eprintln!("{label} : {message}");
            }
        }
    }

    /// Attend `Ready` ; en cas d'échec, le moteur est déjà arrêté ou à arrêter.
    pub fn wait_ready(&mut self, events: &mpsc::Receiver<EngineEvent>) -> Result<()> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => {
                    let status = match &event {
                        EngineEvent::Status { status, .. } => Some(status.clone()),
                        _ => None,
                    };
                    self.on_event(event);
                    match status {
                        Some(EngineStatus::Ready) => return Ok(()),
                        Some(EngineStatus::Stopped) => {
                            while let Ok(event) = events.try_recv() {
                                self.on_event(event);
                            }
                            bail!("le moteur s'est arrêté avant d'être prêt");
                        }
                        _ => {}
                    }
                }
                Err(_) => bail!("moteur pas prêt après {} s", READY_TIMEOUT.as_secs()),
            }
        }
    }

    /// Traite les événements jusqu'à Ctrl+C ou l'échéance ; `report` produit la
    /// partie audio de l'état périodique.
    pub fn run(
        &mut self,
        events: &mpsc::Receiver<EngineEvent>,
        duration: Option<u64>,
        mut report: impl FnMut() -> String,
    ) -> Result<()> {
        let stop = stop_flag()?;
        let deadline = duration.map(|d| Instant::now() + Duration::from_secs(d));
        while !stop.load(Ordering::Relaxed) && deadline.is_none_or(|d| Instant::now() < d) {
            match events.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => self.on_event(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if self.last_report.elapsed() >= STATS_PERIOD {
                self.report(&report());
            }
        }
        Ok(())
    }

    pub fn drain(&mut self, events: &mpsc::Receiver<EngineEvent>) {
        while let Ok(event) = events.try_recv() {
            self.on_event(event);
        }
    }

    pub fn report(&mut self, audio: &str) {
        self.last_report = Instant::now();
        let ms = |d: Option<Duration>| {
            d.map_or("—".into(), |d| {
                format!("{:.0} ms", d.as_secs_f64() * 1000.0)
            })
        };
        let mut line = format!(
            "entrée {:.0} dB / sortie {:.0} dB | {audio}",
            self.levels.0, self.levels.1
        );
        if !self.step_times.is_empty() {
            line += &format!(
                " | pas p50 {} p99 {}",
                ms(self.step_times.percentile(0.5)),
                ms(self.step_times.percentile(0.99))
            );
        }
        if !self.end_offsets.is_empty() {
            line += &format!(" | latence p50 {}", ms(self.end_offsets.percentile(0.5)));
        }
        if self.prompt_tokens > 0 {
            line += &format!(" | jetons {}/{}", self.prompt_tokens, self.response_tokens);
        }
        println!("{line}");
    }
}
