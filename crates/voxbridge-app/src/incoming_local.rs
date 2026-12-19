//! Son d'une appli vers le casque, sur cette machine : l'écoute choisie
//! (Nemotron, ou Cohere Nano réécrit par le 2B) transcrit, Hy-MT3 (celui des
//! sous-titres traduits, sur la carte NVIDIA) traduit, la voix choisie (Pocket
//! dans la langue cible, ou siwis en français) lit chaque phrase terminée.
//! Phrase par phrase : la traduction s'entend après la fin de chaque phrase,
//! bien plus tard qu'avec Gemini.
//!
//! Deux fils : l'écoute (Nemotron, traduction) ne doit jamais attendre la
//! voix, qui parle plusieurs secondes par phrase alors que l'entrée ne garde
//! que 2 s de son.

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
use voxbridge_sherpa::asr::{self, AsrModel, CohereWorker, Nemotron, Vad};
use voxbridge_sherpa::piper;
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, SubtitleModels};

use crate::dictation::local::language;
use crate::i18n::{self, tr};
use crate::local_voice::{self, Speaker, Voice};
use crate::subtitles::local_translation::{self as hy_mt3, LocalTranslator};

/// Fréquence de l'entrée (celle de Nemotron et de Cohere).
const INPUT_RATE: usize = 16_000;
/// Fréquence de la voix Pocket.
const POCKET_RATE: u32 = 24_000;
/// Blocs donnés à Nemotron (100 ms).
const BLOCK: usize = INPUT_RATE / 10;
/// Pas de la boucle d'écoute.
const TICK: Duration = Duration::from_millis(50);
/// Fils de calcul de Nemotron (comme les sous-titres).
const NEMOTRON_THREADS: i32 = 4;
/// Entrée muette depuis ce délai (appli en pause) : du silence est donné à
/// Nemotron pour qu'il termine la phrase en cours.
const QUIET_GRACE: Duration = Duration::from_millis(400);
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
        tr(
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
            tr(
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
            tr(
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
        LocalVoice::Siwis if target.primary() != "fr" => Err(tr(
            "la voix siwis ne lit que le français",
            "the siwis voice only reads French",
            "siwis 语音只能朗读法语",
        )
        .into()),
        LocalVoice::Siwis => local_voice::dir(LocalVoice::Siwis)
            .map(|dir| (Speaker::Siwis, dir))
            .ok_or_else(|| i18n::to_download(tr("Voix siwis", "siwis voice", "siwis 语音"))),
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

/// Moteur local du flux entrant.
pub struct LocalEngine {
    /// Langue entendue ; aucune : détection automatique (Nemotron seul).
    pub source: Option<Lang>,
    pub target: Lang,
    pub asr: LocalAsr,
    pub reader: LocalVoice,
    /// Voix Pocket (nom Kyutai).
    pub voice: String,
}

impl LocalEngine {
    /// Moteur du flux entrant tel que configuré.
    pub fn new(incoming: &IncomingConfig) -> Self {
        Self {
            source: incoming.flow.source_lang.clone(),
            target: incoming.flow.target_lang.clone(),
            asr: incoming.local_asr,
            reader: incoming.local_reader,
            voice: incoming.local_voice.clone(),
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

fn installed(model: AsrModel) -> Result<PathBuf, String> {
    model
        .local_dir()
        .ok_or_else(|| i18n::to_download(i18n::asr_model(model)))
}

fn unknown_pocket_voice(voice: &str) -> String {
    tr(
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
    let EngineIo {
        mut input, output, ..
    } = io;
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
    let lang = language(engine.asr, &heard)?;
    let models = match engine.asr {
        LocalAsr::Nemotron => SubtitleModels::Nemotron(Nemotron::load(
            &installed(AsrModel::Nemotron)?,
            NEMOTRON_THREADS,
        )?),
        LocalAsr::Cohere => {
            let spawn = |model, file: &str, threads| {
                CohereWorker::spawn(installed(model)?.join(file), threads)
                    .map_err(|e| e.to_string())
            };
            SubtitleModels::Cohere {
                nano: spawn(AsrModel::CohereNano, asr::COHERE_NANO.0, asr::NANO_THREADS)?,
                last: spawn(AsrModel::Cohere, asr::COHERE.0, asr::cohere_threads())?,
            }
        }
    };
    let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
    let vad = Vad::load(&silero, local::SUBTITLE_SILENCE, local::LIVE_MAX_SPEECH)?;
    let mut pipeline = LocalSubtitles::new(models, vad, &lang);
    // Morceaux courts : la voix suit l'orateur de plus près.
    pipeline.set_limits(local::VOICE_LIMITS);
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
    match loaded.recv() {
        Ok(Ok(())) => {}
        Ok(Err(why)) => {
            finish_voice(voice);
            return Err(why);
        }
        Err(_) => {
            finish_voice(voice);
            return Err(tr(
                "voix locale arrêtée au chargement",
                "the local voice stopped while loading",
                "本地语音在加载时停止",
            )
            .into());
        }
    }
    let _ = events.send(EngineEvent::Status {
        side,
        status: EngineStatus::Ready,
    });

    let started = Instant::now();
    let mut last_input = Instant::now();
    let mut pending: Vec<f32> = Vec::with_capacity(INPUT_RATE);
    let mut fed = 0usize;
    let mut result = Ok(());
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(TICK);
        let now = Instant::now();
        let available = input.slots();
        if available > 0 {
            if let Ok(chunk) = input.read_chunk(available) {
                pending.extend(chunk);
            }
            last_input = now;
        } else if now - last_input >= QUIET_GRACE {
            // Appli muette : le flux suit l'horloge, la phrase se termine.
            let expected = (started.elapsed().as_secs_f64() * INPUT_RATE as f64) as usize;
            let due = expected.saturating_sub(fed + pending.len() + INPUT_RATE / 2);
            pending.extend(std::iter::repeat_n(0.0, due.min(INPUT_RATE)));
        }
        let mut heard = Vec::new();
        let blocks = pending.len() / BLOCK;
        for block in pending.chunks(BLOCK).take(blocks) {
            heard.extend(pipeline.push(block));
        }
        pending.drain(..blocks * BLOCK);
        fed += blocks * BLOCK;
        heard.extend(pipeline.poll());
        translator.feed(heard);
        let translated = translator.poll();
        if translator.untranslated() {
            result = Err(tr(
                "traduction locale en panne : traduction arrêtée",
                "local translation failed: translation stopped",
                "本地翻译出错：翻译已停止",
            )
            .into());
            break;
        }
        if let Err(why) = relay(translated, side, events, &say) {
            result = Err(why);
            break;
        }
    }
    drop(say);
    // Le serveur de traduction s'arrête avec son fil : attendu (comme les
    // sous-titres), pour qu'un redémarrage trouve la carte libre.
    drop(translator.finish(TRANSLATOR_FINISH));
    finish_voice(voice);
    result
}

/// Transmet le texte à l'interface et les phrases françaises terminées à la
/// voix (une fois chacune : les `Final` définitifs). Le fil de séance reçoit
/// tout, numéroté et borné (`Segment`) ; le texte brut (`Transcript`), les
/// seules phrases définitives et leur original.
fn relay(
    translated: Vec<SttEvent>,
    side: Side,
    events: &Sender<EngineEvent>,
    say: &Sender<String>,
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
                let _ = say.send(text);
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
            let _ = loaded.send(Err(tr(
                format!("voix {label} à {got} Hz, {rate} attendus"),
                format!("{label} voice at {got} Hz, {rate} expected"),
                format!("{label} 语音为 {got} Hz，应为 {rate}"),
            )));
            return;
        }
        Err(why) => {
            let _ = loaded.send(Err(tr(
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
                message: tr(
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
        for batch in batches {
            relay(batch, Side::Incoming, &events, &say).unwrap();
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
