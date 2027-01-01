//! Démarrage et arrêt d'un sens de traduction sans bloquer l'appelant
//! (interface ou CLI) : un thread par flux construit le moteur, attend qu'il
//! soit prêt, branche l'audio, relaie les événements puis nettoie à l'arrêt.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use voxbridge_audio_pw::{
    AudioError, CaptureStats, IncomingSetup, IncomingStats, NodeInfo, PlayoutCounters, PwThread,
};
use voxbridge_core::config::{AppConfig, AppSelector, EngineKind, HibikiWeights, Side};
use voxbridge_core::engine::{EngineEvent, EngineIo, EngineStatus, TranslationEngine};
use voxbridge_core::mix;
use voxbridge_core::playout::PlayoutConfig;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::{Fault, GeminiEngine};
use voxbridge_gemini::protocol::Compression;
use voxbridge_gemini::reconnect::ReconnectConfig;

use crate::flow_text::{Arrival, Covered, FlowText};
use crate::i18n::stopped_unexpectedly;
use crate::llama::Loading;
use crate::nvidia::{self, Libraries};
use crate::screen::{ScreenHold, ScreenSwitch, Shown};
use crate::seance::Access;
use crate::subtitles::Source;
use crate::subtitles::listening::Listenings;

/// Durée des rings entre PipeWire et le moteur.
const INPUT_RING_SECS: u32 = 2;
const OUTPUT_RING_SECS: u32 = 3;
/// Chargement d'Hibiki : 1 à 13 s mesurées ; connexion Gemini : quelques secondes.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);

pub type SharedPw = Arc<Mutex<PwThread>>;

/// Compteurs audio d'un flux en cours.
#[derive(Clone)]
pub enum FlowStats {
    Outgoing {
        capture: Arc<CaptureStats>,
        playout: Arc<PlayoutCounters>,
    },
    Incoming(Arc<IncomingStats>),
}

pub enum FlowEvent {
    Engine(EngineEvent),
    /// Moteur prêt et audio branché.
    Started(FlowStats),
    Failed(String),
    /// Sous-titres à l'écran impossibles (la traduction continue).
    ScreenFailed(String),
    /// Le flux est entièrement arrêté et nettoyé.
    Finished,
}

pub struct FlowMsg {
    pub side: Side,
    pub event: FlowEvent,
}

pub struct FlowHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl FlowHandle {
    /// Demande l'arrêt et attend la fin du nettoyage.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for FlowHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// La fin du fil d'un flux, dite même s'il panique : sans elle, la page
/// resterait « en marche », puis sur « Arrêt… ».
struct Ending<F: Fn(FlowEvent)>(F);

impl<F: Fn(FlowEvent)> Drop for Ending<F> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            (self.0)(FlowEvent::Failed(stopped_unexpectedly().to_owned()));
        }
        (self.0)(FlowEvent::Finished);
    }
}

