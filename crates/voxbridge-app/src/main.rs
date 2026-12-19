//! voxbridge : traduction vocale temps réel. Sans sous-commande : interface
//! graphique ; sous-commandes : ligne de commande.

mod appearance;
mod assistant;
mod bubble;
mod captions;
mod dictate;
mod dictation;
mod flows;
mod gui;
mod i18n;
mod icons;
mod incoming;
mod incoming_local;
mod instance;
mod kit;
mod local_voice;
mod monitor;
mod outgoing;
mod overlay;
mod reader;
mod recap;
mod secrets;
mod services;
mod settings;
mod shortcuts;
mod subtitles;
mod theme;
mod transcribe;
mod tray;
mod weights_dl;
mod x11_child;

use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use voxbridge_core::config::{HibikiWeights, LocalVoice, ReaderEngine};

/// Attente des modèles locaux à la sortie : chargement ou calcul en cours,
/// plus long lu à froid depuis le disque.
const ONNX_EXIT_WAIT: Duration = Duration::from_secs(20);

/// Avant toute sortie du processus : plus aucun fil dans onnxruntime ni
/// ggml, dont les destructeurs de sortie font planter un chargement en cours
/// (vu avec onnxruntime : SIGSEGV).
pub(crate) fn before_exit() {
    if !voxbridge_sherpa::quiesce(ONNX_EXIT_WAIT) {
        eprintln!("voxbridge : un modèle local tourne encore, sortie quand même");
    }
}

