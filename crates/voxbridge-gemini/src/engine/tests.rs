use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use voxbridge_core::engine::EngineStatus;
use voxbridge_core::voice::OutputSink;

use super::*;
use crate::fake_server::{FakeConn, FakeServer, PATIENCE, received, within};

/// Une tâche bloquante restée en cours (résolution DNS) ne retient pas
/// la fin de la session.
#[test]
fn a_stuck_lookup_does_not_hold_the_end_of_a_session() {
    let t = std::time::Instant::now();
    run_session(async {
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(10)));
    });
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn fault_spec() {
    assert_eq!(
        Fault::parse("stall:30"),
        Some(Fault::Stall(Duration::from_secs(30)))
    );
    assert_eq!(
        Fault::parse("drop: 5"),
        Some(Fault::Drop(Duration::from_secs(5)))
    );
    assert_eq!(Fault::parse("drop"), None);
    assert_eq!(
        Fault::parse("freeze:3"),
        Some(Fault::Freeze(Duration::from_secs(3)))
    );
    assert_eq!(Fault::parse("gel:3"), None);
}

#[test]
fn queue_is_trimmed_from_the_oldest_block() {
    let mut queue: VecDeque<Vec<f32>> = (0..5).map(|i| vec![i as f32; 10]).collect();
    let mut queued = 50;
    assert_eq!(trim_queue(&mut queue, &mut queued, 50), 0);
    assert_eq!(trim_queue(&mut queue, &mut queued, 25), 30);
    assert_eq!(queued, 20);
    assert_eq!(queue.front().unwrap()[0], 3.0);
}

/// Contre le vrai serveur : un code de langue inconnu arrête la session
/// au lieu de la reconnecter sans fin.
/// `GEMINI_API_KEY=… cargo test -p voxbridge-gemini --lib -- --ignored unknown_language`
#[test]
#[ignore = "accès réseau à Google, clé réelle"]
fn unknown_language_stops_the_session() {
    session::install_crypto_provider();
    let engine = Box::new(GeminiEngine {
        api_key: std::env::var("GEMINI_API_KEY").expect("GEMINI_API_KEY absente"),
        model: "gemini-3.5-live-translate-preview".into(),
        target_language: "xx".into(),
        echo_target_language: false,
        context_window_compression: None,
        reconnect: ReconnectConfig::default(),
        fault: None,
        keep_early_audio: true,
    });
    let (mut input, engine_input) = rtrb::RingBuffer::new(64_000);
    let (engine_output, _output) = rtrb::RingBuffer::new(48_000);
    let (tx, events) = std::sync::mpsc::channel();
    let io = EngineIo {
        side: Side::Incoming,
        input: engine_input,
        output: voxbridge_core::voice::OutputSink::new(engine_output),
    };
    for _ in 0..32_000 {
        let _ = input.push(0.0);
    }
    let session = engine.start(io, tx).unwrap();
    std::thread::sleep(Duration::from_secs(12));
    session.stop();
    let events: Vec<EngineEvent> = events.try_iter().collect();
    let fatal = events.iter().filter(|e| {
        matches!(e, EngineEvent::Error { message, fatal: true, .. } if message.contains("« xx »"))
    });
    assert_eq!(fatal.count(), 1, "{events:?}");
    let reconnected = events.iter().any(|e| {
        matches!(
            e,
            EngineEvent::Status {
                status: voxbridge_core::engine::EngineStatus::Reconnecting { .. },
                ..
            }
        )
    });
    assert!(!reconnected, "{events:?}");
}

/// Une session contre le faux service : micro et écoute tenus par l'essai.
struct Session {
    mic: rtrb::Producer<f32>,
    /// Ce qu'un auditeur a entendu, tant que `listening`.
    heard: Arc<Mutex<Vec<f32>>>,
    listening: Arc<AtomicBool>,
    events: std::sync::mpsc::Receiver<EngineEvent>,
    seen: Vec<EngineEvent>,
    stop: watch::Sender<bool>,
    driver: tokio::task::JoinHandle<()>,
}