/// Démarre le sens `side` de `cfg`. `notify` est appelé après chaque message
/// (l'interface s'en sert pour se redessiner). `screen` : sous-titres de la
/// traduction à l'écran, réglables en marche. `seance` : la séance où écrire
/// le texte, et quand la Conversation l'écrit à sa place.
#[allow(clippy::too_many_arguments)]
pub fn start(
    side: Side,
    cfg: AppConfig,
    api_key: Option<String>,
    pw: SharedPw,
    out: mpsc::Sender<FlowMsg>,
    notify: Arc<dyn Fn() + Send + Sync>,
    screen: Option<ScreenSwitch>,
    seance: Option<(Access, Covered)>,
) -> FlowHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let join = std::thread::Builder::new()
        .name(format!("flux-{side}"))
        .spawn(move || {
            let post = |event| {
                let _ = out.send(FlowMsg { side, event });
                notify();
            };
            let _ending = Ending(&post);
            let arrival = arrival(cfg.flow(side).engine);
            // Horloge et écoutes de la séance (sans séance : l'horloge du
            // flux, aucune écoute partagée).
            let heard = InSeance {
                t0: seance
                    .as_ref()
                    .map_or_else(Instant::now, |(access, _)| access.t0()),
                listenings: seance.as_ref().map(|(access, _)| access.listenings()),
            };
            let text =
                RefCell::new(seance.as_ref().map(|(access, covered)| {
                    FlowText::new(access, side, arrival, covered.clone())
                }));
            let shown = RefCell::new(match (&seance, screen) {
                (Some((access, _)), Some(switch)) if cfg.flow(side).engine.caps().text => Some(
                    show(access, side, &cfg, &pw, arrival, switch, &out, &notify),
                ),
                _ => None,
            });
            let send = |event: FlowEvent| {
                if let FlowEvent::Engine(e) = &event {
                    if let Some(text) = text.borrow_mut().as_mut() {
                        text.on_event(e);
                    }
                    if let Some((text, _)) = shown.borrow_mut().as_mut() {
                        text.on_event(e);
                    }
                }
                post(event);
            };
            // Une phrase se ferme aussi sur un silence.
            let tick = || {
                let written = text.borrow_mut().as_mut().is_some_and(FlowText::tick);
                if let Some((text, _)) = shown.borrow_mut().as_mut() {
                    text.tick();
                }
                if written {
                    notify();
                }
            };
            if let Err(e) = run(side, &cfg, api_key, &pw, heard, &s, &send, &tick) {
                send(FlowEvent::Failed(format!("{e:#}")));
            }
            // Phrase en cours écrite, et le flux ne se montre plus, avant
            // d'annoncer la fin.
            drop(text.take());
            drop(shown.take());
        })
        .expect("création du thread de flux");
    FlowHandle {
        stop,
        join: Some(join),
    }
}

/// Le flux s'inscrit à l'écran de la séance tant qu'il tourne : toute sa
/// traduction, réglée par `switch` ; un échec de la superposition est dit à
/// sa page.
#[allow(clippy::too_many_arguments)]
fn show(
    access: &Access,
    side: Side,
    cfg: &AppConfig,
    pw: &SharedPw,
    arrival: Arrival,
    switch: ScreenSwitch,
    out: &mpsc::Sender<FlowMsg>,
    notify: &Arc<dyn Fn() + Send + Sync>,
) -> (FlowText, ScreenHold) {
    let (flow, text) = FlowText::own(access, side, arrival);
    // Le même son que la Conversation : le micro par défaut est nommé.
    let sound = crate::flow_text::heard(cfg, side).and_then(|source| {
        let default = matches!(source, Source::Mic(None))
            .then(|| lock(pw).default_source().ok().flatten())
            .flatten();
        source.key(default.as_deref())
    });
    let (out, notify) = (out.clone(), notify.clone());
    let hold = access.screen().show(Shown {
        text,
        own: true,
        tracks: vec![(crate::flow_text::track(side), sound)],
        switch,
        since: access.now(),
        t0: access.t0(),
        report: Box::new(move |why| {
            let _ = out.send(FlowMsg {
                side,
                event: FlowEvent::ScreenFailed(why),
            });
            notify();
        }),
    });
    (flow, hold)
}

/// Comment le moteur envoie son texte : Gemini et Hibiki par fragments, la
/// chaîne locale par phrases.
pub fn arrival(engine: EngineKind) -> Arrival {
    match engine {
        EngineKind::Local => Arrival::Sentences,
        EngineKind::Gemini | EngineKind::Hibiki => Arrival::Fragments,
    }
}

pub(crate) fn lock(pw: &SharedPw) -> std::sync::MutexGuard<'_, PwThread> {
    pw.locked()
}

/// Micro à écouter : `chosen`, sinon celui par défaut du système. Le nôtre,
/// « Micro traduit », peut l'être : d'autres sont alors branchés, à choisir.
pub fn mic_or_default(pw: &SharedPw, chosen: Option<String>) -> Result<String, String> {
    if let Some(mic) = chosen {
        return Ok(mic);
    }
    let pw = lock(pw);
    if let Some(mic) = pw.default_source_now().map_err(|e| e.to_string())? {
        return Ok(mic);
    }
    let nodes = pw.list_nodes().map_err(|e| e.to_string())?;
    Err(if nodes.iter().any(NodeInfo::is_real_mic) {
        crate::i18n::tr!("flows.no_default_source_pick_a_microphone")
    } else {
        crate::i18n::no_mic()
    }
    .to_owned())
}

