//! Page « Fichiers » : analyser un enregistrement ou tout fichier audio ou
//! vidéo. Les fichiers et qui y parle, puis le moteur, la langue, les
//! interlocuteurs et la traduction ; le texte s'écrit dans la séance, où le
//! résumé, les questions et l'enregistrement du texte marchent comme après
//! une conversation.

use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ashpd::desktop::ResponseError;
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use eframe::egui::{self, Align, Layout, RichText, Ui};
use voxbridge_core::catalog::{EngineId, Pick};
use voxbridge_core::config::{AnalysisEngine, LocalAsr, ServiceConfig, SpeakerEngine};
use voxbridge_core::offers;
use voxbridge_core::transcript::Voice;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::conversation_page::{CARD, Place};
use super::{VoxApp, languages, wake};
use crate::analyze::{self, Job, Progress, Speakers};
use crate::dictation::listeners::Listener;
use crate::files::documents;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{Recorded, recorded};
use crate::subtitles::listening::installed;
use crate::subtitles::local_translation;
use crate::theme::{self, pal, regular, semibold};

/// Séances enregistrées proposées, au plus.
const RECENT: usize = 4;
/// Le dossier des enregistrements est relu au plus à ce rythme.
const RECENT_AGE: Duration = Duration::from_secs(3);

/// Un fichier choisi, et qui y parle.
struct Chosen {
    path: PathBuf,
    voice: Voice,
}

/// Une séance enregistrée retrouvée dans le dossier.
struct Recording {
    started: String,
    files: Vec<(PathBuf, Recorded)>,
}

enum Msg {
    Progress(Progress),
    Done(Result<usize, String>),
}

struct Run {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    progress: Option<Progress>,
}

enum Picked {
    Files(Vec<PathBuf>),
    /// Fenêtre fermée sans rien choisir.
    Nothing,
    /// Pas de sélecteur de fichiers sur ce bureau.
    Unavailable(String),
}

#[derive(Default)]
pub(super) struct Analysis {
    files: Vec<Chosen>,
    picker: Option<Receiver<Picked>>,
    no_picker: Option<String>,
    path_field: String,
    path_error: Option<String>,
    run: Option<Run>,
    /// Fin de la dernière analyse : phrases écrites, ou pourquoi elle a
    /// échoué ; `cancelled` : arrêtée par « Annuler ».
    outcome: Option<Result<usize, String>>,
    cancelled: bool,
    notices: Vec<String>,
    /// La séance montrée sur la page vient d'une analyse.
    pub(super) shown: bool,
    /// La question « garder la séance ? » est posée.
    asking: bool,
    recent: Option<(Instant, Vec<Recording>)>,
}

impl Analysis {
    pub(super) fn running(&self) -> bool {
        self.run.is_some()
    }

    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Relaxed);
            self.cancelled = true;
        }
    }

    /// Ajoute un fichier (une fois) ; le micro d'un enregistrement, c'est vous.
    fn add(&mut self, path: PathBuf) {
        if self.files.iter().any(|f| f.path == path) {
            return;
        }
        let mine = recorded(&name_of(&path)).is_some_and(|r| r.mic);
        let voice = if mine { Voice::Me } else { Voice::Them };
        self.files.push(Chosen { path, voice });
        self.outcome = None;
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Chemin d'une adresse `file://`.
fn file_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(path).collect();
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Le sélecteur de fichiers du bureau.
async fn ask_files() -> Result<Vec<PathBuf>, ashpd::Error> {
    let filter = FileFilter::new(tr("Audio et vidéo", "Audio and video", "音频和视频"))
        .mimetype("audio/*")
        .mimetype("video/*");
    let request = SelectedFiles::open_file()
        .title(tr(
            "Fichiers à analyser",
            "Files to analyze",
            "要分析的文件",
        ))
        .modal(true)
        .multiple(true)
        .filter(filter)
        .send()
        .await?;
    let files = request.response()?;
    Ok(files
        .uris()
        .iter()
        .filter_map(|u| file_path(u.as_str()))
        .collect())
}

fn pick_files(ctx: egui::Context) -> Receiver<Picked> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let asked = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|e| e.to_string())
            .map(|runtime| runtime.block_on(ask_files()));
        let picked = match asked {
            Ok(Ok(files)) => Picked::Files(files),
            Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => Picked::Nothing,
            Ok(Err(e)) => Picked::Unavailable(e.to_string()),
            Err(e) => Picked::Unavailable(e),
        };
        let _ = tx.send(picked);
        wake(&ctx);
    });
    rx
}

