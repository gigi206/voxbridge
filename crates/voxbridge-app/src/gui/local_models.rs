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

use eframe::egui::{self, RichText};
use voxbridge_core::config::{EngineKind, HibikiWeights, Lang, LocalVoice};
use voxbridge_core::usages::{self, LocalPart};
use voxbridge_fetch::{DownloadProgress, EXTRACTING, human_size};
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use crate::assistant::local_server;
use crate::subtitles::local_translation as hy_mt3;
use crate::weights_dl::{self, DownloadMsg};
use crate::{flows, local_voice, theme};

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

    pub(super) fn name(self) -> String {
        match self {
            LocalModel::Hibiki(w) => format!("poids Hibiki {}", w.label()),
            LocalModel::Voice(v) => format!("voix {}", v.label()),
            LocalModel::Asr(AsrModel::Nemotron) => "modèle Nemotron".to_owned(),
            LocalModel::Asr(AsrModel::Cohere) => "modèle Cohere Transcribe 2.0".to_owned(),
            LocalModel::Asr(AsrModel::CohereNano) => "modèle Cohere Transcribe 2.0 Nano".to_owned(),
            LocalModel::Asr(AsrModel::Silero) => "détecteur de parole Silero".to_owned(),
            LocalModel::Asr(AsrModel::Speakers) => "modèle d'empreinte de voix TitaNet".to_owned(),
            LocalModel::Asr(AsrModel::Diarizer) => {
                "modèle de suivi des voix Nemotron 3 Diarization".to_owned()
            }
            LocalModel::D3Mini => "modèle d3-mini".to_owned(),
            LocalModel::LlamaCpp => "serveur llama.cpp".to_owned(),
            LocalModel::HyMt3 => "modèle de traduction Hy-MT3".to_owned(),
            LocalModel::PocketLanguage(l) => format!("voix Pocket en {}", l.label()),
            LocalModel::PocketVoice(l, v) => format!(
                "voix Pocket {} en {}",
                voxbridge_pocket::voice_label(v),
                l.label()
            ),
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
                tr(
                    format!("Hibiki, version {version}"),
                    format!("Hibiki, version {version}"),
                    format!("Hibiki，版本 {version}"),
                )
            }
            LocalModel::Voice(LocalVoice::Pocket) => tr(
                "Voix Pocket, français",
                "Pocket voice, French",
                "Pocket 语音，法语",
            )
            .to_owned(),
            LocalModel::Voice(LocalVoice::Siwis) => {
                tr("Voix siwis", "siwis voice", "siwis 语音").to_owned()
            }
            LocalModel::Asr(AsrModel::Nemotron) => {
                tr("Écoute Nemotron", "Nemotron listening", "Nemotron 识别").to_owned()
            }
            LocalModel::Asr(AsrModel::Cohere) => tr(
                "Écoute Cohere Transcribe",
                "Cohere Transcribe listening",
                "Cohere Transcribe 识别",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::CohereNano) => tr(
                "Écoute Cohere Transcribe Nano",
                "Cohere Transcribe Nano listening",
                "Cohere Transcribe Nano 识别",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Silero) => tr(
                "Détection de la parole (Silero)",
                "Speech detection (Silero)",
                "语音检测（Silero）",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Speakers) => tr(
                "Empreinte de voix (TitaNet)",
                "Voice print (TitaNet)",
                "声纹（TitaNet）",
            )
            .to_owned(),
            LocalModel::Asr(AsrModel::Diarizer) => tr(
                "Suivi des voix (Nemotron 3 Diarization)",
                "Voice tracking (Nemotron 3 Diarization)",
                "说话人跟踪（Nemotron 3 Diarization）",
            )
            .to_owned(),
            LocalModel::D3Mini => tr("Modèle d3-mini", "d3-mini model", "d3-mini 模型").to_owned(),
            LocalModel::LlamaCpp => {
                tr("Serveur llama.cpp", "llama.cpp server", "llama.cpp 服务器").to_owned()
            }
            LocalModel::HyMt3 => {
                tr("Traduction Hy-MT3", "Hy-MT3 translation", "Hy-MT3 翻译").to_owned()
            }
            LocalModel::PocketLanguage(l) => {
                let lang = pocket_in(l);
                tr(
                    format!("Voix Pocket, {lang}"),
                    format!("Pocket voice, {lang}"),
                    format!("Pocket 语音，{lang}"),
                )
            }
            LocalModel::PocketVoice(l, v) => {
                let (lang, name) = (pocket_in(l), voxbridge_pocket::voice_label(v));
                tr(
                    format!("Voix Pocket {name}, {lang}"),
                    format!("Pocket voice {name}, {lang}"),
                    format!("Pocket 语音 {name}，{lang}"),
                )
            }
        }
    }

    /// Article et pronom accordés : « les poids… » / « la voix… ».
    fn the(self) -> (&'static str, &'static str) {
        match self {
            LocalModel::Hibiki(_) => ("les", "les"),
            LocalModel::Voice(_) | LocalModel::PocketLanguage(_) | LocalModel::PocketVoice(..) => {
                ("la", "la")
            }
            LocalModel::Asr(_) | LocalModel::D3Mini | LocalModel::LlamaCpp | LocalModel::HyMt3 => {
                ("le", "le")
            }
        }
    }

    /// « supprimés » / « supprimée ».
    fn removed(self) -> &'static str {
        match self {
            LocalModel::Hibiki(_) => "supprimés",
            LocalModel::Voice(_) | LocalModel::PocketLanguage(_) | LocalModel::PocketVoice(..) => {
                "supprimée"
            }
            LocalModel::Asr(_) | LocalModel::D3Mini | LocalModel::LlamaCpp | LocalModel::HyMt3 => {
                "supprimé"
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
    fn source(self) -> Option<&'static str> {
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
            LocalModel::LlamaCpp => Some("GitHub, llama.cpp officiel b11815, version Vulkan (MIT)"),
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
    fn foreign(self) -> Option<(PathBuf, bool)> {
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
                .ok_or_else(|| "dossier personnel introuvable".to_owned())
                .and_then(|d| voxbridge_fetch::remove_install(&d)),
            LocalModel::LlamaCpp => local_server::own_server_dir()
                .ok_or_else(|| "dossier personnel introuvable".to_owned())
                .and_then(|d| voxbridge_fetch::remove_install(&d)),
            LocalModel::HyMt3 => hy_mt3::own_gguf_dir()
                .ok_or_else(|| "dossier personnel introuvable".to_owned())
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

/// Langue et voix Pocket réglées ensemble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PocketChoice {
    /// Lecture à voix haute.
    Reader,
}

impl VoxApp {
    fn pocket_fields(&mut self, choice: PocketChoice) -> (&mut Lang, &mut String) {
        match choice {
            PocketChoice::Reader => (
                &mut self.cfg.reader.language,
                &mut self.cfg.reader.pocket_voice,
            ),
        }
    }

    /// Voix Pocket choisie (langue et voix), si la langue en a une.
    pub(super) fn pocket_model(&mut self, choice: PocketChoice) -> Option<LocalModel> {
        let (lang, voice) = self.pocket_fields(choice);
        LocalModel::pocket_voice(lang, voice)
    }

    /// Les sept langues de Pocket ; « Télécharger » juste dessous quand la
    /// langue manque (son modèle et la voix choisie, d'un coup). Une autre
    /// langue choisie prend la voix dont c'est la langue d'origine.
    pub(super) fn pocket_language_cell(
        &mut self,
        ui: &mut egui::Ui,
        choice: PocketChoice,
        id: &str,
    ) {
        ui.vertical(|ui| {
            let (lang, voice) = self.pocket_fields(choice);
            let before = Language::from_code(lang.as_str());
            super::languages::lang_combo_among(
                ui,
                id,
                lang,
                &voxbridge_core::config::POCKET_LANGUAGES,
            );
            let after = Language::from_code(lang.as_str());
            if let Some(language) = after
                && after != before
            {
                *voice = voxbridge_pocket::native_voice(language).to_owned();
            }
            if let Some(model @ LocalModel::PocketVoice(language, _)) = self.pocket_model(choice)
                && !voxbridge_pocket::language_installed(language)
            {
                self.local_model_row(ui, model);
            }
        });
    }

    /// Les 27 voix Pocket ; « Télécharger » ou « Supprimer » dessous une fois
    /// la langue là.
    pub(super) fn pocket_voice_cell(&mut self, ui: &mut egui::Ui, choice: PocketChoice, id: &str) {
        ui.vertical(|ui| {
            let (lang, chosen) = self.pocket_fields(choice);
            let language = Language::from_code(lang.as_str());
            egui::ComboBox::from_id_salt(id)
                .width(theme::field_width(ui))
                .selected_text(pocket_voice_label(chosen))
                .height(320.0)
                .show_ui(ui, |ui| {
                    for voice in voices_for(language) {
                        let here = language
                            .is_some_and(|l| voxbridge_pocket::installed(l, voice).is_some());
                        let label = if here {
                            format!("{} · téléchargée", pocket_voice_label(voice))
                        } else {
                            pocket_voice_label(voice)
                        };
                        ui.selectable_value(chosen, voice.to_owned(), label);
                    }
                })
                .response
                .on_hover_text(
                    "Chaque voix vient d'un locuteur d'une langue (indiquée) : elle parle \
                     les sept, avec l'accent de son locuteur. Chacune se télécharge à part.",
                );
            if let Some(model @ LocalModel::PocketVoice(language, _)) = self.pocket_model(choice)
                && voxbridge_pocket::language_installed(language)
            {
                self.local_model_row(ui, model);
            }
        });
    }
}

impl VoxApp {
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
        match model {
            LocalModel::Hibiki(_) => self.refresh_hibiki_present(true),
            // L'onglet Assistant relit ce que voxbridge peut lancer.
            LocalModel::D3Mini | LocalModel::LlamaCpp => self.assistant.local_files_changed(),
            _ => {}
        }
    }

    /// Modèle présent (celui de voxbridge, ou d'un autre programme réutilisé).
    pub(super) fn local_model_present(&mut self, model: LocalModel) -> bool {
        model.foreign().is_some() || self.local_models.status(model).0
    }

    /// Raison pour laquelle le modèle ne peut pas être supprimé maintenant.
    fn local_model_in_use(&self, model: LocalModel) -> Option<&'static str> {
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
            return Some("le son d'une appli est traduit avec : l'arrêter d'abord");
        }
        // Voix Pocket de la lecture à voix haute : sa langue et sa voix.
        let reader = &self.cfg.reader;
        let reading_voice = model.pocket_language().is_some_and(|l| {
            Some(l) == Language::from_code(reader.language.as_str())
                && match model {
                    LocalModel::PocketVoice(_, v) => v == reader.pocket_voice,
                    _ => true,
                }
        });
        if reading_voice && self.reading.running() {
            return Some("une lecture est en cours : l'arrêter d'abord");
        }
        match model {
            // Le flux tourne avec les poids choisis à son démarrage : aucune
            // variante n'est supprimée pendant qu'Hibiki traduit.
            LocalModel::Hibiki(_) => (self.outgoing.running()
                && self.cfg.outgoing.flow.engine == EngineKind::Hibiki)
                .then_some("Hibiki traduit en ce moment : l'arrêter d'abord"),
            LocalModel::Voice(_) => self
                .reading
                .running()
                .then_some("une lecture est en cours : l'arrêter d'abord"),
            LocalModel::Asr(m) => {
                let used = usages::dictation_parts(&self.cfg.dictation).contains(&model.part());
                if self.dictation.running() && used {
                    Some("la dictée s'en sert : la désactiver d'abord")
                } else {
                    self.subtitles_use(m)
                        .then_some("les sous-titres s'en servent : les arrêter d'abord")
                }
            }
            LocalModel::D3Mini => (self.assistant.busy() && self.triage_runs_d3_mini())
                .then_some("le tri de l'assistant s'en sert : l'arrêter d'abord"),
            LocalModel::HyMt3 => self
                .subtitles_translate_locally()
                .then_some("les sous-titres s'en servent : les arrêter d'abord"),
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
            LocalModel::LlamaCpp => {
                if self.subtitles_translate_locally() {
                    Some("les sous-titres s'en servent : les arrêter d'abord")
                } else {
                    (self.assistant.busy() && self.triage_runs_d3_mini())
                        .then_some("le tri de l'assistant s'en sert : l'arrêter d'abord")
                }
            }
        }
    }

    /// Le tri de l'assistant passe par le d3-mini que voxbridge lance.
    fn triage_runs_d3_mini(&self) -> bool {
        usages::usages(&self.cfg)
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
        model.spawn_download(tx, cancel.clone(), Arc::new(move || ctx.request_repaint()));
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
    pub(super) fn local_model_row(&mut self, ui: &mut egui::Ui, model: LocalModel) {
        if let Some((path, checked)) = model.foreign() {
            foreign_row(ui, &path, checked);
            return;
        }
        let (present, removable) = self.local_models.status(model);
        let in_use = self.local_model_in_use(model);
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                if let Some(dl) = self.local_models.downloads.get(&model) {
                    let (file, done, total) = dl.progress.clone().unwrap_or_default();
                    if file == EXTRACTING {
                        theme::progress(ui, None, "extraction…");
                    } else {
                        let fraction = (total > 0).then(|| done as f32 / total as f32);
                        let text = if total > 0 {
                            format!("{} / {}", human_size(done), human_size(total))
                        } else {
                            "connexion…".to_owned()
                        };
                        theme::progress(ui, fraction, &text);
                    }
                    if ui.small_button("annuler").clicked() {
                        dl.cancel.store(true, Ordering::Relaxed);
                    }
                } else if present {
                    theme::pill(ui, theme::col::success(), "présent");
                    let button = theme::danger_button(ui, in_use.is_none(), "Supprimer")
                        .on_hover_text(format!("libère {} sur le disque", human_size(removable)))
                        .on_disabled_hover_text(in_use.unwrap_or_default());
                    if button.clicked() {
                        self.local_models.confirm = Some(model);
                    }
                } else {
                    theme::pill(ui, theme::col::warning(), "absent");
                    let label = match model.sizes() {
                        Some((download, disk)) => format!(
                            "Télécharger ({}, {} sur le disque)",
                            human_size(download),
                            human_size(disk)
                        ),
                        None => "Télécharger".to_owned(),
                    };
                    // Un seul téléchargement à la fois par langue Pocket (même dossier).
                    let unusable = model.unusable().or_else(|| {
                        let language = model.pocket_language()?;
                        self.local_models
                            .downloads
                            .keys()
                            .any(|m| m.pocket_language() == Some(language))
                            .then(|| {
                                format!(
                                    "un téléchargement de la voix en {} est en cours",
                                    language.label()
                                )
                            })
                    });
                    let button = ui
                        .add_enabled(
                            model.sizes().is_some() && unusable.is_none(),
                            egui::Button::new(label),
                        )
                        .on_hover_text(match model.source() {
                            Some(source) => format!(
                                "{source} ; téléchargement vérifié (SHA-256), place libre contrôlée"
                            ),
                            None => {
                                "téléchargement vérifié (SHA-256), place libre contrôlée".into()
                            }
                        })
                        .on_disabled_hover_text(
                            unusable
                                .unwrap_or_else(|| "voxbridge a été compilé sans Hibiki".into()),
                        );
                    if button.clicked() {
                        self.start_local_download(model, ui.ctx());
                    }
                }
            });
            if let Some(e) = self.local_models.errors.get(&model) {
                theme::callout(ui, theme::col::error(), &format!("{} : {e}", model.name()));
            }
            if let Some(notice) = self.local_models.notices.get(&model) {
                ui.label(theme::hint(notice));
            }
        });
    }

    /// « Supprimer … ? » : la suppression n'a lieu qu'après confirmation.
    pub(super) fn local_delete_modal(&mut self, ctx: &egui::Context) {
        let Some(model) = self.local_models.confirm else {
            return;
        };
        let (_, removable) = self.local_models.status(model);
        // Variantes de Hibiki : fichiers communs. Une langue Pocket n'en a pas
        // (une voix plus légère qu'Estelle la rend seulement plus petite).
        let shared = model.pocket_language().is_none()
            && model.sizes().is_some_and(|(_, disk)| removable < disk);
        let response = egui::Modal::new(egui::Id::new("supprimer-modele-local")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(format!("Supprimer {} {} ?", model.the().0, model.name()))
                    .font(theme::semibold(16.0))
                    .color(theme::col::text()),
            );
            let download = model
                .sizes()
                .map_or(String::new(), |(d, _)| format!(" ({})", human_size(d)));
            // Après suppression, la copie d'un autre programme sert à sa place.
            let foreign = match model {
                LocalModel::D3Mini => local_server::foreign_gguf(),
                LocalModel::LlamaCpp => match local_server::foreign_server_now() {
                    local_server::Foreign::Usable(p) => Some(p),
                    _ => None,
                },
                _ => None,
            };
            ui.label(theme::sub(match foreign {
                Some(path) => format!(
                    "{} seront libérés sur le disque ; la copie d'un autre programme ({}) \
                     servira ensuite.",
                    human_size(removable),
                    path.display()
                ),
                None => format!(
                    "{} seront libérés sur le disque. Il faudra {} télécharger de \
                     nouveau{download} pour s'en servir.",
                    human_size(removable),
                    model.the().1
                ),
            }));
            if shared {
                ui.label(theme::hint(
                    "Les fichiers partagés avec l'autre variante (Mimi, tokenizer) restent.",
                ));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let delete = theme::danger_button(ui, true, "Supprimer").clicked();
                let cancel = ui.button("Annuler").clicked();
                (delete, cancel)
            })
            .inner
        });
        let (delete, cancel) = response.inner;
        if delete {
            // Revérifié : un flux a pu démarrer pendant que la fenêtre était ouverte.
            let result = match self.local_model_in_use(model) {
                Some(reason) => Err(reason.to_owned()),
                None => model.remove(),
            };
            match result {
                Ok(freed) => {
                    self.local_models.errors.remove(&model);
                    self.local_models.notices.insert(
                        model,
                        format!(
                            "{} {} : {} libérés",
                            model.name(),
                            model.removed(),
                            human_size(freed)
                        ),
                    );
                }
                Err(e) => {
                    self.local_models.errors.insert(model, e);
                }
            }
            self.local_model_changed(model);
        }
        // Échap ou clic hors de la fenêtre : annulation.
        if delete || cancel || response.should_close() {
            self.local_models.confirm = None;
        }
    }
}

/// Fichier d'un autre programme : réutilisé tel quel, jamais supprimé ici.
fn foreign_row(ui: &mut egui::Ui, path: &std::path::Path, checked: bool) {
    ui.horizontal(|ui| {
        if checked {
            theme::pill(ui, theme::col::success(), "trouvé");
        } else {
            theme::pill(ui, theme::col::text_faint(), "vérification…");
        }
        ui.label(theme::hint(short_path(path)))
            .on_hover_text(format!(
                "{} : fichier d'un autre programme, réutilisé tel quel, jamais supprimé ici",
                home_relative(path)
            ));
    });
}

/// Chemin court pour le tableau : au-delà de 48 caractères, les quatre
/// premiers éléments et le nom du fichier.
fn short_path(path: &std::path::Path) -> String {
    let full = home_relative(path);
    let parts: Vec<&str> = full.split('/').collect();
    if full.chars().count() <= 48 || parts.len() <= 5 {
        return full;
    }
    format!("{}/…/{}", parts[..4].join("/"), parts[parts.len() - 1])
}

/// `~/…` pour un chemin du dossier personnel.
fn home_relative(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").and_then(|h| path.strip_prefix(h).ok().map(|p| p.to_owned())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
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
