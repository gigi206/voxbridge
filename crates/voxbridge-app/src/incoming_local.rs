//! Son d'une appli vers le casque, sur cette machine : Nemotron écoute,
//! Hy-MT3 (celui des sous-titres traduits, sur la carte NVIDIA) traduit, la
//! voix Pocket de la langue cible (sept langues) lit chaque phrase terminée. Phrase par phrase : la traduction
//! s'entend après la fin de chaque phrase, bien plus tard qu'avec Gemini.
//!
//! Deux fils : l'écoute (Nemotron, traduction) ne doit jamais attendre la
//! voix, qui parle plusieurs secondes par phrase alors que l'entrée ne garde
//! que 2 s de son.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxbridge_core::config::{EngineKind, Lang, LocalAsr, Side};
use voxbridge_core::engine::{
    EngineError, EngineEvent, EngineIo, EngineStatus, SessionControl, TranscriptKind,
    TranslationEngine,
};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::voice::OutputSink;
use voxbridge_pocket::{Language, PocketVoice};
use voxbridge_sherpa::asr::{self, AsrModel, Nemotron, Vad};
use voxbridge_sherpa::stt::{self as local, LocalSubtitles, SubtitleModels};

use crate::dictation::local::language;
use crate::subtitles::local_translation::{self as hy_mt3, LocalTranslator};

/// Fréquence de l'entrée (celle de Nemotron) et de la voix Pocket.
const INPUT_RATE: usize = 16_000;
const VOICE_RATE: u32 = 24_000;
/// Blocs donnés à Nemotron (100 ms).
const BLOCK: usize = INPUT_RATE / 10;
/// Pas de la boucle d'écoute.
const TICK: Duration = Duration::from_millis(50);
/// Fils de calcul de Nemotron (comme les sous-titres).
const NEMOTRON_THREADS: i32 = 4;
/// Entrée muette depuis ce délai (appli en pause) : du silence est donné à
/// Nemotron pour qu'il termine la phrase en cours.
const QUIET_GRACE: Duration = Duration::from_millis(400);
/// Voix d'avance dans la sortie : la voix est calculée bien plus vite
/// qu'elle ne se dit, et ce qui dépasse la sortie serait jeté.
const VOICE_AHEAD: usize = VOICE_RATE as usize * 8 / 10;
/// Attente au plus de l'arrêt du traducteur (et de son serveur).
const TRANSLATOR_FINISH: Duration = Duration::from_secs(5);
/// Tranche de voix écrite d'un coup (100 ms).
const VOICE_SLICE: usize = VOICE_RATE as usize / 10;

/// Voix Pocket de `target` : sa langue et le dossier, s'il est complet avec
/// `voice`.
pub fn pocket(target: &Lang, voice: &str) -> Result<(Language, PathBuf), String> {
    let language = Language::from_code(target.as_str())
        .ok_or_else(|| format!("pas de voix Pocket en « {} »", target.as_str()))?;
    if !voxbridge_pocket::VOICES.contains(&voice) {
        return Err(format!("voix Pocket inconnue : « {voice} »"));
    }
    let dir = voxbridge_pocket::installed(language, voice).ok_or_else(|| {
        if voxbridge_pocket::language_installed(language) {
            format!(
                "voix Pocket {} absente en {} (à côté de la voix, « Télécharger »)",
                voxbridge_pocket::voice_label(voice),
                language.label()
            )
        } else {
            format!(
                "voix Pocket en {} absente (à côté de la langue, « Télécharger »)",
                language.label()
            )
        }
    })?;
    Ok((language, dir))
}

/// Ce qui manque sur le disque (vérification rapide, pour l'interface) ;
/// rien : prêt à essayer. La carte et llama.cpp sont vérifiés au démarrage.
pub fn missing(target: &Lang, voice: &str) -> Option<String> {
    let model = |m: AsrModel, name: &str| {
        m.local_dir()
            .is_none()
            .then(|| format!("{name} absent (Options, modèles locaux, « Télécharger »)"))
    };
    model(AsrModel::Nemotron, "modèle Nemotron")
        .or_else(|| model(AsrModel::Silero, "détecteur de parole Silero"))
        .or_else(|| {
            hy_mt3::own_gguf().is_none().then(|| {
                "modèle de traduction Hy-MT3 absent (Options, modèles locaux, « Télécharger »)"
                    .to_owned()
            })
        })
        .or_else(|| pocket(target, voice).err())
}

