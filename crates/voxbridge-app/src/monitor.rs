//! Partie commune aux deux sens : validation, attente du moteur, suivi des
//! événements et état périodique.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use voxbridge_audio_pw::PlayoutCounters;
use voxbridge_audio_pw::{PwThread, redirect_state_file};
use voxbridge_core::config::{AppConfig, OnScreen, Side};
use voxbridge_core::engine::{EngineEvent, TranscriptKind};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::validate::{Severity, ValidationContext, validate};

use crate::flow_text::Covered;
use crate::flows::{self, FlowEvent, FlowStats};
use crate::screen::ScreenSwitch;
use crate::seance::Seance;

const STATS_PERIOD: Duration = Duration::from_secs(5);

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
        "{label} : tampon {} ms, trous {} (max {} ms), jetés {}, vidages {}",
        load(&counters.fill) * 1000 / u64::from(rate),
        load(&counters.underruns),
        load(&counters.longest_gap) * 1000 / u64::from(rate),
        load(&counters.discarded),
        load(&counters.flushes),
    )
}

/// Agrège les événements des moteurs et affiche un état périodique. Chaque
/// ligne commence par le temps écoulé depuis le lancement (`[  12.345 s]`),
/// pour rapprocher le journal d'un enregistrement (rotations, trous).
pub struct Monitor {
    start: Instant,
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
            start: Instant::now(),
            step_times: Percentiles::new(10_000),
            end_offsets: Percentiles::new(1_000),
            prompt_tokens: 0,
            response_tokens: 0,
            levels: (-200.0, -200.0),
            last_report: Instant::now(),
        }
    }

    /// Préfixe de ligne : temps écoulé depuis le lancement.
    fn stamp(&self) -> String {
        format!("[{:8.3} s]", self.start.elapsed().as_secs_f64())
    }

    /// Origine des temps du journal, en secondes depuis l'epoch Unix
    /// (comparable à `date +%s.%N`).
    pub fn print_origin(&self) {
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
            - self.start.elapsed().as_secs_f64();
        println!(
            "{} origine du journal : {epoch:.3} s (epoch Unix)",
            self.stamp()
        );
    }

    pub fn on_event(&mut self, event: EngineEvent) {
        let t = self.stamp();
        match event {
            EngineEvent::Status { status, .. } => println!("{t} état : {status:?}"),
            EngineEvent::Transcript {
                kind, text, lang, ..
            } => {
                let label = match kind {
                    TranscriptKind::Source => "entendu",
                    TranscriptKind::Translation => "traduit",
                };
                let lang = lang.map_or_else(|| "?".to_owned(), |l| l.to_string());
                println!("{t} [{label} {lang}] {text}");
            }
            // Doublé par `Transcript`, affiché ci-dessus.
            EngineEvent::Segment { .. } => {}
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
                println!(
                    "{t} latence de fin de phrase : {:.1} s",
                    duration.as_secs_f32()
                );
            }
            EngineEvent::Notice { message, .. } | EngineEvent::Diagnostic { message, .. } => {
                println!("{t} info : {message}")
            }
            EngineEvent::Error { message, fatal, .. } => {
                let label = if fatal { "ERREUR" } else { "incident" };
                eprintln!("{t} {label} : {message}");
            }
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
            "{} entrée {:.0} dB / sortie {:.0} dB | {audio}",
            self.stamp(),
            self.levels.0,
            self.levels.1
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

/// Ligne d'état audio d'un flux en cours.
pub fn stats_line(stats: &FlowStats, output_rate: u32) -> String {
    match stats {
        FlowStats::Outgoing { capture, playout } => {
            let (frames, overflow) = capture.snapshot();
            let mic = if capture.unplugged.load(Ordering::Relaxed) {
                "MICRO DÉBRANCHÉ | "
            } else {
                ""
            };
            let replugs = capture.replugs.load(Ordering::Relaxed);
            let replugs = if replugs > 0 {
                format!(", rebranché {replugs} fois")
            } else {
                String::new()
            };
            format!(
                "{mic}capté {frames} (perdu {overflow}{replugs}) | {}",
                playout_line("micro traduit", playout, output_rate)
            )
        }
        FlowStats::Incoming(stats) => {
            let (frames, overflow) = stats.capture.snapshot();
            let mut line = format!(
                "flux appli {} | capté {frames} (perdu {overflow}) | {}",
                stats.app_streams.load(Ordering::Relaxed),
                playout_line("traduction", &stats.translation, output_rate),
            );
            if stats.original.delivered.load(Ordering::Relaxed) > 0 {
                line += &format!(
                    " | {} (perdu à la capture {}) | gain {:.2}",
                    playout_line("original", &stats.original, 48_000),
                    stats.original_capture_overflow.load(Ordering::Relaxed),
                    stats.duck_gain()
                );
            }
            line
        }
    }
}

/// Objets d'un type dans le graphe PipeWire (`pw-cli ls Node`, `ls Link`).
fn count_pw_objects(kind: &str) -> Result<usize> {
    let out = voxbridge_paths::command("pw-cli")
        .args(["ls", kind])
        .output()?;
    let marker = format!("type PipeWire:Interface:{kind}");
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(&marker))
        .count())
}

