//! Modèles locaux (poids Hibiki, voix, reconnaissance vocale, d3-mini
//! du tri et son serveur llama.cpp, bibliothèques de NVIDIA) : présence,
//! Télécharger ou Supprimer à côté de leur choix. La suppression demande
//! confirmation et n'est pas proposée pendant que le modèle sert ; la place
//! libérée ne compte pas les fichiers partagés avec une autre variante (liens
//! physiques).
//! d3-mini, llama.cpp ou CUDA d'un autre programme est réutilisé tel quel (rien
//! à télécharger, jamais supprimé ici).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui;
use voxbridge_core::catalog::{Chains, EngineId, Pick};
use voxbridge_core::config::{
    AppConfig, EngineKind, HibikiWeights, Lang, LocalVoice, ServiceConfig, Side,
};
use voxbridge_core::usages::{self, LocalPart};
use voxbridge_core::workflow::{Kind, Workflow};
use voxbridge_core::{local_decision, local_translation};
use voxbridge_fetch::{DownloadProgress, EXTRACTING, Old, Place};
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::piper;

use super::VoxApp;
use super::chain::card_trouble;
use super::profiles::Other;
use crate::assistant::local_server;
use crate::i18n::{self, tr};
use crate::kit::{self, Button};
use crate::language_names::pocket_language;
use crate::nvidia::{self, Copies, Libraries};
use crate::subtitles::local_translation as hy_mt3;
use crate::theme::{pal, regular};
use crate::weights_dl::{self, DownloadMsg};
use crate::{gpu, llama, local_voice};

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
    /// CUDA, pour Hibiki et le suivi des voix sur la carte graphique.
    NvidiaLibraries,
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

    /// Nom court dans la langue de l'interface.
    pub(super) fn title(self) -> String {
        match self {
            LocalModel::Hibiki(w) => {
                let version = match w {
                    HibikiWeights::Q8 => "q8",
                    HibikiWeights::Q6k => "q6k",
                };
                tr!("local_models.hibiki_version")
            }
            LocalModel::Voice(LocalVoice::Pocket) => {
                tr!("local_models.pocket_voice_french").to_owned()
            }
            LocalModel::Voice(LocalVoice::Siwis) => tr!("common.siwis_voice").to_owned(),
            LocalModel::Asr(AsrModel::Nemotron) => {
                tr!("local_models.nemotron_listening").to_owned()
            }
            LocalModel::Asr(AsrModel::Cohere) => {
                tr!("local_models.cohere_transcribe_listening").to_owned()
            }
            LocalModel::Asr(AsrModel::CohereNano) => {
                tr!("local_models.cohere_transcribe_nano_listening").to_owned()
            }
            LocalModel::Asr(AsrModel::Silero) => {
                tr!("local_models.speech_detection_silero").to_owned()
            }
            LocalModel::Asr(AsrModel::Speakers) => {
                tr!("local_models.voice_print_titanet").to_owned()
            }
            LocalModel::Asr(AsrModel::Diarizer) => {
                tr!("local_models.voice_tracking_nemotron_3_diarization").to_owned()
            }
            LocalModel::D3Mini => tr!("local_models.d3_mini_model").to_owned(),
            LocalModel::LlamaCpp => tr!("local_models.llama_cpp_server").to_owned(),
            LocalModel::NvidiaLibraries => nvidia::title(),
            LocalModel::HyMt3 => tr!("local_models.hy_mt3_translation").to_owned(),
            LocalModel::PocketLanguage(l) => {
                let lang = pocket_language(l);
                tr!("local_models.pocket_voice")
            }
            LocalModel::PocketVoice(l, v) => {
                let (lang, name) = (pocket_language(l), voxbridge_pocket::voice_label(v));
                tr!("local_models.pocket_voice_2")
            }
        }
    }

    /// Version que voxbridge télécharge, telle que ses auteurs la donnent ;
    /// aucune s'ils n'en donnent pas ([`LocalModel::revision`]) ou si son nom
    /// la dit déjà.
    pub(super) fn version(self) -> Option<&'static str> {
        match self {
            LocalModel::Asr(m) => m.version(),
            LocalModel::Voice(LocalVoice::Siwis) => piper::version(),
            LocalModel::LlamaCpp => Some(llama::version()),
            LocalModel::Hibiki(_)
            | LocalModel::Voice(LocalVoice::Pocket)
            | LocalModel::D3Mini
            | LocalModel::NvidiaLibraries
            | LocalModel::HyMt3
            | LocalModel::PocketLanguage(_)
            | LocalModel::PocketVoice(..) => None,
        }
    }

    /// Révision de son dépôt Hugging Face, abrégée comme là-bas, pour ceux que
    /// leurs auteurs ne numérotent pas.
    fn revision(self) -> Option<&'static str> {
        let revision = match self {
            LocalModel::Hibiki(w) => weights_dl::revision(w)?,
            LocalModel::D3Mini => local_decision::GGUF_REVISION,
            LocalModel::HyMt3 => local_translation::GGUF_REVISION,
            LocalModel::Voice(LocalVoice::Pocket)
            | LocalModel::PocketLanguage(_)
            | LocalModel::PocketVoice(..) => voxbridge_pocket::REVISION,
            LocalModel::Voice(LocalVoice::Siwis)
            | LocalModel::Asr(_)
            | LocalModel::LlamaCpp
            | LocalModel::NvidiaLibraries => return None,
        };
        revision.get(..7)
    }

    /// Il a sa place ici : les bibliothèques de NVIDIA ne servent qu'à
    /// l'AppImage.
    pub(super) fn offered(self) -> bool {
        self != LocalModel::NvidiaLibraries || nvidia::libraries() != Libraries::Apart
    }

    /// Modèles à télécharger pour cette pièce (le serveur llama.cpp avec
    /// son modèle, les bibliothèques de NVIDIA avec Hibiki).
    pub(super) fn of_part(part: LocalPart) -> Vec<LocalModel> {
        match part {
            LocalPart::Hibiki(w) => [LocalModel::Hibiki(w), LocalModel::NvidiaLibraries]
                .into_iter()
                .filter(|m| m.offered())
                .collect(),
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
            LocalModel::NvidiaLibraries => LocalPart::Hibiki(HibikiWeights::default()),
            LocalModel::HyMt3 => LocalPart::HyMt3,
            LocalModel::PocketLanguage(l) | LocalModel::PocketVoice(l, _) => {
                usages::pocket_part(&Lang::new(l.code()))
            }
        }
    }

    /// Usages servis : llama.cpp sert d3-mini et Hy-MT3 ; les bibliothèques de
    /// NVIDIA, Hibiki si le pilote lui suffit et, une fois là, le suivi des
    /// voix (qui s'en passe) s'il est demandé sur la carte.
    pub(super) fn parts(self, cfg: &AppConfig) -> Vec<LocalPart> {
        let voices = cfg.subtitles.speakers_gpu && nvidia::libraries() != Libraries::Missing;
        match self {
            LocalModel::LlamaCpp => vec![LocalPart::D3Mini, LocalPart::HyMt3],
            LocalModel::NvidiaLibraries => HibikiWeights::ALL
                .map(LocalPart::Hibiki)
                .into_iter()
                .filter(|_| gpu::hibiki_driver().is_ok())
                .chain(voices.then_some(LocalPart::Diarizer))
                .collect(),
            other => vec![other.part()],
        }
    }

    /// Ses dossiers, copies de voxbridge seulement (celles d'un autre
    /// programme : [`LocalModel::foreign`]) ; aucun pour une voix de Pocket,
    /// rangée dans celui de sa langue.
    fn place(self) -> Option<Place> {
        match self {
            LocalModel::Hibiki(w) => weights_dl::place(w),
            LocalModel::Voice(v) => local_voice::place(v),
            LocalModel::Asr(m) => m.place(),
            LocalModel::D3Mini => local_server::GGUF.place(),
            LocalModel::LlamaCpp => llama::place(),
            LocalModel::NvidiaLibraries => nvidia::place(),
            LocalModel::HyMt3 => hy_mt3::GGUF.place(),
            LocalModel::PocketLanguage(l) => voxbridge_pocket::place(l),
            LocalModel::PocketVoice(..) => None,
        }
    }

    /// Dossier où il s'écrit (une voix Pocket : celui de sa langue).
    fn dir(self) -> Option<PathBuf> {
        let place = match self {
            LocalModel::PocketVoice(l, _) => voxbridge_pocket::place(l),
            _ => self.place(),
        };
        place.map(|p| p.dir().to_owned())
    }

    /// Ce que voxbridge en a sur le disque.
    fn on_disk(self) -> OnDisk {
        if let LocalModel::PocketVoice(l, v) = self {
            let present = voxbridge_pocket::installed(l, v).is_some();
            return OnDisk {
                present,
                size: if present {
                    voxbridge_pocket::sizes(l, v).1
                } else {
                    0
                },
                old: None,
            };
        }
        self.place().map_or_else(OnDisk::default, |place| OnDisk {
            present: place.installed().is_some(),
            size: place.size(),
            old: place.old(),
        })
    }

    /// À télécharger, puis occupé sur le disque une fois installé (octets).
    pub(super) fn sizes(self) -> Option<(u64, u64)> {
        match self {
            // Fichiers posés tels quels : même taille sur le disque.
            LocalModel::Hibiki(w) => weights_dl::download_size(w).map(|s| (s, s)),
            LocalModel::Voice(v) => Some(local_voice::sizes(v)),
            LocalModel::Asr(m) => Some(m.sizes()),
            LocalModel::D3Mini => Some(local_server::GGUF.sizes()),
            LocalModel::LlamaCpp => Some(llama::SERVER_SIZES),
            LocalModel::NvidiaLibraries => nvidia::sizes(),
            LocalModel::HyMt3 => Some(hy_mt3::GGUF.sizes()),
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

    /// Octets qu'il faut en plus de ceux du téléchargement : une archive est
    /// extraite à côté d'elle-même (les autres fichiers sont posés tels
    /// quels, à la même taille).
    fn unpacked(self) -> u64 {
        match self.sizes() {
            Some((download, disk)) if download != disk => disk,
            _ => 0,
        }
    }

    /// Octets à écrire pour l'avoir, `started` étant déjà là d'un
    /// téléchargement arrêté.
    fn to_write(self, started: u64) -> u64 {
        // L'autre variante a déjà les fichiers communs.
        if let LocalModel::Hibiki(w) = self
            && let Some(left) = weights_dl::to_write(w)
        {
            return left;
        }
        let download = self.sizes().map_or(0, |(download, _)| download);
        download.saturating_sub(started) + self.unpacked()
    }

    /// Ce qui empêche de s'en servir sur cette machine (rien à télécharger
    /// pour rien).
    pub(super) fn unusable(self) -> Option<String> {
        let weights = match self {
            LocalModel::Hibiki(w) => w,
            // Le suivi des voix tient sur une carte trop petite pour Hibiki.
            LocalModel::NvidiaLibraries => {
                return gpu::card_here()
                    .and_then(|()| gpu::card_code())
                    .and_then(|()| gpu::voices_driver())
                    .err();
            }
            _ => HibikiWeights::default(),
        };
        card_trouble(&self.card_engine()?, weights)
    }

    /// Moteur dont la demande à la carte vaut pour ce modèle ; `None` : il
    /// s'en passe. llama.cpp sert d3-mini et Hy-MT3 : le moins exigeant des
    /// deux suffit.
    fn card_engine(self) -> Option<EngineId> {
        match self {
            LocalModel::Hibiki(_) | LocalModel::NvidiaLibraries => Some(EngineId::Hibiki),
            LocalModel::D3Mini => Some(EngineId::D3Mini),
            LocalModel::LlamaCpp | LocalModel::HyMt3 => Some(EngineId::HyMt3),
            LocalModel::Voice(_)
            | LocalModel::Asr(_)
            | LocalModel::PocketLanguage(_)
            | LocalModel::PocketVoice(..) => None,
        }
    }

    /// D'où vient le téléchargement, quand ce n'est pas dit ailleurs, et la
    /// révision de ceux que rien d'autre ne distingue d'une mise à jour.
    pub(super) fn source(self) -> Option<Cow<'static, str>> {
        if self == LocalModel::LlamaCpp {
            let version = llama::version();
            return Some(tr!("local_models.github_official_llama_cpp").into());
        }
        let source = match self {
            LocalModel::Hibiki(HibikiWeights::Q8) => {
                Some("Hugging Face, kyutai/hibiki-1b-rs-q8 (CC-BY 4.0)")
            }
            LocalModel::Hibiki(HibikiWeights::Q6k) => {
                Some("Hugging Face, kyutai/hibiki-1b-rs-q6k (CC-BY 4.0)")
            }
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
            LocalModel::NvidiaLibraries => Some("PyPI, NVIDIA CUDA (NVIDIA EULA)"),
            LocalModel::HyMt3 => Some("Hugging Face, tencent/Hy-MT3-1.8B-GGUF (Apache-2.0)"),
            LocalModel::Voice(LocalVoice::Pocket)
            | LocalModel::PocketLanguage(_)
            | LocalModel::PocketVoice(..) => {
                Some("Hugging Face, kyutai/pocket-tts-without-voice-cloning (CC-BY 4.0)")
            }
            _ => None,
        }?;
        Some(match self.revision() {
            Some(revision) => tr!("local_models.at_revision").into(),
            None => source.into(),
        })
    }

    /// Fichier d'un autre programme réutilisé tel quel, quand voxbridge n'a
    /// pas le sien ; faux : encore en vérification. Un `llama-server` qui ne
    /// voit pas la carte NVIDIA ne compte pas : celui de voxbridge se
    /// télécharge à sa place.
    pub(super) fn foreign(self) -> Option<(PathBuf, bool)> {
        match self {
            LocalModel::D3Mini if local_server::GGUF.path().is_none() => {
                local_server::foreign_gguf().map(|p| (p, true))
            }
            LocalModel::LlamaCpp if llama::own_server().is_none() => {
                match llama::foreign_server_now() {
                    llama::Foreign::Usable(p) | llama::Foreign::Aside(p) => Some((p, true)),
                    llama::Foreign::Checking(p) => Some((p, false)),
                    llama::Foreign::None => None,
                }
            }
            LocalModel::NvidiaLibraries if !nvidia::installed() => {
                nvidia::foreign().map(|p| (p.to_owned(), true))
            }
            _ => None,
        }
    }

    fn remove(self, what: Delete) -> Result<u64, String> {
        if let LocalModel::PocketVoice(l, v) = self {
            return voxbridge_pocket::remove_voice(l, v);
        }
        let place = self.place().ok_or_else(crate::i18n::no_home)?;
        match what {
            Delete::All => place.remove(),
            Delete::Old => place.remove_old(),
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
                local_server::GGUF.download(progress, cancel)
            }),
            LocalModel::LlamaCpp => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                llama::download_server(progress, cancel)
            }),
            LocalModel::NvidiaLibraries => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                nvidia::download(progress, cancel)
            }),
            LocalModel::HyMt3 => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                hy_mt3::GGUF.download(progress, cancel)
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