/// Branchement audio différé jusqu'à ce que le moteur soit prêt (sinon l'audio
/// du chargement déborde des rings).
enum PendingAudio {
    Mic {
        name: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
        playout: Arc<PlayoutCounters>,
    },
    Incoming {
        setup: IncomingSetup,
        /// Aucun : le moteur écoute l'appli lui-même.
        engine_producer: Option<rtrb::Producer<f32>>,
        translation_consumer: rtrb::Consumer<f32>,
    },
}

/// Fréquence de la sortie d'un flux : celle de son moteur, ou en local celle
/// de la voix choisie (PipeWire convertit pour le casque).
pub fn output_rate(cfg: &AppConfig, side: Side) -> u32 {
    match cfg.flow(side).engine {
        EngineKind::Local => crate::incoming_local::voice_rate(cfg.incoming.local_reader),
        engine => engine.caps().output_rate,
    }
}

/// Ce qu'un flux tient de la séance.
struct InSeance {
    /// Origine de son horloge.
    t0: Instant,
    /// Ses écoutes : la chaîne locale partage celle de la Conversation.
    listenings: Option<Listenings>,
}

#[allow(clippy::too_many_arguments)]
fn run(
    side: Side,
    cfg: &AppConfig,
    api_key: Option<String>,
    pw: &SharedPw,
    seance: InSeance,
    stop: &AtomicBool,
    send: &dyn Fn(FlowEvent),
    tick: &dyn Fn(),
) -> Result<()> {
    let flow = cfg.flow(side);
    let mut caps = flow.engine.caps();
    caps.output_rate = output_rate(cfg, side);
    // Le moteur local écoute l'appli lui-même (son écoute peut servir aussi
    // à la Conversation) : rien à capturer pour lui ici.
    let listens_itself = flow.engine == EngineKind::Local;
    let input_secs = if listens_itself { 0 } else { INPUT_RING_SECS };
    let (in_producer, in_consumer) = rtrb::RingBuffer::new((caps.input_rate * input_secs) as usize);
    let (out_producer, out_consumer) =
        rtrb::RingBuffer::new((caps.output_rate * OUTPUT_RING_SECS) as usize);
    let (prefill, target, max) = caps.playout_ms;
    let playout_cfg = PlayoutConfig::from_ms(caps.output_rate, prefill, target, max);

    // Avant la session : elle s'arrête la première.
    let _audio = HeldAudio { side, pw };
    let mut pending = match side {
        Side::Outgoing => {
            let name =
                mic_or_default(pw, cfg.mic_of(&cfg.outgoing.mic)).map_err(anyhow::Error::msg)?;
            // Délai dépassé : la commande peut encore s'exécuter ; l'arrêt,
            // traité après elle, la détache du micro virtuel.
            let playout =
                lock(pw).start_virtual_mic(out_consumer, caps.output_rate, playout_cfg)?;
            Some(PendingAudio::Mic {
                name,
                rate: caps.input_rate,
                producer: in_producer,
                playout,
            })
        }
        Side::Incoming => {
            let app = match &cfg.incoming.app {
                Some(AppSelector::Name(name)) => name.clone(),
                None => bail!("aucune application choisie"),
            };
            Some(PendingAudio::Incoming {
                setup: IncomingSetup {
                    app,
                    mode: cfg.incoming.original_mix,
                    engine_rate: caps.input_rate,
                    translation_rate: caps.output_rate,
                    playout: playout_cfg,
                    output: cfg.output_of(&cfg.incoming.output),
                },
                engine_producer: (!listens_itself).then_some(in_producer),
                translation_consumer: out_consumer,
            })
        }
    };

    let engine = build_engine(side, cfg, api_key, pw, seance)?;
    let mut room = CardRoom::default();
    if flow.engine == EngineKind::Hibiki {
        room.0 = Loading::note(cfg.hibiki.weights.vram_needed_mib());
    }
    let (events_tx, events) = mpsc::channel();
    let session = engine.start(
        EngineIo {
            side,
            input: in_consumer,
            output: OutputSink::new(out_producer),
        },
        events_tx,
    )?;

    let lost = lock(pw).lost_flag();
    let result = pump(
        side,
        pw,
        &lost,
        stop,
        send,
        tick,
        &events,
        &mut pending,
        &mut room,
    );
    session.stop();
    while let Ok(event) = events.try_recv() {
        send(FlowEvent::Engine(event));
    }
    result
}

