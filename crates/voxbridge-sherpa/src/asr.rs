//! Reconnaissance vocale locale (CPU) : Nemotron 3.5 en flux, Cohere
//! Transcribe hors ligne, détecteur de parole Silero, empreinte de voix
//! TitaNet. Archives de la release `asr-models` de sherpa-onnx, épinglées
//! (taille et SHA-256 du champ `digest` de l'API GitHub, relevés le
//! 2026-10-16 ; tailles extraites mesurées). Choix et mesures : spike S-h
//! §10-13 ; TitaNet : spike S-j.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, mpsc};

use sherpa_onnx::{
    LinearResampler, OfflineCohereTranscribeModelConfig, OfflineRecognizer,
    OfflineRecognizerConfig, OnlineRecognizer, OnlineRecognizerConfig, OnlineStream,
    OnlineTransducerModelConfig, SileroVadModelConfig, VadModelConfig, VoiceActivityDetector, Wave,
};
use voxbridge_core::stt::STT_RATE;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile};

use crate::gate;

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
        ("tokens.txt", 131_440, ""),
    ],
    installed: 684_574_872,
};

pub const COHERE: PinnedArchive = PinnedArchive {
    file: (
        "sherpa-onnx-cohere-transcribe-14-lang-int8-2026-04-01.tar.bz2",
        1_699_791_751,
        "bd582588d50685a795dcd2807ab77e11361b8312d96c53884682def45ab4206d",
    ),
    root: "sherpa-onnx-cohere-transcribe-14-lang-int8-2026-04-01",
    check: &[
        ("encoder.int8.onnx", 3_090_822, ""),
        ("encoder.int8.onnx.data", 2_731_503_072, ""),
        ("decoder.int8.onnx", 153_250_705, ""),
        ("tokens.txt", 207_437, ""),
    ],
    installed: 2_889_366_679,
};

/// Détecteur de parole (un seul fichier ONNX).
pub const SILERO: PinnedFile = (
    "silero_vad.onnx",
    643_854,
    "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6",
);
/// Dossier du détecteur de parole sous `models/sherpa/`.
const SILERO_DIR: &str = "silero-vad";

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

/// Modèle local de reconnaissance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AsrModel {
    Nemotron,
    Cohere,
    Silero,
    /// Empreinte de voix TitaNet (distinguer plusieurs interlocuteurs).
    Speakers,
}

impl AsrModel {
    fn dir_name(self) -> &'static str {
        match self {
            AsrModel::Nemotron => NEMOTRON.root,
            AsrModel::Cohere => COHERE.root,
            AsrModel::Silero => SILERO_DIR,
            AsrModel::Speakers => TITANET_DIR,
        }
    }

    /// Dossier d'installation sous `root` (par défaut
    /// `~/.cache/voxbridge/models/sherpa`).
    pub fn dir_in(self, root: &Path) -> PathBuf {
        root.join(self.dir_name())
    }

    fn files(self) -> &'static [PinnedFile] {
        match self {
            AsrModel::Nemotron => NEMOTRON.check,
            AsrModel::Cohere => COHERE.check,
            AsrModel::Silero => std::slice::from_ref(&SILERO),
            AsrModel::Speakers => std::slice::from_ref(&TITANET),
        }
    }

    /// Le dossier contient tous les fichiers, à la bonne taille.
    pub fn complete_in(self, dir: &Path) -> bool {
        voxbridge_fetch::is_complete(dir, self.files())
    }

    /// Octets à télécharger, puis occupés une fois installé.
    pub fn sizes(self) -> (u64, u64) {
        match self {
            AsrModel::Nemotron => (NEMOTRON.file.1, NEMOTRON.installed),
            AsrModel::Cohere => (COHERE.file.1, COHERE.installed),
            AsrModel::Silero => (SILERO.1, SILERO.1),
            AsrModel::Speakers => (TITANET.1, TITANET.1),
        }
    }

    /// Dossier installé, s'il est complet.
    pub fn local_dir(self) -> Option<PathBuf> {
        let dir = self.dir_in(&default_root()?);
        self.complete_in(&dir).then_some(dir)
    }

    pub fn removable_size(self) -> u64 {
        default_root().map_or(0, |r| voxbridge_fetch::removable_size(&self.dir_in(&r)))
    }

    pub fn remove(self) -> Result<u64, String> {
        let root = default_root().ok_or("dossier personnel introuvable")?;
        voxbridge_fetch::remove_install(&self.dir_in(&root))
    }

    /// Télécharge (SHA-256 vérifié, place libre contrôlée) et installe.
    pub fn download(
        self,
        on_progress: impl FnMut(&DownloadProgress),
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        let root = default_root().ok_or("dossier personnel introuvable")?;
        let dir = self.dir_in(&root);
        match self {
            AsrModel::Nemotron | AsrModel::Cohere => {
                let archive = if self == AsrModel::Nemotron {
                    &NEMOTRON
                } else {
                    &COHERE
                };
                let url = format!("{RELEASE}{}", archive.file.0);
                voxbridge_fetch::install_archive(
                    &dir,
                    archive,
                    &url,
                    on_progress,
                    cancel,
                    FetchLimits::DEFAULT,
                )?;
            }
            AsrModel::Silero | AsrModel::Speakers => {
                let release = if self == AsrModel::Silero {
                    RELEASE
                } else {
                    SPEAKERS_RELEASE
                };
                voxbridge_fetch::install(
                    &dir,
                    self.files(),
                    |name| format!("{release}{name}"),
                    Vec::new,
                    on_progress,
                    cancel,
                    FetchLimits::DEFAULT,
                )?
            }
        }
        Ok(dir)
    }
}