/// Moteur local du flux entrant.
pub struct LocalEngine {
    /// Langue entendue ; aucune : détection automatique de Nemotron.
    pub source: Option<Lang>,
    pub target: Lang,
    /// Voix Pocket (nom Kyutai).
    pub voice: String,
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

fn installed(model: AsrModel, name: &str) -> Result<PathBuf, String> {
    model
        .local_dir()
        .ok_or_else(|| format!("{name} absent (Options, modèles locaux, « Télécharger »)"))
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
    if let Some(why) =
        missing(&engine.target, &engine.voice).or_else(|| hy_mt3::missing(&engine.target))
    {
        return Err(why);
    }
    let heard = engine.source.unwrap_or_else(|| Lang::new(Lang::AUTO));
    let lang = language(LocalAsr::Nemotron, &heard)?;
    let nemotron = Nemotron::load(
        &installed(AsrModel::Nemotron, "modèle Nemotron")?,
        NEMOTRON_THREADS,
    )?;
    let silero = installed(AsrModel::Silero, "détecteur de parole Silero")?.join(asr::SILERO.0);
    let vad = Vad::load(&silero, local::SUBTITLE_SILENCE, local::LIVE_MAX_SPEECH)?;
    let mut pipeline = LocalSubtitles::new(SubtitleModels::Nemotron(nemotron), vad, &lang);
    // Morceaux courts : la voix suit l'orateur de plus près.
    pipeline.set_limits(local::VOICE_LIMITS);
    let translator = LocalTranslator::start(&engine.target)?;

    // La voix se charge et parle dans son propre fil.
    let (language, voice_dir) = pocket(&engine.target, &engine.voice)?;
    let voice_name = engine.voice.clone();
    let (say, said) = mpsc::channel::<String>();
    let (loaded_tx, loaded) = mpsc::channel();
    let voice_stop = Arc::new(AtomicBool::new(false));
    let voice = {
        let stop = voice_stop.clone();
        let events = events.clone();
        std::thread::Builder::new()
            .name("local-voix".into())
            .spawn(move || {
                let voice = (voice_dir, language, voice_name);
                speak(voice, output, said, &stop, loaded_tx, &events, side)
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
            return Err("voix Pocket arrêtée au chargement".into());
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
            result = Err("traduction locale en panne : traduction arrêtée".into());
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
/// voix (une fois chacune : les `Final` définitifs).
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
    for event in translated {
        match event {
            SttEvent::Final {
                text,
                provisional: false,
                ..
            } if !text.trim().is_empty() => {
                transcript(TranscriptKind::Translation, &text);
                let _ = say.send(text);
            }
            SttEvent::Original { text, .. } if !text.trim().is_empty() => {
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

/// Fil de la voix : charge Pocket, puis lit les phrases reçues, à mesure,
/// sans prendre plus de [`VOICE_AHEAD`] d'avance sur la sortie.
fn speak(
    (dir, language, name): (PathBuf, Language, String),
    mut output: OutputSink,
    said: Receiver<String>,
    stop: &AtomicBool,
    loaded: Sender<Result<(), String>>,
    events: &Sender<EngineEvent>,
    side: Side,
) {
    let mut voice = match PocketVoice::load_voice(&dir, language, &name) {
        Ok(voice) if voice.sample_rate() == VOICE_RATE => voice,
        Ok(voice) => {
            let _ = loaded.send(Err(format!(
                "voix Pocket à {} Hz, {VOICE_RATE} attendus",
                voice.sample_rate()
            )));
            return;
        }
        Err(why) => {
            let _ = loaded.send(Err(format!("voix Pocket : {why}")));
            return;
        }
    };
    let _ = loaded.send(Ok(()));
    let mut block = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let text = match said.recv_timeout(Duration::from_millis(100)) {
            Ok(text) => text,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Pocket rend parfois plusieurs secondes d'un coup (calcul en avance
        // pendant l'attente) : écrites par tranches, chacune à son heure.
        let spoken = voice.speak(&text, |samples| {
            for slice in samples.chunks(VOICE_SLICE) {
                while output.buffered() > VOICE_AHEAD {
                    if stop.load(Ordering::Relaxed) || output.is_abandoned() {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                block.clear();
                block.extend_from_slice(slice);
                output.write(&mut block);
            }
            !stop.load(Ordering::Relaxed)
        });
        if let Err(why) = spoken {
            let _ = events.send(EngineEvent::Notice {
                side,
                message: format!("voix Pocket : {why} ; phrase sautée"),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