impl Session {
    /// Réglages patients : seul ce que l'essai raccourcit arrive tout seul.
    fn start(server: &FakeServer, set: impl FnOnce(&mut GeminiEngine)) -> Self {
        let long = 3 * PATIENCE;
        let mut engine = GeminiEngine {
            api_key: "cle-de-test".into(),
            model: "essai".into(),
            target_language: "xx".into(),
            echo_target_language: false,
            context_window_compression: None,
            reconnect: ReconnectConfig {
                rotate_after: long,
                switch_window: long,
                go_away_grace: long,
                setup_timeout: long,
                watchdog: long,
                watchdog_startup: long,
                backoff_base: Duration::from_millis(20),
                ..ReconnectConfig::default()
            },
            fault: None,
            keep_early_audio: false,
        };
        set(&mut engine);
        let (mic, input) = rtrb::RingBuffer::new(100 * CHUNK);
        let (output, mut speaker) = rtrb::RingBuffer::new(2 * OUTPUT_RATE as usize);
        let (tx, events) = std::sync::mpsc::channel();
        let (stop, stopped) = watch::channel(false);
        let io = EngineIo {
            side: Side::Outgoing,
            input,
            output: OutputSink::new(output),
        };
        let heard = Arc::<Mutex<Vec<f32>>>::default();
        let listening = Arc::new(AtomicBool::new(true));
        let (ears, on) = (heard.clone(), listening.clone());
        tokio::spawn(async move {
            while !speaker.is_abandoned() {
                if on.load(Ordering::Relaxed) {
                    ears.locked()
                        .extend(std::iter::from_fn(|| speaker.pop().ok()));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        Self {
            mic,
            heard,
            listening,
            events,
            seen: Vec::new(),
            stop,
            driver: tokio::spawn(drive(engine, io, tx, stopped, server.url.clone())),
        }
    }

    /// Un bloc de 100 ms par niveau.
    fn speak(&mut self, levels: impl IntoIterator<Item = f32>) {
        for level in levels {
            for _ in 0..CHUNK {
                self.mic.push(level).expect("micro plein");
            }
        }
    }

    /// Le moteur a pris tout le son du micro.
    async fn taken(&mut self) {
        let empty = 100 * CHUNK;
        self.until("le son du micro pris", |s| s.mic.slots() == empty)
            .await;
    }

    async fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(self) {
            assert!(Instant::now() < deadline, "toujours pas : {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Attend un événement qui n'a pas encore été attendu.
    async fn event(&mut self, what: &str, wanted: impl Fn(&EngineEvent) -> bool) {
        within(what, async {
            loop {
                let event = received(&self.events).await;
                let found = wanted(&event);
                self.seen.push(event);
                if found {
                    return;
                }
            }
        })
        .await;
    }

    async fn status(&mut self, wanted: EngineStatus) {
        let what = format!("{wanted:?}");
        self.event(
            &what,
            |e| matches!(e, EngineEvent::Status { status, .. } if *status == wanted),
        )
        .await;
    }

    async fn notice(&mut self, part: &str) {
        self.event(
            part,
            |e| matches!(e, EngineEvent::Notice { message, .. } if message.contains(part)),
        )
        .await;
    }

    async fn transcript(&mut self, wanted: &str) {
        self.event(
            wanted,
            |e| matches!(e, EngineEvent::Transcript { text, .. } if text == wanted),
        )
        .await;
    }

    async fn hears(&mut self, level: f32, samples: usize) {
        self.until(&format!("{level} entendu"), |s| {
            s.heard.locked().iter().filter(|&&x| is(x, level)).count() >= samples
        })
        .await;
    }

    /// Arrêt demandé, puis tout ce que la session a dit.
    async fn end(mut self) -> Vec<EngineEvent> {
        self.stop.send(true).unwrap();
        within("la fin de la session", self.driver).await.unwrap();
        self.seen.extend(self.events.try_iter());
        self.seen
    }
}

/// Même niveau, à l'arrondi du son sur 16 bits près.
fn is(sample: f32, level: f32) -> bool {
    (sample - level).abs() < 1e-3
}

/// Réponse du service : un quart de seconde de son par niveau, et son texte.
fn spoken(levels: &[f32], text: &str) -> Value {
    let parts: Vec<Value> = levels
        .iter()
        .map(|&level| {
            let data = pcm::encode_pcm16le_base64(&vec![level; QUARTER]);
            json!({"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": data}})
        })
        .collect();
    json!({"serverContent": {
        "modelTurn": {"parts": parts},
        "outputTranscription": {"text": text, "languageCode": "xx"},
    }})
}

const QUARTER: usize = OUTPUT_RATE as usize / 4;

/// Niveaux des blocs reçus jusqu'à `last` compris, silences exceptés.
async fn sounds_until(conn: &mut FakeConn, last: f32) -> Vec<f32> {
    let mut levels = Vec::new();
    loop {
        let block = conn.next_sound().await.expect("connexion fermée");
        let level = *block.last().unwrap();
        if !is(level, 0.0) {
            levels.push(level);
        }
        if is(level, last) {
            return levels;
        }
    }
}

fn errors(events: &[EngineEvent], fatals: bool) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Error { message, fatal, .. } if *fatal == fatals => Some(message.as_str()),
            _ => None,
        })
        .collect()
}

fn diagnosed(events: &[EngineEvent], part: &str) -> bool {
    events
        .iter()
        .any(|e| matches!(e, EngineEvent::Diagnostic { message, .. } if message.contains(part)))
}

fn reconnected(events: &[EngineEvent]) -> bool {
    events.iter().any(|e| {
        matches!(
            e,
            EngineEvent::Status {
                status: EngineStatus::Reconnecting { .. },
                ..
            }
        )
    })
}

/// Le son part, la traduction revient (son, textes, jetons) ; à l'arrêt, la
/// connexion est fermée proprement.
#[tokio::test]
async fn sound_goes_out_and_its_translation_comes_back() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |_| {});
    let mut conn = server.open().await;
    assert_eq!(conn.setup["model"], "models/essai");
    let translation = &conn.setup["generationConfig"]["translationConfig"];
    assert_eq!(translation["targetLanguageCode"], "xx");
    session.status(EngineStatus::Ready).await;
    session.speak([0.5]);
    assert_eq!(sounds_until(&mut conn, 0.5).await, [0.5]);
    let mut illegible = spoken(&[0.1], "");
    illegible["serverContent"]["modelTurn"]["parts"][0]["inlineData"]["data"] = json!("%%%");
    conn.say(illegible).await;
    conn.say(json!({"serverContent": {"inputTranscription": {"text": "hello"}}}))
        .await;
    conn.say(spoken(&[0.25], "bonjour")).await;
    conn.say(json!({"usageMetadata": {"promptTokenCount": 7, "responseTokenCount": 3}}))
        .await;
    session.hears(0.25, QUARTER).await;
    session
        .event("les jetons", |e| {
            matches!(
                e,
                EngineEvent::Usage {
                    prompt_tokens: 7,
                    response_tokens: 3,
                    ..
                }
            )
        })
        .await;
    let events = session.end().await;
    while conn.next().await.is_some() {}
    let texts: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Transcript { kind, text, .. } => Some((*kind, text.as_str())),
            _ => None,
        })
        .collect();
    let (source, translation) = (TranscriptKind::Source, TranscriptKind::Translation);
    assert_eq!(texts, [(source, "hello"), (translation, "bonjour")]);
    let told = errors(&events, false);
    assert!(
        matches!(told[..], [e] if e.contains("illisible")),
        "{told:?}"
    );
    assert!(errors(&events, true).is_empty());
    assert!(matches!(
        events
            .iter()
            .rfind(|e| matches!(e, EngineEvent::Status { .. })),
        Some(EngineEvent::Status {
            status: EngineStatus::Stopped,
            ..
        })
    ));
}

