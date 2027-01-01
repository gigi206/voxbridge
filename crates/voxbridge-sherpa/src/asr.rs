//! Reconnaissance vocale locale (CPU) : Nemotron 3.5 en flux, détecteur de
//! parole Silero et empreinte de voix TitaNet par sherpa-onnx ; Cohere
//! Transcribe 2.0 hors ligne par transcribe.cpp (ggml). Fichiers épinglés :
//! release `asr-models` de sherpa-onnx (taille et SHA-256 du champ `digest` de
//! l'API GitHub, relevés le 2026-10-16 ; tailles extraites mesurées) et dépôt
//! Hugging Face de transcribe.cpp. Choix et mesures : spike S-h §10-13 ;
//! TitaNet : spike S-j.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::thread::JoinHandle;

use sherpa_onnx::{
    LinearResampler, OnlineRecognizer, OnlineRecognizerConfig, OnlineStream,
    OnlineTransducerModelConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector, Wave,
};
use transcribe_cpp::{
    Backend, Model, ModelOptions, RunOptions, Session, SessionOptions, TimestampKind,
    TranscriptStyle,
};
use voxbridge_core::i18n::tr;
use voxbridge_core::stt::STT_RATE;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::text::unspaced;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile, Place, Previous};

use crate::gate::{self, Gated};

const RELEASE: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/";

pub const NEMOTRON: PinnedArchive = PinnedArchive {
    file: (
        "sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-560ms-int8-2026-06-11.tar.bz2",
        475_271_763,
        "c6bf5e0df765f9d5b43bc9e0536d4b4b3e7d40bdf5ecf13e45f134c51c05ae3a",
    ),
    root: "sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-560ms-int8-2026-06-11",
    check: &[
        ("encoder.int8.onnx", 657_601_403, ""),
        ("decoder.int8.onnx", 14_978_075, ""),
        ("joiner.int8.onnx", 9_504_438, ""),
        // Vérifié au chargement : abîmé, sherpa-onnx quitte le programme.
        (
            "tokens.txt",
            131_440,
            "729cc103155bafa785f9cd45746cd41cabe97eab7182fc04d594129587958f8a",
        ),
    ],
    installed: 684_574_872,
};

/// Cohere Transcribe 2.0 (2B, Q4_K_M), converti par l'auteur de transcribe.cpp ;
/// SHA-256 vérifiée au téléchargement le 2026-12-17.
pub const COHERE: PinnedFile = (
    "cohere-transcribe-2.0-Q4_K_M.gguf",
    1_404_711_296,
    "27ce7f9d9a69bf00353e8d69a17a4a79f070fad993a3e836ab76514589da8890",
);
const COHERE_REPO: &str = "https://huggingface.co/handy-computer/cohere-transcribe-2.0-gguf/resolve/c5ee570b152bafdede71a08da15a10526d889209/";
const COHERE_DIR: &str = "cohere-transcribe-2.0-Q4_K_M";

/// Cohere Transcribe 2.0 Nano (456 M, Q8_0) : sous-titres en direct. Moins
/// juste, et invente du texte sur un son entièrement nul : à n'utiliser que
/// sur de la parole détectée.
pub const COHERE_NANO: PinnedFile = (
    "cohere-transcribe-2.0-nano-Q8_0.gguf",
    527_797_280,
    "2afb16bce03e75f2c25aefc3dbc0eaba8734a98a6ddb3bba50147d6b6fcbcd89",
);
const COHERE_NANO_REPO: &str = "https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/e964315c3683c5c767418452ccce0819f455ac11/";
const COHERE_NANO_DIR: &str = "cohere-transcribe-2.0-nano-Q8_0";

/// Détecteur de parole (un seul fichier ONNX), version 6.3 du dépôt de ses
/// auteurs : sherpa-onnx ne publie que la 4, qui prend des souffles pour de la
/// parole et rate des pauses dans le bruit (essai du 2026-12-25).
pub const SILERO: PinnedFile = (
    "silero_vad.onnx",
    2_204_103,
    "f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31",
);
const SILERO_REPO: &str = "https://raw.githubusercontent.com/snakers4/silero-vad/63d4a2a7bfce8cd9bb39ed8fa0afcb5236d73e01/src/silero_vad/data/";
const SILERO_DIR: &str = "silero-vad-6.3";
/// La 4 se charge et découpe la parole avec le même moteur et les mêmes
/// réglages (essai du 2026-12-27) : elle sert jusqu'à la mise à jour.
const SILERO_4: PinnedFile = (
    SILERO.0,
    643_854,
    "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
);
const SILERO_PREVIOUS: &[Previous] = &[Previous::serving(
    "silero-vad",
    &[SILERO_4],
    "Silero 4",
    "Silero 6.3",
)];

/// Empreinte de voix (plusieurs interlocuteurs) : NeMo TitaNet small, release
/// `speaker-recongition-models` (sic) de sherpa-onnx ; SHA-256 de son
/// `checksum.txt`, vérifiée au téléchargement le 2026-10-19 (spike S-j).
pub const TITANET: PinnedFile = (
    "nemo_en_titanet_small.onnx",
    40_257_283,
    "ad4a1802485d8b34c722d2a9d04249662f2ece5d28a7a039063ca22f515a789e",
);
const SPEAKERS_RELEASE: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/";
const TITANET_DIR: &str = "titanet-small";

/// Qui parle quand (Nemotron 3 Diarization, 100 M, Q8_0, 8 voix au plus) :
/// distinction « précise » des interlocuteurs. SHA-256 vérifiée au
/// téléchargement le 2026-12-17.
pub const DIARIZER: PinnedFile = (
    "Nemotron-3-Diarization-Q8_0.gguf",
    108_664_384,
    "8bb6dbb3de10c94f2b413e83e0219f6a7c4a86e3a9be3074e2b46e17b9770028",
);
const DIARIZER_REPO: &str = "https://huggingface.co/handy-computer/Nemotron-3-Diarization-gguf/resolve/dfb4385f5adcd8a108821404b787dbf3835b4590/";
const DIARIZER_DIR: &str = "nemotron-3-diarization-Q8_0";

