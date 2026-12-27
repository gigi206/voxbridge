//! Son d'une appli vers le casque, sur cette machine : l'écoute choisie
//! (Nemotron, ou Cohere Nano réécrit par le 2B) transcrit, Hy-MT3 (celui des
//! sous-titres traduits, sur la carte NVIDIA) traduit, la voix choisie (Pocket
//! dans la langue cible, ou siwis en français) lit chaque phrase terminée.
//! Phrase par phrase : la traduction s'entend après la fin de chaque phrase,
//! bien plus tard qu'avec Gemini.
//!
//! L'écoute (capture de l'appli, Nemotron ou Cohere) est celle des
//! sous-titres ([`Listening`]), coupée en phrases courtes ; ce fil-ci
//! traduit ce qu'elle entend et le donne à la voix, qui parle dans son
//! propre fil (plusieurs secondes par phrase : l'écoute ne l'attend jamais).

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_core::config::{EngineKind, IncomingConfig, Lang, LocalAsr, LocalVoice, Side};
use voxbridge_core::engine::{
    EngineError, EngineEvent, EngineIo, EngineStatus, SessionControl, TranscriptKind,
    TranslationEngine, spawn_session,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::voice::OutputSink;
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::piper;
use voxbridge_sherpa::stt::VOICE_LIMITS;

use crate::flows::SharedPw;
use crate::i18n::{self, tr};
use crate::language_names;
use crate::listen_setup::language;
use crate::local_voice::{self, Speaker, Voice};
use crate::subtitles::Source;
use crate::subtitles::listening::{
    Hearing, Kind, Listening, Listenings, Recognized, Subscriber, TICK, Tap, TapEvent,
};
use crate::subtitles::local_translation::{self as hy_mt3, LocalTranslator};

/// Fréquence de la voix Pocket.
const POCKET_RATE: u32 = 24_000;
/// Voix d'avance dans la sortie (en secondes) : la voix est calculée bien
/// plus vite qu'elle ne se dit, et ce qui dépasse la sortie serait jeté.
const VOICE_AHEAD: f32 = 0.8;
/// Attente au plus de l'arrêt du traducteur (et de son serveur).
const TRANSLATOR_FINISH: Duration = Duration::from_secs(5);
/// Tranches de voix écrites d'un coup, par seconde (100 ms).
const VOICE_SLICES: u32 = 10;

/// Fréquence de la voix choisie, donc de la sortie du moteur local.
pub fn voice_rate(reader: LocalVoice) -> u32 {
    match reader {
        LocalVoice::Pocket => POCKET_RATE,
        LocalVoice::Siwis => piper::SAMPLE_RATE,
    }
}

/// Voix Pocket de `target` : sa langue et le dossier, s'il est complet avec
/// `voice`.
pub fn pocket(target: &Lang, voice: &str) -> Result<(Language, PathBuf), String> {
    let language = Language::from_code(target.as_str()).ok_or_else(|| {
        let code = target.as_str();
        tr!("incoming_local.no_pocket_voice_in")
    })?;
    if !voxbridge_pocket::VOICES.contains(&voice) {
        return Err(unknown_pocket_voice(voice));
    }
    let dir = voxbridge_pocket::installed(language, voice).ok_or_else(|| {
        if voxbridge_pocket::language_installed(language) {
            let (name, lang) = (
                voxbridge_pocket::voice_label(voice),
                language_names::pocket_language(language),
            );
            tr!("incoming_local.pocket_voice_not_downloaded_for_next")
        } else {
            let lang = language_names::pocket_language(language);
            tr!("incoming_local.pocket_voice_for_not_downloaded_next")
        }
    })?;
    Ok((language, dir))
}

/// Voix choisie et son dossier ; `Err` : pourquoi elle ne peut pas lire.
fn chosen_voice(
    reader: LocalVoice,
    target: &Lang,
    voice: &str,
) -> Result<(Speaker, PathBuf), String> {
    match reader {
        LocalVoice::Pocket => {
            let (language, dir) = pocket(target, voice)?;
            let name = voxbridge_pocket::VOICES
                .iter()
                .find(|&&v| v == voice)
                .ok_or_else(|| unknown_pocket_voice(voice))?;
            Ok((Speaker::Pocket(language, name), dir))
        }
        LocalVoice::Siwis if target.primary() != "fr" => {
            Err(tr!("incoming_local.the_siwis_voice_only_reads_french").into())
        }
        LocalVoice::Siwis => local_voice::dir(LocalVoice::Siwis)
            .map(|dir| (Speaker::Siwis, dir))
            .ok_or_else(|| i18n::to_download(tr!("common.siwis_voice"))),
    }
}

/// Ce qui manque sur le disque (vérification rapide, pour l'interface) ;
/// rien : prêt à essayer. La carte et llama.cpp sont vérifiés au démarrage.
pub fn missing(incoming: &IncomingConfig) -> Option<String> {
    let model = |m: AsrModel| {
        m.local_dir()
            .is_none()
            .then(|| i18n::to_download(i18n::asr_model(m)))
    };
    let listen = match incoming.local_asr {
        LocalAsr::Nemotron => model(AsrModel::Nemotron),
        LocalAsr::Cohere => model(AsrModel::CohereNano).or_else(|| model(AsrModel::Cohere)),
    };
    listen
        .or_else(|| model(AsrModel::Silero))
        .or_else(|| {
            hy_mt3::GGUF
                .path()
                .is_none()
                .then(|| i18n::to_download(i18n::hy_mt3_model()))
        })
        .or_else(|| {
            chosen_voice(
                incoming.local_reader,
                &incoming.flow.target_lang,
                &incoming.local_voice,
            )
            .err()
        })
}

/// Moteur local du flux entrant : il écoute l'appli lui-même (la capture
/// du flux ne lui donne rien).
pub struct LocalEngine {
    /// `application.name` de l'appli écoutée.
    pub app: String,
    /// Langue entendue ; aucune : détection automatique (Nemotron seul).
    pub source: Option<Lang>,
    pub target: Lang,
    pub asr: LocalAsr,
    pub reader: LocalVoice,
    /// Voix Pocket (nom Kyutai).
    pub voice: String,
    pub pw: SharedPw,
    /// Origine de l'horloge de la séance.
    pub t0: Instant,
    /// Écoutes de la séance : celle de la Conversation sur la même appli est
    /// partagée (aucune : ligne de commande).
    pub listenings: Option<Listenings>,
}

impl LocalEngine {
    /// Moteur du flux entrant tel que configuré, pour l'appli `app`.
    pub fn new(
        incoming: &IncomingConfig,
        app: String,
        pw: SharedPw,
        t0: Instant,
        listenings: Option<Listenings>,
    ) -> Self {
        Self {
            app,
            source: incoming.flow.source_lang.clone(),
            target: incoming.flow.target_lang.clone(),
            asr: incoming.local_asr,
            reader: incoming.local_reader,
            voice: incoming.local_voice.clone(),
            pw,
            t0,
            listenings,
        }
    }
}

impl TranslationEngine for LocalEngine {
    fn start(
        self: Box<Self>,
        io: EngineIo,
        events: Sender<EngineEvent>,
    ) -> Result<Box<dyn SessionControl>, EngineError> {
        spawn_session("local-ecoute", move |flag| {
            let side = io.side;
            let _ = events.send(EngineEvent::Status {
                side,
                status: EngineStatus::Connecting,
            });
            if let Err(message) = listen(*self, io, &events, &flag) {
                let _ = events.send(EngineEvent::Error {
                    side,
                    message,
                    fatal: true,
                });
            }
            let _ = events.send(EngineEvent::Status {
                side,
                status: EngineStatus::Stopped,
            });
        })
    }
}

fn unknown_pocket_voice(voice: &str) -> String {
    tr!("incoming_local.unknown_pocket_voice")
}

/// Écoute jusqu'à l'arrêt ; `Err` : erreur qui arrête la traduction.
fn listen(
    engine: LocalEngine,
    io: EngineIo,
    events: &Sender<EngineEvent>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let side = io.side;
    let EngineIo { output, .. } = io;
    let incoming = IncomingConfig {
        flow: voxbridge_core::config::FlowConfig {
            enabled: true,
            engine: EngineKind::Local,
            source_lang: engine.source.clone(),
            target_lang: engine.target.clone(),
        },
        local_asr: engine.asr,
        local_reader: engine.reader,
        local_voice: engine.voice.clone(),
        ..IncomingConfig::default()
    };
    if let Some(why) = missing(&incoming).or_else(|| hy_mt3::missing(&engine.target)) {
        return Err(why);
    }
    let heard = engine.source.unwrap_or_else(|| Lang::new(Lang::AUTO));
    language(engine.asr, &heard)?;
    let translator = LocalTranslator::start(&engine.target)?;

    // La voix se charge et parle dans son propre fil.
    let (speaker, voice_dir) = chosen_voice(engine.reader, &engine.target, &engine.voice)?;
    let rate = voice_rate(engine.reader);
    let (say, said) = mpsc::channel::<String>();
    let (loaded_tx, loaded) = mpsc::channel();
    let voice_stop = Arc::new(AtomicBool::new(false));
    let voice = {
        let stop = voice_stop.clone();
        let events = events.clone();
        std::thread::Builder::new()
            .name("local-voix".into())
            .spawn(move || {
                let voice = (speaker, voice_dir, rate);
                speak(voice, output, said, stop, loaded_tx, &events, side)
            })
            .map_err(|e| e.to_string())?
    };
    let finish_voice = |voice: JoinHandle<()>| {
        voice_stop.store(true, Ordering::Relaxed);
        let _ = voice.join();
    };
    let voice_loaded = match loaded.recv() {
        Ok(result) => result,
        Err(_) => Err(tr!("incoming_local.the_local_voice_stopped_while_loading").into()),
    };
    // Morceaux courts : la voix suit l'orateur de plus près.
    let (tap, heard_rx) = mpsc::channel();
    let hearing = Hearing::local(Source::App(engine.app), heard, engine.asr, VOICE_LIMITS);
    let subscriber = Subscriber {
        hearing,
        kind: Kind::Tap(Tap::new(tap)),
    };
    // Arrêtée pendant que la voix se chargeait : rien d'autre ne se charge.
    let listening = voice_loaded.and_then(|()| {
        (!stop.load(Ordering::Relaxed))
            .then(|| Listening::open(engine.listenings.as_ref(), engine.pw, engine.t0, subscriber))
            .transpose()
    });
    let mut written = Written::default();
    let result = listening.and_then(|listening| {
        let Some(listening) = listening else {
            return Ok(());
        };
        let result = follow(
            &heard_rx,
            &translator,
            side,
            events,
            &say,
            stop,
            &mut written,
        );
        // Arrêtée : la voix se tait tout de suite, sans attendre l'écoute ni
        // les dernières traductions.
        voice_stop.store(true, Ordering::Relaxed);
        drop(listening);
        result
    });
    drop(say);
    // Ce que l'écoute a rendu en finissant, et les traductions en cours :
    // écrits dans la séance, plus dits. Le serveur de traduction s'arrête
    // avec le dernier qui s'en sert : attendu (comme les sous-titres), pour
    // qu'un redémarrage trouve la carte libre.
    for event in heard_rx.try_iter() {
        if let TapEvent::Heard(heard) = event {
            translator.feed(written.note(heard));
        }
    }
    let last = translator.finish(TRANSLATOR_FINISH);
    let _ = relay(last, side, events, None, &written);
    finish_voice(voice);
    result
}

/// Suit l'écoute : moteur prêt, puis chaque phrase entendue, traduite, à
/// l'interface et à la voix ; jusqu'à l'arrêt ou une erreur.
fn follow(
    heard: &Receiver<TapEvent>,
    translator: &LocalTranslator,
    side: Side,
    events: &Sender<EngineEvent>,
    say: &Sender<String>,
    stop: &AtomicBool,
    written: &mut Written,
) -> Result<(), String> {
    // Une phrase restée dans sa langue s'écrit, elle ne se dit pas.
    let voice_gone = Cell::new(false);
    let voiced = |id: u64, text: String| {
        if !translator.left_as_is(id) && say.send(text).is_err() {
            voice_gone.set(true);
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let text = match heard.recv_timeout(TICK) {
            Ok(TapEvent::Ready) => {
                let _ = events.send(EngineEvent::Status {
                    side,
                    status: EngineStatus::Ready,
                });
                Vec::new()
            }
            Ok(TapEvent::Heard(heard)) => written.note(heard),
            Ok(TapEvent::Failed(why)) => return Err(why),
            Err(RecvTimeoutError::Timeout) => Vec::new(),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(tr!("incoming_local.listening_stopped").into());
            }
        };
        translator.feed(text);
        let translated = translator.poll();
        if translator.gone() {
            // Ce lot n'est plus à personne : écrit avant de s'arrêter.
            relay(translated, side, events, None, written)?;
            return Err(tr!("incoming_local.local_translation_failed_translation_stopped").into());
        }
        relay(translated, side, events, Some(&voiced), written)?;
        // Le fil de la voix a planté : le reste serait muet.
        if voice_gone.get() {
            return Err(i18n::stopped_unexpectedly().into());
        }
    }
    Ok(())
}

/// Phrases que le flux écrit dans la séance ; les autres, la Conversation
/// (qui écoute la même appli) les écrit.
#[derive(Default)]
struct Written(BTreeMap<u64, bool>);

/// Phrases suivies au plus (les plus anciennes sont finies depuis longtemps).
const WRITTEN_KEPT: usize = 256;

impl Written {
    /// Note qui écrit chaque phrase entendue ; rend le texte.
    fn note(&mut self, heard: Vec<Recognized>) -> Vec<SttEvent> {
        let text = heard
            .into_iter()
            .map(|Recognized { event, write }| {
                if let Some(id) = event.id() {
                    self.0.insert(id, write);
                }
                event
            })
            .collect();
        while self.0.len() > WRITTEN_KEPT {
            self.0.pop_first();
        }
        text
    }

    /// Le flux écrit-il ce texte ?
    fn writes(&self, event: &SttEvent) -> bool {
        event.id().is_none_or(|id| self.0.get(&id) == Some(&true))
    }
}

/// Transmet le texte à l'interface et les phrases traduites terminées à la
/// voix, s'il y en a une (une fois chacune : les `Final` définitifs). Le fil
/// de séance reçoit tout, numéroté et borné (`Segment`) ; le texte brut
/// (`Transcript`), les seules phrases définitives et leur original.
fn relay(
    translated: Vec<SttEvent>,
    side: Side,
    events: &Sender<EngineEvent>,
    say: Option<&dyn Fn(u64, String)>,
    written: &Written,
) -> Result<(), String> {
    let transcript = |kind, text: &str| {
        let _ = events.send(EngineEvent::Transcript {
            side,
            kind,
            text: text.to_owned(),
            lang: None,
        });
    };
    // L'original suit sa traduction ; celui d'une traduction provisoire
    // (réécrite plus tard) attend la définitive, pour n'être montré qu'une fois.
    let mut said = None;
    for event in translated {
        if !matches!(event, SttEvent::Notice(_) | SttEvent::Failed(_)) {
            let _ = events.send(EngineEvent::Segment {
                side,
                own: written.writes(&event),
                event: event.clone(),
            });
        }
        match event {
            SttEvent::Final {
                id,
                text,
                provisional: false,
                ..
            } if !text.trim().is_empty() => {
                said = Some(id);
                transcript(TranscriptKind::Translation, &text);
                if let Some(say) = say {
                    say(id, text);
                }
            }
            SttEvent::Original { id, text } if said == Some(id) && !text.trim().is_empty() => {
                transcript(TranscriptKind::Source, &text);
            }
            SttEvent::Notice(message) => {
                let _ = events.send(EngineEvent::Notice { side, message });
            }
            SttEvent::Failed(why) => return Err(why),
            _ => {}
        }
    }
    Ok(())
}

/// Fil de la voix : charge la voix choisie, puis lit les phrases reçues, à
/// mesure, sans prendre plus de [`VOICE_AHEAD`] d'avance sur la sortie.
fn speak(
    (speaker, dir, rate): (Speaker, PathBuf, u32),
    output: OutputSink,
    said: Receiver<String>,
    stop: Arc<AtomicBool>,
    loaded: Sender<Result<(), String>>,
    events: &Sender<EngineEvent>,
    side: Side,
) {
    let label = speaker.label();
    let mut voice = match Voice::load(speaker, &dir) {
        Ok(voice) if voice.sample_rate() == rate => voice,
        Ok(voice) => {
            let got = voice.sample_rate();
            let _ = loaded.send(Err(tr!("incoming_local.voice_at_hz_expected")));
            return;
        }
        Err(why) => {
            let _ = loaded.send(Err(tr!("incoming_local.voice")));
            return;
        }
    };
    let _ = loaded.send(Ok(()));
    let ahead = (rate as f32 * VOICE_AHEAD) as usize;
    let slice_len = (rate / VOICE_SLICES) as usize;
    let output = Arc::new(Mutex::new(output));
    let prefill = EngineKind::Local.caps().playout_ms.0;
    let silence = vec![0.0; (rate * prefill / 1000) as usize];
    let mut next = None;
    while !stop.load(Ordering::Relaxed) {
        let text = match next.take() {
            Some(text) => text,
            None => match said.recv_timeout(Duration::from_millis(100)) {
                Ok(text) => text,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        // La voix rend parfois plusieurs secondes d'un coup (calcul en avance
        // pendant l'attente) : écrites par tranches, chacune à son heure.
        let (sound, stop) = (output.clone(), stop.clone());
        let mut block = Vec::new();
        let spoken = voice.speak(&text, move |samples| {
            let sink = || sound.locked();
            for slice in samples.chunks(slice_len) {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                loop {
                    let out = sink();
                    if out.buffered() <= ahead {
                        break;
                    }
                    if stop.load(Ordering::Relaxed) || out.is_abandoned() {
                        return false;
                    }
                    drop(out);
                    std::thread::sleep(Duration::from_millis(20));
                }
                block.clear();
                block.extend_from_slice(slice);
                sink().write(&block);
            }
            !stop.load(Ordering::Relaxed)
        });
        if let Err(why) = spoken {
            let _ = events.send(EngineEvent::Notice {
                side,
                message: tr!("incoming_local.voice_sentence_skipped"),
            });
        }
        next = said.try_recv().ok();
        if next.is_none() {
            // Après un manque, le tampon attend de se remplir pour jouer : sans
            // rien derrière elle, la fin de la phrase attendrait la suivante.
            output.locked().write(&silence);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_original_is_shown_once_with_its_final_translation() {
        let fin = |id, text: &str, provisional| SttEvent::Final {
            id,
            text: text.into(),
            start: None,
            end: None,
            provisional,
        };
        let original = |id, text: &str| SttEvent::Original {
            id,
            text: text.into(),
        };
        let (events, rx) = std::sync::mpsc::channel();
        let (say, said) = std::sync::mpsc::channel();
        let batches = [
            vec![fin(1, "Bonjour.", true), original(1, "Hello.")],
            vec![fin(1, "Bonjour à tous.", false), original(1, "Hello all.")],
        ];
        let mut written = Written::default();
        written.note(vec![Recognized {
            event: fin(1, "Hello.", true),
            write: true,
        }]);
        let voiced = |_, text| say.send(text).unwrap();
        for batch in batches {
            relay(batch, Side::Incoming, &events, Some(&voiced), &written).unwrap();
        }
        let shown: Vec<(TranscriptKind, String)> = rx
            .try_iter()
            .filter_map(|e| match e {
                EngineEvent::Transcript { kind, text, .. } => Some((kind, text)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            [
                (TranscriptKind::Translation, "Bonjour à tous.".to_owned()),
                (TranscriptKind::Source, "Hello all.".to_owned()),
            ]
        );
        assert_eq!(said.try_iter().collect::<Vec<_>>(), ["Bonjour à tous."]);
    }

    /// La Conversation écrit la phrase 2 : le flux la dit et la montre, sans
    /// l'écrire dans la séance ; il écrit la 1.
    #[test]
    fn the_flow_writes_only_its_own_phrases_in_the_seance() {
        let fin = |id, text: &str| SttEvent::Final {
            id,
            text: text.into(),
            start: Some(1.0),
            end: Some(2.0),
            provisional: false,
        };
        let partial = |id| SttEvent::OriginalPartial {
            id: Some(id),
            text: "…".into(),
        };
        let mut written = Written::default();
        let heard = written.note(vec![
            Recognized {
                event: fin(1, "One."),
                write: true,
            },
            Recognized {
                event: fin(2, "Two."),
                write: false,
            },
        ]);
        assert_eq!(heard.len(), 2);
        let (events, rx) = std::sync::mpsc::channel();
        let (say, said) = std::sync::mpsc::channel();
        let translated = vec![partial(1), fin(1, "Un."), partial(2), fin(2, "Deux.")];
        let voiced = |_, text| say.send(text).unwrap();
        relay(translated, Side::Incoming, &events, Some(&voiced), &written).unwrap();
        // Toutes ses phrases (l'écran les montre), chacune dite à qui
        // l'écrit dans la séance.
        let segments: Vec<(Option<u64>, bool)> = rx
            .try_iter()
            .filter_map(|e| match e {
                EngineEvent::Segment { event, own, .. } => Some((event.id(), own)),
                _ => None,
            })
            .collect();
        assert_eq!(
            segments,
            [
                (Some(1), true),
                (Some(1), true),
                (Some(2), false),
                (Some(2), false)
            ]
        );
        assert_eq!(said.try_iter().collect::<Vec<_>>(), ["Un.", "Deux."]);
    }

    /// Une traduction en marche, dont l'essai tient l'écoute et le traducteur.
    struct Following {
        heard: Sender<TapEvent>,
        given: Receiver<SttEvent>,
        answer: Sender<SttEvent>,
        events: Receiver<EngineEvent>,
        said: Receiver<String>,
        stop: Arc<AtomicBool>,
        running: JoinHandle<Result<(), String>>,
    }

    fn following() -> Following {
        let (heard, listening) = mpsc::channel();
        let (translator, given, answer) = LocalTranslator::detached();
        let (events_tx, events) = mpsc::channel();
        let (say, said) = mpsc::channel();
        let stop = Arc::<AtomicBool>::default();
        let flag = stop.clone();
        let running = std::thread::spawn(move || {
            let mut written = Written::default();
            let (side, events) = (Side::Incoming, events_tx);
            follow(
                &listening,
                &translator,
                side,
                &events,
                &say,
                &flag,
                &mut written,
            )
        });
        Following {
            heard,
            given,
            answer,
            events,
            said,
            stop,
            running,
        }
    }

    fn next<T>(rx: &Receiver<T>) -> T {
        rx.recv_timeout(Duration::from_secs(20))
            .expect("rien n'est venu")
    }

    fn sentence(id: u64, text: &str) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(0.0),
            end: Some(1.0),
            provisional: false,
        }
    }

    /// De l'écoute à la voix : prête, chaque phrase va au traducteur, et sa
    /// traduction seule est dite ; l'arrêt n'attend rien.
    #[test]
    fn what_is_heard_is_translated_then_said() {
        let f = following();
        f.heard.send(TapEvent::Ready).unwrap();
        assert!(matches!(
            next(&f.events),
            EngineEvent::Status {
                status: EngineStatus::Ready,
                ..
            }
        ));
        let hello = Recognized {
            event: sentence(0, "Hello."),
            write: true,
        };
        f.heard.send(TapEvent::Heard(vec![hello])).unwrap();
        assert_eq!(next(&f.given), sentence(0, "Hello."));
        f.answer.send(sentence(0, "Bonjour.")).unwrap();
        assert!(matches!(
            next(&f.events),
            EngineEvent::Segment { event, own: true, .. } if event == sentence(0, "Bonjour.")
        ));
        assert_eq!(next(&f.said), "Bonjour.");
        f.stop.store(true, Ordering::Relaxed);
        assert_eq!(f.running.join().unwrap(), Ok(()));
        assert!(f.said.try_recv().is_err());
    }

    /// Une écoute en erreur, ou partie sans rien dire, arrête la traduction.
    #[test]
    fn a_lost_listening_stops_the_translation() {
        let f = following();
        f.heard.send(TapEvent::Failed("plus là".into())).unwrap();
        assert_eq!(f.running.join().unwrap(), Err("plus là".to_owned()));
        let f = following();
        drop(f.heard);
        assert!(f.running.join().unwrap().is_err());
    }

    /// Une voix qui a planté arrête la traduction, après avoir laissé
    /// s'écrire la phrase qu'elle n'a pas dite.
    #[test]
    fn a_crashed_voice_stops_the_translation() {
        let f = following();
        drop(f.said);
        f.answer.send(sentence(0, "Bonjour.")).unwrap();
        let why = i18n::stopped_unexpectedly().to_owned();
        assert_eq!(f.running.join().unwrap(), Err(why));
        assert!(matches!(next(&f.events), EngineEvent::Segment { .. }));
    }

    #[test]
    fn core_and_pocket_agree_on_the_languages() {
        let codes: Vec<&str> = Language::ALL.iter().map(|l| l.code()).collect();
        assert_eq!(codes, voxbridge_core::config::POCKET_LANGUAGES);
        assert!(voxbridge_pocket::VOICES.contains(&voxbridge_core::config::POCKET_DEFAULT_VOICE));
        for code in codes {
            let lang = Lang::new(code);
            assert!(
                voxbridge_core::local_translation::target_name(&lang).is_some(),
                "{code}"
            );
        }
        assert!(pocket(&Lang::new("ja"), "estelle").is_err());
        assert!(pocket(&Lang::new("fr"), "personne").is_err());
    }

    /// La sortie suit la fréquence de la voix choisie, et la voix ne lit
    /// jamais une langue qu'elle ne parle pas (siwis : le français).
    #[test]
    fn the_chosen_voice_sets_the_rate_and_the_languages() {
        assert_eq!(voice_rate(LocalVoice::Pocket), POCKET_RATE);
        assert_eq!(voice_rate(LocalVoice::Siwis), piper::SAMPLE_RATE);
        let why = chosen_voice(LocalVoice::Siwis, &Lang::new("en"), "estelle").unwrap_err();
        assert!(why.contains("français"), "{why}");
        assert!(chosen_voice(LocalVoice::Pocket, &Lang::new("ja"), "estelle").is_err());
        for reader in LocalVoice::ALL {
            for code in ["fr", "en", "ja"] {
                let lang = Lang::new(code);
                // Ce que la voix refuse, le cœur le refuse aussi.
                if !reader.speaks(&lang) {
                    assert!(
                        chosen_voice(reader, &lang, "estelle").is_err(),
                        "{reader:?} {code}"
                    );
                }
            }
        }
    }
}
