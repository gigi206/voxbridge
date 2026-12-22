//! Page « Fichiers » : analyser un enregistrement ou tout fichier audio ou
//! vidéo. Les fichiers et qui y parle, puis le moteur, la langue, les
//! interlocuteurs et la traduction ; le texte s'écrit dans la séance, où le
//! résumé, les questions et l'enregistrement du texte marchent comme après
//! une conversation.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText, Ui};
use voxbridge_core::catalog::{EngineId, Pick};
use voxbridge_core::config::{AnalysisEngine, LocalAsr, ServiceConfig, SpeakerEngine};
use voxbridge_core::offers;
use voxbridge_core::transcript::Voice;
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::conversation_page::{CARD, Place};
use super::file_list::FileList;
use super::keep::Then;
use super::shell::Page;
use super::{VoxApp, languages, wake};
use crate::analyze::{self, Job, Progress, Sound, Speakers};
use crate::dictation::listeners::Listener;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{Recorded, recorded};
use crate::subtitles::listening::installed;
use crate::subtitles::local_translation;
use crate::theme::{pal, regular, semibold};

/// Séances enregistrées proposées, au plus.
const RECENT: usize = 4;
/// Le dossier des enregistrements est relu au plus à ce rythme.
const RECENT_AGE: Duration = Duration::from_secs(3);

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

#[derive(Default)]
pub(super) struct Analysis {
    list: FileList,
    run: Option<Run>,
    /// Fin de la dernière analyse : phrases écrites, ou pourquoi elle a
    /// échoué ; `cancelled` : arrêtée par « Annuler ».
    outcome: Option<Result<usize, String>>,
    cancelled: bool,
    notices: Vec<String>,
    recent: Option<(Instant, Vec<Recording>)>,
}

impl Analysis {
    /// Le texte s'efface : ce qu'on en disait aussi (les fichiers restent).
    pub(super) fn forget_outcome(&mut self) {
        self.outcome = None;
        self.notices.clear();
    }

    pub(super) fn running(&self) -> bool {
        self.run.is_some()
    }

    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Relaxed);
            self.cancelled = true;
        }
    }

    fn add(&mut self, path: PathBuf) {
        if self.list.add(path) {
            self.outcome = None;
        }
    }
}