fn default_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".cache/voxbridge/models/sherpa"))
}

/// Lit un WAV et le rend mono 16 kHz (f32).
pub fn read_wav_16k(path: &Path) -> Result<Vec<f32>, String> {
    let wave = Wave::read(&path.to_string_lossy())
        .ok_or_else(|| format!("{} : WAV illisible", path.display()))?;
    let rate = wave.sample_rate();
    if rate == STT_RATE as i32 {
        return Ok(wave.samples().to_vec());
    }
    let resampler =
        LinearResampler::create(rate, STT_RATE as i32).ok_or("rééchantillonneur indisponible")?;
    Ok(resampler.resample(wave.samples(), true))
}

fn path_str(dir: &Path, name: &str) -> Option<String> {
    Some(dir.join(name).to_string_lossy().into_owned())
}

/// Nemotron 3.5 en flux (560 ms) : partiels qui ne font que s'allonger.
pub struct Nemotron {
    recognizer: OnlineRecognizer,
}

impl Nemotron {
    pub fn load(dir: &Path, threads: i32) -> Result<Arc<Self>, String> {
        let mut config = OnlineRecognizerConfig::default();
        config.feat_config.feature_dim = 128;
        config.model_config.transducer = OnlineTransducerModelConfig {
            encoder: path_str(dir, "encoder.int8.onnx"),
            decoder: path_str(dir, "decoder.int8.onnx"),
            joiner: path_str(dir, "joiner.int8.onnx"),
        };
        config.model_config.tokens = path_str(dir, "tokens.txt");
        config.model_config.num_threads = threads;
        // Les fins d'énoncé viennent du détecteur de parole ou du relâchement :
        // celles de Nemotron coupent au milieu des phrases (spike S-h §13).
        config.enable_endpoint = false;
        let _busy = gate::enter();
        OnlineRecognizer::create(&config)
            .map(|recognizer| Arc::new(Self { recognizer }))
            .ok_or_else(|| format!("Nemotron illisible dans {}", dir.display()))
    }
}

/// Énoncé en cours de Nemotron.
pub struct NemotronStream {
    model: Arc<Nemotron>,
    stream: OnlineStream,
    text: String,
}

