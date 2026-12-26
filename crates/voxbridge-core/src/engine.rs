//! Interface commune aux moteurs de traduction (Gemini, Hibiki, chaîne locale
//! de « Traduire une appli »).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use crate::config::{EngineKind, Lang, Side};
use crate::voice::OutputSink;

/// Paires de langues prises en charge par un moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedPairs {
    /// Toute paire ; la langue source peut être détectée automatiquement.
    Any,
    /// Seulement ces paires (sous-étiquettes primaires), source explicite requise.
    Only(&'static [(&'static str, &'static str)]),
}

/// Capacités statiques d'un moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineCaps {
    pub pairs: SupportedPairs,
    /// Fréquence attendue en entrée (Hz, mono).
    pub input_rate: u32,
    /// Fréquence produite en sortie (Hz, mono).
    pub output_rate: u32,
    /// Tampon de sortie (ms) : préremplissage, cible, plafond.
    pub playout_ms: (u32, u32, u32),
    /// Écrit ce qu'il entend et ce qu'il traduit (Hibiki : la voix seule).
    pub text: bool,
}

impl EngineCaps {
    pub fn supports(&self, source: Option<&Lang>, target: &Lang) -> bool {
        match self.pairs {
            SupportedPairs::Any => true,
            SupportedPairs::Only(pairs) => source.is_some_and(|src| {
                let (src, dst) = (src.primary(), target.primary());
                pairs.iter().any(|&(s, t)| s == src && t == dst)
            }),
        }
    }
}