/// Relaie les événements du moteur jusqu'à l'arrêt ; branche l'audio au `Ready`.
/// `tick` à chaque tour, silence compris.
#[allow(clippy::too_many_arguments)]
fn pump(
    side: Side,
    pw: &SharedPw,
    pw_lost: &AtomicBool,
    stop: &AtomicBool,
    send: &dyn Fn(FlowEvent),
    tick: &dyn Fn(),
    events: &mpsc::Receiver<EngineEvent>,
    pending: &mut Option<PendingAudio>,
    room: &mut CardRoom,
) -> Result<()> {
    let deadline = Instant::now() + READY_TIMEOUT;
    // Cause de l'arrêt annoncée par le moteur, reprise dans l'échec du flux ;
    // avant qu'il soit prêt, ce qui l'en empêche encore.
    let mut fatal = None;
    let mut trouble = None;
    let stopped = |fatal: Option<String>| {
        fatal.unwrap_or_else(|| crate::i18n::tr!("flows.the_engine_stopped").into())
    };
    while !stop.load(Ordering::Relaxed) {
        tick();
        if pending.is_some() && Instant::now() > deadline {
            bail!(not_ready(trouble.as_deref()));
        }
        if pw_lost.load(Ordering::Relaxed) {
            bail!(AudioError::Lost);
        }
        let event = match events.recv_timeout(POLL) {
            Ok(event) => room.explain(event),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!(stopped(fatal)),
        };
        let status = match &event {
            EngineEvent::Status { status, .. } => Some(status.clone()),
            EngineEvent::Error {
                message,
                fatal: definitive,
                ..
            } => {
                let kept = if *definitive {
                    &mut fatal
                } else {
                    &mut trouble
                };
                *kept = Some(message.clone());
                None
            }
            _ => None,
        };
        send(FlowEvent::Engine(event));
        match status {
            Some(EngineStatus::Ready) => {
                if let Some(audio) = pending.take() {
                    send(FlowEvent::Started(connect_audio(side, pw, audio)?));
                }
            }
            Some(EngineStatus::Stopped) => bail!(stopped(fatal)),
            _ => {}
        }
    }
    Ok(())
}

/// Place d'Hibiki sur la carte pendant qu'il se charge, et pourquoi il pourrait
/// échouer.
#[derive(Default)]
struct CardRoom(Option<(Loading, Option<String>)>);

impl CardRoom {
    /// `event`, un échec faute de place dit en clair (celui de CUDA ne l'est
    /// pas) ; prêt ou en échec, il ne se charge plus.
    fn explain(&mut self, mut event: EngineEvent) -> EngineEvent {
        match &mut event {
            EngineEvent::Status {
                status: EngineStatus::Ready,
                ..
            } => self.0 = None,
            EngineEvent::Error {
                message,
                fatal: true,
                ..
            } => {
                // De CUDA, ou de cuBLAS créé sur une carte déjà pleine.
                let full = ["out of memory", "ALLOC_FAILED"]
                    .iter()
                    .any(|said| message.contains(said));
                if let Some((_, Some(why))) = self.0.take()
                    && full
                {
                    *message = why;
                }
            }
            _ => {}
        }
        event
    }
}

/// Le moteur n'a pas été prêt à temps, et pourquoi s'il l'a dit.
fn not_ready(why: Option<&str>) -> String {
    let after = crate::i18n::seconds(READY_TIMEOUT.as_secs_f64(), 0);
    let late = crate::i18n::tr!("flows.engine_not_ready_after");
    match why {
        Some(why) => format!("{late}{}{why}", crate::i18n::colon()),
        None => late,
    }
}

