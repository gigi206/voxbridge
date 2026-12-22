//! Modèles locaux (poids Hibiki, voix, reconnaissance vocale, d3-mini
//! du tri et son serveur llama.cpp) : présence, Télécharger ou
//! Supprimer à côté de leur choix. La suppression demande confirmation et
//! n'est pas proposée pendant que le modèle sert ; la place libérée ne compte
//! pas les fichiers partagés avec une autre variante (liens physiques).
//! d3-mini ou llama.cpp d'un autre programme est réutilisé tel quel (rien à
//! télécharger, jamais supprimé ici).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui;
use voxbridge_core::catalog::Chains;
use voxbridge_core::config::{AppConfig, EngineKind, HibikiWeights, Lang, LocalVoice};
use voxbridge_core::usages::{self, LocalPart};
use voxbridge_fetch::{DownloadProgress, EXTRACTING};
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use crate::assistant::local_server;
use crate::subtitles::local_translation as hy_mt3;
use crate::weights_dl::{self, DownloadMsg};
use crate::{flows, local_voice};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum LocalModel {
    Hibiki(HibikiWeights),
    /// Lecture à voix haute.
    Voice(LocalVoice),
    /// Reconnaissance vocale (dictée) : Nemotron, Cohere, détecteur Silero.
    Asr(AsrModel),
    /// Modèle de décision du tri de l'assistant.
    D3Mini,
    /// Serveur de d3-mini et de Hy-MT3.
    LlamaCpp,
    /// Traduction des sous-titres sur cette machine.
    HyMt3,
    /// Voix Pocket d'une langue (modèle et voix ; le français est
    /// `Voice(LocalVoice::Pocket)`) : supprimée en entier.
    PocketLanguage(Language),
    /// Une voix Pocket d'une langue (nom de `voxbridge_pocket::VOICES`) ;
    /// télécharger sans le modèle de la langue l'apporte aussi.
    PocketVoice(Language, &'static str),
}

impl LocalModel {
    /// Ce que demande la traduction locale du son d'une appli (sans la carte),
    /// hors voix Pocket : [`LocalModel::incoming_voice`].
    pub(super) const INCOMING_LOCAL: [LocalModel; 4] = [
        LocalModel::Asr(AsrModel::Nemotron),
        LocalModel::Asr(AsrModel::Silero),
        LocalModel::LlamaCpp,
        LocalModel::HyMt3,
    ];

    /// Voix Pocket `voice` en `target` ; aucune : langue sans voix ou voix
    /// inconnue.
    pub(super) fn pocket_voice(target: &Lang, voice: &str) -> Option<LocalModel> {
        let language = Language::from_code(target.as_str())?;
        let voice = voxbridge_pocket::VOICES.iter().find(|&&v| v == voice)?;
        Some(LocalModel::PocketVoice(language, voice))
    }

    /// Langue Pocket dont ce modèle fait partie (même dossier).
    pub(super) fn pocket_language(self) -> Option<Language> {
        match self {
            LocalModel::Voice(LocalVoice::Pocket) => Some(Language::French),
            LocalModel::PocketLanguage(l) | LocalModel::PocketVoice(l, _) => Some(l),
            _ => None,
        }
    }

    /// Nom court dans la langue de l'interface (pages refaites).
    pub(super) fn title(self) -> String {
        use crate::i18n::tr;
        let pocket_in = |l: Language| super::languages::lang_name(&Lang::new(l.code()));
        match self {
            LocalModel::Hibiki(w) => {
                let version = match w {
                    HibikiWeights::Q8 => "q8",
                    HibikiWeights::Q6k => "q6k",
                };
                tr!(
                    format!("Hibiki, version {version}"),
                    format!("Hibiki, version {version}"),
                    format!("Hibiki，版本 {version}"),
                )
            }
            LocalModel::Voice(LocalVoice::Pocket) => tr!(
                "Voix Pocket, français",
                "Pocket voice, French",
                "Pocket 语音，法语",
            )
            .to_owned(),
            LocalModel::Voice(LocalVoice::Siwis) => {
                tr!("Voix siwis", "siwis voice", "siwis 语音").to_owned()
            }
            LocalModel::Asr(AsrModel::Nemotron) => {
                tr!("Écoute Nemotron", "Nemotron listening", "Nemotron 识别").to_owned()
            }
            LocalModel::Asr(AsrModel::Cohere) => tr!(
                "Écoute Cohere Transcribe",
                "Cohere Transcribe listening",
                "Cohere Transcribe 识别",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::CohereNano) => tr!(
                "Écoute Cohere Transcribe Nano",
                "Cohere Transcribe Nano listening",
                "Cohere Transcribe Nano 识别",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Silero) => tr!(
                "Détection de la parole (Silero)",
                "Speech detection (Silero)",
                "语音检测（Silero）",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Speakers) => tr!(
                "Empreinte de voix (TitaNet)",
                "Voice print (TitaNet)",
                "声纹（TitaNet）",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Diarizer) => tr!(
                "Suivi des voix (Nemotron 3 Diarization)",
                "Voice tracking (Nemotron 3 Diarization)",
                "说话人跟踪（Nemotron 3 Diarization）",
            )
            .to_owned(),
            LocalModel::D3Mini => tr!("Modèle d3-mini", "d3-mini model", "d3-mini 模型").to_owned(),
            LocalModel::LlamaCpp => {
                tr!("Serveur llama.cpp", "llama.cpp server", "llama.cpp 服务器").to_owned()
            }
            LocalModel::HyMt3 => {
                tr!("Traduction Hy-MT3", "Hy-MT3 translation", "Hy-MT3 翻译").to_owned()
            }
            LocalModel::PocketLanguage(l) => {
                let lang = pocket_in(l);
                tr!(
                    format!("Voix Pocket, {lang}"),
                    format!("Pocket voice, {lang}"),
                    format!("Pocket 语音，{lang}"),
                )
            }
            LocalModel::PocketVoice(l, v) => {
                let (lang, name) = (pocket_in(l), voxbridge_pocket::voice_label(v));
                tr!(
                    format!("Voix Pocket {name}, {lang}"),
                    format!("Pocket voice {name}, {lang}"),
                    format!("Pocket 语音 {name}，{lang}"),
                )
            }
        }
    }

    /// Modèles à télécharger pour cette pièce (le serveur llama.cpp avec
    /// son modèle).
    pub(super) fn of_part(part: LocalPart) -> Vec<LocalModel> {
        match part {
            LocalPart::Hibiki(w) => vec![LocalModel::Hibiki(w)],
            LocalPart::Voice(v) => vec![LocalModel::Voice(v)],
            LocalPart::PocketLanguage(code) => Language::from_code(code)
                .map(LocalModel::PocketLanguage)
                .into_iter()
                .collect(),
            LocalPart::Nemotron => vec![LocalModel::Asr(AsrModel::Nemotron)],
            LocalPart::Cohere => vec![LocalModel::Asr(AsrModel::Cohere)],
            LocalPart::CohereNano => vec![LocalModel::Asr(AsrModel::CohereNano)],
            LocalPart::Silero => vec![LocalModel::Asr(AsrModel::Silero)],
            LocalPart::Speakers => vec![LocalModel::Asr(AsrModel::Speakers)],
            LocalPart::Diarizer => vec![LocalModel::Asr(AsrModel::Diarizer)],
            LocalPart::D3Mini => vec![LocalModel::D3Mini, LocalModel::LlamaCpp],
            LocalPart::HyMt3 => vec![LocalModel::HyMt3, LocalModel::LlamaCpp],
        }
    }

    /// Le même modèle, vu des usages (`voxbridge_core::usages`).
    pub(super) fn part(self) -> LocalPart {
        match self {
            LocalModel::Hibiki(w) => LocalPart::Hibiki(w),
            LocalModel::Voice(v) => LocalPart::Voice(v),
            LocalModel::Asr(AsrModel::Nemotron) => LocalPart::Nemotron,
            LocalModel::Asr(AsrModel::Cohere) => LocalPart::Cohere,
            LocalModel::Asr(AsrModel::CohereNano) => LocalPart::CohereNano,
            LocalModel::Asr(AsrModel::Silero) => LocalPart::Silero,
            LocalModel::Asr(AsrModel::Speakers) => LocalPart::Speakers,
            LocalModel::Asr(AsrModel::Diarizer) => LocalPart::Diarizer,
            // Le serveur sert au même usage que son modèle.
            LocalModel::D3Mini | LocalModel::LlamaCpp => LocalPart::D3Mini,
            LocalModel::HyMt3 => LocalPart::HyMt3,
            LocalModel::PocketLanguage(l) | LocalModel::PocketVoice(l, _) => {
                usages::pocket_part(&Lang::new(l.code()))
            }
        }
    }

    /// Usages servis : llama.cpp sert d3-mini et Hy-MT3.
    pub(super) fn parts(self) -> Vec<LocalPart> {
        match self {
            LocalModel::LlamaCpp => vec![LocalPart::D3Mini, LocalPart::HyMt3],
            other => vec![other.part()],
        }
    }

    fn present(self) -> bool {
        match self {
            LocalModel::Hibiki(w) => flows::hibiki_weights_present(w),
            LocalModel::Voice(v) => local_voice::dir(v).is_some(),
            LocalModel::Asr(m) => m.local_dir().is_some(),
            // Copies de voxbridge ; celles d'un autre programme : `foreign`.
            LocalModel::D3Mini => local_server::own_gguf().is_some(),
            LocalModel::LlamaCpp => local_server::own_server().is_some(),
            LocalModel::HyMt3 => hy_mt3::own_gguf().is_some(),
            LocalModel::PocketLanguage(l) => voxbridge_pocket::language_installed(l),
            LocalModel::PocketVoice(l, v) => voxbridge_pocket::installed(l, v).is_some(),
        }
    }

    /// À télécharger, puis occupé sur le disque une fois installé (octets).
    pub(super) fn sizes(self) -> Option<(u64, u64)> {
        match self {
            // Fichiers posés tels quels : même taille sur le disque.
            LocalModel::Hibiki(w) => weights_dl::download_size(w).map(|s| (s, s)),
            LocalModel::Voice(v) => Some(local_voice::sizes(v)),
            LocalModel::Asr(m) => Some(m.sizes()),
            LocalModel::D3Mini => Some(local_server::GGUF_SIZES),
            LocalModel::LlamaCpp => Some(local_server::SERVER_SIZES),
            LocalModel::HyMt3 => Some(hy_mt3::GGUF_SIZES),
            // La langue : son modèle et la voix par défaut.
            LocalModel::PocketLanguage(l) => {
                let (all, _) = voxbridge_pocket::sizes(l, voxbridge_pocket::DEFAULT_VOICE);
                Some((all, all))
            }
            // La voix seule si le modèle est là, sinon les deux.
            LocalModel::PocketVoice(l, v) => {
                let (all, voice) = voxbridge_pocket::sizes(l, v);
                let size = if voxbridge_pocket::language_installed(l) {
                    voice
                } else {
                    all
                };
                Some((size, size))
            }
        }
    }

    /// Ce qui empêche de s'en servir sur cette machine (rien à télécharger
    /// pour rien).
    fn unusable(self) -> Option<String> {
        match self {
            LocalModel::D3Mini => local_server::card_fits().err(),
            // llama.cpp sert aussi Hy-MT3, le plus petit des deux.
            LocalModel::LlamaCpp | LocalModel::HyMt3 => {
                local_server::card_fits_for(voxbridge_core::local_translation::VRAM_NEEDED_MIB)
                    .err()
            }
            _ => None,
        }
    }

    /// D'où vient le téléchargement, quand ce n'est pas dit ailleurs.
    pub(super) fn source(self) -> Option<&'static str> {
        match self {
            LocalModel::Asr(AsrModel::Cohere) => {
                Some("Hugging Face, handy-computer/cohere-transcribe-2.0-gguf (Apache-2.0)")
            }
            LocalModel::Asr(AsrModel::CohereNano) => {
                Some("Hugging Face, handy-computer/cohere-transcribe-2.0-nano-gguf (Apache-2.0)")
            }
            LocalModel::Asr(AsrModel::Diarizer) => {
                Some("Hugging Face, handy-computer/Nemotron-3-Diarization-gguf (OpenMDW-1.1)")
            }
            LocalModel::D3Mini => Some("Hugging Face, ggml-org/vllm-d3-mini-GGUF (Apache-2.0)"),
            LocalModel::LlamaCpp => Some(crate::i18n::tr!(
                "GitHub, llama.cpp officiel b11815, version Vulkan (MIT)",
                "GitHub, official llama.cpp b11815, Vulkan build (MIT)",
                "GitHub，官方 llama.cpp b11815，Vulkan 版本（MIT）",
            )),
            LocalModel::HyMt3 => Some("Hugging Face, tencent/Hy-MT3-1.8B-GGUF (Apache-2.0)"),
            LocalModel::PocketLanguage(_) | LocalModel::PocketVoice(..) => {
                Some("Hugging Face, kyutai/pocket-tts-without-voice-cloning (CC-BY 4.0)")
            }
            _ => None,
        }
    }

    /// Fichier d'un autre programme réutilisé tel quel, quand voxbridge n'a
    /// pas le sien ; faux : encore en vérification. Un `llama-server` qui ne
    /// voit pas la carte NVIDIA ne compte pas : celui de voxbridge se
    /// télécharge à sa place.
    pub(super) fn foreign(self) -> Option<(PathBuf, bool)> {
        match self {
            LocalModel::D3Mini if local_server::own_gguf().is_none() => {
                local_server::foreign_gguf().map(|p| (p, true))
            }
            LocalModel::LlamaCpp if local_server::own_server().is_none() => {
                match local_server::foreign_server_now() {
                    local_server::Foreign::Usable(p) => Some((p, true)),
                    local_server::Foreign::Checking(p) => Some((p, false)),
                    local_server::Foreign::None => None,
                }
            }
            _ => None,
        }
    }

    fn removable(self) -> u64 {
        match self {
            LocalModel::Hibiki(w) => weights_dl::removable_size(w),
            LocalModel::Voice(v) => local_voice::removable_size(v),
            LocalModel::Asr(m) => m.removable_size(),
            LocalModel::D3Mini => {
                local_server::own_gguf_dir().map_or(0, |d| voxbridge_fetch::removable_size(&d))
            }
            LocalModel::LlamaCpp => {
                local_server::own_server_dir().map_or(0, |d| voxbridge_fetch::removable_size(&d))
            }
            LocalModel::HyMt3 => {
                hy_mt3::own_gguf_dir().map_or(0, |d| voxbridge_fetch::removable_size(&d))
            }
            LocalModel::PocketLanguage(l) => voxbridge_pocket::language_removable_size(l),
            LocalModel::PocketVoice(l, v) => {
                voxbridge_pocket::installed(l, v).map_or(0, |_| voxbridge_pocket::sizes(l, v).1)
            }
        }
    }

    fn remove(self) -> Result<u64, String> {
        match self {
            LocalModel::Hibiki(w) => weights_dl::remove(w),
            LocalModel::Voice(v) => local_voice::remove(v),
            LocalModel::Asr(m) => m.remove(),
            LocalModel::D3Mini => local_server::own_gguf_dir()
                .ok_or_else(crate::i18n::no_home)
                .and_then(|d| voxbridge_fetch::remove_install(&d)),
            LocalModel::LlamaCpp => local_server::own_server_dir()
                .ok_or_else(crate::i18n::no_home)
                .and_then(|d| voxbridge_fetch::remove_install(&d)),
            LocalModel::HyMt3 => hy_mt3::own_gguf_dir()
                .ok_or_else(crate::i18n::no_home)
                .and_then(|d| voxbridge_fetch::remove_install(&d)),
            LocalModel::PocketLanguage(l) => voxbridge_pocket::remove_language(l),
            LocalModel::PocketVoice(l, v) => voxbridge_pocket::remove_voice(l, v),
        }
    }

    fn spawn_download(
        self,
        tx: mpsc::Sender<DownloadMsg>,
        cancel: Arc<AtomicBool>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) {
        match self {
            LocalModel::Hibiki(w) => weights_dl::spawn(w, tx, cancel, notify),
            LocalModel::Voice(v) => spawn_fetch(tx, cancel, notify, move |progress, cancel| {
                local_voice::download(v, progress, cancel).map(|_| ())
            }),
            LocalModel::Asr(m) => spawn_fetch(tx, cancel, notify, move |progress, cancel| {
                m.download(progress, cancel).map(|_| ())
            }),
            LocalModel::D3Mini => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                local_server::download_gguf(progress, cancel)
            }),
            LocalModel::LlamaCpp => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                local_server::download_server(progress, cancel)
            }),
            LocalModel::HyMt3 => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                hy_mt3::download_gguf(progress, cancel)
            }),
            LocalModel::PocketLanguage(l) => {
                spawn_fetch(tx, cancel, notify, move |progress, cancel| {
                    voxbridge_pocket::download_voice(
                        l,
                        voxbridge_pocket::DEFAULT_VOICE,
                        progress,
                        cancel,
                    )
                    .map(|_| ())
                })
            }
            LocalModel::PocketVoice(l, v) => {
                spawn_fetch(tx, cancel, notify, move |progress, cancel| {
                    voxbridge_pocket::download_voice(l, v, progress, cancel).map(|_| ())
                })
            }
        }
    }
}