/// Le son d'avant la première connexion : gardé pour des sous-titres, jeté
/// pour une traduction jouée.
#[tokio::test]
async fn sound_from_before_the_connection_is_kept_only_when_asked() {
    for keep in [true, false] {
        let server = FakeServer::start().await;
        let mut session = Session::start(&server, |e| e.keep_early_audio = keep);
        let mut conn = server.accept().await;
        session.speak([0.5, 0.5]);
        session.taken().await;
        conn.say(json!({"setupComplete": {}})).await;
        session.status(EngineStatus::Ready).await;
        session.speak([0.2]);
        let expected: &[f32] = if keep { &[0.5, 0.5, 0.2] } else { &[0.2] };
        let sounds = sounds_until(&mut conn, 0.2).await;
        assert_eq!(sounds.len(), expected.len(), "{keep} : {sounds:?}");
        assert!(sounds.iter().zip(expected).all(|(&a, &b)| is(a, b)));
        session.end().await;
    }
}

/// Une ouverture trop longue : les huit dernières secondes sont gardées, et ce
/// qui est perdu est compté.
#[tokio::test]
async fn a_long_opening_keeps_the_last_seconds_and_counts_the_rest() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |e| e.keep_early_audio = true);
    let level = |i: usize| i as f32 / 100.0;
    session.speak((1..=90).map(level));
    let mut conn = server.accept().await;
    session.taken().await;
    conn.say(json!({"setupComplete": {}})).await;
    let kept = sounds_until(&mut conn, level(90)).await;
    // Du silence arrivé entre-temps en chasse un peu plus.
    assert!((60..=BACKLOG_MAX).contains(&kept.len()), "{}", kept.len());
    let lost = 90 - kept.len();
    assert!(is(kept[0], level(lost + 1)), "{kept:?}");
    let events = session.end().await;
    let told = errors(&events, false);
    assert!(
        matches!(told[..], [e] if e.starts_with(&format!("{lost} blocs"))),
        "{lost} : {told:?}"
    );
}