/// Redirections (`target.object`, `target.node`) dans les métadonnées `default`.
fn count_target_metadata() -> Result<usize> {
    let out = voxbridge_paths::command("pw-metadata")
        .args(["-n", "default"])
        .output()?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("'target.object'") || l.contains("'target.node'"))
        .count())
}

/// Développement : `n` démarrages/arrêts du même sens dans un seul processus
/// (un seul fil PipeWire, comme la fenêtre), `hold_secs` secondes chacun. Après
/// chaque arrêt, nœuds et liens du graphe : ils doivent revenir au niveau de
/// départ (critère J3), au micro traduit près, qui reste ; aucune redirection
/// ni fichier d'état ne doit rester.
/// `VOXBRIDGE_CYCLE_CHECK=<commande sh>` : contrôle supplémentaire affiché
/// après chaque arrêt (ex. sortie de l'appli de test).
pub fn run_cycles(
    side: Side,
    cfg: AppConfig,
    api_key: Option<String>,
    n: u32,
    hold_secs: u64,
) -> Result<()> {
    let pw = Arc::new(Mutex::new(PwThread::spawn()?));
    let stop = stop_flag()?;
    let before = (count_pw_objects("Node")?, count_pw_objects("Link")?);
    println!("avant : {} nœuds, {} liens", before.0, before.1);
    let kept = usize::from(side == Side::Outgoing);
    let expected = (before.0 + kept, before.1);
    // Une appli déjà déplacée vers une autre sortie n'est pas de notre fait.
    let moved = count_target_metadata()?;
    let (mut stable, mut changed) = (0, 0);
    for i in 1..=n {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let handle = flows::start(
            side,
            cfg.clone(),
            api_key.clone(),
            pw.clone(),
            tx,
            Arc::new(|| {}),
            None,
            None,
        );
        let mut ready = None;
        let mut failure = None;
        // Attente du moteur prêt et de l'audio branché (chargement d'Hibiki compris).
        while ready.is_none() && failure.is_none() {
            match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(msg) => match msg.event {
                    FlowEvent::Started(_) => ready = Some(started.elapsed()),
                    FlowEvent::Failed(m) => failure = Some(m),
                    FlowEvent::Finished => failure = Some("fin inattendue".into()),
                    FlowEvent::Engine(_) | FlowEvent::ScreenFailed(_) => {}
                },
                Err(_) => failure = Some("pas prêt en 60 s".into()),
            }
        }
        if let Some(m) = failure {
            handle.stop();
            bail!("cycle {i} : {m}");
        }
        let during = count_pw_objects("Node")?;
        std::thread::sleep(Duration::from_secs(hold_secs));
        let stopping = Instant::now();
        handle.stop();
        let stopped = stopping.elapsed();
        // Laisse le serveur PipeWire retirer les objets détruits.
        std::thread::sleep(Duration::from_millis(500));
        let after = (count_pw_objects("Node")?, count_pw_objects("Link")?);
        let targets = count_target_metadata()?;
        let state = redirect_state_file().is_some_and(|p| p.exists());
        let check = std::env::var("VOXBRIDGE_CYCLE_CHECK")
            .ok()
            .filter(|c| !c.is_empty())
            .map(|cmd| {
                voxbridge_paths::command("sh")
                    .args(["-c", &cmd])
                    .output()
                    .map(|o| format!(", contrôle : {}", String::from_utf8_lossy(&o.stdout).trim()))
                    .unwrap_or_else(|e| format!(", contrôle impossible : {e}"))
            })
            .unwrap_or_default();
        let clean = after == expected && targets == moved && !state;
        stable += u32::from(clean);
        changed += u32::from(!clean);
        println!(
            "cycle {i:>2} : prêt en {:.1} s, {during} nœuds en marche, arrêt en {:.2} s → {} nœuds, \
             {} liens, {targets} redirection(s), état {}{check}{}",
            ready.unwrap_or_default().as_secs_f32(),
            stopped.as_secs_f32(),
            after.0,
            after.1,
            if state { "présent" } else { "absent" },
            if clean {
                ""
            } else {
                "  ← différent du départ"
            }
        );
    }
    println!("{stable}/{n} cycles revenus à l'état de départ");
    if changed > 0 {
        bail!("{changed} cycle(s) sans retour à l'état de départ");
    }
    Ok(())
}