fn connect_audio(side: Side, pw: &SharedPw, audio: PendingAudio) -> Result<FlowStats> {
    let pw = lock(pw);
    Ok(match audio {
        PendingAudio::Mic {
            name,
            rate,
            producer,
            playout,
        } => FlowStats::Outgoing {
            capture: pw.start_mic(&name, rate, producer)?,
            playout,
        },
        PendingAudio::Incoming {
            setup,
            engine_producer,
            translation_consumer,
        } => {
            debug_assert_eq!(side, Side::Incoming);
            FlowStats::Incoming(pw.start_incoming(setup, engine_producer, translation_consumer)?)
        }
    })
}

/// Le son d'un flux. Lâché, même par un plantage, il est rendu : l'appli
/// traduite resterait baissée ou muette, et le micro virtuel pris.
struct HeldAudio<'a> {
    side: Side,
    pw: &'a SharedPw,
}

impl Drop for HeldAudio<'_> {
    fn drop(&mut self) {
        match self.side {
            Side::Outgoing => {
                let _ = lock(self.pw).stop_outgoing();
            }
            Side::Incoming => {
                // Verrou rendu avant d'attendre : « Arrêter la lecture » le
                // prend depuis la fenêtre.
                let pending = lock(self.pw).stop_incoming();
                if let Ok(pending) = pending {
                    let _ = pending.wait();
                }
            }
        }
    }
}

fn build_engine(
    side: Side,
    cfg: &AppConfig,
    api_key: Option<String>,
    pw: &SharedPw,
    seance: InSeance,
) -> Result<Box<dyn TranslationEngine>> {
    let flow = cfg.flow(side);
    Ok(match flow.engine {
        EngineKind::Gemini => Box::new(GeminiEngine {
            api_key: api_key.context(crate::i18n::no_gemini_key())?,
            model: cfg.translate_model(side).to_owned(),
            target_language: flow.target_lang.to_string(),
            echo_target_language: mix::echo_target_language(side, &cfg.incoming.original_mix),
            context_window_compression: Some(gemini_compression()?),
            reconnect: gemini_reconnect_config()?,
            fault: gemini_fault()?,
            keep_early_audio: false,
        }),
        EngineKind::Hibiki => hibiki_engine(cfg)?,
        EngineKind::Local => {
            let Some(AppSelector::Name(app)) = &cfg.incoming.app else {
                bail!("aucune application choisie");
            };
            Box::new(crate::incoming_local::LocalEngine::new(
                &cfg.incoming,
                app.clone(),
                pw.clone(),
                seance.t0,
                seance.listenings,
            ))
        }
    })
}

/// Variable d'environnement de développement (absente ou vide : `None`).
fn dev_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Panne simulée sur la première connexion ; développement :
/// `VOXBRIDGE_GEMINI_FAULT=stall:<s>|drop:<s>|freeze:<s>` (`stall:0` : setup
/// sans réponse).
pub(crate) fn gemini_fault() -> Result<Option<Fault>> {
    dev_env("VOXBRIDGE_GEMINI_FAULT")
        .map(|spec| {
            Fault::parse(&spec).with_context(|| {
                format!("VOXBRIDGE_GEMINI_FAULT={spec} : attendu stall:<s>, drop:<s> ou freeze:<s>")
            })
        })
        .transpose()
}

/// Compression du contexte ; développement :
/// `VOXBRIDGE_GEMINI_COMPRESSION_TRIGGER=<jetons>` abaisse son seuil (défaut
/// du serveur : ≈ 105 000 jetons, atteint après 35 min ou plus) pour
/// l'éprouver en quelques minutes.
pub(crate) fn gemini_compression() -> Result<Compression> {
    let trigger_tokens = dev_env("VOXBRIDGE_GEMINI_COMPRESSION_TRIGGER")
        .map(|n| {
            n.parse::<u64>().with_context(|| {
                format!("VOXBRIDGE_GEMINI_COMPRESSION_TRIGGER={n} : nombre de jetons")
            })
        })
        .transpose()?;
    Ok(Compression { trigger_tokens })
}

