//! Spike S-c : PipeWire.
//!
//! - `list` : flux audio des applications, micros et sorties ;
//! - `mic` : micro virtuel `translated_mic` alimenté par un son de test, puis silence ;
//! - `capture` : son d'une seule application, par liens directs (M2) ou par
//!   redirection vers un null sink privé (M1), avec analyse des fréquences.
//!
//! Exemple : `mise run spike-audio -- capture --app voxtest-A --method links --out samples/out/a.wav`

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::pod::Pod;
use pw::types::ObjectType;
use voxbridge_core::config::{VIRTUAL_MIC_NODE_NAME, virtual_mic_description};
use voxbridge_core::pcm;

/// Null sink privé de la méthode M1.
const REDIRECT_SINK: &str = "voxbridge_in";
const MIC_RATE: u32 = 24_000;

#[derive(Debug, Parser)]
#[command(about = "Spike S-c : PipeWire")]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Liste les flux audio des applications, les micros et les sorties.
    List,
    /// Crée le micro virtuel et y écrit un son de test, puis du silence.
    Mic {
        #[arg(long, default_value_t = 10)]
        secs: u64,
        #[arg(long, default_value_t = 440.0)]
        freq: f32,
        /// Durée du son de test ; ensuite le ring se vide et le micro doit produire du silence.
        #[arg(long, default_value_t = 5)]
        tone_secs: u64,
    },
    /// Capture le son d'une application.
    Capture {
        /// `application.name` ou `application.process.binary` de l'application.
        #[arg(long)]
        app: String,
        #[arg(long, value_enum)]
        method: Method,
        #[arg(long, default_value_t = 5)]
        secs: u64,
        /// Fréquence demandée à PipeWire (conversion faite par PipeWire).
        #[arg(long, default_value_t = 16_000)]
        rate: u32,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Method {
    /// M2 : liens directs vers les ports de l'application.
    Links,
    /// M1 : redirection de l'application vers un null sink privé.
    Redirect,
}

fn main() -> Result<()> {
    let args = Args::parse();
    pw::init();
    match args.cmd {
        Cmd::List => list(),
        Cmd::Mic {
            secs,
            freq,
            tone_secs,
        } => mic(secs, freq, tone_secs),
        Cmd::Capture {
            app,
            method,
            secs,
            rate,
            out,
        } => capture(&app, method, secs, rate, &out),
    }
}

struct Pw {
    mainloop: pw::main_loop::MainLoopRc,
    _context: pw::context::ContextRc,
    core: pw::core::CoreRc,
}

fn connect() -> Result<Pw> {
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    Ok(Pw {
        mainloop,
        _context: context,
        core,
    })
}

/// Attend que le serveur ait traité toutes les requêtes en cours.
fn roundtrip(pw: &Pw) -> Result<()> {
    let done = Rc::new(std::cell::Cell::new(false));
    let pending = pw.core.sync(0)?;
    let (done_cb, ml) = (done.clone(), pw.mainloop.clone());
    let _listener = pw
        .core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pending {
                done_cb.set(true);
                ml.quit();
            }
        })
        .register();
    while !done.get() {
        pw.mainloop.run();
    }
    Ok(())
}

/// Fait tourner la boucle `secs` secondes ou jusqu'à SIGINT/SIGTERM.
fn run_for(pw: &Pw, secs: u64) {
    let ml = pw.mainloop.clone();
    let timer = pw.mainloop.loop_().add_timer(move |_| ml.quit());
    timer.update_timer(Some(Duration::from_secs(secs)), None);
    let (ml_int, ml_term) = (pw.mainloop.clone(), pw.mainloop.clone());
    let _int = pw
        .mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::INT, move || ml_int.quit());
    let _term = pw
        .mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::TERM, move || ml_term.quit());
    pw.mainloop.run();
}

/// Paramètre EnumFormat : F32 mono à `rate` (PipeWire convertit au besoin).
fn mono_f32_format(rate: u32) -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(rate);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    spa::pod::serialize::PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        }),
    )
    .expect("sérialisation du format")
    .0
    .into_inner()
}

#[derive(Debug, Clone, Default)]
struct NodeInfo {
    id: u32,
    class: String,
    name: String,
    app: String,
    binary: String,
    pid: String,
    media: String,
    serial: String,
}

fn node_info(id: u32, props: &spa::utils::dict::DictRef) -> NodeInfo {
    let get = |k: &str| props.get(k).unwrap_or_default().to_owned();
    NodeInfo {
        id,
        class: get("media.class"),
        name: get("node.name"),
        app: get("application.name"),
        binary: get("application.process.binary"),
        pid: get("application.process.id"),
        media: get("media.name"),
        serial: get("object.serial"),
    }
}