impl Fetch {
    /// Peut se lancer d'ici : taille connue, rien ne l'en empêche.
    pub(super) fn startable(&self) -> bool {
        matches!(
            self,
            Self::Absent {
                blocked: None,
                busy: false,
                size: Some(_),
                ..
            }
        )
    }

    /// Octets à télécharger pour ce modèle, s'il peut l'être.
    pub(super) fn missing_bytes(&self) -> u64 {
        match self {
            Self::Absent {
                size: Some(size),
                blocked: None,
                ..
            } => *size,
            _ => 0,
        }
    }

    pub(super) fn running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }
}

/// Où en est un téléchargement : ses octets, ou rien pendant l'extraction.
pub(super) fn progress_text(done: Option<(u64, u64)>) -> String {
    match done {
        None => tr!("models_page.unpacking").to_owned(),
        Some((_, 0)) => tr!("common.connecting").to_owned(),
        Some((done, total)) => format!("{} / {}", i18n::size(done), i18n::size(total)),
    }
}

struct Download {
    rx: mpsc::Receiver<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    /// Le disque où il s'écrit ([`voxbridge_fetch::disk_of`]).
    disk: Option<u64>,
    /// Octets à écrire à son départ, dont `unpacked` pour l'extraction.
    to_write: u64,
    unpacked: u64,
    progress: Option<(String, u64, u64)>,
}