/// Réglages de rotation ; développement : `VOXBRIDGE_GEMINI_ROTATE_S=<s>`
/// avance la rotation (essais sans attendre 8 min) et ramène l'attente d'une
/// pause à la moitié de ce délai.
pub(crate) fn gemini_reconnect_config() -> Result<ReconnectConfig> {
    let mut cfg = ReconnectConfig::default();
    if let Some(secs) = dev_env("VOXBRIDGE_GEMINI_ROTATE_S") {
        let secs: u64 = secs
            .parse()
            .with_context(|| format!("VOXBRIDGE_GEMINI_ROTATE_S={secs} : nombre de secondes"))?;
        cfg.rotate_after = Duration::from_secs(secs);
        cfg.switch_window = cfg.switch_window.min(cfg.rotate_after / 2);
    }
    Ok(cfg)
}

/// Poids Hibiki présents localement (révision épinglée).
pub fn hibiki_weights_present(weights: HibikiWeights) -> bool {
    crate::weights_dl::place(weights).is_some_and(|p| p.installed().is_some())
}

/// Hibiki peut tourner ici : version CUDA (il ne tient pas le direct sur le
/// processeur), carte assez grande et pilote assez récent ; sinon la raison,
/// rien à télécharger.
/// Les bibliothèques de NVIDIA à télécharger ne l'empêchent pas : elles
/// viennent avec ses poids. Là toutes les deux, il attend la relance.
pub fn hibiki_fits(weights: HibikiWeights) -> Result<(), String> {
    let libraries = nvidia::libraries();
    if !cfg!(feature = "cuda") && libraries == Libraries::Apart {
        return Err(crate::i18n::tr!("flows.hibiki_needs_cuda").to_owned());
    }
    crate::gpu::card_code()?;
    crate::gpu::hibiki_driver()?;
    crate::gpu::card_fits_for(weights.vram_needed_mib())?;
    let waits = match libraries {
        Libraries::Apart | Libraries::InUse | Libraries::Missing => false,
        Libraries::NextLaunch => hibiki_weights_present(weights),
        Libraries::Unusable => true,
    };
    let why = nvidia::trouble().filter(|_| waits);
    why.map_or(Ok(()), |why| Err(why.to_owned()))
}

#[cfg(feature = "hibiki")]
fn hibiki_engine(cfg: &AppConfig) -> Result<Box<dyn TranslationEngine>> {
    use voxbridge_hibiki::model::{HibikiFiles, TranslatorOptions};
    use voxbridge_hibiki::worker::HibikiEngine;

    // Au terminal, rien n'a encore regardé la carte ni son pilote.
    crate::gpu::card_code_now()
        .and_then(|()| crate::gpu::hibiki_driver_now())
        .map_err(anyhow::Error::msg)?;
    if let Some(why) = nvidia::trouble() {
        bail!("{why}");
    }
    let dir = voxbridge_hibiki::weights::local_dir(cfg.hibiki.weights)
        .context(crate::i18n::tr!("flows.hibiki_weights_missing"))?;
    Ok(Box::new(HibikiEngine {
        files: HibikiFiles::from_dir(&dir)?,
        gpu: 0,
        options: TranslatorOptions {
            cfg_alpha: f64::from(cfg.hibiki.cfg_alpha),
            ..TranslatorOptions::default()
        },
    }))
}

#[cfg(not(feature = "hibiki"))]
fn hibiki_engine(_: &AppConfig) -> Result<Box<dyn TranslationEngine>> {
    bail!(
        "{}",
        crate::i18n::tr!("flows.voxbridge_was_built_without_hibiki_feature")
    )
}

