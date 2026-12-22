//! Chargement du modèle et génération du son.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use ptts::Tokenizer as _;
use ptts::flow_lm::{FlowLMState, NormalRng, StepInput};
use ptts::tok::Tok;
use ptts::transformer::{LayerAttentionState, StreamingMHAState, StreamingTransformerState};
use ptts::tts_model::{TTSConfig, TTSModel, TTSState};
use voxbridge_i18n::tr;
use xn::threadpool::PoolConfig;
use xn::{CPU, CpuDevice, Tensor, Unquantized};

use crate::{DEFAULT_VOICE, Language, TOKENIZER, WEIGHTS, text, voice_file};

type Latent = Tensor<f32, CpuDevice>;
type VoiceState = StreamingTransformerState<f32, CpuDevice>;

const SAMPLE_RATE: u32 = 24_000;
const FRAME_RATE: f64 = 12.5;
const LAYERS: usize = 6;
const HEADS: usize = 16;
const HEAD_DIM: usize = 64;
/// Réglages du programme officiel.
const TEMPERATURE: f32 = 0.3;
const SEED: u64 = 42;
/// Fils de calcul : au-delà, ils s'attendent plus qu'ils n'aident (sur 16 :
/// deux fois plus lent, mesuré le 2026-12-16 ; 4 dans le programme officiel).
const THREADS: usize = 4;
/// Au-delà, le modèle saute des mots.
const MAX_TOKENS: usize = 50;
/// Avant que la voix commence, la fin peut être annoncée à tort.
const MIN_FRAMES_BEFORE_END: usize = 6;
/// Fondu du premier bloc (5 ms) : le décodeur neuf y met un petit clic.
const FADE_IN: usize = SAMPLE_RATE as usize / 200;

/// `french.yaml` du programme officiel, traduit comme son `Config::to_ptts`
/// (architecture identique dans les sept langues, yaml comparés le 2026-12-18).
fn config() -> Result<TTSConfig, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "flow_lm": {
            "d_model": HEADS * HEAD_DIM,
            "num_heads": HEADS,
            "num_layers": LAYERS,
            "dim_feedforward": 4096,
            "max_period": 10000.0,
            "n_bins": 4000,
            "lut_dim": 1024,
            "flow_dim": 512,
            "flow_depth": 6,
            "ldim": 32,
        },
        "mimi": {
            "channels": 1,
            "sample_rate": SAMPLE_RATE,
            "frame_rate": FRAME_RATE,
            "dimension": 512,
            "quantizer_dimension": 32,
            "quantizer_output_dimension": 512,
            "n_filters": 64,
            "n_residual_layers": 1,
            "ratios": [6, 5, 4],
            "kernel_size": 7,
            "last_kernel_size": 3,
            "residual_kernel_size": 3,
            "dilation_base": 2,
            "compress": 2,
            "transformer_d_model": 512,
            "transformer_num_heads": 8,
            "transformer_num_layers": 2,
            "transformer_layer_scale": 0.01,
            // 250 chez Kyutai, position en cours comprise ; ptts ne la compte pas.
            "transformer_context": 249,
            "transformer_max_period": 10000.0,
            "transformer_dim_feedforward": 2048,
            "inner_dim": 32,
        },
        "lsd_decode_steps": 1,
        "eos_threshold": -4.0,
        // Sans identifiant : ptts prend les réglages des modèles Pocket TTS.
        "model_id": null,
        "prefix_sinks": { "speaker_wavs": {} },
        "cfg_null_audio_empty": true,
    }))
}

/// Noms des poids de Kyutai → ceux de ptts.
fn weight_name(name: &str) -> Option<String> {
    let name = ptts::loader::remap_key(name)?;
    Some(if name == "flow_lm.bos_before_voice" {
        "flow_lm.condition_provider.conditioners.speaker_wavs.sink".into()
    } else {
        name
    })
}