/// Modèle local de reconnaissance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AsrModel {
    Nemotron,
    Cohere,
    CohereNano,
    Silero,
    /// Empreinte de voix TitaNet (distinguer plusieurs interlocuteurs).
    Speakers,
    /// Nemotron 3 Diarization (les distinguer même quand ils se coupent).
    Diarizer,
}

/// [`AsrModel::ALL`], et la preuve qu'il n'y manque rien : un modèle absent de
/// la liste rend le `match` incomplet.
macro_rules! all_asr_models {
    ($($model:ident),+) => {
        impl AsrModel {
            pub const ALL: [Self; [$(stringify!($model)),+].len()] = [$(Self::$model),+];
        }
        const _: fn(AsrModel) = |model| match model {
            $(AsrModel::$model => {})+
        };
    };
}

all_asr_models!(Nemotron, Cohere, CohereNano, Silero, Speakers, Diarizer);

impl AsrModel {
    fn folder(self) -> &'static str {
        match self {
            AsrModel::Nemotron => NEMOTRON.root,
            AsrModel::Cohere => COHERE_DIR,
            AsrModel::CohereNano => COHERE_NANO_DIR,
            AsrModel::Silero => SILERO_DIR,
            AsrModel::Speakers => TITANET_DIR,
            AsrModel::Diarizer => DIARIZER_DIR,
        }
    }

    /// Version que ses auteurs lui donnent, lue dans le nom de son dossier ;
    /// aucune pour TitaNet, qui n'en a pas, ni pour le suivi des voix, dont le
    /// nom la dit déjà (Nemotron 3 Diarization).
    pub fn version(self) -> Option<&'static str> {
        let before = match self {
            AsrModel::Nemotron => "nemotron-",
            AsrModel::Cohere | AsrModel::CohereNano => "cohere-transcribe-",
            AsrModel::Silero => "silero-vad-",
            AsrModel::Speakers | AsrModel::Diarizer => return None,
        };
        let (_, version) = self.folder().split_once(before)?;
        version.split('-').next()
    }

    /// Ses dossiers sous `root` (par défaut
    /// `~/.cache/voxbridge/models/sherpa`).
    pub fn place_in(self, root: &Path) -> Place {
        let previous = match self {
            AsrModel::Silero => SILERO_PREVIOUS,
            _ => &[],
        };
        Place::among_others(root.join(self.folder()), self.files(), previous)
    }

    pub fn place(self) -> Option<Place> {
        Some(self.place_in(&default_root()?))
    }

    fn files(self) -> &'static [PinnedFile] {
        match self {
            AsrModel::Nemotron => NEMOTRON.check,
            AsrModel::Cohere => std::slice::from_ref(&COHERE),
            AsrModel::CohereNano => std::slice::from_ref(&COHERE_NANO),
            AsrModel::Silero => std::slice::from_ref(&SILERO),
            AsrModel::Speakers => std::slice::from_ref(&TITANET),
            AsrModel::Diarizer => std::slice::from_ref(&DIARIZER),
        }
    }

    /// Octets à télécharger, puis occupés une fois installé.
    pub fn sizes(self) -> (u64, u64) {
        match self {
            AsrModel::Nemotron => (NEMOTRON.file.1, NEMOTRON.installed),
            AsrModel::Cohere => (COHERE.1, COHERE.1),
            AsrModel::CohereNano => (COHERE_NANO.1, COHERE_NANO.1),
            AsrModel::Silero => (SILERO.1, SILERO.1),
            AsrModel::Speakers => (TITANET.1, TITANET.1),
            AsrModel::Diarizer => (DIARIZER.1, DIARIZER.1),
        }
    }

    /// Dossier installé, s'il est complet : une version précédente qui sert
    /// encore, faute de la nouvelle.
    pub fn local_dir(self) -> Option<PathBuf> {
        self.place()?.installed()
    }

    /// Télécharge (SHA-256 vérifié, place libre contrôlée) et installe.
    pub fn download(
        self,
        on_progress: impl FnMut(&DownloadProgress),
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let root = default_root().ok_or(tr!("common.home_folder_not_found"))?;
        self.download_in(&root, on_progress, cancel)
    }

    fn download_in(
        self,
        root: &Path,
        on_progress: impl FnMut(&DownloadProgress),
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let place = self.place_in(root);
        let dir = place.dir();
        let source = match self {
            AsrModel::Nemotron => {
                let url = format!("{RELEASE}{}", NEMOTRON.file.0);
                voxbridge_fetch::install_archive(
                    dir,
                    &NEMOTRON,
                    &url,
                    on_progress,
                    cancel,
                    FetchLimits::DEFAULT,
                )?;
                return Ok(installed(&place));
            }
            AsrModel::Cohere => COHERE_REPO,
            AsrModel::CohereNano => COHERE_NANO_REPO,
            AsrModel::Silero => SILERO_REPO,
            AsrModel::Speakers => SPEAKERS_RELEASE,
            AsrModel::Diarizer => DIARIZER_REPO,
        };
        voxbridge_fetch::install(
            dir,
            self.files(),
            |name| format!("{source}{name}"),
            Vec::new,
            on_progress,
            cancel,
            FetchLimits::DEFAULT,
        )?;
        Ok(installed(&place))
    }
}

/// La version attendue est là : les précédentes partent.
fn installed(place: &Place) -> PathBuf {
    place.drop_old();
    place.dir().to_owned()
}

fn default_root() -> Option<PathBuf> {
    voxbridge_paths::models_dir("sherpa")
}

/// Lit un WAV et le rend mono 16 kHz (f32).
pub fn read_wav_16k(path: &Path) -> Result<Vec<f32>, String> {
    let wave = Wave::read(&path.to_string_lossy())
        .ok_or_else(|| format!("{} : WAV illisible", path.display()))?;
    let rate = wave.sample_rate();
    if rate == STT_RATE as i32 {
        return Ok(wave.samples().to_vec());
    }
    let resampler = LinearResampler::create(rate, STT_RATE as i32)
        .ok_or(tr!("sherpa_asr.resampler_unavailable"))?;
    Ok(resampler.resample(wave.samples(), true))
}

fn path_str(dir: &Path, name: &str) -> Option<String> {
    Some(dir.join(name).to_string_lossy().into_owned())
}

/// Nemotron 3.5 en flux (560 ms) : partiels qui ne font que s'allonger.
pub struct Nemotron {
    recognizer: Gated<OnlineRecognizer>,
}