/// Pour un flux, une config où seul ce sens est actif (validation par sens).
pub fn single_flow(cfg: &AppConfig, side: Side) -> AppConfig {
    let mut c = cfg.clone();
    c.incoming.flow.enabled = side == Side::Incoming;
    c.outgoing.flow.enabled = side == Side::Outgoing;
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une connexion jamais ouverte : la cause affichée jusque-là reste dite.
    #[test]
    fn a_late_engine_says_what_kept_it() {
        let late = not_ready(None);
        let why = "adresse introuvable";
        let said = not_ready(Some(why));
        assert!(!late.is_empty() && said.starts_with(&late) && said.ends_with(why));
    }

    /// Hibiki qui échoue en se chargeant, la carte déjà prise : la page dit quoi
    /// arrêter. Assez de place, ou prêt : l'erreur reste celle du moteur.
    #[test]
    fn a_full_card_explains_the_failure() {
        let side = Side::Outgoing;
        const FULL: &str = r#"DriverError(CUDA_ERROR_OUT_OF_MEMORY, "out of memory")"#;
        let failed = |message: &str| EngineEvent::Error {
            side,
            message: message.into(),
            fatal: true,
        };
        let ready = EngineEvent::Status {
            side,
            status: EngineStatus::Ready,
        };
        let told = |room: &mut CardRoom, why| match room.explain(failed(why)) {
            EngineEvent::Error { message, .. } => message,
            other => panic!("{other:?}"),
        };
        let said = |room: &mut CardRoom| told(room, FULL);
        let room = |short: Option<&str>| {
            let loading = Loading::for_test();
            let held = loading.held();
            let short = short.map(str::to_owned);
            (CardRoom(Some((loading, short))), held)
        };
        let (mut full, held) = room(Some("pas de place"));
        assert!(held());
        assert_eq!(said(&mut full), "pas de place");
        assert!(!held(), "la place est rendue");
        let (mut free, _) = room(None);
        assert_eq!(said(&mut free), FULL);
        let (mut blas, _) = room(Some("pas de place"));
        assert_eq!(
            told(&mut blas, "CUBLAS_STATUS_ALLOC_FAILED"),
            "pas de place"
        );
        let (mut loaded, held) = room(Some("pas de place"));
        loaded.explain(ready);
        assert!(!held());
        assert_eq!(said(&mut loaded), FULL);
        // Place comptée large : il peut échouer pour autre chose.
        let (mut other, _) = room(Some("pas de place"));
        assert_eq!(told(&mut other, "poids abîmés"), "poids abîmés");
    }

    /// Un fil qui panique le dit, puis dit sa fin.
    #[test]
    fn a_crashed_flow_still_ends() {
        let (tx, rx) = mpsc::channel();
        let crashed = std::thread::spawn(move || {
            let post = |event| {
                let _ = tx.send(event);
            };
            let _ending = Ending(&post);
            // Sans passer par le message de panique, attendu ici.
            std::panic::resume_unwind(Box::new(()));
        });
        assert!(crashed.join().is_err());
        assert!(matches!(rx.recv(), Ok(FlowEvent::Failed(_))));
        assert!(matches!(rx.recv(), Ok(FlowEvent::Finished)));
        assert!(rx.recv().is_err());
    }

    /// Un flux qui plante rend le micro virtuel et le son de l'appli : le
    /// suivant les prend. Demande une appli `essai-appli` qui joue.
    #[test]
    #[ignore = "serveur PipeWire"]
    fn a_crashed_flow_gives_the_sound_back() {
        let pw: SharedPw = Arc::new(Mutex::new(PwThread::spawn().unwrap()));
        let playout = PlayoutConfig::from_ms(24_000, 100, 100, 300);
        let sound = || rtrb::RingBuffer::<f32>::new(48_000).1;
        let start = |side| match side {
            Side::Outgoing => lock(&pw)
                .start_virtual_mic(sound(), 24_000, playout)
                .map(drop),
            Side::Incoming => {
                let setup = IncomingSetup {
                    app: "essai-appli".into(),
                    output: None,
                    mode: voxbridge_core::config::OriginalMix::Ducked { level: 0.2 },
                    engine_rate: 16_000,
                    translation_rate: 24_000,
                    playout,
                };
                lock(&pw).start_incoming(setup, None, sound()).map(drop)
            }
        };
        for side in [Side::Outgoing, Side::Incoming] {
            let crashed = crate::guarded::crash_of(|| {
                let _audio = HeldAudio { side, pw: &pw };
                start(side).unwrap();
                assert!(start(side).is_err(), "pris par le premier");
                std::panic::resume_unwind(Box::new(()));
            });
            assert!(crashed.is_some());
            start(side).unwrap();
        }
    }
}