/// Séances enregistrées dans `dir`, les plus récentes d'abord.
fn recordings(dir: &Path) -> Vec<Recording> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, Recorded)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.path(), recorded(&e.file_name().to_string_lossy())?)))
        .collect();
    found.sort_by(|a, b| b.1.started.cmp(&a.1.started).then_with(|| a.0.cmp(&b.0)));
    let mut out: Vec<Recording> = Vec::new();
    for (path, info) in found {
        let full = out.len() == RECENT;
        match out.last_mut() {
            Some(last) if last.started == info.started => last.files.push((path, info)),
            _ if full => break,
            _ => out.push(Recording {
                started: info.started.clone(),
                files: vec![(path, info)],
            }),
        }
    }
    out
}

/// « 2026-12-22-09h34 » tel qu'il se lit.
fn shown_date(started: &str) -> String {
    let parts: Vec<&str> = started.split('-').collect();
    match parts[..] {
        [y, m, d, h] => tr(
            format!("{d}/{m}/{y} à {h}"),
            format!("{y}-{m}-{d} at {h}"),
            format!("{y}-{m}-{d} {h}"),
        ),
        _ => started.to_owned(),
    }
}

/// Qui peut transcrire un fichier : le choix, son nom et ce qui le
/// distingue.
struct Engine {
    value: AnalysisEngine,
    name: String,
    detail: String,
}

fn engines(services: &[ServiceConfig]) -> Vec<Engine> {
    let local = [
        (
            AnalysisEngine::Cohere,
            LocalAsr::Cohere,
            tr(
                "Sur cet ordinateur ; le plus juste.",
                "On this computer; the most accurate.",
                "本机运行；最准确。",
            ),
        ),
        (
            AnalysisEngine::Nemotron,
            LocalAsr::Nemotron,
            tr(
                "Sur cet ordinateur ; plus rapide et plus léger.",
                "On this computer; faster and lighter.",
                "本机运行；更快、更省资源。",
            ),
        ),
    ];
    let local = local.map(|(value, kind, detail)| Engine {
        value,
        name: kind.name().to_owned(),
        detail: detail.to_owned(),
    });
    let remote = services.iter().flat_map(|s| {
        s.models
            .iter()
            .filter(|m| m.capability == voxbridge_core::config::Capability::Transcription)
            .map(|m| Engine {
                value: AnalysisEngine::Service {
                    id: s.id.clone(),
                    model: m.id.clone(),
                },
                name: s.label(&m.id),
                detail: if offers::is_local(&s.base_url) {
                    tr(
                        "Votre serveur, sur cet ordinateur.",
                        "Your server, on this computer.",
                        "您的服务器，位于本机。",
                    )
                } else {
                    tr(
                        "En ligne : le son part chez ce service.",
                        "Online: the sound is sent to this service.",
                        "在线：声音会发送到该服务。",
                    )
                }
                .to_owned(),
            })
    });
    local.into_iter().chain(remote).collect()
}

impl VoxApp {
    fn analysis_listener(&self) -> Listener {
        match &self.cfg.analysis.engine {
            AnalysisEngine::Cohere => Listener::Local(LocalAsr::Cohere),
            AnalysisEngine::Nemotron => Listener::Local(LocalAsr::Nemotron),
            AnalysisEngine::Service { id, model } => Listener::of(
                &Pick::new(EngineId::Service(id.clone()), Some(model.clone())),
                &self.cfg.services,
            ),
        }
    }