impl EngineKind {
    pub fn caps(self) -> EngineCaps {
        match self {
            // PCM16 16 kHz en entrée par blocs de 100 ms, 24 kHz en sortie.
            EngineKind::Gemini => EngineCaps {
                pairs: SupportedPairs::Any,
                input_rate: 16_000,
                output_rate: 24_000,
                // Audio reçu par rafales réseau : marge large, plafond haut
                // pour ne pas jeter de parole (à ajuster d'après les mesures J1).
                playout_ms: (300, 300, 1_500),
                text: true,
            },
            // Mimi 24 kHz, un pas = 80 ms ; Hibiki ne traduit que fr → en.
            EngineKind::Hibiki => EngineCaps {
                pairs: SupportedPairs::Only(&[("fr", "en")]),
                input_rate: 24_000,
                output_rate: 24_000,
                // Audio produit par rafales de 80 ms : 3 pas d'avance gardent
                // ~130 ms de marge quand la machine est chargée (2 pas
                // donnaient des trous pendant l'endurance J1).
                playout_ms: (240, 240, 480),
                text: false,
            },
            // Nemotron à 16 kHz, voix Pocket à 24 kHz. Langues : voir
            // `validate` (celles que parle la voix choisie : sept pour
            // Pocket, le français pour siwis).
            EngineKind::Local => EngineCaps {
                pairs: SupportedPairs::Any,
                input_rate: 16_000,
                output_rate: 24_000,
                // Voix calculée plus vite que le temps réel et écrite à
                // mesure : le plafond n'est jamais atteint.
                playout_ms: (300, 300, 1_500),
                text: true,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    Connecting,
    Ready,
    Reconnecting { attempt: u32 },
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptKind {
    /// Ce qui a été entendu.
    Source,
    /// La traduction produite.
    Translation,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    Status {
        side: Side,
        status: EngineStatus,
    },
    Transcript {
        side: Side,
        kind: TranscriptKind,
        text: String,
        lang: Option<Lang>,
    },
    /// Texte numéroté et borné (chaîne locale) : phrase en cours, finie ou
    /// réécrite, texte d'origine, par `id` ; bornes en secondes sur
    /// l'horloge de la séance. Doublé par `Transcript` pour qui lit le texte
    /// brut.
    Segment {
        side: Side,
        event: crate::stt::SttEvent,
        /// Phrase que ce flux écrit ; sinon, une autre page qui entend le
        /// même son l'écrit, et le flux ne fait que la montrer.
        own: bool,
    },
    /// Durée d'un pas d'inférence local (Hibiki).
    StepTime {
        side: Side,
        duration: std::time::Duration,
    },
    Usage {
        side: Side,
        prompt_tokens: u64,
        response_tokens: u64,
    },
    /// Niveaux crête sur la période écoulée (≈ 10 Hz).
    Levels {
        side: Side,
        input_dbfs: f32,
        output_dbfs: f32,
    },
    /// Fin de la parole source → fin de la parole traduite.
    EndOffset {
        side: Side,
        duration: std::time::Duration,
    },
    /// Information utile à l'utilisateur (micro débranché, sortie non lue…),
    /// dans la langue de l'interface.
    Notice {
        side: Side,
        message: String,
    },
    /// Détail de mise au point (rotation de connexion, connexion figée,
    /// statistiques de fin) : journal et ligne de commande seulement, en
    /// français.
    Diagnostic {
        side: Side,
        message: String,
    },
    Error {
        side: Side,
        message: String,
        fatal: bool,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{}", cannot_start(.0))]
    Start(String),
}

fn cannot_start(why: &str) -> String {
    crate::i18n::tr!("core_engine.the_engine_could_not_start")
}

/// Entrées/sorties audio d'une session.
pub struct EngineIo {
    pub side: Side,
    /// Audio source mono à `EngineCaps::input_rate`.
    pub input: rtrb::Consumer<f32>,
    /// Audio traduit mono à `EngineCaps::output_rate`.
    pub output: OutputSink,
}

/// Contrôle d'une session démarrée.
pub trait SessionControl: Send {
    /// Arrête la session et libère ses ressources.
    fn stop(self: Box<Self>);
}

/// Lance dans son fil `name` un moteur qui tourne jusqu'à ce que son drapeau
/// d'arrêt soit levé ; l'arrêt de la session le lève et attend la fin du fil.
pub fn spawn_session(
    name: &str,
    run: impl FnOnce(Arc<AtomicBool>) + Send + 'static,
) -> Result<Box<dyn SessionControl>, EngineError> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let join = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || run(flag))
        .map_err(|e| EngineError::Start(e.to_string()))?;
    Ok(Box::new(ThreadSession { stop, join }))
}

struct ThreadSession {
    stop: Arc<AtomicBool>,
    join: std::thread::JoinHandle<()>,
}

impl SessionControl for ThreadSession {
    fn stop(self: Box<Self>) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.join.join();
    }
}

pub trait TranslationEngine: Send {
    fn start(
        self: Box<Self>,
        io: EngineIo,
        events: Sender<EngineEvent>,
    ) -> Result<Box<dyn SessionControl>, EngineError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hibiki_supports_only_explicit_fr_to_en() {
        let caps = EngineKind::Hibiki.caps();
        let (fr, en) = (Lang::new("fr"), Lang::new("en"));
        assert!(caps.supports(Some(&fr), &en));
        assert!(caps.supports(Some(&Lang::new("fr-FR")), &Lang::new("en-US")));
        assert!(
            !caps.supports(None, &en),
            "détection auto non prise en charge"
        );
        assert!(!caps.supports(Some(&en), &fr));
        assert!(!caps.supports(Some(&Lang::new("es")), &en));
    }

    /// L'arrêt lève le drapeau du moteur et attend sa fin.
    #[test]
    fn a_stopped_session_has_ended() {
        let (ended, end) = std::sync::mpsc::channel();
        let session = spawn_session("essai", move |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            ended.send(()).unwrap();
        })
        .unwrap();
        let stopping = std::thread::spawn(move || session.stop());
        let wait = std::time::Duration::from_secs(10);
        end.recv_timeout(wait).expect("le moteur tourne encore");
        stopping.join().unwrap();
    }

    #[test]
    fn gemini_supports_any_pair_and_auto_detect() {
        let caps = EngineKind::Gemini.caps();
        assert!(caps.supports(None, &Lang::new("fr")));
        assert!(caps.supports(Some(&Lang::new("ja")), &Lang::new("en")));
    }
}