/// Connexion coupée : la suivante reprend la même séance, et reçoit ce qui a
/// été dit entre-temps.
#[tokio::test]
async fn a_cut_connection_is_resumed_without_losing_sound() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |_| {});
    let mut first = server.open().await;
    assert!(first.setup["sessionResumption"]["handle"].is_null());
    let update = json!({"newHandle": "reprise-1", "resumable": true});
    first.say(json!({"sessionResumptionUpdate": update})).await;
    first.say(spoken(&[], "un")).await;
    session.transcript("un").await;
    drop(first);
    let mut second = server.accept().await;
    assert_eq!(second.setup["sessionResumption"]["handle"], "reprise-1");
    session.speak([0.3]);
    session.taken().await;
    second.say(json!({"setupComplete": {}})).await;
    assert_eq!(sounds_until(&mut second, 0.3).await.len(), 1);
    session.status(EngineStatus::Ready).await;
    let events = session.end().await;
    assert!(reconnected(&events));
    assert_eq!(errors(&events, false).len(), 1, "{events:?}");
    assert!(errors(&events, true).is_empty());
}

/// Rotation : la fin de l'ancienne connexion est jouée d'abord, puis ce que la
/// nouvelle a déjà traduit, sans son silence de tête.
#[tokio::test]
async fn a_rotation_plays_the_end_of_the_old_connection_first() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |e| {
        e.reconnect.quiet_input = Duration::from_millis(100);
        e.reconnect.drain_quiet = Duration::from_millis(1_500);
        e.reconnect.drain_max = 3 * PATIENCE;
    });
    let mut old = server.open().await;
    session.status(EngineStatus::Ready).await;
    old.say(json!({"goAway": {"timeLeft": "50s"}})).await;
    let mut new = server.open().await;
    // La bascule attend que la nouvelle réponde, puis une pause au micro.
    new.say(json!({"serverContent": {}})).await;
    session.status(EngineStatus::Ready).await;
    session.speak([0.6]);
    assert_eq!(sounds_until(&mut new, 0.6).await.len(), 1);
    new.say(spoken(&[0.0, 0.4], "suite")).await;
    session.transcript("suite").await;
    old.say(spoken(&[0.2], "fin")).await;
    session.transcript("fin").await;
    session.hears(0.2, QUARTER).await;
    session.hears(0.4, QUARTER).await;
    let heard = session.heard.locked().clone();
    let end = heard.iter().rposition(|&x| is(x, 0.2)).unwrap();
    assert!(is(heard[end + 1], 0.4), "pas aussitôt la suite");
    assert!(!heard[..end].iter().any(|&x| is(x, 0.4)), "avant son tour");
    // L'ancienne n'a reçu que du silence avant d'être fermée.
    while let Some(block) = old.next_sound().await {
        assert!(block.iter().all(|&x| is(x, 0.0)));
    }
    let events = session.end().await;
    assert!(diagnosed(&events, "ancienne connexion tue"), "{events:?}");
    assert!(errors(&events, false).is_empty());
}

/// Connexion figée : ce qui est resté sans réponse est renvoyé à la suivante.
#[tokio::test]
async fn a_frozen_connection_has_its_sound_sent_again() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |e| {
        e.reconnect.watchdog = Duration::from_secs(1);
    });
    let mut frozen = server.open().await;
    session.status(EngineStatus::Ready).await;
    frozen.say(spoken(&[], "un")).await;
    session.transcript("un").await;
    session.speak([0.2, 0.3, 0.4]);
    let mut next = server.open().await;
    let again = sounds_until(&mut next, 0.4).await;
    assert_eq!(again.len(), 3, "{again:?}");
    // La première les avait bien reçus, puis a été fermée.
    assert_eq!(sounds_until(&mut frozen, 0.4).await.len(), 3);
    while frozen.next().await.is_some() {}
    let events = session.end().await;
    assert!(diagnosed(&events, "connexion figée"), "{events:?}");
    assert!(reconnected(&events));
}