impl Download {
    /// Octets encore à écrire.
    fn left(&self) -> u64 {
        match &self.progress {
            None => self.to_write,
            Some((file, ..)) if file == EXTRACTING => self.unpacked,
            Some((_, done, total)) => total.saturating_sub(*done) + self.unpacked,
        }
    }

    /// Lit ce qui est arrivé ; rend le résultat s'il est fini, un fil mort
    /// compris.
    fn drain(&mut self) -> Option<Result<(), String>> {
        loop {
            match self.rx.try_recv() {
                Ok(DownloadMsg::Progress { file, done, total }) => {
                    self.progress = Some((file, done, total));
                }
                Ok(DownloadMsg::Done(result)) => return Some(result),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Some(Err(i18n::stopped_unexpectedly().to_owned()));
                }
            }
        }
    }
}

/// La licence des bibliothèques de NVIDIA, dans la fenêtre qui la fait
/// accepter : dite, ou affichée en entier. Illisible, elle ne s'accepte pas.
enum Licence {
    Named,
    Read(Result<String, String>),
}

/// Ce que voxbridge a d'un modèle sur le disque.
#[derive(Default)]
struct OnDisk {
    /// Complet : la version attendue, ou une précédente qui sert encore.
    present: bool,
    /// Place de la version attendue, téléchargement commencé compris.
    size: u64,
    old: Option<Old>,
}

impl OnDisk {
    /// Une version précédente sert, faute de la nouvelle.
    fn outdated(&self) -> bool {
        self.old.as_ref().is_some_and(|old| old.serves)
    }

    /// Tout ce qu'il occupe, anciennes versions comprises.
    fn taken(&self) -> u64 {
        self.size + self.old.as_ref().map_or(0, |old| old.size)
    }

    /// Reste d'un téléchargement arrêté : voir [`LocalModels::leftover`].
    fn leftover(&self) -> u64 {
        if self.present && !self.outdated() {
            0
        } else {
            self.size
        }
    }
}

/// Ce que « Supprimer » efface d'un modèle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delete {
    All,
    /// L'ancienne version : celle qui sert reste.
    Old,
}

#[derive(Default)]
pub(super) struct LocalModels {
    downloads: HashMap<LocalModel, Download>,
    /// Présence et place libérable, relues après un téléchargement ou une
    /// suppression.
    status: HashMap<LocalModel, OnDisk>,
    errors: HashMap<LocalModel, String>,
    /// « supprimés : 1,5 Go libérés ».
    notices: HashMap<LocalModel, String>,
    /// Modèle dont la suppression attend confirmation.
    confirm: Option<(LocalModel, Delete)>,
    /// La licence de NVIDIA attend d'être acceptée, avant le téléchargement.
    licence: Option<Licence>,
    /// Téléchargements finis et suppressions depuis le lancement.
    changes: u64,
}

impl LocalModels {
    fn status(&mut self, model: LocalModel) -> &OnDisk {
        self.status.entry(model).or_insert_with(|| model.on_disk())
    }