impl NemotronStream {
    /// `lang` : « fr », ou « auto » pour la détection.
    pub fn new(model: Arc<Nemotron>, lang: &str) -> Self {
        let _busy = gate::enter();
        let stream = model.recognizer.create_stream();
        stream.set_option("language", lang);
        Self {
            model,
            stream,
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

    /// Fin de l'énoncé : 0,5 s de silence vide le dernier bloc (0,07 s mesuré).
    pub fn finish(mut self) -> String {
        let _busy = gate::enter();
        self.feed(&[0.0; STT_RATE as usize / 2]);
        let r = &self.model.recognizer;
        self.stream.input_finished();
        while r.is_ready(&self.stream) {
            r.decode(&self.stream);
        }
        r.get_result(&self.stream)
            .map_or(self.text, |r| r.text.trim().to_owned())
    }
}

/// Cohere Transcribe : un énoncé entier à la fois (ponctuation et majuscules
/// jusqu'à ~20 s ; au-delà de ~40 s, du texte disparaît : spike S-h §17).
pub struct Cohere {
    recognizer: OfflineRecognizer,
}

impl Cohere {
    pub fn load(dir: &Path, threads: i32) -> Result<Self, String> {
        let mut config = OfflineRecognizerConfig::default();
        config.model_config.cohere_transcribe = OfflineCohereTranscribeModelConfig {
            encoder: path_str(dir, "encoder.int8.onnx"),
            decoder: path_str(dir, "decoder.int8.onnx"),
            use_punct: true,
            use_itn: true,
            ..Default::default()
        };
        config.model_config.tokens = path_str(dir, "tokens.txt");
        config.model_config.num_threads = threads;
        let _busy = gate::enter();
        OfflineRecognizer::create(&config)
            .map(|recognizer| Self { recognizer })
            .ok_or_else(|| format!("Cohere illisible dans {}", dir.display()))
    }

    /// `lang` : code de langue (« fr ») ; Cohere n'a pas de détection.
    ///
    /// Texte arrêté au plafond de jetons ([`token_cap`]) : repris avec plus de
    /// silence à la fin, qui relève le plafond à 9 puis 12 jetons par seconde.
    /// Pas de long silence d'office : il ralentit chaque énoncé et fait plus
    /// souvent écrire les nombres en toutes lettres.
    pub fn transcribe(&self, samples: &[f32], lang: &str) -> String {
        let _busy = gate::enter();
        let total = COHERE_PAD + samples.len() + COHERE_PAD;
        let (tokens, text) = self.decode(samples, COHERE_PAD, lang);
        if tokens < token_cap(total) {
            return text;
        }
        for extra in [total / 2, total] {
            let (tokens, retry) = self.decode(samples, COHERE_PAD + extra, lang);
            if tokens < token_cap(total + extra) && !stops_earlier(&retry, &text) {
                return retry;
            }
        }
        text
    }

    /// Nombre de jetons et texte, avec `tail` échantillons de silence à la fin.
    fn decode(&self, samples: &[f32], tail: usize, lang: &str) -> (usize, String) {
        let stream = self.recognizer.create_stream();
        stream.set_option("language", lang);
        stream.accept_waveform(STT_RATE as i32, &[0.0; COHERE_PAD]);
        stream.accept_waveform(STT_RATE as i32, samples);
        stream.accept_waveform(STT_RATE as i32, &vec![0.0; tail]);
        self.recognizer.decode(&stream);
        stream.get_result().map_or_else(Default::default, |r| {
            (r.tokens.len(), r.text.trim().to_owned())
        })
    }
}

/// Silence ajouté de chaque côté de l'audio donné à Cohere (0,3 s).
const COHERE_PAD: usize = STT_RATE as usize * 3 / 10;

/// Jetons que sherpa-onnx laisse écrire à Cohere pour `samples` échantillons :
/// 6 par seconde (trames de 10 ms, arrondies), puis il s'arrête, même au
/// milieu d'un mot. Non réglable, relevé dans
/// `offline-cohere-transcribe-greedy-search-decoder.cc` (1.13.8) et mesuré.
fn token_cap(samples: usize) -> usize {
    const FRAME: usize = STT_RATE as usize / 100;
    let frames = (samples + FRAME / 2) / FRAME;
    (frames as f64 / 100.0 * 6.0) as usize
}

/// `retry` n'est que le début de `text` : le silence ajouté arrête parfois
/// Cohere après quelques mots.
fn stops_earlier(retry: &str, text: &str) -> bool {
    let letters = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let (retry, text) = (letters(retry), letters(text));
    retry.len() < text.len() && text.starts_with(&retry)
}

/// Fils de Cohere : la moitié des cœurs (8 sur 16 était le plus rapide, 16
/// plus lent : spike S-h §12).
pub fn cohere_threads() -> i32 {
    std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(1) as i32)
}

struct Job {
    samples: Vec<f32>,
    lang: String,
    reply: mpsc::Sender<Result<String, String>>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    stop: bool,
}

/// Cohere dans un thread unique, partagé par la dictée et les sous-titres :
/// un travail urgent (dictée) passe devant les autres.
#[derive(Clone)]
pub struct CohereWorker {
    queue: Arc<(Mutex<Queue>, Condvar)>,
}

impl CohereWorker {
    /// Charge le modèle dans son thread (≈ 4,5 s, 3,7 Go de mémoire au
    /// travail) ; les travaux soumis entre-temps attendent.
    pub fn spawn(dir: PathBuf, threads: i32) -> std::io::Result<Self> {
        let queue: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let q = queue.clone();
        std::thread::Builder::new()
            .name("cohere".into())
            .spawn(move || {
                let model = Cohere::load(&dir, threads);
                loop {
                    let job = {
                        let (lock, wake) = &*q;
                        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if queue.stop {
                                return;
                            }
                            if let Some(job) = queue.jobs.pop_front() {
                                break job;
                            }
                            queue = wake.wait(queue).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let result = match &model {
                        Ok(model) => Ok(model.transcribe(&job.samples, &job.lang)),
                        Err(e) => Err(e.clone()),
                    };
                    let _ = job.reply.send(result);
                }
            })?;
        Ok(Self { queue })
    }

    /// Soumet un énoncé ; le texte arrive sur le récepteur rendu.
    pub fn submit(
        &self,
        samples: Vec<f32>,
        lang: &str,
        urgent: bool,
    ) -> mpsc::Receiver<Result<String, String>> {
        let (reply, rx) = mpsc::channel();
        let job = Job {
            samples,
            lang: lang.to_owned(),
            reply,
        };
        let (lock, wake) = &*self.queue;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        if urgent {
            queue.jobs.push_front(job);
        } else {
            queue.jobs.push_back(job);
        }
        wake.notify_one();
        rx
    }

    /// Arrête le thread après le travail en cours (les autres sont abandonnés).
    pub fn stop(&self) {
        let (lock, wake) = &*self.queue;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        wake.notify_one();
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
    vad: VoiceActivityDetector,
    pending: Vec<f32>,
    /// Échantillons donnés au détecteur.
    fed: usize,
    speaking: bool,
}

const VAD_WINDOW: usize = 512;

impl Vad {
    /// `min_silence` : pause qui termine un segment (s) ; `max_speech` :
    /// durée maximale d'un segment (s).
    pub fn load(model: &Path, min_silence: f32, max_speech: f32) -> Result<Self, String> {
        let config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: Some(model.to_string_lossy().into_owned()),
                threshold: 0.5,
                min_silence_duration: min_silence,
                min_speech_duration: 0.25,
                window_size: VAD_WINDOW as i32,
                max_speech_duration: max_speech,
            },
            sample_rate: STT_RATE as i32,
            num_threads: 1,
            ..Default::default()
        };
        let _busy = gate::enter();
        let vad = VoiceActivityDetector::create(&config, 60.0)
            .ok_or_else(|| format!("détecteur de parole illisible : {}", model.display()))?;
        Ok(Self {
            vad,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plafonds relevés en faisant varier la durée d'une phrase coupée.
    #[test]
    fn token_cap_matches_sherpa() {
        for (samples, cap) in [
            (47_520, 17),
            (47_919, 17),
            (47_920, 18),
            (50_639, 18),
            (50_640, 19),
            (53_359, 19),
            (53_360, 20),
        ] {
            assert_eq!(token_cap(samples), cap, "{samples} échantillons");
        }
    }

    #[test]
    fn retry_that_stops_earlier_is_rejected() {
        let text = "Mon numéro est le zéro six quarante-deux trente-et-";
        assert!(stops_earlier("Mon numéro est le zéro", text));
        assert!(stops_earlier("", text));
        assert!(!stops_earlier(
            "Mon numéro est le zéro six, quarante-deux, trente et un.",
            text
        ));
        assert!(!stops_earlier("Mon numéro est le 06 42 31.", text));
        // Phrase complète, pile au plafond : même texte.
        assert!(!stops_earlier("Oui, bien sûr.", "Oui bien sûr"));
    }

    /// `VOXBRIDGE_COHERE_WAV` : phrase dite trop vite pour 6 jetons par
    /// seconde ; `VOXBRIDGE_COHERE_FIN` : ses derniers mots.
    #[test]
    #[ignore = "modèle Cohere téléchargé et enregistrement requis"]
    fn dense_sentence_keeps_its_end() {
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} absente"));
        let samples = read_wav_16k(Path::new(&var("VOXBRIDGE_COHERE_WAV"))).expect("WAV");
        let dir = AsrModel::Cohere.local_dir().expect("Cohere installé");
        let cohere = Cohere::load(&dir, cohere_threads()).expect("Cohere");
        let (tokens, _) = cohere.decode(&samples, COHERE_PAD, "fr");
        assert_eq!(tokens, token_cap(samples.len() + 2 * COHERE_PAD));
        let text = cohere.transcribe(&samples, "fr");
        let end = var("VOXBRIDGE_COHERE_FIN");
        assert!(
            text.trim_end_matches([' ', '.', '?', '!']).ends_with(&end),
            "{text}"
        );
    }
}