/// Fils de calcul de Nemotron. Mesuré sur deux voix : 4 coûtent presque deux
/// fois plus de processeur que 2, pour 30 ms de moins par bloc ; sur 4 cœurs,
/// ils se gênent (jusqu'à 840 ms pour un bloc de 560, contre 210). Le direct
/// l'emporte : sur 16 cœurs, un fichier prend un quart de temps en plus, sur 4
/// il en prend deux cinquièmes de moins.
fn nemotron_threads() -> i32 {
    half_the_cores().min(2)
}

/// Modèle que se partagent ceux qui s'en servent en même temps, et d'où il
/// vient ; rendu à la mémoire quand plus personne ne s'en sert.
type InUse<T> = Mutex<Option<(PathBuf, Weak<T>)>>;

/// Le modèle de `from` déjà en service s'il `serves` encore, sinon celui de
/// `create`.
fn shared<T>(
    in_use: &InUse<T>,
    from: &Path,
    serves: impl FnOnce(&T) -> bool,
    create: impl FnOnce() -> Result<Arc<T>, String>,
) -> Result<Arc<T>, String> {
    // Tenu pendant la création : qui arrive entre-temps attend le même.
    let mut in_use = in_use.locked();
    if let Some((of, model)) = &*in_use
        && of == from
        && let Some(model) = model.upgrade()
        && serves(&model)
    {
        return Ok(model);
    }
    let model = create()?;
    *in_use = Some((from.to_owned(), Arc::downgrade(&model)));
    Ok(model)
}

static NEMOTRON_IN_USE: InUse<Nemotron> = Mutex::new(None);

impl Nemotron {
    /// Le modèle de `dir`, chargé une fois pour tous ceux qui s'en servent en
    /// même temps (deux voies de la conversation, la dictée) : chacun a son
    /// flux, et sherpa-onnx en décode plusieurs à la fois. Mesuré avec deux
    /// écoutes : même texte, même délai, 0,7 Go de moins et moitié moins de
    /// calcul.
    pub fn load(dir: &Path) -> Result<Arc<Self>, String> {
        shared(&NEMOTRON_IN_USE, dir, |_| true, || Self::create(dir))
    }

    fn create(dir: &Path) -> Result<Arc<Self>, String> {
        let mut config = OnlineRecognizerConfig::default();
        config.feat_config.feature_dim = 128;
        config.model_config.transducer = OnlineTransducerModelConfig {
            encoder: path_str(dir, "encoder.int8.onnx"),
            decoder: path_str(dir, "decoder.int8.onnx"),
            joiner: path_str(dir, "joiner.int8.onnx"),
        };
        config.model_config.tokens = path_str(dir, "tokens.txt");
        config.model_config.num_threads = nemotron_threads();
        // Les fins d'énoncé viennent du détecteur de parole ou du relâchement :
        // celles de Nemotron coupent au milieu des phrases (spike S-h §13).
        config.enable_endpoint = false;
        config.blank_penalty = BLANK_PENALTY;
        let _busy = gate::enter();
        voxbridge_fetch::is_intact(dir, NEMOTRON.check)
            .then(|| OnlineRecognizer::create(&config))
            .flatten()
            .map(|recognizer| {
                Arc::new(Self {
                    recognizer: Gated::new(recognizer),
                })
            })
            .ok_or_else(|| {
                let dir = dir.display();
                tr!("sherpa_asr.nemotron_unreadable")
            })
    }
}

/// Ce qui retient Nemotron de se taire. À 0, sa valeur d'origine, il n'écrit
/// presque aucun mot dit seul et oublie des bouts de phrase. Une heure de parole
/// comparée au texte de Cohere (7 657 mots) : 342 oubliés à 0, 141 à 1,5, pour
/// 1 030 et 948 erreurs en tout ; à 2, il se trompe davantage. Une lecture y perd
/// quelques accords. Des bruits, des pauses et des musiques ne lui font rien
/// écrire.
const BLANK_PENALTY: f32 = 1.5;

/// Énoncé en cours de Nemotron.
pub struct NemotronStream {
    /// Avant le modèle : un flux se détruit avant ce qui l'a créé.
    stream: Gated<OnlineStream>,
    model: Arc<Nemotron>,
    text: String,
}

/// Silence ajouté à la fin d'un énoncé (1,25 s) : un mot ne sort que jusqu'à
/// deux blocs de 0,56 s après avoir été dit. Sur 90 sons coupés net, 0,5 s
/// perdait le dernier mot une fois sur deux ; 1,25 s rend le même texte que 2 s.
const TAIL: usize = STT_RATE as usize * 5 / 4;

impl NemotronStream {
    /// `lang` : « fr », ou « auto » pour la détection.
    pub fn new(model: Arc<Nemotron>, lang: &str) -> Self {
        let _busy = gate::enter();
        let stream = model.recognizer.create_stream();
        stream.set_option("language", lang);
        // Sans quoi sherpa-onnx ôte le signe qui ouvre le texte, même une
        // apostrophe ou un guillemet (`RemoveLeadingPunct`).
        stream.set_option("keep_leading_punct", "1");
        Self {
            stream: Gated::new(stream),
            model,
            text: String::new(),
        }
    }

    /// Ajoute de l'audio (16 kHz) ; renvoie le texte s'il a changé.
    pub fn accept(&mut self, samples: &[f32]) -> Option<&str> {
        let _busy = gate::enter();
        self.feed(samples)
    }

    fn feed(&mut self, samples: &[f32]) -> Option<&str> {
        let r = &self.model.recognizer;
        self.stream.accept_waveform(STT_RATE as i32, samples);
        while r.is_ready(&self.stream) {
            r.decode(&self.stream);
        }
        let text = r
            .get_result(&self.stream)
            .map(|r| r.text.trim().to_owned())?;
        (text != self.text).then(|| {
            self.text = text;
            self.text.as_str()
        })
    }

    /// Texte reçu jusqu'ici.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Début de chaque mot du texte reçu : octet, et secondes depuis le début
    /// de l'énoncé (≈ 0,1 s après le mot prononcé). Vide si inconnus.
    pub fn words(&self) -> Vec<(usize, f32)> {
        let _busy = gate::enter();
        self.model
            .recognizer
            .get_result(&self.stream)
            .map_or_else(Vec::new, |r| {
                word_starts(
                    &self.text,
                    &r.tokens,
                    r.timestamps.as_deref().unwrap_or(&[]),
                )
            })
    }