/// Une tâche qui n'obéit plus est abandonnée, et la suivante a pris sa place.
#[tokio::test]
async fn a_stuck_connection_is_given_up() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |e| {
        e.fault = Some(Fault::Freeze(Duration::from_millis(50)));
        e.reconnect.watchdog_startup = Duration::from_millis(500);
    });
    let stuck = server.open().await;
    let mut next = server.open().await;
    next.say(spoken(&[0.25], "suite")).await;
    session.hears(0.25, QUARTER).await;
    session
        .event(
            "l'abandon",
            |e| matches!(e, EngineEvent::Diagnostic { message, .. } if message == "connexion 0 figée abandonnée"),
        )
        .await;
    stuck.cut().await;
    session.end().await;
}

/// Refus définitifs : dits une fois, sans nouvel essai.
#[tokio::test]
async fn a_refusal_stops_the_session_at_once() {
    for (case, cause) in [
        ("clé", "API key not valid"),
        ("langue", "« xx »"),
        ("http", "refus de l'essai"),
    ] {
        let server = FakeServer::start().await;
        let mut session = Session::start(&server, |_| {});
        match case {
            "clé" => {
                let mut conn = server.accept().await;
                conn.close(1007, "API key not valid.").await;
            }
            "langue" => {
                let mut conn = server.open().await;
                conn.close(1007, "target_language_code is not a valid code")
                    .await;
            }
            _ => server.refuse(403).await,
        }
        session.status(EngineStatus::Stopped).await;
        assert!(server.stays_alone(Duration::from_millis(300)).await);
        let events = session.end().await;
        let fatal = errors(&events, true);
        let plain = |s: &str| s.replace('\u{a0}', " ");
        assert!(
            matches!(fatal[..], [e] if plain(e).contains(cause)),
            "{case} : {fatal:?}"
        );
        assert!(!reconnected(&events), "{case}");
    }
}

/// Un refus passager est réessayé.
#[tokio::test]
async fn a_passing_refusal_is_tried_again() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |_| {});
    server.refuse(503).await;
    let _conn = server.open().await;
    session.status(EngineStatus::Ready).await;
    let events = session.end().await;
    assert_eq!(errors(&events, false).len(), 1, "{events:?}");
    assert!(errors(&events, true).is_empty() && reconnected(&events));
}

/// Une ouverture abandonnée (trop longue) qui échoue plus tard n'est plus un
/// incident.
#[tokio::test]
async fn an_abandoned_opening_fails_silently() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |e| {
        e.reconnect.setup_timeout = Duration::from_secs(1);
    });
    let mute = server.knock().await;
    let _conn = server.open().await;
    session.status(EngineStatus::Ready).await;
    drop(mute);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let events = session.end().await;
    assert!(errors(&events, false).is_empty(), "{events:?}");
}

/// Un service qui se tait, reprend, se tait encore : dit à chaque fois, sans
/// reconnexion.
#[tokio::test]
async fn a_silent_service_is_told_then_its_return() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |_| {});
    let mut conn = server.open().await;
    session.status(EngineStatus::Ready).await;
    conn.say(spoken(&[], "un")).await;
    session.notice("ne répond plus depuis").await;
    conn.say(spoken(&[], "deux")).await;
    session.notice("puis a repris").await;
    session.notice("ne répond plus depuis").await;
    let events = session.end().await;
    assert!(!reconnected(&events));
}

/// Personne n'écoute : rien ne s'accumule, c'est dit ; un auditeur revient et
/// entend la suite.
#[tokio::test]
async fn nothing_piles_up_while_nobody_listens() {
    let server = FakeServer::start().await;
    let mut session = Session::start(&server, |_| {});
    session.listening.store(false, Ordering::Relaxed);
    let mut conn = server.open().await;
    session.status(EngineStatus::Ready).await;
    // Trois secondes de voix : une seule tient dans le tampon. Puis du
    // silence, sauté tant que le tampon est plein.
    conn.say(spoken(&[0.3; 12], "perdu")).await;
    conn.say(spoken(&[0.0; 4], "silence")).await;
    session.notice("la traduction ne sort pas").await;
    session.listening.store(true, Ordering::Relaxed);
    session.notice("sort de nouveau").await;
    conn.say(spoken(&[0.2], "suite")).await;
    session.hears(0.2, QUARTER).await;
    session.hears(0.3, 4 * QUARTER).await;
    let heard = session.heard.locked().len();
    assert_eq!(heard, 5 * QUARTER);
    let events = session.end().await;
    assert!(
        diagnosed(&events, "2000 ms de sortie jetés faute d'auditeur"),
        "{events:?}"
    );
    assert!(
        diagnosed(&events, "1000 ms de silence de sortie sautés"),
        "{events:?}"
    );
}
