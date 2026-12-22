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
    TranslationEngine,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::voice::OutputSink;
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::piper;
use voxbridge_sherpa::stt::VOICE_LIMITS;

use crate::dictation::local::language;
use crate::flows::SharedPw;
use crate::i18n::{self, tr};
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
        tr!(
            format!("pas de voix Pocket en « {code} »"),
            format!("no Pocket voice in “{code}”"),
            format!("没有“{code}”的 Pocket 语音"),
        )
    })?;
    if !voxbridge_pocket::VOICES.contains(&voice) {
        return Err(unknown_pocket_voice(voice));
    }
    let dir = voxbridge_pocket::installed(language, voice).ok_or_else(|| {
        if voxbridge_pocket::language_installed(language) {
            let (name, lang) = (
                voxbridge_pocket::voice_label(voice),
                i18n::pocket_language(language),
            );
            tr!(
                format!(
                    "voix Pocket {name} absente en {lang} (à côté de la voix, « Télécharger »)"
                ),
                format!(
                    "Pocket voice {name} not downloaded for {lang} (next to the voice, “Download”)"
                ),
                format!("{lang}的 Pocket 语音 {name} 未下载（在语音旁点击“下载”）"),
            )
        } else {
            let lang = i18n::pocket_language(language);
            tr!(
                format!("voix Pocket en {lang} absente (à côté de la langue, « Télécharger »)"),
                format!(
                    "Pocket voice for {lang} not downloaded (next to the language, “Download”)"
                ),
                format!("{lang}的 Pocket 语音未下载（在语言旁点击“下载”）"),
            )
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
        LocalVoice::Siwis if target.primary() != "fr" => Err(tr!(
            "la voix siwis ne lit que le français",
            "the siwis voice only reads French",
            "siwis 语音只能朗读法语",
        )
        .into()),
        LocalVoice::Siwis => local_voice::dir(LocalVoice::Siwis)
            .map(|dir| (Speaker::Siwis, dir))
            .ok_or_else(|| i18n::to_download(tr!("Voix siwis", "siwis voice", "siwis 语音"))),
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
            hy_mt3::own_gguf()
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

struct Session {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SessionControl for Session {
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl TranslationEngine for LocalEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Local
    }

    fn start(
        self: Box<Self>,
        io: EngineIo,
        events: Sender<EngineEvent>,
    ) -> Result<Box<dyn SessionControl>, EngineError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let join = std::thread::Builder::new()
            .name("local-ecoute".into())
            .spawn(move || {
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
            .map_err(|e| EngineError::Start(e.to_string()))?;
        Ok(Box::new(Session {
            stop,
            join: Some(join),
        }))
    }
}

fn unknown_pocket_voice(voice: &str) -> String {
    tr!(
        format!("voix Pocket inconnue : « {voice} »"),
        format!("unknown Pocket voice: “{voice}”"),
        format!("未知的 Pocket 语音：“{voice}”"),
    )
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
        Err(_) => Err(tr!(
            "voix locale arrêtée au chargement",
            "the local voice stopped while loading",
            "本地语音在加载时停止",
        )
        .into()),
    };
    // Morceaux courts : la voix suit l'orateur de plus près.
    let (tap, heard_rx) = mpsc::channel();
    let hearing = Hearing::local(Source::App(engine.app), heard, engine.asr, VOICE_LIMITS);
    let subscriber = Subscriber {
        hearing,
        kind: Kind::Tap(Tap::new(tap)),
    };
    let listening = voice_loaded.and_then(|()| {
        Listening::open(engine.listenings.as_ref(), engine.pw, engine.t0, subscriber)
    });
    let mut written = Written::default();
    let result = listening.and_then(|listening| {
        let result = follow(
            &heard_rx,
            &translator,
            side,
            events,
            &say,
            stop,
            &mut written,
        );
        // L'écoute finit avant la voix (rien n'est plus dit après l'arrêt).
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
                return Err(tr!("écoute arrêtée", "listening stopped", "监听已停止").into());
            }
        };
        translator.feed(text);
        let translated = translator.poll();
        if translator.untranslated() {
            return Err(tr!(
                "traduction locale en panne : traduction arrêtée",
                "local translation failed: translation stopped",
                "本地翻译出错：翻译已停止",
            )
            .into());
        }
        relay(translated, side, events, Some(say), written)?;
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

/// Transmet le texte à l'interface et les phrases françaises terminées à la
/// voix, s'il y en a une (une fois chacune : les `Final` définitifs). Le fil
/// de séance reçoit tout, numéroté et borné (`Segment`) ; le texte brut
/// (`Transcript`), les seules phrases définitives et leur original.
fn relay(
    translated: Vec<SttEvent>,
    side: Side,
    events: &Sender<EngineEvent>,
    say: Option<&Sender<String>>,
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
                    let _ = say.send(text);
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
            let _ = loaded.send(Err(tr!(
                format!("voix {label} à {got} Hz, {rate} attendus"),
                format!("{label} voice at {got} Hz, {rate} expected"),
                format!("{label} 语音为 {got} Hz，应为 {rate}"),
            )));
            return;
        }
        Err(why) => {
            let _ = loaded.send(Err(tr!(
                format!("voix {label} : {why}"),
                format!("voice {label}: {why}"),
                format!("{label} 语音：{why}"),
            )));
            return;
        }
    };
    let _ = loaded.send(Ok(()));
    let ahead = (rate as f32 * VOICE_AHEAD) as usize;
    let slice_len = (rate / VOICE_SLICES) as usize;
    let output = Arc::new(Mutex::new(output));
    while !stop.load(Ordering::Relaxed) {
        let text = match said.recv_timeout(Duration::from_millis(100)) {
            Ok(text) => text,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // La voix rend parfois plusieurs secondes d'un coup (calcul en avance
        // pendant l'attente) : écrites par tranches, chacune à son heure.
        let (output, stop) = (output.clone(), stop.clone());
        let mut block = Vec::new();
        let spoken = voice.speak(&text, move |samples| {
            let sink = || output.lock().unwrap_or_else(|e| e.into_inner());
            for slice in samples.chunks(slice_len) {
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
                sink().write(&mut block);
            }
            !stop.load(Ordering::Relaxed)
        });
        if let Err(why) = spoken {
            let _ = events.send(EngineEvent::Notice {
                side,
                message: tr!(
                    format!("voix {label} : {why} ; phrase sautée"),
                    format!("{label} voice: {why}; sentence skipped"),
                    format!("{label} 语音：{why}；已跳过该句"),
                ),
            });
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
        for batch in batches {
            relay(batch, Side::Incoming, &events, Some(&say), &written).unwrap();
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
        relay(translated, Side::Incoming, &events, Some(&say), &written).unwrap();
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