    /// Fin de l'énoncé : du silence ([`TAIL`]) fait sortir les derniers mots
    /// (≈ 0,2 s de calcul).
    pub fn finish(mut self) -> String {
        self.end();
        self.text
    }

    /// Comme [`Self::finish`], avec le début des mots.
    pub fn finish_words(mut self) -> (String, Vec<(usize, f32)>) {
        self.end();
        let words = self.words();
        (self.text, words)
    }

    fn end(&mut self) {
        let _busy = gate::enter();
        self.feed(&[0.0; TAIL]);
        let r = &self.model.recognizer;
        self.stream.input_finished();
        while r.is_ready(&self.stream) {
            r.decode(&self.stream);
        }
        if let Some(r) = r.get_result(&self.stream) {
            self.text = r.text.trim().to_owned();
        }
    }
}

/// Début des mots de `text` (octet, instant) d'après les morceaux du modèle :
/// un mot commence à un morceau précédé d'une espace, ou, dans une écriture
/// qui n'en met pas, à chaque morceau qui commence par un caractère de mot, et
/// après elle (« はい。3時 »).
/// Vide si les morceaux ne redonnent pas exactement le texte.
fn word_starts(text: &str, tokens: &[String], times: &[f32]) -> Vec<(usize, f32)> {
    let joined = tokens.concat();
    if joined.trim() != text || tokens.len() != times.len() {
        return Vec::new();
    }
    let lead = joined.len() - joined.trim_start().len();
    let mut out: Vec<(usize, f32)> = Vec::new();
    let mut at = 0;
    for (token, time) in tokens.iter().zip(times) {
        let first = out.is_empty() && !token.trim().is_empty();
        let after = joined[..at].ends_with(unspaced);
        let new_word = token.starts_with(char::is_whitespace)
            || token.starts_with(|c: char| c.is_alphanumeric() && (after || unspaced(c)));
        if (first || new_word) && at.max(lead) - lead < text.len() {
            let byte = if first { 0 } else { at.max(lead) - lead };
            match out.last_mut() {
                Some(last) if last.0 == byte => last.1 = *time,
                _ => out.push((byte, *time)),
            }
        }
        at += token.len();
    }
    out
}

/// Cohere Transcribe 2.0 (2B ou Nano) : un énoncé entier à la fois.
pub struct Cohere {
    session: Gated<Session>,
}

impl Cohere {
    /// `file` : modèle GGUF.
    pub fn load(file: &Path, threads: i32) -> Result<Self, String> {
        cpu_supported()?;
        let _busy = gate::enter();
        // Sinon transcribe.cpp écrit son journal sur stderr ; ses erreurs sont
        // rendues par les appels.
        transcribe_cpp::disable_logging();
        // Processeur, même dans la version CUDA : la carte sert à Hibiki.
        let options = ModelOptions {
            backend: Backend::Cpu,
            ..Default::default()
        };
        Model::load_with(file, &options)
            .and_then(|model| {
                model.session_with(&SessionOptions {
                    n_threads: threads,
                    ..Default::default()
                })
            })
            .map(|session| Self {
                session: Gated::new(session),
            })
            .map_err(|e| {
                let file = file.display();
                tr!("sherpa_asr.cohere_unreadable")
            })
    }

    /// `lang` : code de langue (« fr ») ; Cohere n'a pas de détection.
    pub fn transcribe(&mut self, samples: &[f32], lang: &str) -> Result<String, String> {
        let mut audio = vec![0.0; COHERE_PAD];
        audio.extend_from_slice(samples);
        audio.resize(audio.len() + COHERE_PAD, 0.0);
        let options = RunOptions {
            language: Some(lang.to_owned()),
            transcript_style: TranscriptStyle::Clean,
            timestamps: TimestampKind::None,
            ..Default::default()
        };
        let _busy = gate::enter();
        match self.session.run(&audio, &options) {
            Ok(transcript) => Ok(transcript.text.trim().to_owned()),
            // Arrêté à sa longueur maximale : le début vaut mieux que rien. C'est
            // là que finit un modèle pris dans une répétition, que rien
            // n'arrête avant.
            Err(e) => e
                .partial()
                .map(|t| without_loop(t.text.trim()).to_owned())
                .ok_or_else(|| e.to_string()),
        }
    }
}

/// `text`, sans les reprises du bloc de mots qui se répète à sa fin : trois
/// fois au moins, la dernière peut-être inachevée, même au milieu d'un mot. Une
/// langue écrite sans espaces n'y gagne rien.
fn without_loop(text: &str) -> &str {
    let words: Vec<&str> = text.split_whitespace().collect();
    for block in 1..=words.len() / 3 {
        let cut = |at: usize| at + 1 == words.len() && words[at - block].starts_with(words[at]);
        let same = |&at: &usize| words[at] == words[at - block] || cut(at);
        let repeated = (block..words.len()).rev().take_while(same).count();
        if repeated >= 2 * block {
            let last = words[words.len() - repeated - 1];
            let end = last.as_ptr().addr() - text.as_ptr().addr() + last.len();
            return &text[..end];
        }
    }
    text
}

/// ggml est compilé pour AVX2, FMA, F16C et BMI2 (`.cargo/config.toml`) : sans
/// eux, le programme s'arrêterait net sur une instruction inconnue.
pub(crate) fn cpu_supported() -> Result<(), String> {
    #[cfg(target_arch = "x86_64")]
    if !(is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("f16c")
        && is_x86_feature_detected!("bmi2"))
    {
        return Err(tr!("sherpa_asr.this_model_needs_a_processor_with").into());
    }
    Ok(())
}

/// Silence ajouté de chaque côté de l'audio donné à Cohere : 0,1 s. Mesuré sur
/// 8 extraits de 20 s : sans lui, un premier mot perdu ; avec 0,3 s, un mot
/// déformé et moins de ponctuation en dictée, un mot ajouté en sous-titres.
const COHERE_PAD: usize = STT_RATE as usize / 10;