#[derive(Debug, Parser)]
#[command(name = "voxbridge", about = "Traduction vocale temps réel")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Ouvre l'interface graphique (par défaut).
    Gui,
    /// Liste les micros (sources audio) disponibles.
    Mics,
    /// Télécharge les poids Hibiki (révision épinglée, SHA-256 vérifiés).
    DownloadWeights {
        /// Variante : q8 (≈ 2,3 Go) ou q6k (≈ 1,9 Go, plus légère).
        #[arg(long, value_enum, default_value_t = WeightsArg::Q8)]
        weights: WeightsArg,
    },
    /// Liste les applications qui jouent du son.
    Apps,
    /// Traduit ta voix vers le micro virtuel « Micro traduit ».
    Outgoing(OutgoingArgs),
    /// Traduit le son d'une application dans ton casque.
    Incoming(IncomingArgs),
    /// Lit un texte à voix haute (Gemini TTS ou voix locale).
    Read(ReadArgs),
    /// Télécharge une voix locale : pocket (227 Mo) ou siwis (70 Mo), SHA-256
    /// vérifiés.
    DownloadVoice {
        #[arg(long, value_enum, default_value_t = LocalVoiceArg::Pocket)]
        voice: LocalVoiceArg,
    },
    /// Liste les modèles Gemini que ta clé peut utiliser, par usage.
    Models,
    /// Essai de la reconnaissance vocale (dictée, sous-titres) sur des WAV.
    Transcribe(transcribe::TranscribeArgs),
    /// Sous-titres d'une conversation dans le terminal : l'interlocuteur
    /// (son d'une application) et/ou toi (micro).
    Subtitles(subtitles::cli::SubtitlesArgs),
    /// Assistant en direct dans le terminal, sur les sous-titres : fiches
    /// (mode auto) et réponse à dire sur appui (Entrée), calculée d'avance.
    Assistant(Box<assistant::cli::AssistantArgs>),
    /// Essai de la dictée sans raccourci ni frappe : Entrée pour parler,
    /// Entrée pour finir ; le texte est affiché.
    Dictate(dictate::DictateArgs),
    /// Bulle de dictée (lancée par voxbridge lui-même, ordres sur l'entrée).
    #[command(hide = true)]
    Bubble,
    /// Sous-titres en superposition (lancés par voxbridge lui-même, ordres
    /// sur l'entrée).
    #[command(hide = true)]
    Overlay,
    /// Liste les voix Gemini en français.
    Voices {
        /// Ajoute les voix du français canadien.
        #[arg(long)]
        canada: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum WeightsArg {
    Q8,
    Q6k,
}

impl From<WeightsArg> for HibikiWeights {
    fn from(w: WeightsArg) -> Self {
        match w {
            WeightsArg::Q8 => HibikiWeights::Q8,
            WeightsArg::Q6k => HibikiWeights::Q6k,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EngineArg {
    Hibiki,
    Gemini,
}

#[derive(Debug, clap::Args)]
struct OutgoingArgs {
    #[arg(long, value_enum)]
    engine: EngineArg,
    /// `node.name` du micro (défaut : source par défaut).
    #[arg(long)]
    mic: Option<String>,
    /// Langue de la traduction.
    #[arg(long, default_value = "en")]
    target: String,
    /// Langue parlée (Hibiki : fr par défaut ; Gemini : détection automatique).
    #[arg(long)]
    source: Option<String>,
    /// Ressemblance de la voix pour Hibiki (1 = sans guidance).
    #[arg(long, default_value_t = 3.0)]
    cfg: f32,
    /// Variante des poids Hibiki.
    #[arg(long, value_enum, default_value_t = WeightsArg::Q8)]
    weights: WeightsArg,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
    /// Développement : N démarrages/arrêts dans le même processus (comme la
    /// fenêtre), `--duration` secondes chacun (3 par défaut) ; compte les nœuds
    /// et liens PipeWire après chaque arrêt.
    #[arg(long, hide = true)]
    cycles: Option<u32>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModeArg {
    /// Original baissé pendant que la traduction parle.
    Ducked,
    /// Original laissé tel quel (routage non modifié).
    Unchanged,
    /// Traduction seule.
    Muted,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum IncomingEngineArg {
    /// Gemini, dans le cloud.
    Gemini,
    /// Sur cette machine (écoute `--asr`, Hy-MT3, voix `--tts`), phrase par
    /// phrase.
    Local,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum AsrArg {
    Nemotron,
    /// Cohere Nano en direct, réécrit par Cohere à la fin de chaque phrase.
    Cohere,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TtsArg {
    Pocket,
    /// Français seulement.
    Siwis,
}

#[derive(Debug, clap::Args)]
struct IncomingArgs {
    /// `application.name` de l'application (voir `voxbridge apps`).
    #[arg(long)]
    app: String,
    /// Moteur de traduction.
    #[arg(long, value_enum, default_value_t = IncomingEngineArg::Gemini)]
    engine: IncomingEngineArg,
    /// Langue entendue, pour le moteur local (défaut : détection automatique).
    #[arg(long)]
    source: Option<String>,
    /// Voix Pocket du moteur local : nom Kyutai (estelle, juergen, alba…,
    /// 27 ; défaut : celle dont la langue cible est la langue d'origine).
    #[arg(long)]
    voice: Option<String>,
    /// Écoute du moteur local.
    #[arg(long, value_enum, default_value_t = AsrArg::Nemotron)]
    asr: AsrArg,
    /// Voix du moteur local.
    #[arg(long, value_enum, default_value_t = TtsArg::Pocket)]
    tts: TtsArg,
    /// Ce que tu entends du son original.
    #[arg(long, value_enum, default_value_t = ModeArg::Ducked)]
    mode: ModeArg,
    /// Niveau de l'original pendant la traduction (mode ducked), de 0 à 1.
    #[arg(long, default_value_t = 0.2)]
    level: f32,
    /// Langue de la traduction.
    #[arg(long, default_value = "fr")]
    target: String,
    /// `node.name` de la sortie (défaut : sortie par défaut).
    #[arg(long)]
    output: Option<String>,
    /// Sous-titres de la traduction à l'écran.
    #[arg(long, value_enum, default_value_t = ScreenArg::Off)]
    screen: ScreenArg,
    /// Arrêt automatique après ce nombre de secondes (essais).
    #[arg(long)]
    duration: Option<u64>,
    /// Développement : voir `outgoing --cycles`.
    #[arg(long, hide = true)]
    cycles: Option<u32>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScreenArg {
    /// Aucun.
    Off,
    /// La traduction.
    Translation,
    /// Le texte entendu au-dessus de sa traduction.
    WithOriginal,
}

impl From<ScreenArg> for voxbridge_core::config::OnScreen {
    fn from(arg: ScreenArg) -> Self {
        match arg {
            ScreenArg::Off => Self::Off,
            ScreenArg::Translation => Self::Translation,
            ScreenArg::WithOriginal => Self::WithOriginal,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReaderArg {
    Gemini,
    Local,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LocalVoiceArg {
    Pocket,
    Siwis,
}

impl From<LocalVoiceArg> for LocalVoice {
    fn from(voice: LocalVoiceArg) -> Self {
        match voice {
            LocalVoiceArg::Pocket => LocalVoice::Pocket,
            LocalVoiceArg::Siwis => LocalVoice::Siwis,
        }
    }
}

#[derive(Debug, clap::Args)]
struct ReadArgs {
    /// Moteur : gemini (voix locale en relais si elle est téléchargée) ou local.
    #[arg(long, value_enum, default_value_t = ReaderArg::Gemini)]
    engine: ReaderArg,
    /// Voix locale (défaut : celle de la configuration ; jamais remplacée par
    /// une autre ; siwis : français seulement, Pocket lit ailleurs).
    #[arg(long, value_enum)]
    local_voice: Option<LocalVoiceArg>,
    /// Langue du texte, pour la voix locale (défaut : celle de la
    /// configuration ; en, fr, de, es, it, pt, nl).
    #[arg(long)]
    lang: Option<String>,
    /// Voix Pocket (défaut : celle de la configuration ; estelle, alba…).
    #[arg(long)]
    pocket_voice: Option<String>,
    /// Texte à lire (sinon `--file`).
    #[arg(required_unless_present = "file", conflicts_with = "file")]
    text: Vec<String>,
    /// Fichier texte à lire.
    #[arg(long)]
    file: Option<std::path::PathBuf>,
    /// Voix Gemini (voir `voxbridge voices`).
    #[arg(long, default_value = voxbridge_core::config::DEFAULT_GEMINI_VOICE)]
    voice: String,
    /// Modèle Gemini TTS (défaut : ceux de la configuration, le suivant
    /// prenant le relais quand le quota du jour du précédent est épuisé ;
    /// voir `voxbridge models`).
    #[arg(long)]
    model: Option<String>,
    /// `node.name` de la sortie (défaut : celle des réglages, sinon la sortie
    /// par défaut).
    #[arg(long)]
    output: Option<String>,
    /// Développement : taille maximale d'un morceau envoyé à Gemini.
    #[arg(long, hide = true, default_value_t = voxbridge_gemini::tts::MAX_CHUNK_CHARS)]
    chunk_chars: usize,
}

fn main() -> Result<()> {
    // Fournisseur cryptographique de rustls choisi explicitement (ring) : ne
    // dépend pas des fonctionnalités que les dépendances activent.
    voxbridge_gemini::session::install_crypto_provider();
    let cli = Cli::parse();
    // Bulle et superposition : la langue de l'interface qui les lance. La
    // ligne de commande reste en français.
    if let Some(lang) = std::env::var(voxbridge_core::i18n::CHILD_ENV)
        .ok()
        .and_then(|tag| voxbridge_core::i18n::Ui::from_tag(&tag))
    {
        voxbridge_core::i18n::set(lang);
    }
    let result = match cli.cmd {
        None | Some(Cmd::Gui) => gui::run(),
        Some(Cmd::Mics) => outgoing::list_mics(),
        Some(Cmd::DownloadWeights { weights }) => download_weights(weights.into()),
        Some(Cmd::Apps) => incoming::list_apps(),
        Some(Cmd::Outgoing(args)) => outgoing::run(args),
        Some(Cmd::Incoming(args)) => incoming::run(args),
        Some(Cmd::Read(args)) => {
            let text = match &args.file {
                Some(path) => std::fs::read_to_string(path)?,
                None => args.text.join(" "),
            };
            reader::run_cli(
                &text,
                reader::ReadSettings {
                    engine: match args.engine {
                        ReaderArg::Gemini => ReaderEngine::Gemini,
                        ReaderArg::Local => ReaderEngine::Local,
                    },
                    local_voice: {
                        let reader = settings::peek().reader;
                        local_voice::installed(
                            args.local_voice.map_or(reader.local_voice, Into::into),
                            &args
                                .lang
                                .as_deref()
                                .map_or(reader.language, voxbridge_core::config::Lang::new),
                            args.pocket_voice.as_deref().unwrap_or(&reader.pocket_voice),
                        )
                    },
                    models: match args.model {
                        Some(model) => vec![model],
                        None => settings::peek().gemini.tts_models,
                    },
                    voice: args.voice,
                    output: args.output.or_else(|| settings::peek().reader.output),
                    chunk_chars: args.chunk_chars,
                },
            )
        }
        Some(Cmd::DownloadVoice { voice }) => reader::download_voice_cli(voice.into()),
        Some(Cmd::Models) => list_models(),
        Some(Cmd::Transcribe(args)) => transcribe::run(args),
        Some(Cmd::Subtitles(args)) => subtitles::cli::run(args),
        Some(Cmd::Assistant(args)) => assistant::cli::run(*args),
        Some(Cmd::Dictate(args)) => dictate::run(args),
        Some(Cmd::Bubble) => bubble::run(),
        Some(Cmd::Overlay) => overlay::run(),
        Some(Cmd::Voices { canada }) => {
            let languages: &[&str] = if canada {
                &["fr-FR", "fr-CA"]
            } else {
                &["fr-FR"]
            };
            reader::list_voices_cli(languages)
        }
    };
    before_exit();
    result
}

/// Modèles Gemini par usage : « ← choisi » (configuration), « conseillé »
/// (défaut essayé). La liste lue sert aussi de cache à l'interface.
fn list_models() -> Result<()> {
    use voxbridge_gemini::models::{self, Family, ModelCache};

    let (key, _) = secrets::gemini_api_key().ok_or_else(|| {
        anyhow::anyhow!("clé Gemini absente : variable d'environnement GEMINI_API_KEY ou trousseau")
    })?;
    let all = models::list_models(&key).map_err(anyhow::Error::msg)?;
    let cfg = settings::peek().gemini;
    let translate = [
        (&cfg.model, "← entrant"),
        (&cfg.outgoing_model, "← sortant"),
        (&cfg.subtitles_model, "← sous-titres"),
    ];
    let families = [
        (Family::Translate, "Traduction en direct", vec![]),
        (Family::Transcribe, "Transcription en direct", vec![]),
        (Family::Speech, "Lecture à voix haute", cfg.tts_models),
        (Family::Text, "Texte (correction)", vec![]),
    ];
    for (family, title, chosen) in families {
        println!("{title} :");
        for m in models::of_family(&all, family) {
            let mut marks = Vec::new();
            if let Some(i) = chosen.iter().position(|c| *c == m.id) {
                marks.push(if i == 0 { "← choisi" } else { "← relais" });
            }
            if family == Family::Translate {
                marks.extend(translate.iter().filter(|(c, _)| **c == m.id).map(|t| t.1));
            }
            if family.recommended().contains(&m.id.as_str()) {
                marks.push("conseillé");
            }
            println!("  {:<40} {} {}", m.id, m.display_name, marks.join(" · "));
        }
    }
    let cache = ModelCache {
        fetched_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        models: all,
    };
    models::save_cache(&cache)?;
    Ok(())
}

fn download_weights(weights: HibikiWeights) -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let (tx, rx) = std::sync::mpsc::channel();
    weights_dl::spawn(
        weights,
        tx,
        Arc::new(AtomicBool::new(false)),
        Arc::new(|| {}),
    );
    let mut last_percent = None;
    for msg in rx {
        match msg {
            weights_dl::DownloadMsg::Progress { file, done, total } => {
                let percent = done * 100 / total.max(1);
                if last_percent != Some(percent / 5) {
                    last_percent = Some(percent / 5);
                    println!("{percent:>3} %  {file}");
                }
            }
            weights_dl::DownloadMsg::Done(result) => {
                return result
                    .map_err(anyhow::Error::msg)
                    .map(|()| println!("poids Hibiki prêts : {}", weights.label()));
            }
        }
    }
    Ok(())
}