/// État du modèle après avoir « entendu » la voix, tel que Kyutai le publie.
fn voice_state(path: &Path) -> Result<VoiceState, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let file = safetensors::SafeTensors::deserialize(&bytes).map_err(|e| e.to_string())?;
    let mut layer_states = Vec::with_capacity(LAYERS);
    for i in 0..LAYERS {
        let tensor = |name: &str| {
            file.tensor(&format!("transformer.layers.{i}.self_attn/{name}"))
                .map_err(|e| e.to_string())
        };
        let cache = tensor("cache")?;
        let [2, 1, len, HEADS, HEAD_DIM] = *cache.shape() else {
            return Err(format!("voix inattendue : forme {:?}", cache.shape()));
        };
        let offset = tensor("offset")?;
        let used = <[u8; 8]>::try_from(offset.data())
            .ok()
            .map(i64::from_le_bytes);
        if cache.dtype() != safetensors::Dtype::F32 || used != Some(len as i64) {
            return Err(tr!(
                "voix inattendue : format de l'état",
                "unexpected voice: state format",
                "语音格式异常：状态格式不符",
            )
            .into());
        }
        let (floats, _) = cache.data().as_chunks::<4>();
        let values: Vec<f32> = floats.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let (keys, values) = values.split_at(values.len() / 2);
        let half = |v: &[f32]| {
            Tensor::from_vec(v.to_vec(), (1, len, HEADS, HEAD_DIM), &CPU).map_err(|e| e.to_string())
        };
        layer_states.push(LayerAttentionState::FlowLm(StreamingMHAState {
            k_cache: half(keys)?,
            v_cache: half(values)?,
            current_end: len,
            ring: None,
        }));
    }
    Ok(StreamingTransformerState { layer_states })
}

fn filled(state: &VoiceState) -> usize {
    match state.layer_states.first() {
        Some(LayerAttentionState::FlowLm(layer)) => layer.current_end,
        _ => 0,
    }
}

/// Voix chargée (environ 850 Mo de mémoire pendant la lecture).
pub struct PocketVoice {
    model: TTSModel<Unquantized<f32, CpuDevice>>,
    tokenizer: Tok,
    voice: VoiceState,
    rng: NormalRng,
    language: Language,
}

impl PocketVoice {
    /// Charge la voix de la lecture à voix haute : français, Estelle.
    pub fn load(dir: &Path) -> Result<Self, String> {
        Self::load_voice(dir, Language::French, DEFAULT_VOICE)
    }