/// Fait tourner un sens en ligne de commande jusqu'à Ctrl+C ou l'échéance.
pub fn run_cli(
    side: Side,
    cfg: AppConfig,
    api_key: Option<String>,
    duration: Option<u64>,
) -> Result<()> {
    let output_rate = crate::flows::output_rate(&cfg, side);
    let pw = PwThread::spawn()?;
    if pw.stale_redirects_cleaned > 0 {
        println!(
            "{} redirection(s) laissée(s) par un arrêt brutal précédent : effacée(s)",
            pw.stale_redirects_cleaned
        );
    }
    let pw = Arc::new(Mutex::new(pw));
    let (tx, rx) = mpsc::channel();
    let screen =
        (cfg.on_screen(side) != OnScreen::Off).then(|| ScreenSwitch::new(cfg.on_screen(side)));
    // Une séance le temps de la commande : l'écran la lit.
    let mut seance = Seance::default();
    let access = (seance.access(), Covered::default());
    let handle = flows::start(
        side,
        cfg,
        api_key,
        pw,
        tx,
        Arc::new(|| {}),
        screen,
        Some(access),
    );
    let stop = stop_flag()?;
    // Au-delà de ce que l'horloge sait compter : pas de fin.
    let deadline = duration.and_then(|d| Instant::now().checked_add(Duration::from_secs(d)));
    let mut monitor = Monitor::new();
    monitor.print_origin();
    let mut stats: Option<FlowStats> = None;
    let mut failure = None;
    let mut handle = Some(handle);
    loop {
        if handle.is_some()
            && (stop.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d))
        {
            println!("arrêt…");
            if let Some(h) = handle.take() {
                h.stop();
            }
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(msg) => match msg.event {
                FlowEvent::Engine(event) => monitor.on_event(event),
                FlowEvent::Started(s) => stats = Some(s),
                FlowEvent::Failed(message) => failure = Some(message),
                FlowEvent::ScreenFailed(m) => println!("sous-titres à l'écran : {m}"),
                FlowEvent::Finished => break,
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Some(s) = &stats
            && monitor.last_report.elapsed() >= STATS_PERIOD
        {
            monitor.report(&stats_line(s, output_rate));
        }
    }
    if let Some(s) = &stats {
        monitor.report(&stats_line(s, output_rate));
    }
    match failure {
        Some(message) => bail!(message),
        None => Ok(()),
    }
}