/// Plus de fils de calcul que de cœurs libres s'attendent les uns les autres :
/// plusieurs fois plus lent.
fn half_the_cores() -> i32 {
    std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(1) as i32)
}

/// Fils de Cohere (8 sur 16 cœurs ; avec 4, le texte définitif des sous-titres
/// arrive 0,3 s plus tard, et 16 est bien plus lent).
pub fn cohere_threads() -> i32 {
    half_the_cores()
}

/// Fils du Nano, qui tourne en même temps que le 2B et le Nano de l'autre voix.
/// Mesuré sur une conversation : avec 4, dès que l'ordinateur est occupé, le
/// premier texte d'une phrase arrive en 0,8 à 1,1 s au lieu de 0,5, et le
/// définitif une demi-seconde à une seconde plus tard ; libre, 2 font aussi bien, le texte en
/// direct seulement un peu moins souvent rafraîchi.
pub fn nano_threads() -> i32 {
    half_the_cores().min(2)
}

struct Job {
    samples: Vec<f32>,
    lang: String,
    reply: mpsc::Sender<Result<String, String>>,
    /// Qui l'a soumis est parti : personne ne lira ce texte.
    abandoned: Arc<AtomicBool>,
}

/// Texte à venir d'un son envoyé à Cohere.
pub type Reply = mpsc::Receiver<Result<String, String>>;

/// Cohere dans son propre fil, qui transcrit un énoncé après l'autre. Le
/// dernier exemplaire lâché, ses énoncés en attente sont abandonnés ; le
/// modèle est libéré avec le dernier qui s'en sert.
#[derive(Clone)]
pub struct CohereWorker(Arc<Handle>);

struct Handle {
    thread: Arc<CohereThread>,
    abandoned: Arc<AtomicBool>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

/// Un modèle et son fil, qui finit quand ce lien est lâché.
struct CohereThread {
    jobs: mpsc::Sender<Job>,
    /// Pourquoi le modèle n'a pas pu être chargé, dès que c'est su.
    failure: Arc<OnceLock<String>>,
    running: JoinHandle<()>,
}

impl CohereThread {
    /// Ni illisible, ni arrêté par un plantage.
    fn serves(&self) -> bool {
        self.failure.get().is_none() && !self.running.is_finished()
    }
}

static SUBTITLES_COHERE: InUse<CohereThread> = Mutex::new(None);

impl CohereWorker {
    /// Le Cohere 2B de toutes les écoutes (les deux voix de la Conversation,
    /// l'appli traduite à voix haute), chargé par la première. Avec un modèle
    /// chacune, deux phrases finies en même temps se disputaient les cœurs :
    /// mesuré sur un ordinateur occupé, la dernière prête en 7,5 s au lieu de
    /// 3,5, et dans une conversation des textes en retard d'une minute, pour
    /// 1,4 Go de plus. Le prix : une phrase courte finie avec une de 20 s
    /// l'attend (3,1 s au lieu de 2,2 sur un ordinateur libre). La dictée et
    /// l'analyse d'un fichier gardent le leur.
    pub fn for_subtitles(file: PathBuf) -> Result<Self, String> {
        let spawn = || CohereThread::spawn(file.clone(), cohere_threads());
        shared(&SUBTITLES_COHERE, &file, CohereThread::serves, spawn).map(Self::of)
    }

    fn of(thread: Arc<CohereThread>) -> Self {
        Self(Arc::new(Handle {
            thread,
            abandoned: Arc::default(),
        }))
    }

    /// Charge le modèle dans son fil (1,6 Go de mémoire au travail ; le
    /// fichier est lu au premier énoncé, ≈ 1 s de plus à froid) ; les travaux
    /// soumis entre-temps attendent. Un processeur qui ne convient pas est dit
    /// ici, un modèle illisible par [`Self::failure`].
    pub fn spawn(file: PathBuf, threads: i32) -> Result<Self, String> {
        CohereThread::spawn(file, threads).map(Self::of)
    }

    /// Soumet un énoncé ; le texte arrive sur le récepteur rendu.
    pub fn submit(&self, samples: Vec<f32>, lang: &str) -> Reply {
        let (reply, rx) = mpsc::channel();
        // Fil arrêté : la réponse, lâchée ici, se ferme aussitôt.
        let _ = self.0.thread.jobs.send(Job {
            samples,
            lang: lang.to_owned(),
            reply,
            abandoned: self.0.abandoned.clone(),
        });
        rx
    }

    /// Pourquoi le modèle n'a pas pu être chargé ; rien tant que le
    /// chargement n'a pas échoué.
    pub fn failure(&self) -> Option<&str> {
        self.0.thread.failure.get().map(String::as_str)
    }
}

impl CohereThread {
    fn spawn(file: PathBuf, threads: i32) -> Result<Arc<Self>, String> {
        cpu_supported()?;
        let (jobs, queue) = mpsc::channel::<Job>();
        let failure = Arc::<OnceLock<String>>::default();
        let report = failure.clone();
        let running = std::thread::Builder::new()
            .name("cohere".into())
            .spawn(move || {
                let mut model = Cohere::load(&file, threads);
                if let Err(e) = &model {
                    let _ = report.set(e.clone());
                }
                // La file fermée avec le fil (même par une panique) ferme les
                // réponses attendues : personne n'attend sans fin.
                for job in queue {
                    if job.abandoned.load(Ordering::Relaxed) {
                        continue;
                    }
                    let result = match &mut model {
                        Ok(model) => model.transcribe(&job.samples, &job.lang),
                        Err(e) => Err(e.clone()),
                    };
                    let _ = job.reply.send(result);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            jobs,
            failure,
            running,
        }))
    }
}

/// Événement du détecteur de parole, en échantillons du flux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VadEvent {
    /// Parole détectée (au moins `min_speech` s) ; échantillon de la détection.
    Started(usize),
    /// Segment de parole terminé (pause d'au moins `min_silence` s, ou
    /// durée maximale atteinte).
    Segment(Range<usize>),
}

/// Détecteur de parole Silero (fenêtres de 512 échantillons).
pub struct Vad {
    model: PathBuf,
    vad: Gated<VoiceActivityDetector>,
    pending: Vec<f32>,
    /// Échantillons donnés au détecteur.
    fed: usize,
    speaking: bool,
}