    pub(super) fn present(&mut self, model: LocalModel) -> bool {
        self.status(model).present
    }

    /// Place libérée en le supprimant, ancienne version comprise.
    pub(super) fn removable(&mut self, model: LocalModel) -> u64 {
        self.status(model).taken()
    }

    /// Place que prennent ces modèles ; les fichiers communs aux variantes
    /// d'Hibiki, qu'aucune ne libère seule, comptés une fois.
    pub(super) fn taken(&mut self, models: &[LocalModel]) -> u64 {
        let (mut total, mut shared) = (0, 0);
        for &model in models {
            let disk = self.status(model);
            total += disk.taken();
            if matches!(model, LocalModel::Hibiki(_)) && disk.present && !disk.outdated() {
                let whole = model.sizes().map_or(0, |(_, whole)| whole);
                shared = shared.max(whole.saturating_sub(disk.size));
            }
        }
        total + shared
    }

    /// Octets d'un téléchargement commencé d'un modèle absent, ou de sa mise
    /// à jour : à reprendre ou à supprimer.
    pub(super) fn leftover(&mut self, model: LocalModel) -> u64 {
        self.status(model).leftover()
    }

    /// Une ancienne version, que son téléchargement remplacerait.
    pub(super) fn old(&mut self, model: LocalModel) -> Option<Old> {
        self.status(model).old.clone()
    }

    /// Octets que les téléchargements en cours ont encore à écrire sur `disk`.
    fn still_coming(&self, disk: Option<u64>) -> u64 {
        let here = self.downloads.values().filter(|dl| dl.disk == disk);
        here.map(Download::left).sum()
    }

    /// Refuse un téléchargement de `size` octets sur `disk` si `room` dit qu'il
    /// n'y tient pas avec ceux en cours.
    fn fits(
        &self,
        size: u64,
        disk: Option<u64>,
        room: impl Fn(u64) -> Result<(), String>,
    ) -> Result<(), String> {
        room(self.still_coming(disk) + size)
    }

    /// Un autre téléchargement écrit dans son dossier : celui de sa langue
    /// Pocket, ou d'une voix de cette langue.
    pub(super) fn shares_a_download(&self, model: LocalModel) -> bool {
        model.pocket_language().is_some_and(|language| {
            self.downloads
                .keys()
                .any(|m| *m != model && m.pocket_language() == Some(language))
        })
    }