    /// Pourquoi « Analyser » ne peut pas partir.
    fn analysis_blocked(&self) -> Option<String> {
        let a = &self.cfg.analysis;
        if self.analysis.files.is_empty() {
            return Some(
                tr(
                    "Ajoutez d'abord un fichier.",
                    "Add a file first.",
                    "请先添加文件。",
                )
                .to_owned(),
            );
        }
        if self.writers_busy() {
            return Some(
                tr(
                    "Arrêtez d'abord la conversation et les traductions.",
                    "Stop the conversation and the translations first.",
                    "请先停止对话和翻译。",
                )
                .to_owned(),
            );
        }
        let missing = |model: AsrModel| installed(model).err();
        match self.analysis_listener() {
            Listener::Local(kind) => {
                let model = match kind {
                    LocalAsr::Cohere => AsrModel::Cohere,
                    LocalAsr::Nemotron => AsrModel::Nemotron,
                };
                if let Some(e) = missing(model).or_else(|| missing(AsrModel::Silero)) {
                    return Some(e);
                }
                if kind.language(&a.language).is_none() {
                    return Some(tr(
                        format!("{} ne connaît pas la langue choisie.", kind.name()),
                        format!("{} doesn't know the chosen language.", kind.name()),
                        format!("{} 不支持所选语言。", kind.name()),
                    ));
                }
            }
            Listener::Unavailable { why, .. } => return Some(why),
            Listener::Gemini(_) | Listener::Service(_) => {
                if let Some(e) = missing(AsrModel::Silero) {
                    return Some(e);
                }
            }
        }
        if a.speakers && self.analysis.files.iter().any(|f| f.voice == Voice::Them) {
            let model = match a.speaker_engine {
                SpeakerEngine::Precise => AsrModel::Diarizer,
                SpeakerEngine::Light => AsrModel::Speakers,
            };
            if let Some(e) = missing(model) {
                return Some(e);
            }
        }
        if a.translate {
            return local_translation::missing(&a.translate_language);
        }
        None
    }

    fn analysis_job(&self) -> Job {
        let a = &self.cfg.analysis;
        Job {
            files: self
                .analysis
                .files
                .iter()
                .map(|f| (f.path.clone(), f.voice))
                .collect(),
            listener: self.analysis_listener(),
            language: a.language.clone(),
            speakers: a.speakers.then_some(Speakers {
                engine: a.speaker_engine,
                gpu: self.cfg.subtitles.speakers_gpu && GPU_BUILD,
            }),
            translate: a.translate.then(|| a.translate_language.clone()),
        }
    }

    /// « Analyser » : la séance d'avant s'efface, proposée à garder si elle
    /// ne l'est pas.
    fn ask_analysis(&mut self, ctx: &egui::Context) {
        if self.seance_unsaved() {
            self.analysis.asking = true;
        } else {
            self.start_analysis(ctx);
        }
    }

    fn start_analysis(&mut self, ctx: &egui::Context) {
        if self.seance_busy() || self.analysis_blocked().is_some() {
            return;
        }
        if self.seance.started_at().is_some() {
            self.new_seance();
        }
        let job = self.analysis_job();
        let transcript = self.seance.access().transcript();
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let stop = cancel.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("analyse".into())
            .spawn(move || {
                let report = |p| {
                    let _ = tx.send(Msg::Progress(p));
                    wake(&ctx);
                };
                let result = analyze::run(&job, &transcript, &stop, &report);
                let _ = tx.send(Msg::Done(result));
                wake(&ctx);
            });
        let a = &mut self.analysis;
        a.outcome = None;
        a.cancelled = false;
        a.notices.clear();
        a.shown = true;
        match spawned {
            Ok(_) => {
                a.run = Some(Run {
                    rx,
                    cancel,
                    progress: None,
                })
            }
            Err(e) => a.outcome = Some(Err(e.to_string())),
        }
    }