/// Choix de la distinction des interlocuteurs, de la plus légère à la plus
/// précise ; vrai s'il a changé.
pub(super) fn speakers_choice(ui: &mut Ui, value: &mut Option<SpeakerEngine>) -> bool {
    kit::segmented(
        ui,
        value,
        &[
            (None, tr!("Non", "No", "否")),
            (Some(SpeakerEngine::Light), tr!("Légère", "Light", "轻量")),
            (
                Some(SpeakerEngine::Precise),
                tr!("Précise", "Precise", "精确"),
            ),
        ],
    )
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
        [y, m, d, h] => tr!(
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
            tr!(
                "Sur cet ordinateur ; le plus juste.",
                "On this computer; the most accurate.",
                "本机运行；最准确。",
            ),
        ),
        (
            AnalysisEngine::Nemotron,
            LocalAsr::Nemotron,
            tr!(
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
                    tr!(
                        "Votre serveur, sur cet ordinateur.",
                        "Your server, on this computer.",
                        "您的服务器，位于本机。",
                    )
                } else {
                    tr!(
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
        if self.analysis.list.is_empty() {
            return Some(
                tr!(
                    "Ajoutez d'abord un fichier.",
                    "Add a file first.",
                    "请先添加文件。",
                )
                .to_owned(),
            );
        }
        if self.workflows.running() {
            return Some(
                tr!(
                    "Un workflow est en cours : attendez sa fin ou annulez-le.",
                    "A workflow is running: wait for it or cancel it.",
                    "工作流正在运行：请等待结束或取消。",
                )
                .to_owned(),
            );
        }
        if self.writers_busy() {
            return Some(
                tr!(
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
                    return Some(tr!(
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
        if a.speakers
            && self
                .analysis
                .list
                .files()
                .iter()
                .any(|(_, v)| *v == Voice::Them)
        {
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
            sounds: self
                .analysis
                .list
                .files()
                .iter()
                .map(|(path, voice)| (Sound::File(path.clone()), *voice))
                .collect(),
            backups: Vec::new(),
            listener: self.analysis_listener(),
            language: a.language.clone(),
            speakers: a.speakers.then_some(Speakers {
                engine: a.speaker_engine,
                gpu: self.cfg.subtitles.speakers_gpu && GPU_BUILD,
            }),
            translate: a.translate.then(|| a.translate_language.clone()),
        }
    }

    /// « Analyser » : dans une séance neuve.
    pub(super) fn start_analysis(&mut self, ctx: &egui::Context) {
        if self.seance_busy() || self.analysis_blocked().is_some() {
            return;
        }
        if self.seance.started_at().is_some() {
            self.new_seance();
        }
        let job = self.analysis_job();
        let transcript = self.seance.access().transcript();
        self.seance.mark_file();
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
            if self.page == Page::Workflows && self.workflows.takes_files() {
                self.workflows.add_files(dropped);
            } else {
                self.analyze_files(dropped);
            }
        }
        let a = &mut self.analysis;
        if a.list.poll() {
            a.outcome = None;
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
                    break Some(Err(tr!(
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
                self.analysis.list.clear();
                self.analysis.outcome = None;
            }
            files.into_iter().for_each(|f| self.analysis.add(f));
        }
        self.page = Page::Files;
    }

    pub(super) fn analysis_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        kit::page_title(
            ui,
            tr!("Analyser un fichier", "Analyze a file", "分析文件"),
            tr!(
                "Texte, sous-titres, interlocuteurs et traduction, à partir d'un enregistrement ou de tout fichier audio ou vidéo.",
                "Text, subtitles, speakers and translation, from a recording or any audio or video file.",
                "从录音或任意音频、视频文件中获得文字、字幕、说话人和译文。",
            ),
        );
        let running = self.analysis.running();
        ui.add_space(20.0);
        ui.add_enabled_ui(!running, |ui| {
            self.analysis_sources(ui);
            ui.add_space(20.0);
            self.analysis_options(ui);
        });
        ui.add_space(16.0);
        self.analysis_action(ui, ctx);
        if self.seance.holds_file() {
            ui.add_space(24.0);
            self.analysis_result(ui, ctx);
        }
    }

    fn analysis_sources(&mut self, ui: &mut Ui) {
        let together = tr!(
            "Analysés ensemble, ces fichiers sont pris au même moment : leurs phrases s'entremêlent à l'heure où elles sont dites.",
            "Analyzed together, these files are taken as the same moment: their sentences interleave by the time they are said.",
            "一起分析的文件视为同一时间段：句子按说出的时间交错排列。",
        );
        if self.analysis.list.show(ui, together) {
            self.analysis.outcome = None;
        }
        self.recent_recordings(ui);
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
            let dir = crate::record::folder(&self.cfg.recording);
            let found = dir.map_or_else(Vec::new, |d| recordings(&d));
            self.analysis.recent = Some((Instant::now(), found));
        }
        let chosen = |path: &PathBuf| self.analysis.list.holds(path);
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
            RichText::new(tr!(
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
                    if kit::button(ui, "", tr!("Ajouter", "Add", "添加"), Button::Small, true)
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
                    tr!("Service retiré", "Removed service", "已移除的服务").to_owned(),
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
                tr!("Transcription", "Transcription", "转写"),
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
                tr!("Langue parlée", "Spoken language", "所说语言"),
                "",
                220.0,
                |ui| languages::speech_lang_combo(ui, "analyse_langue", &mut a.language, &local),
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::USERS,
                tr!("Interlocuteurs", "Speakers", "说话人"),
                match (a.speakers, a.speaker_engine) {
                    (false, _) => tr!(
                        "Une seule voix par fichier.",
                        "One voice per file.",
                        "每个文件一个声音。",
                    ),
                    (true, SpeakerEngine::Precise) => tr!(
                        "Précise : les voix des autres suivies sur tout le fichier.",
                        "Precise: other voices followed through the whole file.",
                        "精确：在整个文件中跟踪他人的声音。",
                    ),
                    (true, SpeakerEngine::Light) => tr!(
                        "Légère : une voix par phrase.",
                        "Light: one voice per sentence.",
                        "轻量：每句一个声音。",
                    ),
                },
                280.0,
                |ui| {
                    let mut value = a.speakers.then_some(a.speaker_engine);
                    if speakers_choice(ui, &mut value) {
                        a.speakers = value.is_some();
                        a.speaker_engine = value.unwrap_or(a.speaker_engine);
                    }
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::TRANSLATE,
                tr!("Traduction", "Translation", "翻译"),
                tr!(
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
                            (false, tr!("Non", "No", "否")),
                            (true, tr!("Vers", "To", "译为")),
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
                        tr!("Arrêt…", "Stopping…", "正在停止…").to_owned()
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
                        tr!("Annuler", "Cancel", "取消"),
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
                    tr!("Analyser", "Analyze", "分析"),
                    Button::Primary,
                    blocked.is_none(),
                )
                .clicked();
                if let Some(why) = &blocked
                    && !self.analysis.list.is_empty()
                {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Label::new(RichText::new(why).font(regular(13.0)).color(p.warn))
                            .wrap(),
                    );
                }
            });
            if go {
                self.replace_seance(Then::Analyze, ctx);
            }
        }
        match &self.analysis.outcome {
            Some(Ok(n)) => {
                ui.add_space(10.0);
                let text = match (*n, self.analysis.cancelled) {
                    (0, true) => tr!(
                        "Analyse annulée : rien n'a été écrit.",
                        "Analysis cancelled: nothing was written.",
                        "分析已取消：未写入任何内容。",
                    )
                    .to_owned(),
                    (n, true) => tr!(
                        format!("Analyse annulée : {n} phrases écrites avant l'arrêt."),
                        format!("Analysis cancelled: {n} sentences written before stopping."),
                        format!("分析已取消：停止前写入了 {n} 句。"),
                    ),
                    (0, false) => tr!(
                        "Aucune parole trouvée dans ces fichiers.",
                        "No speech found in these files.",
                        "这些文件中未找到语音。",
                    )
                    .to_owned(),
                    (n, false) => tr!(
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
                    &tr!(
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
}

/// Étape en cours, et sa fraction quand elle se compte.
pub(super) fn progress_text(progress: Option<&Progress>) -> (String, Option<f32>) {
    let loading = || {
        tr!(
            "Chargement du modèle…",
            "Loading the model…",
            "正在加载模型…",
        )
        .to_owned()
    };
    match progress {
        None => (tr!("Démarrage…", "Starting…", "正在启动…").to_owned(), None),
        Some(Progress::Reading(name)) => (
            tr!(
                format!("Lecture de {name}…"),
                format!("Reading {name}…"),
                format!("正在读取 {name}…"),
            ),
            None,
        ),
        Some(Progress::Speakers) => (
            tr!(
                "Recherche des interlocuteurs…",
                "Finding the speakers…",
                "正在识别说话人…",
            )
            .to_owned(),
            None,
        ),
        Some(Progress::Loading) | Some(Progress::Notice(_)) => (loading(), None),
        Some(Progress::Transcribing { done, total }) => (
            tr!(
                format!("Transcription : {done} sur {total}"),
                format!("Transcribing: {done} of {total}"),
                format!("正在转写：{done}/{total}"),
            ),
            Some(*done as f32 / (*total).max(1) as f32),
        ),
        Some(Progress::Translating) => (
            tr!(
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