fn list() -> Result<()> {
    let pw = connect()?;
    let registry = pw.core.get_registry_rc()?;
    let nodes: Rc<RefCell<Vec<NodeInfo>>> = Rc::default();
    let n = nodes.clone();
    let _listener = registry
        .add_listener_local()
        .global(move |g| {
            if g.type_ == ObjectType::Node
                && let Some(props) = g.props
            {
                n.borrow_mut().push(node_info(g.id, props));
            }
        })
        .register();
    roundtrip(&pw)?;
    for (title, class) in [
        ("Applications qui jouent du son", "Stream/Output/Audio"),
        ("Micros (sources)", "Audio/Source"),
        ("Sorties (sinks)", "Audio/Sink"),
    ] {
        println!("== {title}");
        for n in nodes.borrow().iter().filter(|n| n.class == class) {
            println!(
                "  id {:>4} serial {:>6}  app={:?} binaire={:?} pid={:?} média={:?} nœud={:?}",
                n.id, n.serial, n.app, n.binary, n.pid, n.media, n.name
            );
        }
    }
    Ok(())
}

/// Compteurs partagés avec le callback temps réel.
#[derive(Default)]
struct RtStats {
    frames: AtomicU64,
    silence_filled: AtomicU64,
    cycles: AtomicU64,
}

fn mic(secs: u64, freq: f32, tone_secs: u64) -> Result<()> {
    let pw = connect()?;
    // 1 s de tampon entre le « moteur » (minuterie) et le callback temps réel.
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(MIC_RATE as usize);
    let stats = Arc::new(RtStats::default());

    let stream = pw::stream::StreamBox::new(
        &pw.core,
        "voxbridge-micro-traduit",
        properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_ROLE => "Communication",
            *pw::keys::MEDIA_CLASS => "Audio/Source",
            *pw::keys::NODE_NAME => VIRTUAL_MIC_NODE_NAME,
            *pw::keys::NODE_DESCRIPTION => virtual_mic_description(),
        },
    )?;
    let rt = stats.clone();
    let _listener = stream
        .add_local_listener_with_user_data(consumer)
        .process(move |stream, consumer| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let requested = buffer.requested() as usize;
            let data = &mut buffer.datas_mut()[0];
            let Some(slice) = data.data() else {
                return;
            };
            let capacity = slice.len() / 4;
            let n = if requested > 0 {
                requested.min(capacity)
            } else {
                capacity.min(1024)
            };
            let available = consumer.slots().min(n);
            if available > 0
                && let Ok(chunk) = consumer.read_chunk(available)
            {
                let (a, b) = chunk.as_slices();
                for (i, s) in a.iter().chain(b).enumerate() {
                    slice[i * 4..i * 4 + 4].copy_from_slice(&s.to_le_bytes());
                }
                chunk.commit_all();
            }
            // Pas de données : silence plutôt qu'un trou.
            slice[available * 4..n * 4].fill(0);
            rt.frames.fetch_add(n as u64, Ordering::Relaxed);
            rt.silence_filled
                .fetch_add((n - available) as u64, Ordering::Relaxed);
            rt.cycles.fetch_add(1, Ordering::Relaxed);
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = 4;
            *chunk.size_mut() = (n * 4) as u32;
        })
        .register()?;
    let format = mono_f32_format(MIC_RATE);
    let mut params = [Pod::from_bytes(&format).context("pod de format")?];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
        &mut params,
    )?;

    // « Moteur » simulé : 20 ms de sinus toutes les 20 ms pendant `tone_secs`.
    let start = Instant::now();
    let generator_state = RefCell::new((producer, 0.0f32));
    let pushed_total = Rc::new(std::cell::Cell::new(0u64));
    let pt = pushed_total.clone();
    let generator = pw.mainloop.loop_().add_timer(move |_| {
        if start.elapsed() >= Duration::from_secs(tone_secs) {
            return;
        }
        let (producer, phase) = &mut *generator_state.borrow_mut();
        // 100 ms d'avance pour absorber l'irrégularité de la minuterie.
        let due = (start.elapsed().as_secs_f64() * MIC_RATE as f64) as u64 + MIC_RATE as u64 / 10;
        let mut pushed = pt.get();
        while pushed < due && producer.slots() > 0 {
            *phase = (*phase + 2.0 * std::f32::consts::PI * freq / MIC_RATE as f32)
                % (2.0 * std::f32::consts::PI);
            let _ = producer.push(0.3 * phase.sin());
            pushed += 1;
        }
        pt.set(pushed);
    });
    generator.update_timer(
        Some(Duration::from_millis(20)),
        Some(Duration::from_millis(20)),
    );

    println!(
        "Micro virtuel « {} » ({VIRTUAL_MIC_NODE_NAME}) actif {secs} s : {freq} Hz pendant {tone_secs} s, puis silence.",
        virtual_mic_description()
    );
    run_for(&pw, secs);
    let frames = stats.frames.load(Ordering::Relaxed);
    println!(
        "cycles {} | échantillons livrés {} | dont silence de bouche-trou {} | poussés par le moteur {}",
        stats.cycles.load(Ordering::Relaxed),
        frames,
        stats.silence_filled.load(Ordering::Relaxed),
        pushed_total.get()
    );
    Ok(())
}