    /// Messages de l'analyse et du sélecteur, fichiers déposés dans la
    /// fenêtre : à chaque image.
    pub(super) fn poll_analysis(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .filter(|p| p.is_file())
                .collect()
        });
        if !dropped.is_empty() {
            self.analyze_files(dropped);
        }
        let a = &mut self.analysis;
        if let Some(rx) = &a.picker {
            match rx.try_recv() {
                Ok(Picked::Files(files)) => {
                    files.into_iter().for_each(|f| a.add(f));
                    a.picker = None;
                }
                Ok(Picked::Nothing) | Err(TryRecvError::Disconnected) => a.picker = None,
                Ok(Picked::Unavailable(why)) => {
                    a.no_picker = Some(why);
                    a.picker = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let Some(run) = &mut a.run else {
            return;
        };
        let done = loop {
            match run.rx.try_recv() {
                Ok(Msg::Progress(Progress::Notice(n))) => {
                    if !a.notices.contains(&n) {
                        a.notices.push(n);
                    }
                }
                Ok(Msg::Progress(p)) => run.progress = Some(p),
                Ok(Msg::Done(result)) => break Some(result),
                Err(TryRecvError::Empty) => break None,
                Err(TryRecvError::Disconnected) => {
                    break Some(Err(tr(
                        "l'analyse s'est arrêtée de façon inattendue",
                        "the analysis stopped unexpectedly",
                        "分析意外停止",
                    )
                    .to_owned()));
                }
            }
        };
        if let Some(result) = done {
            a.run = None;
            a.outcome = Some(result);
            a.recent = None;
        }
    }

    /// Prend ces fichiers et ouvre la page (fichiers déposés, ou bouton
    /// « Analyser » après un enregistrement).
    pub(super) fn analyze_files(&mut self, files: Vec<PathBuf>) {
        if !self.analysis.running() {
            // Les fichiers d'une analyse finie laissent la place.
            if self.analysis.outcome.is_some() {
                self.analysis.files.clear();
                self.analysis.outcome = None;
            }
            files.into_iter().for_each(|f| self.analysis.add(f));
        }
        self.page = super::shell::Page::Files;
    }

    pub(super) fn analysis_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        kit::page_title(
            ui,
            tr("Analyser un fichier", "Analyze a file", "分析文件"),
            tr(
                "Texte, sous-titres, interlocuteurs et traduction, à partir d'un enregistrement ou de tout fichier audio ou vidéo.",
                "Text, subtitles, speakers and translation, from a recording or any audio or video file.",
                "从录音或任意音频、视频文件中获得文字、字幕、说话人和译文。",
            ),
        );
        let running = self.analysis.running();
        ui.add_space(20.0);
        ui.add_enabled_ui(!running, |ui| {
            self.analysis_sources(ui, ctx);
            ui.add_space(20.0);
            self.analysis_options(ui);
        });
        ui.add_space(16.0);
        self.analysis_action(ui, ctx);
        if self.analysis.shown && self.seance.started_at().is_some() {
            ui.add_space(24.0);
            self.analysis_result(ui, ctx);
        }
        self.analysis_question(ctx);
    }

    fn analysis_sources(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        let mut removed = None;
        kit::group(ui, |ui| {
            for (i, f) in self.analysis.files.iter_mut().enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                let folder = f
                    .path
                    .parent()
                    .map_or_else(String::new, |d| d.display().to_string());
                kit::row(
                    ui,
                    icons::FILE_AUDIO,
                    &name_of(&f.path),
                    &folder,
                    260.0,
                    |ui| {
                        if kit::button(ui, icons::X, "", Button::Small, true)
                            .on_hover_text(tr(
                                "Retirer de la liste",
                                "Remove from the list",
                                "从列表中移除",
                            ))
                            .clicked()
                        {
                            removed = Some(i);
                        }
                        kit::segmented(
                            ui,
                            &mut f.voice,
                            &[
                                (Voice::Them, tr("Les autres", "Others", "他人")),
                                (Voice::Me, tr("Moi", "Me", "我")),
                            ],
                        );
                    },
                );
            }
            if !self.analysis.files.is_empty() {
                kit::divider(ui);
            }
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(18, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let picking = self.analysis.picker.is_some();
                        if kit::button(
                            ui,
                            icons::PLUS,
                            tr("Ajouter un fichier…", "Add a file…", "添加文件…"),
                            Button::Quiet,
                            !picking,
                        )
                        .clicked()
                        {
                            self.analysis.picker = Some(pick_files(ctx.clone()));
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr(
                                "ou glissez-le dans la fenêtre",
                                "or drop it on the window",
                                "或拖到窗口中",
                            ))
                            .font(regular(12.8))
                            .color(p.sub),
                        );
                    });
                    if let Some(why) = self.analysis.no_picker.clone() {
                        self.path_entry(ui, &why);
                    }
                });
        });
        if let Some(i) = removed {
            self.analysis.files.remove(i);
        }
        self.recent_recordings(ui);
    }

    /// Sans sélecteur de fichiers : le chemin, tapé ou collé ; pourquoi il
    /// manque, au survol.
    fn path_entry(&mut self, ui: &mut Ui, why: &str) {
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                RichText::new(tr(
                    "Le sélecteur de fichiers de ce bureau ne répond pas : indiquez le chemin.",
                    "The file chooser of this desktop does not answer: type the path.",
                    "本桌面的文件选择器没有响应：请输入路径。",
                ))
                .font(regular(12.8))
                .color(pal().faint),
            )
            .wrap(),
        )
        .on_hover_text(why);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 110.0).max(160.0);
            let entered = ui
                .add(
                    theme::field(&mut self.analysis.path_field)
                        .desired_width(width)
                        .hint_text("/home/…/reunion.mp4"),
                )
                .lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let clicked = kit::button(
                ui,
                "",
                tr("Ajouter", "Add", "添加"),
                Button::Quiet,
                !self.analysis.path_field.trim().is_empty(),
            )
            .clicked();
            if entered || clicked {
                let path = PathBuf::from(self.analysis.path_field.trim());
                if path.is_file() {
                    self.analysis.add(path);
                    self.analysis.path_field.clear();
                    self.analysis.path_error = None;
                } else {
                    self.analysis.path_error = Some(
                        tr(
                            "Aucun fichier à ce chemin.",
                            "No file at this path.",
                            "该路径下没有文件。",
                        )
                        .to_owned(),
                    );
                }
            }
        });
        if let Some(e) = &self.analysis.path_error {
            kit::callout(ui, pal().warn, e);
        }
    }

    fn recent_recordings(&mut self, ui: &mut Ui) {
        if self.analysis.running() {
            return;
        }
        let stale = self
            .analysis
            .recent
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() > RECENT_AGE);
        if stale {
            let dir = self
                .cfg
                .recording
                .folder
                .as_ref()
                .map(PathBuf::from)
                .or_else(documents);
            let found = dir.map_or_else(Vec::new, |d| recordings(&d));
            self.analysis.recent = Some((Instant::now(), found));
        }
        let chosen = |path: &PathBuf| self.analysis.files.iter().any(|f| &f.path == path);
        let offered: Vec<(String, String, Vec<PathBuf>)> = self
            .analysis
            .recent
            .iter()
            .flat_map(|(_, found)| found)
            .filter(|r| !r.files.iter().all(|(p, _)| chosen(p)))
            .map(|r| {
                let labels: Vec<&str> = r.files.iter().map(|(_, i)| i.label.as_str()).collect();
                (
                    shown_date(&r.started),
                    labels.join(", "),
                    r.files.iter().map(|(p, _)| p.clone()).collect(),
                )
            })
            .collect();
        if offered.is_empty() {
            return;
        }
        ui.add_space(14.0);
        ui.label(
            RichText::new(tr(
                "Enregistrements récents",
                "Recent recordings",
                "最近的录音",
            ))
            .font(semibold(14.0))
            .color(pal().sub),
        );
        ui.add_space(6.0);
        let mut added = None;
        kit::group(ui, |ui| {
            for (i, (date, labels, files)) in offered.iter().enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                kit::row(ui, icons::RECORD, date, labels, 90.0, |ui| {
                    if kit::button(ui, "", tr("Ajouter", "Add", "添加"), Button::Small, true)
                        .clicked()
                    {
                        added = Some(files.clone());
                    }
                });
            }
        });
        if let Some(files) = added {
            self.analyze_files(files);
        }
    }

    fn analysis_options(&mut self, ui: &mut Ui) {
        let engines = engines(&self.cfg.services);
        let chosen = engines.iter().find(|e| e.value == self.cfg.analysis.engine);
        let (name, detail) = chosen.map_or_else(
            || {
                (
                    tr("Service retiré", "Removed service", "已移除的服务").to_owned(),
                    String::new(),
                )
            },
            |e| (e.name.clone(), e.detail.clone()),
        );
        let local: Vec<LocalAsr> = match self.analysis_listener() {
            Listener::Local(kind) => vec![kind],
            _ => Vec::new(),
        };
        let a = &mut self.cfg.analysis;
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::EAR,
                tr("Transcription", "Transcription", "转写"),
                &detail,
                320.0,
                |ui| {
                    egui::ComboBox::from_id_salt("analyse_moteur")
                        .width(300.0)
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            for e in &engines {
                                ui.selectable_value(&mut a.engine, e.value.clone(), &e.name)
                                    .on_hover_text(&e.detail);
                            }
                        });
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::GLOBE_SIMPLE,
                tr("Langue parlée", "Spoken language", "所说语言"),
                "",
                220.0,
                |ui| languages::speech_lang_combo(ui, "analyse_langue", &mut a.language, &local),
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::USERS,
                tr("Interlocuteurs", "Speakers", "说话人"),
                match (a.speakers, a.speaker_engine) {
                    (false, _) => tr(
                        "Une seule voix par fichier.",
                        "One voice per file.",
                        "每个文件一个声音。",
                    ),
                    (true, SpeakerEngine::Precise) => tr(
                        "Précise : les voix des autres suivies sur tout le fichier.",
                        "Precise: other voices followed through the whole file.",
                        "精确：在整个文件中跟踪他人的声音。",
                    ),
                    (true, SpeakerEngine::Light) => tr(
                        "Légère : une voix par phrase.",
                        "Light: one voice per sentence.",
                        "轻量：每句一个声音。",
                    ),
                },
                280.0,
                |ui| {
                    let mut value = a.speakers.then_some(a.speaker_engine);
                    if kit::segmented(
                        ui,
                        &mut value,
                        &[
                            (None, tr("Non", "No", "否")),
                            (
                                Some(SpeakerEngine::Precise),
                                tr("Précise", "Precise", "精确"),
                            ),
                            (Some(SpeakerEngine::Light), tr("Légère", "Light", "轻量")),
                        ],
                    ) {
                        a.speakers = value.is_some();
                        a.speaker_engine = value.unwrap_or(a.speaker_engine);
                    }
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::TRANSLATE,
                tr("Traduction", "Translation", "翻译"),
                tr(
                    "Sur cet ordinateur, l'original gardé.",
                    "On this computer, the original kept.",
                    "在本机翻译，保留原文。",
                ),
                320.0,
                |ui| {
                    if a.translate {
                        languages::lang_combo(ui, "analyse_vers", &mut a.translate_language);
                        ui.add_space(8.0);
                    }
                    kit::segmented(
                        ui,
                        &mut a.translate,
                        &[
                            (false, tr("Non", "No", "否")),
                            (true, tr("Vers", "To", "译为")),
                        ],
                    );
                },
            );
        });
    }

    fn analysis_action(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        if let Some(run) = &self.analysis.run {
            let (text, fraction) = progress_text(run.progress.as_ref());
            let cancelling = self.analysis.cancelled;
            let mut cancel = false;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if cancelling {
                        tr("Arrêt…", "Stopping…", "正在停止…").to_owned()
                    } else {
                        text
                    })
                    .font(regular(14.0))
                    .color(p.text),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    cancel = kit::button(
                        ui,
                        icons::STOP,
                        tr("Annuler", "Cancel", "取消"),
                        Button::Quiet,
                        !cancelling,
                    )
                    .clicked();
                });
            });
            ui.add_space(6.0);
            kit::progress_bar(ui, fraction, ui.available_width());
            if cancel {
                self.analysis.cancel();
            }
        } else {
            let blocked = self.analysis_blocked();
            let mut go = false;
            ui.horizontal(|ui| {
                go = kit::button(
                    ui,
                    icons::WAVEFORM,
                    tr("Analyser", "Analyze", "分析"),
                    Button::Primary,
                    blocked.is_none(),
                )
                .clicked();
                if let Some(why) = &blocked
                    && !self.analysis.files.is_empty()
                {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(RichText::new(why).font(regular(13.0)).color(p.warn))
                            .wrap(),
                    );
                }
            });
            if go {
                self.ask_analysis(ctx);
            }
        }
        match &self.analysis.outcome {
            Some(Ok(n)) => {
                ui.add_space(10.0);
                let text = match (*n, self.analysis.cancelled) {
                    (0, true) => tr(
                        "Analyse annulée : rien n'a été écrit.",
                        "Analysis cancelled: nothing was written.",
                        "分析已取消：未写入任何内容。",
                    )
                    .to_owned(),
                    (n, true) => tr(
                        format!("Analyse annulée : {n} phrases écrites avant l'arrêt."),
                        format!("Analysis cancelled: {n} sentences written before stopping."),
                        format!("分析已取消：停止前写入了 {n} 句。"),
                    ),
                    (0, false) => tr(
                        "Aucune parole trouvée dans ces fichiers.",
                        "No speech found in these files.",
                        "这些文件中未找到语音。",
                    )
                    .to_owned(),
                    (n, false) => tr(
                        format!("Analyse terminée : {n} phrases."),
                        format!("Analysis done: {n} sentences."),
                        format!("分析完成：{n} 句。"),
                    ),
                };
                let (icon, color) = if self.analysis.cancelled {
                    (icons::STOP, p.sub)
                } else {
                    (icons::CHECK_CIRCLE, p.local)
                };
                kit::status_line(ui, icon, color, &text);
            }
            Some(Err(e)) => {
                ui.add_space(10.0);
                kit::callout(
                    ui,
                    p.warn,
                    &tr(
                        format!("Analyse impossible : {e}"),
                        format!("Could not analyze: {e}"),
                        format!("无法分析：{e}"),
                    ),
                );
            }
            None => {}
        }
        for n in &self.analysis.notices {
            ui.add_space(6.0);
            kit::callout(ui, p.warn, n);
        }
    }

    /// Le texte écrit, puis le résumé et les questions.
    fn analysis_result(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if self.seance_window.is_open() {
            self.detached_row(ui, ctx);
        } else {
            self.conversation_live(ui, Place::Page);
        }
        if self.analysis.running() {
            return;
        }
        ui.add_space(14.0);
        egui::Frame::new()
            .fill(pal().surface)
            .stroke(egui::Stroke::new(1.0, pal().border))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(CARD)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.recap_row(ui, ctx);
                self.recap_answers(ui);
            });
    }

    /// La question avant d'effacer la séance qui n'est pas enregistrée.
    fn analysis_question(&mut self, ctx: &egui::Context) {
        if !self.analysis.asking {
            return;
        }
        // Une réponse ou un résumé encore attendu : il manquerait au fichier.
        let writable = !self.recap_awaited();
        let left_out = self.left_out();
        let ((save, go, cancel), closed) = kit::modal(
            ctx,
            "analyser_seance",
            560.0,
            tr(
                "Garder la séance avant d'analyser ?",
                "Keep the session before analyzing?",
                "分析前要保存当前会话吗？",
            ),
            |ui| {
                kit::modal_text(
                    ui,
                    tr(
                        "Le texte du fichier prend sa place, et tout n'en est pas enregistré.",
                        "The text of the file takes its place, and not all of it is saved.",
                        "文件文字将取代当前会话，而它尚未全部保存。",
                    ),
                    false,
                );
                if let Some(text) = left_out {
                    kit::modal_text(ui, text, true);
                }
                if let Some(e) = self.save_error() {
                    kit::modal_warning(ui, e);
                }
            },
            |ui| {
                let save = kit::button(
                    ui,
                    "",
                    tr(
                        "Enregistrer puis analyser",
                        "Save, then analyze",
                        "保存后分析",
                    ),
                    Button::Confirm,
                    writable,
                )
                .clicked();
                let go = kit::button(
                    ui,
                    "",
                    tr(
                        "Analyser sans enregistrer",
                        "Analyze without saving",
                        "不保存直接分析",
                    ),
                    Button::Danger,
                    true,
                )
                .clicked();
                let cancel =
                    kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                        .clicked();
                (save, go, cancel)
            },
        );
        if (save && self.save_text()) || go {
            self.analysis.asking = false;
            self.start_analysis(ctx);
        } else if cancel || closed {
            self.analysis.asking = false;
        }
    }
}