    /// Charge le modèle de `language` et la voix `voice` rangés dans `dir`
    /// (≈ 0,2 s).
    pub fn load_voice(dir: &Path, language: Language, voice: &str) -> Result<Self, String> {
        // Fils propres à ce moteur, créés une fois (ensuite sans effet) :
        // `xn::set_num_threads` changerait aussi ceux d'Hibiki.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let pool = PoolConfig {
            workers: THREADS.min(cores) - 1,
            spin_budget: None,
        };
        xn::threadpool::start_pool_with(pool, |worker| {
            std::thread::spawn(worker);
        });
        let open = || Tok::open(&dir.join(TOKENIZER)).map_err(|e| e.to_string());
        let config = config().map_err(|e| e.to_string())?;
        let weights = xn::nn::VB::load_with_key_map(&[dir.join(WEIGHTS)], CPU, weight_name)
            .map_err(|e| e.to_string())?;
        let model = TTSModel::load(&weights.root(), Box::new(open()?), &config, &HashMap::new())
            .map_err(|e| e.to_string())?;
        Ok(Self {
            model,
            tokenizer: open()?,
            voice: voice_state(
                &dir.join(voice_file(voice).ok_or_else(|| format!("voix inconnue : {voice}"))?),
            )?,
            rng: NormalRng::new(TEMPERATURE, SEED).map_err(|e| e.to_string())?,
            language,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    /// Lit `text` ; `on_audio` reçoit le son au fur et à mesure (premier bloc
    /// en ≈ 0,1 s) et renvoie `false` pour arrêter.
    pub fn speak(
        &mut self,
        text: &str,
        mut on_audio: impl FnMut(&[f32]) -> bool + Send,
    ) -> Result<(), String> {
        let count = |t: &str| self.tokenizer.encode(t).map_or(usize::MAX, |v| v.len());
        for piece in text::pieces(text, self.language, MAX_TOKENS, count) {
            if !self.speak_piece(&piece, &mut on_audio)? {
                break;
            }
        }
        Ok(())
    }

    /// Lit un morceau d'au plus [`MAX_TOKENS`] ; `false` si arrêté.
    fn speak_piece(
        &mut self,
        piece: &str,
        on_audio: &mut (impl FnMut(&[f32]) -> bool + Send),
    ) -> Result<bool, String> {
        let error = |e: xn::Error| format!("voix Pocket : {e}");
        let tokens = self.tokenizer.encode(piece).map_err(error)?;
        let max_frames = ((tokens.len() as f64 / 3.0 + 2.0) * FRAME_RATE).ceil() as usize;
        // Un peu plus long après un texte court, sinon la fin est coupée.
        let tail = if piece.split_whitespace().count() <= 4 {
            5
        } else {
            3
        };
        let state = self
            .voice
            .with_seq_budget(filled(&self.voice) + tokens.len() + max_frames)
            .map_err(error)?;
        let mut state = TTSState {
            flow_lm_state: FlowLMState::new(state, None),
        };
        let (model, rng) = (&self.model, &mut self.rng);
        model.prompt_text(&mut state, &tokens).map_err(error)?;

        let stopped = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel::<Latent>();
        std::thread::scope(|scope| {
            let decoder = scope.spawn(|| decode(model, rx, on_audio, &stopped));
            let generated = (|| {
                let mut previous: Option<Latent> = None;
                let mut end = None;
                for frame in 0..max_frames {
                    if stopped.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let input = match &previous {
                        None => StepInput::Bos { batch: 1 },
                        Some(latent) => StepInput::Latent(latent),
                    };
                    let (latent, is_end) = model.generate_step(&mut state, input, rng)?;
                    if is_end && end.is_none() && frame >= MIN_FRAMES_BEFORE_END {
                        end = Some(frame);
                    }
                    // Canal fermé : le décodeur s'est arrêté, il dit pourquoi.
                    if end.is_some_and(|end| frame >= end + tail)
                        || tx.send(latent.clone()).is_err()
                    {
                        return Ok(());
                    }
                    previous = Some(latent);
                }
                tracing::warn!(piece, "voix Pocket : fin non détectée, morceau coupé");
                Ok(())
            })();
            drop(tx);
            let decoded = decoder.join().unwrap_or_else(|_| {
                Err(xn::Error::msg(tr!(
                    "le décodeur a planté",
                    "the decoder crashed",
                    "解码器崩溃",
                )))
            });
            generated.and(decoded).map_err(error)
        })?;
        Ok(!stopped.into_inner())
    }
}

/// Décode les trames dès qu'elles arrivent, toutes celles en attente à la fois.
fn decode(
    model: &TTSModel<Unquantized<f32, CpuDevice>>,
    frames: mpsc::Receiver<Latent>,
    on_audio: &mut impl FnMut(&[f32]) -> bool,
    stopped: &AtomicBool,
) -> xn::Result<()> {
    let mut state = model.init_mimi_state(1)?;
    let mut first = true;
    while let Ok(frame) = frames.recv() {
        let mut batch = vec![frame];
        batch.extend(frames.try_iter());
        let batch: Vec<&Latent> = batch.iter().collect();
        let mut samples = model
            .decode_latent(&Tensor::cat(&batch, 1)?, &mut state)?
            .to_vec()?;
        if std::mem::take(&mut first) {
            for (i, sample) in samples.iter_mut().take(FADE_IN).enumerate() {
                *sample *= i as f32 / (FADE_IN - 1) as f32;
            }
        }
        if !on_audio(&samples) {
            stopped.store(true, Ordering::Relaxed);
            break;
        }
    }
    Ok(())
}