    /// `model` a changé sur le disque : ce qui en était su, et de ce qui
    /// partage son dossier (la langue, ses voix et, en français, la voix de
    /// lecture) ou ses fichiers (l'autre variante d'Hibiki), est à revoir ; un
    /// refus de supprimer un voisin, ou sa suppression, ne tiennent plus.
    fn changed(&mut self, model: LocalModel) {
        self.changes += 1;
        self.status.remove(&model);
        if let LocalModel::Hibiki(_) = model {
            self.status
                .retain(|m, _| !matches!(m, LocalModel::Hibiki(_)));
        }
        if let Some(language) = model.pocket_language() {
            let elsewhere = |m: &LocalModel| m.pocket_language() != Some(language);
            self.status.retain(|m, _| elsewhere(m));
            self.errors.retain(|m, _| *m == model || elsewhere(m));
            self.notices.retain(|m, _| *m == model || elsewhere(m));
        }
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
        pocket_language(voxbridge_pocket::origin(voice))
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
    pub(super) fn ask_local_delete(&mut self, model: LocalModel, what: Delete) {
        self.local_models.confirm = Some((model, what));
    }

    /// Progression et fin des téléchargements (appelé à chaque image).
    pub(super) fn drain_local_models(&mut self) {
        let mut finished = Vec::new();
        for (&model, dl) in &mut self.local_models.downloads {
            if let Some(result) = dl.drain() {
                finished.push((model, result));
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

    /// Change avec ce qu'on sait de la machine : modèles là ou non, carte et
    /// serveurs vus.
    pub(super) fn machine_facts(&self) -> (u64, u64) {
        let checked = gpu::facts();
        (self.local_models.changes, checked)
    }

    fn local_model_changed(&mut self, model: LocalModel) {
        self.local_models.changed(model);
        if let LocalModel::Hibiki(_) = model {
            self.refresh_hibiki_present(true);
        }
        self.dictation.models_changed();
    }

    /// Modèle présent (celui de voxbridge, ou d'un autre programme réutilisé).
    pub(super) fn local_model_present(&mut self, model: LocalModel) -> bool {
        model.foreign().is_some()
            || self.local_models.present(model)
            || model == LocalModel::NvidiaLibraries && nvidia::copies() == Copies::SystemNext
    }

    /// Modèles de ces pièces qui ne sont pas sur cet ordinateur, sans doublon.
    pub(super) fn absent_models(
        &mut self,
        parts: impl IntoIterator<Item = LocalPart>,
    ) -> Vec<LocalModel> {
        let mut out = Vec::new();
        for model in parts.into_iter().flat_map(LocalModel::of_part) {
            if !out.contains(&model) && !self.local_model_present(model) {
                out.push(model);
            }
        }
        out
    }

    /// Les pages que `model` sert, d'après `list` (« Dictée, Lecture à voix
    /// haute (relais) ») : celles dont un moteur passe par ses pièces ; pour
    /// une voix de Pocket, seulement là où elle est choisie (sa langue sert
    /// aussi aux autres voix).
    pub(super) fn model_pages(&self, model: LocalModel, list: &[usages::Usage]) -> Option<String> {
        let workflows = self.workflows.list();
        model_pages(&self.cfg, &self.chains, workflows, model, list)
    }

    /// Raison pour laquelle le modèle ne peut pas être supprimé maintenant.
    pub(super) fn local_model_in_use(&mut self, model: LocalModel) -> Option<&'static str> {
        if self.local_models.shares_a_download(model) {
            return Some(crate::i18n::tr!(
                "models_page.another_download_of_this_language_is"
            ));
        }
        // Un llama-server d'un autre programme passe avant celui de voxbridge.
        if model == LocalModel::LlamaCpp
            && matches!(llama::foreign_server_now(), llama::Foreign::Usable(_))
        {
            return None;
        }
        // Pas encore chargées, refusées par le pilote, ou celles du système à
        // leur place : rien ne s'en sert.
        if model == LocalModel::NvidiaLibraries && !nvidia::ours_in_use() {
            return None;
        }
        let own = model.parts(&self.cfg);
        let used = |parts: &[LocalPart]| own.iter().any(|p| parts.contains(p));
        if self.analysis.running() && used(self.analysis.parts_in_use()) {
            return Some(crate::i18n::tr!("local_models.a_file_analysis_uses_it"));
        }
        if used(&self.workflows.parts_in_use(&self.cfg.services)) {
            return Some(crate::i18n::tr!("local_models.a_workflow_uses_it_stop_it"));
        }
        // Un flux garde les modèles de son départ, quoi qu'on ait choisi
        // depuis.
        let incoming_local =
            self.incoming.running() && self.flow_engine(Side::Incoming) == EngineKind::Local;
        let (cfg, chains) = self.flow_settings(Side::Incoming);
        let same_voice = match model {
            LocalModel::PocketVoice(_, v) => v == cfg.incoming.local_voice,
            // La langue entière (ou la lecture, en français) : toutes ses voix.
            _ => true,
        };
        if incoming_local && same_voice && used(&usages::flow_parts(cfg, chains, Side::Incoming)) {
            return Some(crate::i18n::tr!(
                "local_models.an_apps_sound_is_being_translated"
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
            return Some(crate::i18n::tr!("local_models.a_reading_is_under_way_stop"));
        }
        if self.subtitles.busy() && used(&usages::subtitles_parts(&self.cfg.subtitles)) {
            // Arrêt compris : le moteur local écrit ses dernières phrases.
            return Some(crate::i18n::tr!(
                "local_models.the_conversation_uses_it_stop_it"
            ));
        }
        if self.assistant.busy() && used(&[LocalPart::D3Mini]) && self.triage_runs_d3_mini() {
            return Some(crate::i18n::tr!(
                "local_models.the_assistants_triage_uses_it_stop"
            ));
        }
        if used(&self.dictation_needs()) {
            return Some(crate::i18n::tr!(
                "local_models.dictation_uses_it_turn_dictation_off"
            ));
        }
        match model {
            // Le flux tourne avec les poids choisis à son démarrage : aucune
            // variante n'est supprimée pendant qu'Hibiki traduit.
            LocalModel::Hibiki(_) | LocalModel::NvidiaLibraries => (self.outgoing.running()
                && self.flow_engine(Side::Outgoing) == EngineKind::Hibiki)
                .then_some(crate::i18n::tr!(
                    "local_models.hibiki_is_translating_right_now_stop"
                )),
            LocalModel::Voice(_) => self
                .reading
                .running()
                .then_some(crate::i18n::tr!("local_models.a_reading_is_under_way_stop")),
            _ => None,
        }
    }

    /// Modèles dont la dictée activée se sert, profils d'application compris ;
    /// arrêtée : aucun.
    fn dictation_needs(&mut self) -> Vec<LocalPart> {
        if !self.dictation.running() {
            return Vec::new();
        }
        let mut parts = usages::dictation_parts(&self.cfg, &self.chains);
        parts.extend(self.app_profile_parts());
        parts
    }

    /// Le tri de l'assistant passe par le d3-mini que voxbridge lance.
    fn triage_runs_d3_mini(&self) -> bool {
        self.assistant.runs_d3_mini().unwrap_or_else(|| {
            usages::usages(&self.cfg, &self.chains)
                .iter()
                .any(|u| u.active && u.uses(LocalPart::D3Mini))
        })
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
        Fetch::Absent {
            size: model.sizes().map(|(download, _)| download),
            blocked: model.unusable(),
            busy: self.local_models.shares_a_download(model),
            error: self.local_models.errors.get(&model).cloned(),
        }
    }

    pub(super) fn cancel_local_download(&self, model: LocalModel) {
        if let Some(dl) = self.local_models.downloads.get(&model) {
            dl.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Lance ceux qui peuvent l'être et qui tiennent ensemble sur le disque ;
    /// deux voix d'une même langue Pocket : une à la fois.
    pub(super) fn start_downloads(
        &mut self,
        models: impl IntoIterator<Item = LocalModel>,
        ctx: &egui::Context,
    ) {
        for model in models {
            if self.fetch_state(model).startable() {
                self.start_local_download(model, ctx);
            }
        }
    }

    pub(super) fn start_local_download(&mut self, model: LocalModel, ctx: &egui::Context) {
        if model == LocalModel::NvidiaLibraries {
            self.local_models.licence = Some(Licence::Named);
        } else {
            self.begin_download(model, ctx);
        }
    }

    /// Avant de télécharger les bibliothèques de NVIDIA : leur licence.
    pub(super) fn nvidia_licence_modal(&mut self, ctx: &egui::Context) {
        let Some(mut licence) = self.local_models.licence.take() else {
            return;
        };
        let old = self.local_models.old(LocalModel::NvidiaLibraries);
        let readable = !matches!(licence, Licence::Read(Err(_)));
        let version = nvidia::version();
        let old = old.and_then(|old| old.names).map(|(old, _)| old);
        let ((accept, cancel), closed) = kit::modal(
            ctx,
            "licence-nvidia",
            460.0,
            &tr!("nvidia.download_them"),
            |ui| {
                kit::modal_text(ui, tr!("nvidia.under_their_own_licence"), false);
                let (download, disk) = nvidia::sizes().unwrap_or_default();
                let (download, disk) = (i18n::size(download), i18n::size(disk));
                kit::modal_text(ui, &tr!("nvidia.sizes_and_next_launch"), true);
                if nvidia::system_chosen() {
                    kit::modal_text(ui, tr!("nvidia.instead_of_the_system"), true);
                }
                if let Some(old) = &old {
                    kit::modal_text(ui, &tr!("nvidia.the_old_one_goes"), true);
                }
                ui.add_space(4.0);
                match &licence {
                    Licence::Named => {
                        let read = tr!("nvidia.read_the_licence");
                        if kit::button(ui, "", read, Button::Quiet, true).clicked() {
                            licence = Licence::Read(nvidia::licence());
                        }
                    }
                    Licence::Read(Err(e)) => kit::callout(ui, pal().warn, e),
                    Licence::Read(Ok(text)) => {
                        egui::ScrollArea::vertical()
                            .max_height(300.0)
                            .show(ui, |ui| {
                                let text = egui::RichText::new(text.as_str()).font(regular(12.0));
                                ui.add(egui::Label::new(text.color(pal().sub)).wrap());
                            });
                    }
                }
            },
            |ui| {
                let accept = tr!("nvidia.accept_and_download");
                let accept = kit::button(ui, "", accept, Button::Confirm, readable).clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
                (accept, cancel)
            },
        );
        if accept {
            self.begin_download(LocalModel::NvidiaLibraries, ctx);
        }
        if !(accept || cancel || closed) {
            self.local_models.licence = Some(licence);
        }
    }

    /// Lance un téléchargement, s'il tient sur le disque avec ceux en cours.
    fn begin_download(&mut self, model: LocalModel, ctx: &egui::Context) {
        let to_write = model.to_write(self.local_models.leftover(model));
        // Son dossier : le cache peut mener à un autre disque.
        let dir = model.dir().unwrap_or_default();
        let disk = voxbridge_fetch::disk_of(&dir);
        let room = |all| voxbridge_fetch::check_space(&dir, all);
        if let Err(e) = self.local_models.fits(to_write, disk, room) {
            self.local_models.errors.insert(model, e);
            return;
        }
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
                disk,
                to_write,
                unpacked: model.unpacked(),
                progress: None,
            },
        );
    }

    /// « Supprimer … ? » : la suppression n'a lieu qu'après confirmation.
    pub(super) fn local_delete_modal(&mut self, ctx: &egui::Context) {
        use crate::i18n::tr;
        let Some((model, what)) = self.local_models.confirm else {
            return;
        };
        let current_stays = what == Delete::Old;
        let started = self.local_models.leftover(model) > 0;
        let old = self.local_models.old(model);
        let removable = match (&old, what) {
            (Some(old), Delete::Old) => old.size,
            _ => self.local_models.removable(model),
        };
        let present = self.local_models.present(model) && !current_stays;
        let old = old.filter(|_| !present && !started);
        // Variantes de Hibiki : leurs fichiers communs ne sont pas comptés. Les
        // autres modèles n'en ont pas (une ancienne version qui sert encore ou
        // une langue Pocket peuvent seulement être plus légères).
        let current = self.local_models.status(model).size;
        let shared = present
            && matches!(model, LocalModel::Hibiki(_))
            && model.sizes().is_some_and(|(_, disk)| current < disk);
        // Après suppression, la copie d'un autre programme sert à sa place.
        let reuses = |path: PathBuf| {
            let path = home_relative(&path);
            tr!("local_models.another_programs_copy_will_be_used")
        };
        let next = match model {
            LocalModel::D3Mini => local_server::foreign_gguf().map(reuses),
            LocalModel::LlamaCpp => match llama::foreign_server_now() {
                llama::Foreign::Usable(p) => Some(reuses(p)),
                _ => None,
            },
            LocalModel::NvidiaLibraries => {
                nvidia::system_takes_over().then(|| tr!("nvidia.system_takes_over").to_owned())
            }
            _ => None,
        };
        let title = match &old {
            Some(Old {
                names: Some((old, _)),
                ..
            }) => old.clone(),
            _ => model.title(),
        };
        let freed = crate::i18n::size(removable);
        let uses = self.uses();
        // Un téléchargement commencé ne sert à aucune page.
        let pages = present
            .then(|| self.model_pages(model, &uses.list))
            .flatten();
        let also = present
            .then(|| uses.also(|o| other_model_pages(o, model).is_some()))
            .flatten();
        let again = model.sizes().map(|(d, _)| crate::i18n::size(d));
        let answer = crate::kit::confirm(
            ctx,
            "supprimer-modele-local",
            &tr!("local_models.delete"),
            tr!("common.delete"),
            |ui| {
                crate::kit::modal_text(ui, &tr!("local_models.will_be_freed_on_disk"), false);
                let after = match (&next, &again) {
                    _ if current_stays => tr!("local_models.the_current_version_stays").to_owned(),
                    _ if old.is_some() => String::new(),
                    _ if !present => {
                        tr!("local_models.the_next_download_will_start_over").to_owned()
                    }
                    (Some(next), _) => next.clone(),
                    (None, Some(size)) => tr!("local_models.to_use_it_again_you_will"),
                    (None, None) => String::new(),
                };
                if !after.is_empty() {
                    crate::kit::modal_text(ui, &after, true);
                }
                if let Some(pages) = &pages
                    && next.is_none()
                {
                    crate::kit::modal_warning(ui, &tr!("local_models.in_use_by_they_wont_be"));
                }
                if let Some(also) = &also
                    && next.is_none()
                {
                    crate::kit::modal_warning(ui, also);
                }
                if present && model == LocalModel::NvidiaLibraries && nvidia::ours_in_use() {
                    crate::kit::modal_text(ui, tr!("nvidia.freed_when_it_closes"), true);
                }
                if shared {
                    crate::kit::modal_text(
                        ui,
                        tr!("local_models.the_files_shared_with_the_other"),
                        true,
                    );
                }
            },
        );
        if answer == Some(true) {
            // Effacées mais encore chargées, elles gardent leur place.
            let held = present && model == LocalModel::NvidiaLibraries && nvidia::ours_in_use();
            // Revérifié : un flux a pu démarrer pendant que la fenêtre était ouverte.
            let result = match self.local_model_in_use(model).filter(|_| present) {
                Some(reason) => Err(reason.to_owned()),
                None => model.remove(what),
            };
            match result {
                Ok(freed) => {
                    self.local_models.errors.remove(&model);
                    let freed = crate::i18n::size(freed);
                    let notice = if held {
                        tr!("nvidia.freed_when_it_closes").to_owned()
                    } else {
                        tr!("local_models.deleted_freed")
                    };
                    self.local_models.notices.insert(model, notice);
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

/// [`VoxApp::model_pages`] pour les réglages d'un autre profil, qui n'a pas de
/// workflows à lui.
pub(super) fn other_model_pages(other: &Other, model: LocalModel) -> Option<String> {
    model_pages(&other.cfg, &other.chains, &[], model, &other.list)
}

/// [`VoxApp::model_pages`] pour ces réglages (`list` : leurs usages).
fn model_pages(
    cfg: &AppConfig,
    chains: &Chains,
    workflows: &[Workflow],
    model: LocalModel,
    list: &[usages::Usage],
) -> Option<String> {
    let list: Vec<usages::Usage> = list
        .iter()
        .filter(|u| match model {
            LocalModel::PocketVoice(..) if u.name == usages::WORKFLOWS => {
                workflows.iter().any(|w| says(w, model, &cfg.services))
            }
            LocalModel::PocketVoice(l, v) => pocket_voice_serves(cfg, chains, u.name, l, v),
            _ => true,
        })
        .cloned()
        .collect();
    let own = model.parts(cfg);
    super::models_page::used_pages(&list, |e| own.iter().any(|part| e.parts.contains(part)))
}

/// La voix Pocket dont ce choix de l'étape `i` se sert : aucune s'il ne dit
/// rien, ou par un autre moteur.
pub(super) fn pocket_voice_of(
    w: &Workflow,
    i: usize,
    pick: &Pick,
    services: &[ServiceConfig],
) -> Option<LocalModel> {
    let step = &w.steps[i];
    if step.kind != Kind::Speak || pick.engine != EngineId::Pocket {
        return None;
    }
    let voice = step.voiced().voice_or_default(pick, services)?;
    LocalModel::pocket_voice(&w.language_at(i), &voice)
}

/// Une étape de `w`, ou un de ses secours, dit le texte avec cette voix.
fn says(w: &Workflow, voice: LocalModel, services: &[ServiceConfig]) -> bool {
    let mut steps = w.steps.iter().enumerate();
    steps.any(|(i, step)| {
        let mut picks = step.picks();
        picks.any(|pick| pocket_voice_of(w, i, pick, services) == Some(voice))
    })
}

/// La voix `voice` de Pocket en `language` est celle de l'usage `usage`
/// (son nom dans [`usages`]) de ces réglages : la traduction d'une appli (sa
/// langue d'arrivée et sa voix) ou la lecture (sa langue et sa voix) ; pour
/// les workflows, voir [`says`]. Les autres voix téléchargées attendent
/// qu'on les choisisse.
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

#[cfg(test)]
mod tests {
    use voxbridge_core::catalog::VoiceKey;
    use voxbridge_core::workflow::{Source, Step};

    use super::*;

    /// Sans version de ses auteurs, un modèle dit au survol d'où il vient et à
    /// quelle révision ; jamais les deux.
    #[test]
    fn a_model_without_a_version_gives_its_revision() {
        for (model, revision) in [
            (LocalModel::D3Mini, "e7230e2"),
            (LocalModel::HyMt3, "0296962"),
            (LocalModel::Voice(LocalVoice::Pocket), "0fc1853"),
        ] {
            assert_eq!(model.version(), None);
            assert!(model.source().unwrap().contains(revision), "{model:?}");
        }
        for (model, version) in [
            (LocalModel::Voice(LocalVoice::Siwis), "2026-11"),
            (LocalModel::LlamaCpp, llama::version()),
            (LocalModel::Asr(AsrModel::Silero), "6.3"),
        ] {
            assert_eq!((model.version(), model.revision()), (Some(version), None));
        }
    }

    /// Une voix Pocket téléchargée ramène sa langue : « supprimés » ne se dit
    /// plus de cette langue, et se dit encore des autres.
    #[test]
    fn a_language_that_is_back_is_no_longer_said_removed() {
        let mut models = LocalModels::default();
        let [german, italian] = [Language::German, Language::Italian];
        for language in [german, italian] {
            let gone = LocalModel::PocketLanguage(language);
            models.notices.insert(gone, "supprimés".into());
        }
        models.changed(LocalModel::PocketVoice(german, "a"));
        let left: Vec<_> = models.notices.keys().copied().collect();
        assert_eq!(left, [LocalModel::PocketLanguage(italian)]);
        // Celui que la suppression vient d'écrire reste.
        models.changed(LocalModel::PocketLanguage(italian));
        assert_eq!(models.notices.len(), 1);
    }

    /// Un téléchargement dont il reste `left` octets à écrire.
    fn running(left: u64) -> Download {
        Download {
            rx: mpsc::channel().1,
            cancel: Arc::default(),
            disk: Some(1),
            to_write: left,
            unpacked: 0,
            progress: None,
        }
    }

    /// Lancés ensemble ou l'un après l'autre, les téléchargements se comptent
    /// ensemble ; un plus petit part encore après un trop gros.
    #[test]
    fn downloads_start_only_if_they_fit_together() {
        let room = |all| (all <= 10).then_some(()).ok_or_else(String::new);
        let mut models = LocalModels::default();
        assert!(models.fits(6, Some(1), room).is_ok());
        models.downloads.insert(LocalModel::D3Mini, running(6));
        assert!(models.fits(6, Some(1), room).is_err() && models.fits(4, Some(1), room).is_ok());
        // Sur un autre disque, il ne prend pas cette place.
        assert!(models.fits(6, Some(2), room).is_ok());
        // Ce qui est reçu ne compte plus.
        let arriving = models.downloads.get_mut(&LocalModel::D3Mini).unwrap();
        arriving.progress = Some(("modele".into(), 4, 6));
        assert!(models.fits(6, Some(1), room).is_ok());
    }

    /// Une archive s'extrait à côté d'elle-même : la place des deux, jusqu'à
    /// la fin de l'extraction.
    #[test]
    fn an_archive_needs_room_for_what_it_holds() {
        let archive = LocalModel::Asr(AsrModel::Nemotron);
        let (download, disk) = archive.sizes().unwrap();
        assert_eq!(archive.to_write(0), download + disk);
        assert_eq!(archive.to_write(100), download - 100 + disk);
        let left = |file: &str, done| {
            let mut dl = running(archive.to_write(0));
            dl.unpacked = archive.unpacked();
            dl.progress = Some((file.to_owned(), done, download));
            dl.left()
        };
        assert_eq!(left("a.tar.bz2", 100), download - 100 + disk);
        assert_eq!(left(EXTRACTING, download), disk);
        // Un fichier posé tel quel.
        let file = LocalModel::Asr(AsrModel::Cohere);
        assert_eq!(file.to_write(0), file.sizes().unwrap().0);
    }

    fn old(size: u64, serves: bool) -> Option<Old> {
        let names = None;
        Some(Old {
            names,
            size,
            serves,
        })
    }

    /// Absent, commencé, à jour, avec un reste, dépassé, dépassé et sa mise à
    /// jour commencée : ce qui en est dit et compté.
    #[test]
    fn what_is_on_disk_is_counted_whatever_its_state() {
        let cases = [
            // présent, taille, ancienne → dépassé, reste, total
            ((false, 0, None), (false, 0, 0)),
            ((false, 3, None), (false, 3, 3)),
            ((true, 9, None), (false, 0, 9)),
            ((true, 9, old(5, false)), (false, 0, 14)),
            ((true, 0, old(5, true)), (true, 0, 5)),
            ((true, 3, old(5, true)), (true, 3, 8)),
            // Une ancienne version qui ne sert plus, seule sur le disque.
            ((false, 0, old(5, false)), (false, 0, 5)),
        ];
        let model = LocalModel::LlamaCpp;
        for ((present, size, old), (outdated, leftover, taken)) in cases {
            let mut models = LocalModels::default();
            let disk = OnDisk { present, size, old };
            models.status.insert(model, disk);
            assert_eq!(models.present(model), present);
            assert_eq!(models.status(model).outdated(), outdated);
            assert_eq!(models.leftover(model), leftover);
            assert_eq!(models.removable(model), taken);
            assert_eq!(models.taken(&[model]), taken);
        }
    }

    /// Les fichiers communs aux deux variantes d'Hibiki se comptent une fois,
    /// et l'arrivée de l'une change ce que l'autre libère.
    #[test]
    fn the_two_hibiki_share_their_files() {
        let both = HibikiWeights::ALL.map(LocalModel::Hibiki);
        let whole = both.map(|m| m.sizes().unwrap().1);
        let common = 385;
        let on_disk = |size| OnDisk {
            present: true,
            size,
            old: None,
        };
        let mut models = LocalModels::default();
        models.status.insert(both[0], on_disk(whole[0]));
        models.status.insert(both[1], OnDisk::default());
        models.status.insert(LocalModel::D3Mini, on_disk(1));
        assert_eq!(models.taken(&both), whole[0]);
        models.changed(both[1]);
        assert_eq!(
            models.status.keys().collect::<Vec<_>>(),
            [&LocalModel::D3Mini]
        );
        for (model, whole) in both.into_iter().zip(whole) {
            models.status.insert(model, on_disk(whole - common));
        }
        assert_eq!(models.taken(&both), whole[0] + whole[1] - common);
    }

    /// La langue Pocket et ses voix partagent un dossier : rien ne s'y supprime
    /// pendant un téléchargement, et sa fin efface le refus.
    #[test]
    fn neighbours_in_a_folder_wait_for_each_other() {
        let language = LocalModel::PocketLanguage(Language::French);
        let voice = LocalModel::PocketVoice(Language::French, voxbridge_pocket::VOICES[0]);
        let other = LocalModel::PocketLanguage(Language::German);
        let mut models = LocalModels::default();
        models.downloads.insert(voice, running(1));
        assert!(models.shares_a_download(language));
        // Le sien se montre autrement ; une autre langue a son dossier.
        assert!(!models.shares_a_download(voice) && !models.shares_a_download(other));
        for model in [language, voice, other] {
            models.errors.insert(model, "refusé".into());
        }
        models.downloads.remove(&voice);
        models.changed(voice);
        let mut left: Vec<LocalModel> = models.errors.keys().copied().collect();
        left.sort_by_key(|m| *m == other);
        assert_eq!(left, [voice, other]);
    }

    /// Un fil mort sans rien dire finit le téléchargement, en échec ; une fin
    /// normale ferme aussi son canal, sans devenir une erreur.
    #[test]
    fn a_dead_download_ends_with_an_error() {
        let download = |last: Option<DownloadMsg>| {
            let (tx, rx) = mpsc::channel();
            let progress = DownloadMsg::Progress {
                file: "modele".into(),
                done: 1,
                total: 2,
            };
            tx.send(progress).unwrap();
            if let Some(last) = last {
                tx.send(last).unwrap();
            }
            (tx, Download { rx, ..running(2) })
        };
        let (alive, mut dl) = download(None);
        assert_eq!(dl.drain(), None);
        assert_eq!(dl.progress, Some(("modele".into(), 1, 2)));
        drop(alive);
        assert_eq!(dl.drain(), Some(Err(i18n::stopped_unexpectedly().into())));
        let (done, mut dl) = download(Some(DownloadMsg::Done(Ok(()))));
        drop(done);
        assert_eq!(dl.drain(), Some(Ok(())));
    }

    /// La page refuse un téléchargement faute de carte pour les modèles des
    /// moteurs qui la demandent, et pour eux seuls.
    #[test]
    fn a_model_asks_for_the_card_like_its_engine() {
        let langs = voxbridge_core::catalog::Langs {
            spoken: Vec::new(),
            target: None,
        };
        for engine in EngineId::BUILTINS {
            let models: Vec<LocalModel> = engine
                .file_parts(&langs, HibikiWeights::default())
                .into_iter()
                .flat_map(|(part, _)| LocalModel::of_part(part))
                .collect();
            if !models.is_empty() {
                let asks = models.iter().any(|m| m.card_engine().is_some());
                assert_eq!(asks, engine.needs_gpu(), "{engine}");
            }
        }
    }

    /// Une voix téléchargée pour un workflow lui sert ; une autre, ou la même
    /// dans une autre langue, non.
    #[test]
    fn a_workflow_holds_the_voice_it_speaks_with() {
        let [voice, other] = [0, 1].map(|i| voxbridge_pocket::VOICES[i]);
        let mut speak = Step::new(Kind::Speak, Pick::engine(EngineId::Pocket));
        speak.voices = [(VoiceKey::of(&speak.pick), voice.into())].into();
        let w = Workflow {
            id: "w1".into(),
            name: "essai".into(),
            source: Source::Text,
            language: Lang::new("fr"),
            outputs: Vec::new(),
            steps: vec![speak],
        };
        let (cfg, chains) = (AppConfig::default(), Chains::default());
        let list = usages::of_workflows(std::slice::from_ref(&w), &[]);
        let pages = |language, voice| {
            let model = LocalModel::PocketVoice(language, voice);
            model_pages(&cfg, &chains, std::slice::from_ref(&w), model, &list)
        };
        assert!(pages(Language::French, voice).is_some());
        assert_eq!(pages(Language::French, other), None);
        assert_eq!(pages(Language::German, voice), None);
    }

    /// Le suivi des voix sur le processeur se passe des bibliothèques de
    /// NVIDIA.
    #[test]
    fn voices_followed_on_the_processor_do_not_hold_the_nvidia_libraries() {
        let mut cfg = AppConfig::default();
        let follows = |cfg: &AppConfig| {
            let parts = LocalModel::NvidiaLibraries.parts(cfg);
            parts.contains(&LocalPart::Diarizer)
        };
        cfg.subtitles.speakers_gpu = true;
        assert!(follows(&cfg));
        cfg.subtitles.speakers_gpu = false;
        assert!(!follows(&cfg));
    }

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

    /// Les trois moments d'un téléchargement : connexion, octets reçus,
    /// extraction de l'archive.
    #[test]
    fn a_download_says_where_it_is() {
        assert_eq!(progress_text(Some((0, 0))), "Connexion…");
        assert_eq!(
            progress_text(Some((150_000_000, 1_200_000_000))),
            "150 Mo / 1,2 Go"
        );
        assert_eq!(progress_text(None), "Décompression…");
    }
}
