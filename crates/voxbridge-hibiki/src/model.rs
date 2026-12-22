//! Chargement d'Hibiki et traduction pas à pas (80 ms), d'après la boucle de
//! référence `kyutai-labs/hibiki/hibiki-rs/src/gen.rs`, portée sur moshi 0.6
//! (`encode_step`/`decode_step` prennent un `StreamMask`, vide ici).

use std::path::{Path, PathBuf};

use candle_transformers::generation::{LogitsProcessor, Sampling};
use moshi::candle::{self, DType, Device, IndexOp, Tensor};
use moshi::conditioner::Condition;
use moshi::lm::{self, LmModel};
use moshi::lm_generate_multistream::{self, State};
use moshi::mimi::{self, Mimi};
use serde::Deserialize;
use voxbridge_core::i18n::tr;

/// Fréquence d'échantillonnage de Mimi (entrée et sortie).
pub const SAMPLE_RATE: u32 = 24_000;
/// Un pas du modèle : 80 ms à 24 kHz.
pub const FRAME: usize = 1_920;

/// Pas exécutés à vide au chargement (voir [`Translator::warm_up`]).
const WARM_UP_STEPS: usize = 4;

/// Jetons texte sans contenu (fin de mot, remplissage).
const TEXT_EOP: u32 = 0;
const TEXT_PAD: u32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum HibikiError {
    #[error("{}", unreadable(.path, .source))]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}", bad_config(.0))]
    Config(#[from] toml::de::Error),
    #[error("candle : {0}")]
    Candle(#[from] candle::Error),
    #[error("bloc de {0} échantillons au lieu de {FRAME}")]
    FrameSize(usize),
}

fn unreadable(path: &Path, source: &std::io::Error) -> String {
    let path = path.display();
    tr!(
        format!("lecture de {path} : {source}"),
        format!("reading {path}: {source}"),
        format!("读取 {path}：{source}"),
    )
}

fn bad_config(e: &toml::de::Error) -> String {
    tr!(
        format!("config.toml invalide : {e}"),
        format!("invalid config.toml: {e}"),
        format!("config.toml 无效：{e}"),
    )
}

/// `config.toml` publié avec les poids (`kyutai/hibiki-1b-rs-*`).
#[derive(Debug, Clone, Deserialize)]
struct ConfigFile {
    mimi_name: String,
    moshi_name: String,
    model: lm::Config,
}

/// Fichiers d'un dossier de poids Hibiki.
#[derive(Debug, Clone)]
pub struct HibikiFiles {
    pub lm: PathBuf,
    pub mimi: PathBuf,
    pub lm_config: lm::Config,
}

impl HibikiFiles {
    pub fn from_dir(dir: &Path) -> Result<Self, HibikiError> {
        let path = dir.join("config.toml");
        let text =
            std::fs::read_to_string(&path).map_err(|source| HibikiError::Io { path, source })?;
        let cfg: ConfigFile = toml::from_str(&text)?;
        Ok(Self {
            lm: dir.join(cfg.moshi_name),
            mimi: dir.join(cfg.mimi_name),
            lm_config: cfg.model,
        })
    }

    fn generated_audio_codebooks(&self) -> usize {
        self.lm_config
            .depformer
            .as_ref()
            .map_or(8, |d| d.num_slices)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranslatorOptions {
    /// Coefficient de classifier-free guidance (ressemblance de voix) ; 1 = sans.
    pub cfg_alpha: f64,
    pub seed: u64,
    /// Pas préalloués avant réinitialisation obligatoire.
    pub max_steps: usize,
}

impl Default for TranslatorOptions {
    fn default() -> Self {
        Self {
            cfg_alpha: 1.0,
            seed: 299_792_458,
            // Valeur de kyutai-labs/moshi-webrtc (≈ 5 min 27 s).
            max_steps: 4_096,
        }
    }
}

/// Résultat d'un pas de 80 ms.
#[derive(Debug, Default)]
pub struct StepOutput {
    /// Audio traduit à 24 kHz (vide pendant l'amorçage).
    pub audio: Vec<f32>,
    /// Jetons texte produits (hors remplissage), non décodés.
    pub text_tokens: Vec<u32>,
}

pub struct Translator {
    /// Copie vierge du modèle : les poids sont partagés, seul l'état est recréé.
    base_model: LmModel,
    mimi: Mimi,
    state: State,
    conditions: Option<Condition>,
    lm_config: lm::Config,
    generated_audio_codebooks: usize,
    opts: TranslatorOptions,
    prev_text_token: u32,
    device: Device,
}

impl Translator {
    pub fn load(
        files: &HibikiFiles,
        device: &Device,
        opts: TranslatorOptions,
    ) -> Result<Self, HibikiError> {
        let dtype = device.bf16_default_to_f32();
        let base_model = lm::load_lm_model(files.lm_config.clone(), &files.lm, dtype, device)?;
        let generated_audio_codebooks = files.generated_audio_codebooks();
        let mimi_path = files.mimi.to_string_lossy();
        let mimi = mimi::load(&mimi_path, Some(generated_audio_codebooks), device)?;

        let conditions = match base_model.condition_provider() {
            None => None,
            Some(cp) if use_cfg(opts.cfg_alpha) => {
                // Guidance : lot de 2 (voix fidèle / voix non fidèle).
                let Condition::AddToInput(good) = cp.condition_lut("description", "very_good")?;
                let Condition::AddToInput(bad) = cp.condition_lut("description", "very_bad")?;
                Some(Condition::AddToInput(Tensor::cat(&[good, bad], 0)?))
            }
            Some(cp) => Some(cp.condition_lut("description", "very_good")?),
        };

        let state = new_state(
            &base_model,
            &files.lm_config,
            generated_audio_codebooks,
            &opts,
        );
        let mut translator = Self {
            prev_text_token: text_start_token(&files.lm_config),
            base_model,
            mimi,
            state,
            conditions,
            lm_config: files.lm_config.clone(),
            generated_audio_codebooks,
            opts,
            device: device.clone(),
        };
        translator.warm_up()?;
        Ok(translator)
    }

    /// Exécute quelques pas à vide pour que l'initialisation du GPU (cuBLAS,
    /// compilation des noyaux : ~2,5 s mesurées au spike S-b2) ne tombe pas
    /// sur le premier vrai pas. Le décodage audio démarre au 3e pas.
    fn warm_up(&mut self) -> Result<(), HibikiError> {
        for _ in 0..WARM_UP_STEPS {
            self.step(&[0.0; FRAME])?;
        }
        self.reset();
        Ok(())
    }

    /// Pas restants avant réinitialisation obligatoire.
    pub fn steps_left(&self) -> usize {
        self.opts.max_steps.saturating_sub(self.state.step_idx())
    }

    /// Repart d'un état vierge sans recharger les poids.
    pub fn reset(&mut self) {
        self.state = new_state(
            &self.base_model,
            &self.lm_config,
            self.generated_audio_codebooks,
            &self.opts,
        );
        self.mimi.reset_state();
        self.prev_text_token = text_start_token(&self.lm_config);
    }

    /// Traduit 80 ms d'audio source (24 kHz mono).
    pub fn step(&mut self, pcm: &[f32]) -> Result<StepOutput, HibikiError> {
        if pcm.len() != FRAME {
            return Err(HibikiError::FrameSize(pcm.len()));
        }
        let mut out = StepOutput::default();
        let input = Tensor::from_slice(pcm, (1, 1, FRAME), &self.device)?;
        let codes = self.mimi.encode_step(&input.into(), &().into())?;
        let Some(codes) = codes.as_option() else {
            return Ok(out);
        };
        let (_batch, _codebooks, steps) = codes.dims3()?;
        for step in 0..steps {
            let codes = codes.i((0, .., step))?.to_vec1::<u32>()?;
            let text_token = self.state.step_(
                Some(self.prev_text_token),
                &codes,
                None,
                None,
                self.conditions.as_ref(),
            )?;
            if text_token != TEXT_EOP && text_token != TEXT_PAD {
                out.text_tokens.push(text_token);
            }
            self.prev_text_token = text_token;
            if let Some(audio_tokens) = self.state.last_audio_tokens() {
                let audio_tokens = Tensor::new(
                    &audio_tokens[..self.generated_audio_codebooks],
                    &self.device,
                )?
                .reshape((1, 1, ()))?
                .t()?;
                let pcm = self.mimi.decode_step(&audio_tokens.into(), &().into())?;
                if let Some(pcm) = pcm.as_option() {
                    out.audio
                        .extend(pcm.i((0, 0))?.to_dtype(DType::F32)?.to_vec1::<f32>()?);
                }
            }
        }
        Ok(out)
    }
}

fn use_cfg(cfg_alpha: f64) -> bool {
    cfg_alpha != 1.0
}

fn text_start_token(cfg: &lm::Config) -> u32 {
    cfg.text_out_vocab_size as u32
}

fn new_state(
    base: &LmModel,
    cfg: &lm::Config,
    generated_audio_codebooks: usize,
    opts: &TranslatorOptions,
) -> State {
    let mut model = base.clone();
    model.reset_state();
    // Échantillonnage de la référence Kyutai.
    let audio_lp = LogitsProcessor::from_sampling(
        opts.seed,
        Sampling::TopK {
            k: 250,
            temperature: 0.8,
        },
    );
    let text_lp = LogitsProcessor::from_sampling(
        opts.seed,
        Sampling::TopK {
            k: 25,
            temperature: 0.8,
        },
    );
    let config = lm_generate_multistream::Config {
        acoustic_delay: 2,
        audio_vocab_size: cfg.audio_vocab_size,
        generated_audio_codebooks,
        input_audio_codebooks: cfg.audio_codebooks - generated_audio_codebooks,
        text_start_token: text_start_token(cfg),
        text_eop_token: TEXT_EOP,
        text_pad_token: TEXT_PAD,
    };
    State::new(
        model,
        opts.max_steps,
        audio_lp,
        text_lp,
        None,
        None,
        use_cfg(opts.cfg_alpha).then_some(opts.cfg_alpha),
        config,
    )
}