#[derive(Debug, Clone)]
struct PortInfo {
    node: u32,
    output: bool,
    monitor: bool,
    channel: String,
}

type Target = (Option<String>, String);

#[derive(Default)]
struct Graph {
    app_nodes: BTreeMap<u32, NodeInfo>,
    ports: BTreeMap<u32, PortInfo>,
    our_node: Option<u32>,
    sink_serial: Option<String>,
    metadata: Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>,
    /// Sortie choisie pour un flux (`target.object` : type, valeur).
    targets: BTreeMap<u32, Target>,
    /// Flux redirigés, et leur sortie d'avant.
    redirected: BTreeMap<u32, Option<Target>>,
    links: Vec<pw::link::Link>,
    linked: BTreeSet<(u32, u32)>,
}

impl Graph {
    fn matches(app: &str, n: &NodeInfo) -> bool {
        n.class == "Stream/Output/Audio" && (n.app == app || n.binary == app)
    }

    /// M2 : relie chaque port de sortie des flux de l'appli à notre port d'entrée.
    fn link_all(&mut self, core: &pw::core::CoreRc) {
        let Some(our) = self.our_node else {
            return;
        };
        let inputs: Vec<u32> = self
            .ports
            .iter()
            .filter(|(_, p)| p.node == our && !p.output)
            .map(|(id, _)| *id)
            .collect();
        let outputs: Vec<(u32, u32, String)> = self
            .ports
            .iter()
            .filter(|(_, p)| p.output && !p.monitor && self.app_nodes.contains_key(&p.node))
            .map(|(id, p)| (*id, p.node, p.channel.clone()))
            .collect();
        for &input in &inputs {
            for (output, node, channel) in &outputs {
                if !self.linked.insert((*output, input)) {
                    continue;
                }
                match core.create_object::<pw::link::Link>(
                    "link-factory",
                    &properties! {
                        "link.output.node" => node.to_string(),
                        "link.output.port" => output.to_string(),
                        "link.input.node" => our.to_string(),
                        "link.input.port" => input.to_string(),
                        "object.linger" => "false",
                    },
                ) {
                    Ok(link) => {
                        println!(
                            "lien créé : nœud {node} port {output} ({channel}) → port {input}"
                        );
                        self.links.push(link);
                    }
                    Err(e) => println!("échec du lien {output} → {input} : {e}"),
                }
            }
        }
    }

    /// M1 : pointe chaque flux de l'appli vers le null sink (par son serial),
    /// une fois notre capture prête : les sorties d'avant sont alors connues.
    fn redirect_all(&mut self) {
        let (Some(_), Some((metadata, _)), Some(serial)) =
            (self.our_node, &self.metadata, &self.sink_serial)
        else {
            return;
        };
        for id in self.app_nodes.keys() {
            if let Entry::Vacant(slot) = self.redirected.entry(*id) {
                slot.insert(self.targets.get(id).cloned());
                metadata.set_property(*id, "target.object", Some("Spa:Id"), Some(serial));
                println!("flux {id} redirigé vers {REDIRECT_SINK} (serial {serial})");
            }
        }
    }

    /// Rend à chaque flux sa sortie d'avant ; combien étaient redirigés.
    fn restore_all(&mut self) -> usize {
        let redirected = std::mem::take(&mut self.redirected);
        if let Some((metadata, _)) = &self.metadata {
            for (id, before) in &redirected {
                let (kind, value) = before.as_ref().map_or((None, None), |(kind, value)| {
                    (kind.as_deref(), Some(value.as_str()))
                });
                metadata.set_property(*id, "target.object", kind, value);
                println!("flux {id} : redirection retirée");
            }
        }
        redirected.len()
    }
}