/// Étape en cours, et sa fraction quand elle se compte.
fn progress_text(progress: Option<&Progress>) -> (String, Option<f32>) {
    let loading = || {
        tr(
            "Chargement du modèle…",
            "Loading the model…",
            "正在加载模型…",
        )
        .to_owned()
    };
    match progress {
        None => (tr("Démarrage…", "Starting…", "正在启动…").to_owned(), None),
        Some(Progress::Reading(name)) => (
            tr(
                format!("Lecture de {name}…"),
                format!("Reading {name}…"),
                format!("正在读取 {name}…"),
            ),
            None,
        ),
        Some(Progress::Speakers) => (
            tr(
                "Recherche des interlocuteurs…",
                "Finding the speakers…",
                "正在识别说话人…",
            )
            .to_owned(),
            None,
        ),
        Some(Progress::Loading) | Some(Progress::Notice(_)) => (loading(), None),
        Some(Progress::Transcribing { done, total }) => (
            tr(
                format!("Transcription : {done} sur {total}"),
                format!("Transcribing: {done} of {total}"),
                format!("正在转写：{done}/{total}"),
            ),
            Some(*done as f32 / (*total).max(1) as f32),
        ),
        Some(Progress::Translating) => (
            tr(
                "Dernières traductions…",
                "Last translations…",
                "最后的翻译…",
            )
            .to_owned(),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_address_becomes_its_path() {
        assert_eq!(
            file_path("file:///home/a/r%C3%A9union%201.mp4"),
            Some(PathBuf::from("/home/a/réunion 1.mp4"))
        );
        assert_eq!(
            file_path("file://localhost/tmp/a.wav"),
            Some(PathBuf::from("/tmp/a.wav"))
        );
        assert_eq!(file_path("https://exemple.org/a.wav"), None);
    }

    #[test]
    fn a_recording_microphone_is_me_and_a_file_is_added_once() {
        let mut a = Analysis::default();
        a.add("/x/séance-2026-12-22-09h34-micro.opus".into());
        a.add("/x/séance-2026-12-22-09h34-pw-play.opus".into());
        a.add("/x/séance-2026-12-22-09h34-micro.opus".into());
        let voices: Vec<Voice> = a.files.iter().map(|f| f.voice).collect();
        assert_eq!(voices, [Voice::Me, Voice::Them]);
    }

    #[test]
    fn recordings_of_a_folder_are_grouped_by_session_newest_first() {
        let dir = std::env::temp_dir().join(format!("vb-rec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dossier");
        for name in [
            "séance-2026-12-21-18h00-micro.opus",
            "séance-2026-12-22-09h34-pw-play.opus",
            "séance-2026-12-22-09h34-micro.opus",
            "séance-2026-12-22-09h34.srt",
            "musique.mp3",
        ] {
            std::fs::write(dir.join(name), b"").expect("fichier");
        }
        let found = recordings(&dir);
        std::fs::remove_dir_all(&dir).expect("ménage");
        let summary: Vec<(&str, usize)> = found
            .iter()
            .map(|r| (r.started.as_str(), r.files.len()))
            .collect();
        assert_eq!(summary, [("2026-12-22-09h34", 2), ("2026-12-21-18h00", 1)]);
    }
}