/// Téléchargement dans son thread ; au plus 10 messages de progression par seconde.
fn spawn_fetch(
    tx: mpsc::Sender<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    notify: Arc<dyn Fn() + Send + Sync>,
    fetch: impl FnOnce(&mut dyn FnMut(&DownloadProgress), &AtomicBool) -> Result<(), String>
    + Send
    + 'static,
) {
    std::thread::spawn(move || {
        let mut last = std::time::Instant::now();
        let mut progress = |p: &DownloadProgress| {
            if last.elapsed().as_millis() >= 100 || p.done == p.total {
                last = std::time::Instant::now();
                let _ = tx.send(DownloadMsg::Progress {
                    file: p.file.clone(),
                    done: p.done,
                    total: p.total,
                });
                notify();
            }
        };
        let result = fetch(&mut progress, &cancel);
        let _ = tx.send(DownloadMsg::Done(result));
        notify();
    });
}

/// État d'un modèle local, vu d'une page qui en a besoin.
pub(super) enum Fetch {
    Present,
    Absent {
        /// Taille à télécharger, si connue.
        size: Option<u64>,
        /// Pourquoi il ne peut pas servir ici (carte trop petite…).
        blocked: Option<String>,
        /// Un autre téléchargement de la même langue Pocket est en cours.
        busy: bool,
        /// Dernier téléchargement raté.
        error: Option<String>,
    },
    Running {
        fraction: Option<f32>,
        /// Octets reçus et attendus (rien pendant l'extraction).
        done: Option<(u64, u64)>,
    },
}