/// Suit les sorties choisies pour les flux.
fn watch_targets(
    graph: Rc<RefCell<Graph>>,
    metadata: &pw::metadata::Metadata,
) -> pw::metadata::MetadataListener {
    metadata
        .add_listener_local()
        .property(move |subject, key, kind, value| {
            let mut graph = graph.borrow_mut();
            match (key, value) {
                (Some("target.object"), Some(value)) => {
                    let target = (kind.map(str::to_owned), value.to_owned());
                    graph.targets.insert(subject, target);
                }
                (Some("target.object") | None, _) => {
                    graph.targets.remove(&subject);
                }
                _ => {}
            }
            0
        })
        .register()
}

struct CaptureData {
    producer: rtrb::Producer<f32>,
    rate: u32,
    channels: u32,
    format: spa::param::audio::AudioInfoRaw,
}

fn capture(app: &str, method: Method, secs: u64, rate: u32, out: &Path) -> Result<()> {
    let pw = connect()?;
    let registry = pw.core.get_registry_rc()?;
    let graph: Rc<RefCell<Graph>> = Rc::default();

    // M1 : null sink privé, détruit avec le client (pas de linger).
    let _sink = match method {
        Method::Redirect => Some(pw.core.create_object::<pw::node::Node>(
            "adapter",
            &properties! {
                "factory.name" => "support.null-audio-sink",
                *pw::keys::NODE_NAME => REDIRECT_SINK,
                *pw::keys::NODE_DESCRIPTION => "voxbridge (capture)",
                *pw::keys::MEDIA_CLASS => "Audio/Sink",
                "audio.position" => "FL,FR",
                "object.linger" => "false",
            },
        )?),
        Method::Links => None,
    };

    let app_name = app.to_owned();
    let (g, core, reg) = (graph.clone(), pw.core.clone(), registry.clone());
    let _reg_listener = registry
        .add_listener_local()
        .global(move |global| {
            let Some(props) = global.props else {
                return;
            };
            let mut graph = g.borrow_mut();
            match global.type_ {
                ObjectType::Node => {
                    let info = node_info(global.id, props);
                    if info.name == REDIRECT_SINK {
                        graph.sink_serial = Some(info.serial.clone());
                    } else if Graph::matches(&app_name, &info)
                        && info.pid != std::process::id().to_string()
                    {
                        println!(
                            "flux de l'appli trouvé : id {} serial {} média {:?}",
                            info.id, info.serial, info.media
                        );
                        graph.app_nodes.insert(global.id, info);
                    }
                }
                ObjectType::Port => {
                    let get = |k: &str| props.get(k).unwrap_or_default();
                    if let Ok(node) = get("node.id").parse() {
                        graph.ports.insert(
                            global.id,
                            PortInfo {
                                node,
                                output: get("port.direction") == "out",
                                monitor: get("port.monitor") == "true",
                                channel: get("audio.channel").to_owned(),
                            },
                        );
                    }
                }
                ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                    match reg.bind::<pw::metadata::Metadata, _>(global) {
                        Ok(m) => {
                            let listener = watch_targets(g.clone(), &m);
                            graph.metadata = Some((m, listener));
                        }
                        Err(e) => println!("métadonnées « default » inaccessibles : {e}"),
                    }
                }
                _ => {}
            }
            match method {
                Method::Links => graph.link_all(&core),
                Method::Redirect => graph.redirect_all(),
            }
        })
        .global_remove({
            let g = graph.clone();
            move |id| {
                let mut graph = g.borrow_mut();
                if graph.app_nodes.remove(&id).is_some() {
                    println!("flux {id} disparu");
                }
                graph.ports.remove(&id);
                graph.redirected.remove(&id);
            }
        })
        .register();
    roundtrip(&pw)?;

    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(rate as usize * 2);
    let consumer = RefCell::new(consumer);
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => "voxbridge_capture",
        *pw::keys::NODE_DONT_RECONNECT => "true",
        "node.dont-move" => "true",
    };
    if let Method::Redirect = method {
        props.insert(*pw::keys::TARGET_OBJECT, REDIRECT_SINK);
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = pw::stream::StreamBox::new(&pw.core, "voxbridge-capture", props)?;
    let overflow = Arc::new(AtomicU64::new(0));
    let ov = overflow.clone();
    let _listener = stream
        .add_local_listener_with_user_data(CaptureData {
            producer,
            rate: 0,
            channels: 0,
            format: Default::default(),
        })
        .param_changed(|_, data, id, param| {
            let Some(param) = param else {
                return;
            };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if data.format.parse(param).is_ok() {
                data.rate = data.format.rate();
                data.channels = data.format.channels();
                println!(
                    "format négocié : {:?} {} Hz {} canal(aux)",
                    data.format.format(),
                    data.rate,
                    data.channels
                );
            }
        })
        .process(move |stream, data| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let d = &mut buffer.datas_mut()[0];
            let (offset, size) = (d.chunk().offset() as usize, d.chunk().size() as usize);
            let Some(bytes) = d.data() else {
                return;
            };
            let bytes = &bytes[offset..(offset + size).min(bytes.len())];
            for &s in bytes.as_chunks::<4>().0 {
                let v = f32::from_le_bytes(s);
                if data.producer.push(v).is_err() {
                    ov.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
        .register()?;
    let format = mono_f32_format(rate);
    let mut params = [Pod::from_bytes(&format).context("pod de format")?];
    let mut flags = pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS;
    if let Method::Redirect = method {
        flags |= pw::stream::StreamFlags::AUTOCONNECT;
    }
    stream.connect(spa::utils::Direction::Input, None, flags, &mut params)?;
    // L'identifiant du nœud n'est attribué qu'après l'enregistrement côté serveur.
    let deadline = Instant::now() + Duration::from_secs(2);
    while stream.node_id() == spa::sys::SPA_ID_INVALID && Instant::now() < deadline {
        roundtrip(&pw)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    anyhow::ensure!(
        stream.node_id() != spa::sys::SPA_ID_INVALID,
        "le nœud de capture n'a pas reçu d'identifiant"
    );
    graph.borrow_mut().our_node = Some(stream.node_id());
    println!("nœud de capture : {}", stream.node_id());
    roundtrip(&pw)?;
    match method {
        Method::Links => graph.borrow_mut().link_all(&pw.core),
        Method::Redirect => graph.borrow_mut().redirect_all(),
    }

    // Vidage du ring sur le thread principal.
    let samples: Rc<RefCell<Vec<f32>>> = Rc::default();
    let first_sample: Rc<std::cell::Cell<Option<Instant>>> = Rc::default();
    let (s, f) = (samples.clone(), first_sample.clone());
    let drain = pw.mainloop.loop_().add_timer(move |_| {
        let mut consumer = consumer.borrow_mut();
        let n = consumer.slots();
        if n == 0 {
            return;
        }
        if f.get().is_none() {
            f.set(Some(Instant::now()));
        }
        if let Ok(chunk) = consumer.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            let mut s = s.borrow_mut();
            s.extend_from_slice(a);
            s.extend_from_slice(b);
            chunk.commit_all();
        }
    });
    drain.update_timer(
        Some(Duration::from_millis(50)),
        Some(Duration::from_millis(50)),
    );

    println!("capture de « {app} » ({method:?}) pendant {secs} s à {rate} Hz…");
    run_for(&pw, secs);
    let elapsed = first_sample.get().map(|t| t.elapsed());
    let redirected = graph.borrow_mut().restore_all();
    roundtrip(&pw)?;

    let samples = samples.borrow();
    let per_sec = elapsed.map_or(0.0, |e| samples.len() as f64 / e.as_secs_f64());
    let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    println!(
        "échantillons : {} ({:.0}/s mesurés pour {rate} demandés) | crête {:.3} | débordements {}",
        samples.len(),
        per_sec,
        peak,
        overflow.load(Ordering::Relaxed)
    );
    for freq in [440.0, 1000.0] {
        println!(
            "énergie à {freq:>6} Hz : {:>6.1} dB",
            goertzel_db(&samples, rate, freq)
        );
    }
    println!(
        "liens créés : {} | flux redirigés : {redirected}",
        graph.borrow().links.len()
    );
    write_wav(out, &samples, rate)?;
    println!("capture écrite dans {}", out.display());
    Ok(())
}

/// Puissance relative (dB) d'une fréquence par l'algorithme de Goertzel.
fn goertzel_db(samples: &[f32], rate: u32, freq: f32) -> f32 {
    if samples.is_empty() {
        return f32::NEG_INFINITY;
    }
    let w = 2.0 * std::f32::consts::PI * freq / rate as f32;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = (s1 * s1 + s2 * s2 - coeff * s1 * s2) / (samples.len() as f32).powi(2);
    10.0 * power.max(1e-20).log10()
}

fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        writer.write_sample(pcm::f32_to_i16(s))?;
    }
    writer.finalize()?;
    Ok(())
}