pub(crate) const VAD_WINDOW: usize = 512;

/// Durée à partir de laquelle un son est de la parole (s) : plus court, un
/// bruit passerait pour un mot.
pub(crate) const MIN_SPEECH: f32 = 0.25;
/// De même, pour un mot seul ([`Vad::short_words`]) : trois fenêtres de suite.
/// À cinq (0,1 s), Silero 6.3 perd des « stop » dits à voix basse.
const MIN_WORD: f32 = 0.06;

impl Vad {
    /// `min_silence` : pause qui termine un segment (s) ; `max_speech` :
    /// durée maximale d'un segment (s).
    pub fn load(model: &Path, min_silence: f32, max_speech: f32) -> Result<Self, String> {
        Self::create(model, MIN_SPEECH, min_silence, max_speech)
    }

    pub(crate) fn create(
        model: &Path,
        min_speech: f32,
        min_silence: f32,
        max_speech: f32,
    ) -> Result<Self, String> {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(model.to_string_lossy().into_owned()),
                threshold: 0.5,
                min_silence_duration: min_silence,
                min_speech_duration: min_speech,
                window_size: VAD_WINDOW as i32,
                max_speech_duration: max_speech,
            },
            sample_rate: STT_RATE as i32,
            num_threads: 1,
            ..Default::default()
        };
        let _busy = gate::enter();
        let vad = VoiceActivityDetector::create(&config, 60.0).ok_or_else(|| {
            let model = model.display();
            tr!("sherpa_asr.unreadable_speech_detector")
        })?;
        Ok(Self {
            model: model.to_owned(),
            vad: Gated::new(vad),
            pending: Vec::new(),
            fed: 0,
            speaking: false,
        })
    }

    /// Ajoute de l'audio ; `on_window(fin, événements)` est appelé après
    /// chaque fenêtre de 512 échantillons (fin : échantillon du flux), pour
    /// suivre la parole au plus près.
    pub fn accept(&mut self, samples: &[f32], mut on_window: impl FnMut(usize, &[VadEvent])) {
        self.pending.extend_from_slice(samples);
        let mut offset = 0;
        while self.pending.len() - offset >= VAD_WINDOW {
            // Le rappel hors de la garde : il peut entrer lui-même.
            let events = {
                let _busy = gate::enter();
                self.vad
                    .accept_waveform(&self.pending[offset..offset + VAD_WINDOW]);
                offset += VAD_WINDOW;
                self.fed += VAD_WINDOW;
                self.events()
            };
            on_window(self.fed, &events);
        }
        self.pending.drain(..offset);
    }

    /// Fins de segment d'abord, puis un début de parole : un segment coupé à
    /// la durée maximale est suivi tout de suite du suivant.
    fn events(&mut self) -> Vec<VadEvent> {
        let mut events = Vec::new();
        while let Some(segment) = self.vad.front() {
            self.vad.pop();
            let start = segment.start().max(0) as usize;
            events.push(VadEvent::Segment(start..start + segment.samples().len()));
            self.speaking = false;
        }
        if !self.speaking && self.vad.detected() {
            self.speaking = true;
            events.push(VadEvent::Started(self.fed));
        }
        events
    }

    /// Fin du flux : le segment en cours est terminé.
    pub fn flush(&mut self) -> Vec<VadEvent> {
        let _busy = gate::enter();
        self.vad.flush();
        self.speaking = false;
        let mut events = Vec::new();
        while let Some(segment) = self.vad.front() {
            self.vad.pop();
            let start = segment.start().max(0) as usize;
            events.push(VadEvent::Segment(start..start + segment.samples().len()));
        }
        events
    }

    pub fn speaking(&self) -> bool {
        self.speaking
    }

    /// Ce qui se dit dans `samples`, du premier mot au dernier, même très courts
    /// (« non », « ok ») et sous le seuil de ce détecteur. Une touche, un
    /// ronflement n'en sont pas ; pour Silero 4, un souffle en est souvent un,
    /// qui donne rarement du texte. Dans le doute, tout.
    pub fn short_words(&self, samples: &[f32]) -> Option<Range<usize>> {
        let longest = samples.len() as f32 / STT_RATE as f32;
        let Ok(mut vad) = Self::create(&self.model, MIN_WORD, MIN_SPEECH, longest.max(1.0)) else {
            return Some(0..samples.len());
        };
        let mut words: Option<Range<usize>> = None;
        vad.accept(samples, |_, events| {
            for event in events {
                // Un mot commencé va jusqu'au bout, tant que rien ne le finit.
                let heard = match event {
                    VadEvent::Started(at) => *at..samples.len(),
                    VadEvent::Segment(range) => range.clone(),
                };
                let first = words.as_ref().map_or(heard.start, |w| w.start);
                words = Some(first.min(heard.start)..heard.end);
            }
        });
        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transcription_stuck_in_a_loop_keeps_one_copy() {
        let cases = [
            ("Et voilà merci merci merci", "Et voilà merci"),
            (
                "On y va. Je ne sais pas. Je ne sais pas. Je ne sais pas. Je ne",
                "On y va. Je ne sais pas.",
            ),
            ("oui oui oui", "oui"),
            // Coupée au milieu d'un mot, ou avant sa ponctuation.
            ("Et voilà merci, merci, merci, merci", "Et voilà merci,"),
            (
                "Je ne sais pas. Je ne sais pas. Je ne sais pas. Je ne sa",
                "Je ne sais pas.",
            ),
            // Deux fois, ou pas à la fin : ce qui a été dit.
            ("Non, non, on verra", "Non, non, on verra"),
            ("non non non on verra", "non non non on verra"),
            ("Bonjour", "Bonjour"),
            ("", ""),
        ];
        for (said, kept) in cases {
            assert_eq!(without_loop(said), kept);
        }
    }

    /// Sans son empreinte, une liste de symboles abîmée quitterait le programme.
    #[test]
    fn the_symbols_of_nemotron_are_checked() {
        let dir = std::env::temp_dir().join(format!("voxbridge-symboles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tokens.txt"), "abîmé").unwrap();
        let tokens = NEMOTRON.check.iter().find(|f| f.0 == "tokens.txt").unwrap();
        assert!(!voxbridge_fetch::is_intact(&dir, &[*tokens]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn words_start_where_a_space_precedes_them() {
        let tokens = [" ", " On", " ", "n", "'", "a", " ja", "mais", ","].map(str::to_owned);
        let times = [0.0, 0.1, 0.2, 0.3, 0.3, 0.3, 0.5, 0.6, 0.7];
        let text = "On n'a jamais,";
        // « On » après deux espaces : le texte, rogné, commence à lui.
        let words = word_starts(text, &tokens, &times);
        let at: Vec<&str> = words.iter().map(|(b, _)| text[*b..].trim_start()).collect();
        assert_eq!(at, ["On n'a jamais,", "n'a jamais,", "jamais,"]);
        assert_eq!(words[2].1, 0.5);
        // Texte différent des morceaux : on ne coupe pas.
        assert!(word_starts("On n’a jamais,", &tokens, &times).is_empty());
        // Japonais : aucun espace, un mot par morceau, la ponctuation collée.
        let tokens = ["こん", "にちは", "。", "元", "気"].map(str::to_owned);
        let text = "こんにちは。元気";
        let words = word_starts(text, &tokens, &[0.1, 0.4, 0.9, 1.5, 1.8]);
        let at: Vec<&str> = words.iter().map(|(b, _)| &text[*b..]).collect();
        assert_eq!(at, [text, "にちは。元気", "元気", "気"]);
        // Un nombre commence un mot, pas chacun de ses chiffres.
        let tokens = ["はい", "。", "1", "2", "時"].map(str::to_owned);
        let text = "はい。12時";
        let words = word_starts(text, &tokens, &[0.1, 0.4, 0.9, 1.0, 1.2]);
        let at: Vec<&str> = words.iter().map(|(b, _)| &text[*b..]).collect();
        assert_eq!(at, [text, "12時", "時"]);
    }

    /// Une autre version prend un autre dossier (`voxbridge_fetch::Place`) :
    /// changer une empreinte ici, c'est changer le dossier à côté et déclarer
    /// l'ancien dans [`AsrModel::place_in`].
    #[test]
    fn each_version_has_its_own_folder() {
        let pinned = AsrModel::ALL.map(|m| {
            let (_, _, sha256) = match m {
                AsrModel::Nemotron => NEMOTRON.file,
                other => other.files()[0],
            };
            (m.folder(), &sha256[..8])
        });
        assert_eq!(
            pinned,
            [
                (
                    "sherpa-onnx-nemotron-3.5-asr-streaming-0.6b-560ms-int8-2026-06-11",
                    "c6bf5e0d"
                ),
                ("cohere-transcribe-2.0-Q4_K_M", "27ce7f9d"),
                ("cohere-transcribe-2.0-nano-Q8_0", "2afb16bc"),
                ("silero-vad-6.3", "f6f4407b"),
                ("titanet-small", "ad4a1802"),
                ("nemotron-3-diarization-Q8_0", "8bb6dbb3"),
            ]
        );
        assert_eq!(
            AsrModel::ALL.map(AsrModel::version),
            [
                Some("3.5"),
                Some("2.0"),
                Some("2.0"),
                Some("6.3"),
                None,
                None
            ]
        );
    }

    /// Le nouveau détecteur installé, l'ancien part ; les autres modèles du
    /// même dossier restent.
    #[test]
    fn an_installed_detector_drops_only_the_old_one() {
        let root = std::env::temp_dir().join(format!("voxbridge-silero-la-{}", std::process::id()));
        let write = |folder: &str, size| {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join(SILERO.0), vec![0; size]).unwrap();
        };
        let new = AsrModel::Silero.folder();
        let place = AsrModel::Silero.place_in(&root);
        write("silero-vad", 643_854);
        write(AsrModel::Speakers.folder(), 5);
        let (_, replaced_by) = place.old().and_then(|old| old.names).unwrap();
        let version = AsrModel::Silero.version().unwrap();
        assert_eq!(replaced_by, format!("Silero {version}"));
        write(new, SILERO.1 as usize);
        assert_eq!(installed(&place), root.join(new));
        let there = ["silero-vad", AsrModel::Speakers.folder(), new].map(|f| root.join(f).exists());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(there, [false, true, true]);
    }

    /// Mise à jour réelle, dans un dossier temporaire : l'ancien détecteur
    /// sert en attendant, et part une fois le nouveau installé.
    /// `cargo test -p voxbridge-sherpa -- --ignored replaces`
    #[test]
    #[ignore = "télécharge 2 Mo"]
    fn the_new_detector_replaces_the_old_one() {
        let root = std::env::temp_dir().join(format!("voxbridge-silero-{}", std::process::id()));
        let old = root.join("silero-vad");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(SILERO.0), vec![0; 643_854]).unwrap();
        let model = AsrModel::Silero;
        assert_eq!(model.place_in(&root).installed(), Some(old.clone()));
        let dir = model
            .download_in(&root, |_| {}, &AtomicBool::new(false))
            .unwrap();
        assert_eq!(model.place_in(&root).installed(), Some(dir.clone()));
        assert!(!old.exists());
        // De la parole n'est pas inventée dans une minute de silence.
        let mut vad = Vad::load(&dir.join(SILERO.0), 0.5, 20.0).unwrap();
        let mut heard = 0;
        vad.accept(&vec![0.0; 960_000], |_, events| heard += events.len());
        assert_eq!(heard, 0);
        assert_eq!(model.place_in(&root).remove(), Ok(SILERO.1));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Un modèle illisible est dit, ses travaux échouent sans attendre, et
    /// son fil s'arrête avec le dernier exemplaire.
    #[test]
    fn an_unreadable_cohere_is_said_and_its_thread_ends() {
        let threads = || {
            std::fs::read_dir("/proc/self/task")
                .expect("fils du processus")
                .filter_map(Result::ok)
                .filter(|t| {
                    std::fs::read_to_string(t.path().join("comm"))
                        .is_ok_and(|name| name.trim() == "cohere")
                })
                .count()
        };
        let file = std::env::temp_dir().join(format!("voxbridge-cohere-{}", std::process::id()));
        std::fs::write(&file, b"pas un modele").expect("fichier");
        let worker = CohereWorker::spawn(file.clone(), 1).expect("processeur pris en charge");
        let text = worker.submit(vec![0.0; 16_000], "fr").recv();
        assert!(
            matches!(&text, Ok(Err(why)) if why.contains("Cohere")),
            "{text:?}"
        );
        assert!(worker.failure().is_some_and(|why| why.contains("Cohere")));
        // La liste de /proc peut sauter un fil quand d'autres essais en
        // ferment : relue jusqu'au compte attendu.
        let settled = |wanted| {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while threads() != wanted && std::time::Instant::now() < limit {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            threads()
        };
        assert_eq!(settled(1), 1);
        drop(worker);
        assert_eq!(settled(0), 0);
        // Illisible, il n'est pas rendu au suivant : réparé entre-temps, son
        // fichier est relu.
        let subtitles = || CohereWorker::for_subtitles(file.clone()).expect("fil");
        let first = subtitles();
        let _ = first.submit(Vec::new(), "fr").recv();
        assert!(!Arc::ptr_eq(&first.0.thread, &subtitles().0.thread));
        std::fs::remove_file(file).expect("retrait");
    }

    /// Un modèle est partagé tant qu'il sert ; d'ailleurs, arrêté ou lâché par
    /// tous, un autre est chargé.
    #[test]
    fn a_model_is_shared_while_it_serves() {
        let in_use = InUse::<AtomicBool>::new(None);
        let get = |from: &str| {
            let create = || Ok(Arc::new(AtomicBool::new(true)));
            let serves = |model: &AtomicBool| model.load(Ordering::Relaxed);
            shared(&in_use, Path::new(from), serves, create).unwrap()
        };
        let first = get("a");
        assert!(Arc::ptr_eq(&first, &get("a")));
        first.store(false, Ordering::Relaxed);
        let second = get("a");
        assert!(!Arc::ptr_eq(&first, &second), "arrêté");
        assert!(!Arc::ptr_eq(&second, &get("b")), "d'ailleurs");
        let kept = Arc::downgrade(&get("b"));
        assert!(kept.upgrade().is_none(), "plus personne ne s'en sert");
    }

    /// Deux voix, un seul Cohere : chacune a son texte ; l'une partie, ses
    /// phrases en attente sont abandonnées, pas celles de l'autre.
    #[test]
    #[ignore = "modèle Cohere"]
    fn two_voices_share_one_cohere() {
        let file = AsrModel::Cohere.local_dir().expect("modèle absent");
        let file = file.join(COHERE.0);
        let load = || CohereWorker::for_subtitles(file.clone()).unwrap();
        let (first, second) = (load(), load());
        assert!(Arc::ptr_eq(&first.0.thread, &second.0.thread));
        let calm = || vec![0.0; STT_RATE as usize];
        let texts = [&first, &second].map(|voice| voice.submit(calm(), "fr"));
        assert!(texts.iter().all(|text| matches!(text.recv(), Ok(Ok(_)))));
        // En cours chez la seconde quand la première part.
        let running = second.submit(calm(), "fr");
        let left = first.submit(calm(), "fr");
        let next = second.submit(calm(), "fr");
        drop(first);
        assert!(matches!(running.recv(), Ok(Ok(_))));
        assert!(left.recv().is_err(), "abandonnée");
        assert!(matches!(next.recv(), Ok(Ok(_))));
        let kept = Arc::downgrade(&second.0.thread);
        drop(second);
        assert!(kept.upgrade().is_none(), "plus personne ne s'en sert");
    }

    /// Un seul Nemotron en mémoire pour ceux qui s'en servent ensemble, rendu
    /// quand le dernier a fini :
    /// `cargo test -p voxbridge-sherpa -- --ignored share_one`
    #[test]
    #[ignore = "modèle Nemotron téléchargé requis"]
    fn listeners_share_one_nemotron() {
        let dir = AsrModel::Nemotron.local_dir().expect("modèle absent");
        let (first, second) = std::thread::scope(|s| {
            let load = || s.spawn(|| Nemotron::load(&dir).unwrap());
            let (a, b) = (load(), load());
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(Arc::ptr_eq(&first, &second));
        let kept = Arc::downgrade(&first);
        let stream = NemotronStream::new(first, "fr");
        drop(second);
        assert!(kept.upgrade().is_some(), "un flux s'en sert encore");
        drop(stream);
        assert!(kept.upgrade().is_none(), "plus personne ne s'en sert");
    }

    /// `VOXBRIDGE_NEMOTRON_WAV` : quelques phrases en anglais. Coupé n'importe
    /// où, le son garde son dernier mot, comme s'il était suivi de silence.
    #[test]
    #[ignore = "modèle Nemotron téléchargé et enregistrement requis"]
    fn a_sound_cut_short_keeps_its_last_word() {
        let wav = std::env::var("VOXBRIDGE_NEMOTRON_WAV").expect("variable absente");
        let samples = read_wav_16k(Path::new(&wav)).expect("WAV");
        let dir = AsrModel::Nemotron.local_dir().expect("modèle absent");
        let model = Nemotron::load(&dir).expect("Nemotron");
        for end in (0..samples.len()).step_by(11_000).skip(3).take(20) {
            let text = |silence: usize| {
                let mut stream = NemotronStream::new(model.clone(), "en");
                stream.accept(&samples[..end]);
                stream.accept(&vec![0.0; silence]);
                stream.finish()
            };
            assert_eq!(text(0), text(STT_RATE as usize), "coupé à {end}");
        }
    }

    /// `VOXBRIDGE_COHERE_WAV` : phrase dite vite ; `VOXBRIDGE_COHERE_FIN` : ses
    /// derniers mots.
    #[test]
    #[ignore = "modèle Cohere téléchargé et enregistrement requis"]
    fn dense_sentence_keeps_its_end() {
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} absente"));
        let samples = read_wav_16k(Path::new(&var("VOXBRIDGE_COHERE_WAV"))).expect("WAV");
        let dir = AsrModel::Cohere.local_dir().expect("Cohere installé");
        let mut cohere = Cohere::load(&dir.join(COHERE.0), cohere_threads()).expect("Cohere");
        let text = cohere.transcribe(&samples, "fr").expect("texte");
        let end = var("VOXBRIDGE_COHERE_FIN");
        assert!(
            text.trim_end_matches([' ', '.', '?', '!']).ends_with(&end),
            "{text}"
        );
    }
}