struct Download {
    rx: mpsc::Receiver<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    progress: Option<(String, u64, u64)>,
}

#[derive(Default)]
pub(super) struct LocalModels {
    downloads: HashMap<LocalModel, Download>,
    /// Présence et place libérable, relues après un téléchargement ou une
    /// suppression.
    status: HashMap<LocalModel, (bool, u64)>,
    errors: HashMap<LocalModel, String>,
    /// « supprimés : 1,5 Go libérés ».
    notices: HashMap<LocalModel, String>,
    /// Modèle dont la suppression attend confirmation.
    confirm: Option<LocalModel>,
}

impl LocalModels {
    fn status(&mut self, model: LocalModel) -> (bool, u64) {
        *self
            .status
            .entry(model)
            .or_insert_with(|| (model.present(), model.removable()))
    }

    pub(super) fn present(&mut self, model: LocalModel) -> bool {
        self.status(model).0
    }

    /// Place libérée en le supprimant.
    pub(super) fn removable(&mut self, model: LocalModel) -> u64 {
        self.status(model).1
    }

    pub(super) fn downloading(&self) -> bool {
        !self.downloads.is_empty()
    }

    /// Fermeture de la fenêtre : téléchargements interrompus.
    pub(super) fn cancel_all(&self) {
        for dl in self.downloads.values() {
            dl.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// « Juergen · allemand » : nom et langue d'origine.
pub(super) fn pocket_voice_label(voice: &str) -> String {
    format!(
        "{} · {}",
        voxbridge_pocket::voice_label(voice),
        voxbridge_pocket::origin(voice).label()
    )
}

/// Les 27 voix : celles dont `language` est la langue d'origine d'abord.
pub(super) fn voices_for(language: Option<Language>) -> Vec<&'static str> {
    let mut voices = voxbridge_pocket::VOICES.to_vec();
    voices.sort_by_key(|&v| Some(voxbridge_pocket::origin(v)) != language);
    voices
}

impl VoxApp {
    /// Dernière erreur d'un téléchargement ou d'une suppression du modèle.
    pub(super) fn local_error(&self, model: LocalModel) -> Option<String> {
        self.local_models.errors.get(&model).cloned()
    }

    /// « … : 1,5 Go libérés » après une suppression.
    pub(super) fn local_notice(&self, model: LocalModel) -> Option<String> {
        self.local_models.notices.get(&model).cloned()
    }

    /// Ouvre la confirmation de suppression du modèle.
    pub(super) fn ask_local_delete(&mut self, model: LocalModel) {
        self.local_models.confirm = Some(model);
    }

    /// Progression et fin des téléchargements (appelé à chaque image).
    pub(super) fn drain_local_models(&mut self) {
        let mut finished = Vec::new();
        for (&model, dl) in &mut self.local_models.downloads {
            while let Ok(msg) = dl.rx.try_recv() {
                match msg {
                    DownloadMsg::Progress { file, done, total } => {
                        dl.progress = Some((file, done, total));
                    }
                    DownloadMsg::Done(result) => finished.push((model, result)),
                }
            }
        }
        for (model, result) in finished {
            self.local_models.downloads.remove(&model);
            if let Err(e) = result {
                self.local_models.errors.insert(model, e);
            }
            self.local_model_changed(model);
        }
    }

    fn local_model_changed(&mut self, model: LocalModel) {
        self.local_models.status.remove(&model);
        // Même dossier : la langue, ses voix et (français) la voix de lecture.
        if let Some(language) = model.pocket_language() {
            self.local_models
                .status
                .retain(|m, _| m.pocket_language() != Some(language));
        }
        if let LocalModel::Hibiki(_) = model {
            self.refresh_hibiki_present(true);
        }
    }

    /// Modèle présent (celui de voxbridge, ou d'un autre programme réutilisé).
    pub(super) fn local_model_present(&mut self, model: LocalModel) -> bool {
        model.foreign().is_some() || self.local_models.status(model).0
    }

    /// Les pages que `model` sert, d'après `list` (« Dictée, Lecture à voix
    /// haute (relais) ») : celles dont un moteur passe par ses pièces ; pour
    /// une voix de Pocket, seulement là où elle est choisie (sa langue sert
    /// aussi aux autres voix).
    pub(super) fn model_pages(&self, model: LocalModel, list: &[usages::Usage]) -> Option<String> {
        model_pages(&self.cfg, &self.chains, model, list)
    }

    /// Raison pour laquelle le modèle ne peut pas être supprimé maintenant.
    pub(super) fn local_model_in_use(&self, model: LocalModel) -> Option<&'static str> {
        let incoming_local =
            self.incoming.running() && self.cfg.incoming.flow.engine == EngineKind::Local;
        let target = Language::from_code(self.cfg.incoming.flow.target_lang.as_str());
        let same_voice = match model {
            LocalModel::PocketVoice(_, v) => v == self.cfg.incoming.local_voice,
            // La langue entière (ou la lecture, en français) : toutes ses voix.
            _ => true,
        };
        if incoming_local
            && (LocalModel::INCOMING_LOCAL.contains(&model)
                || model.pocket_language().is_some_and(|l| Some(l) == target) && same_voice)
        {
            return Some(crate::i18n::tr!(
                "Le son d'une appli est traduit avec : l'arrêter d'abord.",
                "An app's sound is being translated with it: stop that first.",
                "正在用它翻译应用声音：请先停止。",
            ));
        }
        // Voix Pocket de la lecture à voix haute : sa langue et sa voix.
        let pocket_voice = self.reading_pocket_voice();
        let reading_voice = model.pocket_language().is_some_and(|l| {
            Some(l) == Language::from_code(self.cfg.reader.language.as_str())
                && match model {
                    LocalModel::PocketVoice(_, v) => *v == pocket_voice,
                    _ => true,
                }
        });
        if reading_voice && self.reading.running() {
            return Some(crate::i18n::tr!(
                "Une lecture est en cours : l'arrêter d'abord.",
                "A reading is under way: stop it first.",
                "正在朗读：请先停止。",
            ));
        }
        match model {
            // Le flux tourne avec les poids choisis à son démarrage : aucune
            // variante n'est supprimée pendant qu'Hibiki traduit.
            LocalModel::Hibiki(_) => (self.outgoing.running()
                && self.cfg.outgoing.flow.engine == EngineKind::Hibiki)
                .then_some(crate::i18n::tr!(
                    "Hibiki traduit en ce moment : l'arrêter d'abord.",
                    "Hibiki is translating right now: stop it first.",
                    "Hibiki 正在翻译：请先停止。",
                )),
            LocalModel::Voice(_) => self.reading.running().then_some(crate::i18n::tr!(
                "Une lecture est en cours : l'arrêter d'abord.",
                "A reading is under way: stop it first.",
                "正在朗读：请先停止。",
            )),
            LocalModel::Asr(m) => {
                let used = usages::dictation_parts(&self.cfg, &self.chains).contains(&model.part());
                if self.dictation.running() && used {
                    Some(dictation_uses())
                } else {
                    self.subtitles_use(m).then_some(crate::i18n::tr!(
                        "Les sous-titres s'en servent : les arrêter d'abord.",
                        "The subtitles use it: stop them first.",
                        "字幕正在使用它：请先停止字幕。",
                    ))
                }
            }
            LocalModel::D3Mini => {
                (self.assistant.busy() && self.triage_runs_d3_mini()).then_some(crate::i18n::tr!(
                    "Le tri de l'assistant s'en sert : l'arrêter d'abord.",
                    "The assistant's triage uses it: stop it first.",
                    "助手的筛选正在使用它：请先停止。",
                ))
            }
            LocalModel::HyMt3 if self.dictation_translates() => Some(dictation_uses()),
            LocalModel::HyMt3 => self
                .subtitles_translate_locally()
                .then_some(crate::i18n::tr!(
                    "Les sous-titres s'en servent : les arrêter d'abord.",
                    "The subtitles use it: stop them first.",
                    "字幕正在使用它：请先停止字幕。",
                )),
            // Un llama-server d'un autre programme passe avant celui de voxbridge.
            LocalModel::LlamaCpp
                if matches!(
                    local_server::foreign_server_now(),
                    local_server::Foreign::Usable(_)
                ) =>
            {
                None
            }
            LocalModel::PocketLanguage(_) | LocalModel::PocketVoice(..) => None,
            LocalModel::LlamaCpp if self.dictation_translates() => Some(dictation_uses()),
            LocalModel::LlamaCpp => {
                if self.subtitles_translate_locally() {
                    Some(crate::i18n::tr!(
                        "Les sous-titres s'en servent : les arrêter d'abord.",
                        "The subtitles use it: stop them first.",
                        "字幕正在使用它：请先停止字幕。",
                    ))
                } else {
                    (self.assistant.busy() && self.triage_runs_d3_mini()).then_some(
                        crate::i18n::tr!(
                            "Le tri de l'assistant s'en sert : l'arrêter d'abord.",
                            "The assistant's triage uses it: stop it first.",
                            "助手的筛选正在使用它：请先停止。",
                        ),
                    )
                }
            }
        }
    }

    /// Le tri de l'assistant passe par le d3-mini que voxbridge lance.
    /// La dictée, activée, traduit avec Hy-MT3.
    fn dictation_translates(&self) -> bool {
        self.dictation.running()
            && usages::dictation_parts(&self.cfg, &self.chains).contains(&LocalPart::HyMt3)
    }

    fn triage_runs_d3_mini(&self) -> bool {
        usages::usages(&self.cfg, &self.chains)
            .iter()
            .any(|u| u.active && u.uses(LocalPart::D3Mini))
    }

    /// Où en est un modèle, pour une ligne « Télécharger » (Pocket : la voix
    /// choisie, qui apporte sa langue).
    pub(super) fn fetch_state(&mut self, model: LocalModel) -> Fetch {
        if let Some(dl) = self.local_models.downloads.get(&model) {
            let (file, done, total) = dl.progress.clone().unwrap_or_default();
            return Fetch::Running {
                fraction: (file != EXTRACTING && total > 0).then(|| done as f32 / total as f32),
                done: (file != EXTRACTING).then_some((done, total)),
            };
        }
        if self.local_model_present(model) {
            return Fetch::Present;
        }
        let busy_language = model.pocket_language().is_some_and(|language| {
            self.local_models
                .downloads
                .keys()
                .any(|m| m.pocket_language() == Some(language))
        });
        Fetch::Absent {
            size: model.sizes().map(|(download, _)| download),
            blocked: model.unusable(),
            busy: busy_language,
            error: self.local_models.errors.get(&model).cloned(),
        }
    }

    pub(super) fn cancel_local_download(&self, model: LocalModel) {
        if let Some(dl) = self.local_models.downloads.get(&model) {
            dl.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn start_local_download(&mut self, model: LocalModel, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx = ctx.clone();
        model.spawn_download(tx, cancel.clone(), Arc::new(move || super::wake(&ctx)));
        self.local_models.errors.remove(&model);
        self.local_models.notices.remove(&model);
        self.local_models.downloads.insert(
            model,
            Download {
                rx,
                cancel,
                progress: None,
            },
        );
    }

    /// Ligne d'un modèle local : état, Télécharger (tailles) ou Supprimer.
    /// « Supprimer … ? » : la suppression n'a lieu qu'après confirmation.
    pub(super) fn local_delete_modal(&mut self, ctx: &egui::Context) {
        use crate::i18n::tr;
        let Some(model) = self.local_models.confirm else {
            return;
        };
        let (_, removable) = self.local_models.status(model);
        // Variantes de Hibiki : fichiers communs. Une langue Pocket n'en a pas
        // (une voix plus légère qu'Estelle la rend seulement plus petite).
        let shared = model.pocket_language().is_none()
            && model.sizes().is_some_and(|(_, disk)| removable < disk);
        // Après suppression, la copie d'un autre programme sert à sa place.
        let foreign = match model {
            LocalModel::D3Mini => local_server::foreign_gguf(),
            LocalModel::LlamaCpp => match local_server::foreign_server_now() {
                local_server::Foreign::Usable(p) => Some(p),
                _ => None,
            },
            _ => None,
        };
        let title = model.title();
        let freed = crate::i18n::size(removable);
        let uses = self.uses();
        let pages = self.model_pages(model, &uses.list);
        let also = uses.also(|o| model_pages(&o.cfg, &o.chains, model, &o.list).is_some());
        let again = model.sizes().map(|(d, _)| crate::i18n::size(d));
        let answer = crate::kit::confirm(
            ctx,
            "supprimer-modele-local",
            &tr!(
                format!("Supprimer « {title} » ?"),
                format!("Delete “{title}”?"),
                format!("删除“{title}”？"),
            ),
            tr!("Supprimer", "Delete", "删除"),
            |ui| {
                crate::kit::modal_text(
                    ui,
                    &tr!(
                        format!("{freed} seront libérés sur le disque."),
                        format!("{freed} will be freed on disk."),
                        format!("将释放 {freed} 磁盘空间。"),
                    ),
                    false,
                );
                let after = match (&foreign, &again) {
                    (Some(path), _) => {
                        let path = home_relative(path);
                        tr!(
                            format!("La copie d'un autre programme servira ensuite ({path})."),
                            format!("Another program's copy will be used afterwards ({path})."),
                            format!("之后将使用其他程序的副本（{path}）。"),
                        )
                    }
                    (None, Some(size)) => tr!(
                        format!("Pour s'en servir de nouveau, il faudra le télécharger ({size})."),
                        format!("To use it again, you will have to download it ({size})."),
                        format!("如需再次使用，需要重新下载（{size}）。"),
                    ),
                    (None, None) => String::new(),
                };
                if !after.is_empty() {
                    crate::kit::modal_text(ui, &after, true);
                }
                if let Some(pages) = &pages
                    && foreign.is_none()
                {
                    crate::kit::modal_warning(
                        ui,
                        &tr!(
                            format!(
                                "En service dans : {pages}. Elles ne pourront plus s'en servir avant un nouveau téléchargement."
                            ),
                            format!(
                                "In use by: {pages}. They won't be able to use it until it is downloaded again."
                            ),
                            format!(
                                "正在使用它的功能：{pages}。重新下载之前，这些功能无法使用它。"
                            ),
                        ),
                    );
                }
                if let Some(also) = &also
                    && foreign.is_none()
                {
                    crate::kit::modal_warning(ui, also);
                }
                if shared {
                    crate::kit::modal_text(
                        ui,
                        tr!(
                            "Les fichiers communs avec l'autre version de Hibiki restent.",
                            "The files shared with the other Hibiki version stay.",
                            "与另一 Hibiki 版本共用的文件会保留。",
                        ),
                        true,
                    );
                }
            },
        );
        if answer == Some(true) {
            // Revérifié : un flux a pu démarrer pendant que la fenêtre était ouverte.
            let result = match self.local_model_in_use(model) {
                Some(reason) => Err(reason.to_owned()),
                None => model.remove(),
            };
            match result {
                Ok(freed) => {
                    self.local_models.errors.remove(&model);
                    let freed = crate::i18n::size(freed);
                    self.local_models.notices.insert(
                        model,
                        tr!(
                            format!("Supprimé : {freed} libérés."),
                            format!("Deleted: {freed} freed."),
                            format!("已删除：释放了 {freed}。"),
                        ),
                    );
                }
                Err(e) => {
                    self.local_models.errors.insert(model, e);
                }
            }
            self.local_model_changed(model);
        }
        if answer.is_some() {
            self.local_models.confirm = None;
        }
    }
}

/// Chemin court pour le tableau : au-delà de 48 caractères, les quatre
/// premiers éléments et le nom du fichier.
pub(super) fn short_path(path: &std::path::Path) -> String {
    let full = home_relative(path);
    let parts: Vec<&str> = full.split('/').collect();
    if full.chars().count() <= 48 || parts.len() <= 5 {
        return full;
    }
    format!("{}/…/{}", parts[..4].join("/"), parts[parts.len() - 1])
}

/// `~/…` pour un chemin du dossier personnel.
pub(super) fn home_relative(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").and_then(|h| path.strip_prefix(h).ok().map(|p| p.to_owned())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// [`VoxApp::model_pages`] pour d'autres réglages (`list` : leurs usages).
pub(super) fn model_pages(
    cfg: &AppConfig,
    chains: &Chains,
    model: LocalModel,
    list: &[usages::Usage],
) -> Option<String> {
    let list: Vec<usages::Usage> = list
        .iter()
        .filter(|u| match model {
            LocalModel::PocketVoice(l, v) => pocket_voice_serves(cfg, chains, u.name, l, v),
            _ => true,
        })
        .cloned()
        .collect();
    super::models_page::used_pages(&list, |e| {
        model.parts().iter().any(|part| e.parts.contains(part))
    })
}

/// La voix `voice` de Pocket en `language` est celle de l'usage `usage`
/// (son nom dans [`usages`]) de ces réglages : la traduction d'une appli (sa
/// langue d'arrivée et sa voix) ou la lecture (sa langue et sa voix). Les
/// autres voix téléchargées attendent qu'on les choisisse.
fn pocket_voice_serves(
    cfg: &AppConfig,
    chains: &Chains,
    usage: &str,
    language: Language,
    voice: &str,
) -> bool {
    let (lang, chosen) = match usage {
        usages::INCOMING => (
            &cfg.incoming.flow.target_lang,
            cfg.incoming.local_voice.clone(),
        ),
        usages::READING => (
            &cfg.reader.language,
            super::reading::reading_pocket_voice(cfg, chains),
        ),
        _ => return false,
    };
    Language::from_code(lang.as_str()) == Some(language) && voice == chosen
}

/// Pourquoi un modèle de la dictée en marche reste là.
fn dictation_uses() -> &'static str {
    crate::i18n::tr!(
        "La dictée s'en sert : la désactiver d'abord.",
        "Dictation uses it: turn dictation off first.",
        "听写正在使用它：请先关闭听写。",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_keep_their_program_and_file_name() {
        let home = std::env::var("HOME").unwrap();
        let gguf = format!(
            "{home}/.local/share/opencode-guard/models/ggml-org/d3-mini/vllm-d3-mini-Q4_K_M.gguf"
        );
        assert_eq!(
            short_path(std::path::Path::new(&gguf)),
            "~/.local/share/opencode-guard/…/vllm-d3-mini-Q4_K_M.gguf"
        );
        let server = format!("{home}/llama.cpp/build-cuda/bin/llama-server");
        assert_eq!(
            short_path(std::path::Path::new(&server)),
            "~/llama.cpp/build-cuda/bin/llama-server"
        );
    }
}
