//! Page « Workflows » : des enchaînements composés par l'utilisateur à partir
//! des moteurs des pages (un départ, des étapes qui s'emboîtent, des
//! sorties). En haut, on le lance ; en dessous, on le compose. Chaque
//! changement s'enregistre dans `workflows.toml`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Layout, Margin, Popup, PopupCloseBehavior, RectAlign, RichText, Ui,
};
use voxbridge_core::catalog::{self, Activity, Availability, EngineId, Langs, Offer, Pick, Slot};
use voxbridge_core::config::{Lang, LocalAsr, SpeakerEngine};
use voxbridge_core::offers::State;
use voxbridge_core::workflow::{Kind, Output, Problem, Source, Step, Template, Workflow, choices};
use voxbridge_pocket::Language;

use super::chain::{Need, RowView, World, engine_detail, opened_now, place_badge, selectable};
use super::file_list::FileList;
use super::local_models::{self, LocalModel};
use super::reading_page::pocket_voice_list;
use super::{SAVE_DELAY, VoxApp, analysis, languages, wake};
use crate::analyze;
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{MicTake, TAKE_MOST};
use crate::theme::{self, pal, regular, semibold};
use crate::workflow::store::{self, Store};
use crate::workflow::{Input, Outcome, Phrase, Progress, Setup, plain};

/// Largeur de la liste d'un moteur ou d'une voix.
const POPUP_WIDTH: f32 = 400.0;
/// Largeur des réglages à droite d'une ligne.
const CONTROL: f32 = 360.0;
/// Au-delà, le nom d'un moteur est abrégé sur son bouton.
const NAME_CHARS: usize = 34;

/// Ce que la page garde d'une image à l'autre.
#[derive(Default)]
pub(super) struct WorkflowUi {
    store: Store,
    selected: Option<String>,
    /// Depuis quand un changement attend d'être écrit.
    changed_at: Option<Instant>,
    save_error: Option<String>,
    /// La suppression demande confirmation.
    deleting: bool,
    /// Ce qu'on donne au lancement.
    files: FileList,
    text: String,
    run: Option<Running>,
    /// Ce qu'a donné le dernier lancement.
    results: Option<Results>,
    /// Prise au micro en cours, et le workflow qu'elle lancera.
    take: Option<(String, MicTake)>,
    /// La dernière prise traitée : relancée sans reparler.
    last_take: Option<(String, Arc<Vec<f32>>)>,
    take_error: Option<String>,
}

/// Ce qu'on demande à la prise au micro.
enum TakeOrder {
    Start,
    Finish,
    Abandon,
    Again,
}

enum Msg {
    Progress(Progress),
    Done(Result<Outcome, String>),
}

/// Un lancement en cours.
struct Running {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    name: String,
    listening: Option<analyze::Progress>,
    step: usize,
}

/// Ce que rend un lancement, à mesure.
struct Results {
    /// Workflow lancé.
    id: String,
    kinds: Vec<Kind>,
    /// Il joue une voix : la lecture attend.
    plays: bool,
    texts: BTreeMap<usize, Vec<Phrase>>,
    notices: Vec<String>,
    /// Fin : fichiers écrits, ou pourquoi il a échoué.
    end: Option<Result<Outcome, String>>,
    cancelled: bool,
}

impl WorkflowUi {
    pub(super) fn load() -> Self {
        Self {
            store: store::load(),
            ..Self::default()
        }
    }

    /// Un lancement, ou la prise qui le précède.
    pub(super) fn running(&self) -> bool {
        self.run.is_some() || self.take.is_some()
    }

    /// Le workflow `id` est pris au micro ou lancé.
    fn busy(&self, id: &str) -> bool {
        self.take.as_ref().is_some_and(|(taken, _)| taken == id)
            || self.run.is_some() && self.results.as_ref().is_some_and(|r| r.id == id)
    }

    /// Avant de quitter : arrête le lancement et rend le micro.
    pub(super) fn shutdown(&mut self) {
        self.cancel();
        self.take = None;
    }

    /// Un lancement qui jouera une voix : il tient le flux de lecture.
    pub(super) fn speaking(&self) -> bool {
        self.run.is_some() && self.results.as_ref().is_some_and(|r| r.plays)
    }

    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Relaxed);
            if let Some(results) = &mut self.results {
                results.cancelled = true;
            }
        }
    }

    /// Le workflow montré part de fichiers : ceux qu'on dépose sont pour lui.
    pub(super) fn takes_files(&self) -> bool {
        self.selected().is_some_and(|w| w.source == Source::Files)
    }

    pub(super) fn add_files(&mut self, files: Vec<PathBuf>) {
        for file in files {
            self.files.add(file);
        }
    }

    pub(super) fn list(&self) -> &[Workflow] {
        &self.store.workflows.list
    }

    /// Celui qu'on regarde (le premier tant que rien n'est choisi).
    pub(super) fn selected(&self) -> Option<&Workflow> {
        let list = self.list();
        list.iter()
            .find(|w| Some(&w.id) == self.selected.as_ref())
            .or_else(|| list.first())
    }

    fn keep(&mut self, edited: Workflow) {
        let list = &mut self.store.workflows.list;
        if let Some(w) = list.iter_mut().find(|w| w.id == edited.id)
            && *w != edited
        {
            *w = edited;
            self.changed_at = Some(Instant::now());
        }
    }

    /// Écrit ce qui a changé, après une pause (`now` : tout de suite) ;
    /// vrai tant qu'un changement attend.
    pub(super) fn save(&mut self, now: bool) -> bool {
        if self
            .changed_at
            .is_some_and(|t| now || t.elapsed() >= SAVE_DELAY)
        {
            self.save_error = self.store.save().err();
            self.changed_at = None;
        }
        self.changed_at.is_some()
    }
}

/// Ce que choisit un bouton de moteur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Choosing {
    Main,
    Backup(usize),
    NewBackup,
}

fn title_of(w: &Workflow) -> String {
    let name = w.name.trim();
    if name.is_empty() {
        tr!("Sans titre", "Untitled", "未命名").to_owned()
    } else {
        name.to_owned()
    }
}

fn kind_title(kind: Kind) -> &'static str {
    match kind {
        Kind::Listen => tr!("Transcrire", "Transcribe", "转写"),
        Kind::Translate => tr!("Traduire", "Translate", "翻译"),
        Kind::Instruct => tr!("Appliquer une consigne", "Apply an instruction", "执行指令"),
        Kind::Speak => tr!("Dire à voix haute", "Say it aloud", "朗读"),
    }
}

fn kind_about(kind: Kind) -> &'static str {
    match kind {
        Kind::Listen => tr!(
            "Le son devient du texte, phrase par phrase.",
            "Sound becomes text, sentence by sentence.",
            "声音逐句转为文字。",
        ),
        Kind::Translate => tr!(
            "Le texte passe dans une autre langue.",
            "The text goes into another language.",
            "文字译成另一种语言。",
        ),
        Kind::Instruct => tr!(
            "Résumer, reformuler, extraire… d'après votre consigne.",
            "Summarize, rephrase, extract… following your instruction.",
            "按您的指令总结、改写、提取等。",
        ),
        Kind::Speak => tr!(
            "Le texte devient une voix ; rien ne suit.",
            "The text becomes a voice; nothing follows.",
            "文字变为语音；之后没有步骤。",
        ),
    }
}

fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Listen => icons::EAR,
        Kind::Translate => icons::TRANSLATE,
        Kind::Instruct => icons::CHAT_TEXT,
        Kind::Speak => icons::SPEAKER_HIGH,
    }
}

/// Emplacement d'une page qui fait le même travail (mêmes pastilles).
fn slot_of(kind: Kind) -> Slot {
    match kind {
        Kind::Listen => Slot::Listen,
        Kind::Translate => Slot::Translate,
        Kind::Instruct => Slot::Recap,
        Kind::Speak => Slot::Voice,
    }
}

/// Page dont les explications des moteurs conviennent à ce travail.
fn activity_of(kind: Kind) -> Activity {
    match kind {
        Kind::Listen => Activity::Dictation,
        Kind::Translate | Kind::Instruct => Activity::Conversation,
        Kind::Speak => Activity::Reading,
    }
}

fn output_title(output: Output) -> (&'static str, &'static str) {
    match output {
        Output::Copy => (
            tr!("Copier le texte", "Copy the text", "复制文字"),
            tr!(
                "Dans le presse-papiers, à la fin.",
                "To the clipboard, at the end.",
                "完成后放入剪贴板。",
            ),
        ),
        Output::Save => (
            tr!("Enregistrer le texte", "Save the text", "保存文字"),
            tr!(
                "Un fichier .txt, et des sous-titres .srt s'il est daté, dans le dossier des enregistrements.",
                "A .txt file, plus .srt subtitles when it is timed, in the recordings folder.",
                "保存到录音文件夹：.txt 文件；带时间时另存 .srt 字幕。",
            ),
        ),
        Output::Play => (
            tr!("Jouer la voix", "Play the voice", "播放语音"),
            tr!(
                "Sur la sortie de la lecture à voix haute.",
                "On the read-aloud output.",
                "从“朗读”的输出设备播放。",
            ),
        ),
        Output::SaveSound => (
            tr!("Enregistrer la voix", "Save the voice", "保存语音"),
            tr!(
                "Un fichier son au format des enregistrements, dans leur dossier.",
                "A sound file in the recording format, in their folder.",
                "按录音格式保存到录音文件夹。",
            ),
        ),
    }
}

fn short(name: &str) -> String {
    if name.chars().count() <= NAME_CHARS {
        return name.to_owned();
    }
    let cut: String = name.chars().take(NAME_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Moteurs sur cet ordinateur de l'écoute : ils bornent les langues offertes.
fn local_asr(w: &Workflow) -> Vec<LocalAsr> {
    match w.steps.first().map(|s| (s.kind, &s.pick.engine)) {
        Some((Kind::Listen, EngineId::Nemotron)) => vec![LocalAsr::Nemotron],
        Some((Kind::Listen, EngineId::Cohere)) => vec![LocalAsr::Cohere],
        _ => Vec::new(),
    }
}

impl VoxApp {
    pub(super) fn workflows_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        kit::page_title(
            ui,
            tr!("Workflows", "Workflows", "工作流"),
            tr!(
                "Vos enchaînements : d'une prise au micro, de fichiers ou d'un texte jusqu'au texte ou à la voix.",
                "Your own chains: from a mic take, files or a text to text or speech.",
                "自定义流程：从麦克风录音、文件或文本到文字或语音。",
            ),
        );
        let p = pal();
        let store = &self.workflows.store;
        let editable = store.read_only.is_none();
        if let Some(why) = &store.read_only {
            kit::callout(ui, p.warn, why);
        }
        let hidden = store.workflows.unreadable();
        if hidden > 0 {
            kit::callout(
                ui,
                p.warn,
                &tr!(
                    format!(
                        "Workflows non affichés, écrits par une version plus récente et gardés tels quels : {hidden}."
                    ),
                    format!(
                        "Workflows not shown, written by a newer version and kept as they are: {hidden}."
                    ),
                    format!("由较新版本写入、原样保留但未显示的工作流：{hidden} 个。"),
                ),
            );
        }
        if let Some(e) = &self.workflows.save_error {
            kit::callout(ui, p.warn, e);
        }
        ui.add_space(20.0);
        let Some(mut edited) = self.workflows.selected().cloned() else {
            ui.add_enabled_ui(editable, |ui| self.workflow_start(ui));
            return;
        };
        let hibiki = self.cfg.hibiki.weights;
        let world = self.world_of(edited.parts(hibiki));
        // La liste reste ouverte en lecture seule : on regarde les autres.
        self.workflow_picker(ui, &mut edited, editable);
        ui.add_space(16.0);
        self.workflow_launch(ui, ctx, &world, &edited);
        ui.add_space(28.0);
        kit::section_head(
            ui,
            tr!("Composition", "Composition", "组成"),
            tr!(
                "Le départ, les étapes dans l'ordre, et ce qu'on fait du résultat.",
                "Where it starts, the steps in order, and what happens to the result.",
                "起点、按顺序执行的步骤，以及结果的处理方式。",
            ),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        ui.add_enabled_ui(editable, |ui| {
            self.workflow_source(ui, &world, &mut edited);
            self.workflow_steps(ui, &world, &mut edited);
            workflow_outputs(ui, &mut edited);
        });
        self.workflows.keep(edited);
        self.delete_workflow_confirm(ctx);
    }

    /// Ce qu'on donne, « Lancer », la progression et le résultat.
    fn workflow_launch(&mut self, ui: &mut Ui, ctx: &egui::Context, world: &World, w: &Workflow) {
        match w.source {
            Source::Text => self.workflow_text_input(ui),
            Source::Files => {
                let together = tr!(
                    "Traités ensemble, ces fichiers sont pris au même moment : leurs phrases s'entremêlent à l'heure où elles sont dites.",
                    "Processed together, these files are taken as the same moment: their sentences interleave by the time they are said.",
                    "一起处理的文件视为同一时间段：句子按说出的时间交错排列。",
                );
                self.workflows.files.show(ui, together);
            }
            Source::Microphone => {}
        }
        ui.add_space(12.0);
        let ready = self.workflow_status(ui, ctx, world, w);
        self.workflow_action(ui, ctx, w, ready);
        self.workflow_results(ui, w);
    }

    fn workflow_text_input(&mut self, ui: &mut Ui) {
        kit::group(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let hint = tr!(
                        "Écrivez ou collez le texte…",
                        "Type or paste the text…",
                        "输入或粘贴文本…",
                    );
                    egui::ScrollArea::vertical()
                        .id_salt("workflow_texte")
                        .max_height(220.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.workflows.text)
                                    .id_salt("workflow_texte_donne")
                                    .desired_rows(4)
                                    .desired_width(f32::INFINITY)
                                    .margin(Margin::symmetric(10, 6))
                                    .hint_text(hint),
                            );
                        });
                });
        });
    }

    /// Pourquoi « Lancer » ne peut pas partir, hors ce que dit
    /// `workflow_status`.
    fn workflow_blocked(&self, w: &Workflow) -> Option<String> {
        let why = if w.source == Source::Text && self.workflows.text.trim().is_empty() {
            tr!(
                "Écrivez ou collez d'abord un texte.",
                "Type or paste a text first.",
                "请先输入或粘贴文本。",
            )
        } else if w.source == Source::Files && self.workflows.files.is_empty() {
            tr!(
                "Ajoutez d'abord un fichier.",
                "Add a file first.",
                "请先添加文件。",
            )
        } else if self.analysis.running() {
            tr!(
                "Une analyse de fichier est en cours (page « Fichiers »).",
                "A file analysis is running (“Files” page).",
                "正在分析文件（“文件”页面）。",
            )
        } else if w.outputs.contains(&Output::Play) && self.reading.running() {
            tr!(
                "La lecture à voix haute est en cours : arrêtez-la d'abord.",
                "Reading aloud is running: stop it first.",
                "正在朗读：请先停止。",
            )
        } else {
            return None;
        };
        Some(why.to_owned())
    }

    fn workflow_action(&mut self, ui: &mut Ui, ctx: &egui::Context, w: &Workflow, ready: bool) {
        let p = pal();
        if let Some(run) = &self.workflows.run {
            let (text, fraction) = self.run_progress(run);
            let cancelling = self.workflows.results.as_ref().is_some_and(|r| r.cancelled);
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
                self.workflows.cancel();
            }
            return;
        }
        if w.source == Source::Microphone || self.workflows.take.is_some() {
            self.workflow_take(ui, ctx, w, ready);
            return;
        }
        let blocked = self.workflow_blocked(w);
        let mut go = false;
        ui.horizontal(|ui| {
            go = kit::button(
                ui,
                icons::PLAY,
                tr!("Lancer", "Run", "运行"),
                Button::Primary,
                ready && blocked.is_none(),
            )
            .clicked();
            if let Some(why) = &blocked
                && ready
            {
                ui.add_space(8.0);
                ui.add(
                    egui::Label::new(RichText::new(why).font(regular(13.0)).color(p.sub)).wrap(),
                );
            }
        });
        if go {
            let input = match w.source {
                Source::Text => Input::Text(self.workflows.text.clone()),
                Source::Files => Input::Files(self.workflows.files.files().to_vec()),
                Source::Microphone => return,
            };
            self.start_workflow(w, input, ctx);
        }
    }

    /// Micro d'une prise : celui des Réglages, sinon celui du système.
    fn take_mic(&self) -> Option<String> {
        self.cfg
            .audio
            .mic
            .clone()
            .or_else(|| self.default_source.clone())
    }

    /// Prendre, puis « Arrêter et lancer » ; ou relancer la dernière prise.
    fn workflow_take(&mut self, ui: &mut Ui, ctx: &egui::Context, w: &Workflow, ready: bool) {
        let p = pal();
        let mut order = None;
        if let Some((id, take)) = &self.workflows.take {
            let seconds = take.elapsed().as_secs();
            let name = self
                .workflows
                .list()
                .iter()
                .find(|x| &x.id == id)
                .map_or_else(String::new, title_of);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icons::RECORD)
                        .font(regular(16.0))
                        .color(p.live),
                );
                let time = format!("{}:{:02}", seconds / 60, seconds % 60);
                let text = tr!(
                    format!("Prise en cours pour « {name} » : {time}"),
                    format!("Recording for “{name}”: {time}"),
                    format!("正在为“{name}”录音：{time}"),
                );
                ui.label(RichText::new(text).font(regular(14.0)).color(p.text));
            });
            if take.elapsed() >= TAKE_MOST {
                kit::callout(
                    ui,
                    p.warn,
                    tr!(
                        "La prise a atteint sa longueur maximale : la suite n'est pas gardée.",
                        "The recording reached its maximum length: what follows is not kept.",
                        "录音已达最长时间：之后的内容不再保留。",
                    ),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if kit::button(
                    ui,
                    icons::PLAY,
                    tr!("Arrêter et lancer", "Stop and run", "停止并运行"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    order = Some(TakeOrder::Finish);
                }
                if kit::button(
                    ui,
                    "",
                    tr!("Abandonner", "Discard", "放弃"),
                    Button::Quiet,
                    true,
                )
                .clicked()
                {
                    order = Some(TakeOrder::Abandon);
                }
            });
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            let mic = self.take_mic();
            let blocked = self.workflow_blocked(w).or_else(|| {
                if mic.is_none() {
                    Some(i18n::no_mic().to_owned())
                } else if self.mic_unplugged(mic.as_ref()) {
                    Some(
                        tr!(
                            "Le micro choisi dans les Réglages n'est pas branché.",
                            "The microphone chosen in Settings is not plugged in.",
                            "设置中选择的麦克风未连接。",
                        )
                        .to_owned(),
                    )
                } else {
                    None
                }
            });
            let again = self
                .workflows
                .last_take
                .as_ref()
                .is_some_and(|(id, _)| id == &w.id);
            ui.horizontal(|ui| {
                if kit::button(
                    ui,
                    icons::RECORD,
                    tr!("Prendre au micro", "Record", "开始录音"),
                    Button::Primary,
                    ready && blocked.is_none(),
                )
                .clicked()
                {
                    order = Some(TakeOrder::Start);
                }
                if again
                    && kit::button(
                        ui,
                        "",
                        tr!(
                            "Relancer la dernière prise",
                            "Run the last recording again",
                            "再次运行上次录音",
                        ),
                        Button::Quiet,
                        ready && blocked.is_none(),
                    )
                    .clicked()
                {
                    order = Some(TakeOrder::Again);
                }
            });
            ui.add_space(6.0);
            let mics = self.mics();
            let heard = mic
                .as_ref()
                .and_then(|m| mics.iter().find(|(n, _)| n == m))
                .map(|(_, description)| description.clone());
            if ready && let Some(why) = &blocked {
                ui.add(
                    egui::Label::new(RichText::new(why).font(regular(13.0)).color(p.sub)).wrap(),
                );
            } else if let Some(heard) = heard {
                let origin = if self.cfg.audio.mic.is_some() {
                    tr!("Réglages", "Settings", "设置")
                } else {
                    tr!("système", "system", "系统")
                };
                kit::hint(
                    ui,
                    &tr!(
                        format!("Micro : {heard} ({origin})."),
                        format!("Microphone: {heard} ({origin})."),
                        format!("麦克风：{heard}（{origin}）。"),
                    ),
                );
            }
        }
        if let Some(e) = &self.workflows.take_error {
            kit::callout(ui, p.warn, e);
        }
        if let Some(order) = order {
            self.take_order(order, w, ctx);
        }
    }

    fn take_order(&mut self, order: TakeOrder, w: &Workflow, ctx: &egui::Context) {
        self.workflows.take_error = None;
        match order {
            TakeOrder::Start => {
                let Some(mic) = self.take_mic() else {
                    return;
                };
                match MicTake::start(&self.pw, &mic) {
                    Ok(take) => {
                        self.workflows.take = Some((w.id.clone(), take));
                        self.workflows.results = None;
                    }
                    Err(e) => self.workflows.take_error = Some(e),
                }
            }
            TakeOrder::Abandon => self.workflows.take = None,
            TakeOrder::Finish => {
                let Some((id, take)) = self.workflows.take.take() else {
                    return;
                };
                self.run_take(id, Arc::new(take.finish()), ctx);
            }
            TakeOrder::Again => {
                let Some((id, samples)) = self.workflows.last_take.take() else {
                    return;
                };
                self.run_take(id, samples, ctx);
            }
        }
    }

    /// Lance le workflow `id` sur la prise, gardée pour la relancer.
    fn run_take(&mut self, id: String, samples: Arc<Vec<f32>>, ctx: &egui::Context) {
        let Some(w) = self.workflows.list().iter().find(|x| x.id == id).cloned() else {
            return;
        };
        // Son résultat s'affiche, même si on en regardait un autre.
        self.workflows.selected = Some(id.clone());
        self.workflows.last_take = Some((id, samples.clone()));
        // Une lecture a pu démarrer pendant la prise : elle est gardée, et la
        // page dit pourquoi le workflow attend.
        if self.workflow_blocked(&w).is_none() {
            self.start_workflow(&w, Input::Take(samples), ctx);
        }
    }

    /// Où en est le lancement, et sa fraction quand elle se compte.
    fn run_progress(&self, run: &Running) -> (String, Option<f32>) {
        let results = self.workflows.results.as_ref();
        let total = results.map_or(0, |r| r.kinds.len());
        let (detail, fraction) = match &run.listening {
            Some(listening) => analysis::progress_text(Some(listening)),
            None => {
                let doing = results
                    .and_then(|r| r.kinds.get(run.step))
                    .map_or_else(String::new, |&kind| kind_title(kind).to_owned());
                (format!("{doing}…"), None)
            }
        };
        let (n, name) = (run.step + 1, &run.name);
        let text = tr!(
            format!("« {name} », étape {n} sur {total} : {detail}"),
            format!("“{name}”, step {n} of {total}: {detail}"),
            format!("“{name}”，第 {n}/{total} 步：{detail}"),
        );
        (text, fraction)
    }

    fn start_workflow(&mut self, w: &Workflow, input: Input, ctx: &egui::Context) {
        let plays = w.outputs.contains(&Output::Play);
        let setup = Setup::new(&self.cfg, None, plays.then(|| self.pw.clone()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (workflow, stop, ctx) = (w.clone(), cancel.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("workflow".into())
            .spawn(move || {
                let report = |p| {
                    let _ = tx.send(Msg::Progress(p));
                    wake(&ctx);
                };
                let result = crate::workflow::run(&workflow, input, &setup, &stop, &report);
                let _ = tx.send(Msg::Done(result));
                wake(&ctx);
            });
        let mut results = Results {
            id: w.id.clone(),
            kinds: w.steps.iter().map(|s| s.kind).collect(),
            plays,
            texts: BTreeMap::new(),
            notices: Vec::new(),
            end: None,
            cancelled: false,
        };
        match spawned {
            Ok(_) => {
                self.workflows.run = Some(Running {
                    rx,
                    cancel,
                    name: title_of(w),
                    listening: None,
                    step: 0,
                });
            }
            Err(e) => results.end = Some(Err(e.to_string())),
        }
        self.workflows.results = Some(results);
    }

    /// Messages du lancement et du sélecteur de fichiers : à chaque image.
    pub(super) fn poll_workflow(&mut self, ctx: &egui::Context) {
        let ui = &mut self.workflows;
        ui.files.poll();
        let (Some(run), Some(results)) = (&mut ui.run, &mut ui.results) else {
            return;
        };
        let end = loop {
            match run.rx.try_recv() {
                // Les incidents de l'écoute arrivent aussi à part.
                Ok(Msg::Progress(Progress::Listening(analyze::Progress::Notice(_)))) => {}
                Ok(Msg::Progress(Progress::Listening(p))) => run.listening = Some(p),
                Ok(Msg::Progress(Progress::Step { step })) => {
                    run.step = step;
                    run.listening = None;
                }
                Ok(Msg::Progress(Progress::Text { step, phrases })) => {
                    results.texts.insert(step, phrases);
                }
                Ok(Msg::Progress(Progress::Notice(n))) => {
                    if !results.notices.contains(&n) {
                        results.notices.push(n);
                    }
                }
                Ok(Msg::Done(end)) => break Some(end),
                Err(TryRecvError::Empty) => break None,
                Err(TryRecvError::Disconnected) => {
                    break Some(Err(tr!(
                        "le workflow s'est arrêté de façon inattendue",
                        "the workflow stopped unexpectedly",
                        "工作流意外停止",
                    )
                    .to_owned()));
                }
            }
        };
        if let Some(end) = end {
            if let Ok(Outcome {
                copy: Some(text), ..
            }) = &end
            {
                ctx.copy_text(text.clone());
            }
            results.end = Some(end);
            ui.run = None;
        }
    }

    /// Ce qu'a rendu le dernier lancement de ce workflow.
    fn workflow_results(&self, ui: &mut Ui, w: &Workflow) {
        let p = pal();
        let Some(results) = self.workflows.results.as_ref().filter(|r| r.id == w.id) else {
            return;
        };
        for notice in &results.notices {
            ui.add_space(8.0);
            kit::callout(ui, p.sub, notice);
        }
        for (&step, phrases) in &results.texts {
            let Some(&kind) = results.kinds.get(step) else {
                continue;
            };
            let text = plain(phrases);
            if !text.is_empty() {
                ui.add_space(12.0);
                result_card(ui, step, kind, &text);
            }
        }
        match &results.end {
            Some(Err(e)) => {
                ui.add_space(8.0);
                kit::callout(ui, p.warn, e);
            }
            Some(Ok(outcome)) => {
                ui.add_space(8.0);
                if results.cancelled {
                    kit::hint(
                        ui,
                        tr!(
                            "Arrêté avant la fin.",
                            "Stopped before the end.",
                            "已中途停止。",
                        ),
                    );
                }
                if outcome.copy.is_some() {
                    kit::status_line(
                        ui,
                        icons::CHECK_CIRCLE,
                        p.local,
                        tr!(
                            "Texte copié dans le presse-papiers.",
                            "Text copied to the clipboard.",
                            "文字已复制到剪贴板。",
                        ),
                    );
                }
                saved_files(ui, &outcome.saved);
            }
            None => {}
        }
    }

    /// Aucun workflow : par quoi commencer.
    fn workflow_start(&mut self, ui: &mut Ui) {
        let p = pal();
        let mut chosen = None;
        kit::group(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(18, 16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr!(
                                "Un workflow enchaîne ce que voxbridge sait faire : transcrire, traduire, appliquer une consigne, dire à voix haute.",
                                "A workflow chains what voxbridge can do: transcribe, translate, apply an instruction, say it aloud.",
                                "工作流将 voxbridge 的能力串联起来：转写、翻译、执行指令、朗读。",
                            ))
                            .font(regular(14.0))
                            .color(p.text),
                        )
                        .wrap(),
                    );
                    ui.label(
                        RichText::new(tr!("Partir d'un modèle :", "Start from a template:", "从模板开始："))
                            .font(semibold(13.5))
                            .color(p.sub),
                    );
                    ui.horizontal_wrapped(|ui| {
                        for template in Template::ALL {
                            if kit::button(ui, icons::PLUS, template.title(), Button::Quiet, true)
                                .clicked()
                            {
                                chosen = Some(template);
                            }
                        }
                    });
                });
        });
        if let Some(template) = chosen {
            self.new_workflow(template);
        }
    }

    fn new_workflow(&mut self, template: Template) {
        let language = match template {
            Template::DictateTranslated => self.cfg.dictation.language.clone(),
            Template::SummarizeFile => self.cfg.analysis.language.clone(),
            Template::ReadTranslated | Template::Empty => self.cfg.reader.language.clone(),
        };
        let target = self.cfg.outgoing.flow.target_lang.clone();
        // De quoi juger les moteurs à ces deux langues.
        let probe = Workflow {
            id: String::new(),
            name: String::new(),
            source: Source::Text,
            language: language.clone(),
            outputs: Vec::new(),
            steps: vec![Step {
                to: Some(target.clone()),
                ..Step::new(Kind::Translate, Pick::engine(EngineId::HyMt3))
            }],
        };
        let world = self.world_of(probe.parts(self.cfg.hibiki.weights));
        let id = self.workflows.store.workflows.free_id();
        let mut workflow = world.with(|cx| template.build(id.clone(), &language, &target, cx));
        if workflow.source == Source::Text && workflow.language.is_auto() {
            workflow.language = Lang::new("fr");
        }
        self.workflows.store.workflows.list.push(workflow);
        self.workflows.selected = Some(id);
        self.workflows.changed_at = Some(Instant::now());
    }

    fn workflow_picker(&mut self, ui: &mut Ui, edited: &mut Workflow, editable: bool) {
        let mut chosen = None;
        let mut template = None;
        kit::group(ui, |ui| {
            let title = tr!("Workflow", "Workflow", "工作流");
            kit::row(ui, icons::FLOW_ARROW, title, "", CONTROL, |ui| {
                let delete = tr!(
                    "Supprimer ce workflow",
                    "Delete this workflow",
                    "删除此工作流",
                );
                // Lancé ou pris au micro : il se supprime après.
                let busy = self.workflows.busy(&edited.id);
                if kit::button(ui, icons::TRASH, "", Button::Small, editable && !busy)
                    .on_hover_text(delete)
                    .on_disabled_hover_text(if busy {
                        tr!(
                            "Annulez d'abord ce workflow.",
                            "Cancel this workflow first.",
                            "请先取消此工作流。",
                        )
                    } else {
                        delete
                    })
                    .clicked()
                {
                    self.workflows.deleting = true;
                }
                let new = kit::button(
                    ui,
                    icons::PLUS,
                    tr!("Nouveau", "New", "新建"),
                    Button::Small,
                    editable,
                );
                Popup::menu(&new).show(|ui| {
                    for t in Template::ALL {
                        if ui.button(t.title()).clicked() {
                            template = Some(t);
                        }
                    }
                });
                egui::ComboBox::from_id_salt("workflow_choisi")
                    .width(220.0)
                    .selected_text(short(&title_of(edited)))
                    .show_ui(ui, |ui| {
                        for w in self.workflows.list() {
                            if ui
                                .selectable_label(w.id == edited.id, title_of(w))
                                .clicked()
                            {
                                chosen = Some(w.id.clone());
                            }
                        }
                    });
            });
            kit::divider(ui);
            kit::row(
                ui,
                icons::PENCIL_SIMPLE,
                tr!("Nom", "Name", "名称"),
                "",
                CONTROL,
                |ui| {
                    ui.add_enabled(
                        editable,
                        theme::field(&mut edited.name).desired_width(280.0),
                    );
                },
            );
        });
        if let Some(id) = chosen {
            self.workflows.selected = Some(id);
        }
        if let Some(t) = template {
            self.new_workflow(t);
        }
    }

    fn workflow_source(&mut self, ui: &mut Ui, world: &World, w: &mut Workflow) {
        kit::group(ui, |ui| {
            let (icon, about) = match w.source {
                Source::Microphone => (
                    icons::MICROPHONE,
                    tr!(
                        "Une prise au micro : vous parlez, puis vous l'arrêtez.",
                        "A mic take: you speak, then stop it.",
                        "麦克风录音：说完后停止。",
                    ),
                ),
                Source::Files => (
                    icons::FILE_AUDIO,
                    tr!(
                        "Des fichiers audio ou vidéo, choisis au lancement.",
                        "Audio or video files, chosen at launch.",
                        "启动时选择音频或视频文件。",
                    ),
                ),
                Source::Text => (
                    icons::TEXT_AA,
                    tr!(
                        "Un texte écrit ou collé au lancement.",
                        "A text typed or pasted at launch.",
                        "启动时输入或粘贴文本。",
                    ),
                ),
            };
            kit::row(
                ui,
                icon,
                tr!("Départ", "Starts from", "起点"),
                about,
                CONTROL,
                |ui| {
                    let mut source = w.source;
                    let options = [
                        (Source::Microphone, tr!("Micro", "Mic", "麦克风")),
                        (Source::Files, tr!("Fichiers", "Files", "文件")),
                        (Source::Text, tr!("Texte", "Text", "文本")),
                    ];
                    if kit::segmented(ui, &mut source, &options) {
                        world.with(|cx| w.set_source(source, cx));
                        if w.source == Source::Text && w.language.is_auto() {
                            w.language = self.cfg.reader.language.clone();
                        }
                    }
                },
            );
            kit::divider(ui);
            let text = w.source == Source::Text;
            let title = if text {
                tr!("Langue du texte", "Text language", "文本语言")
            } else {
                tr!("Langue parlée", "Spoken language", "所说语言")
            };
            let local = local_asr(w);
            kit::row(ui, icons::GLOBE_SIMPLE, title, "", 220.0, |ui| {
                if text {
                    languages::lang_combo(ui, "workflow_langue", &mut w.language);
                } else {
                    languages::speech_lang_combo(ui, "workflow_langue", &mut w.language, &local);
                }
            });
        });
    }

    fn workflow_steps(&mut self, ui: &mut Ui, world: &World, w: &mut Workflow) {
        let mut removed = None;
        for i in 0..w.steps.len() {
            ui.add_space(12.0);
            self.workflow_step(ui, world, w, i, &mut removed);
        }
        if let Some(i) = removed {
            w.steps.remove(i);
            w.prune_outputs();
        }
        let next = w.next_kinds();
        if next.is_empty() {
            return;
        }
        ui.add_space(12.0);
        let add = kit::button(
            ui,
            icons::PLUS,
            tr!("Ajouter une étape", "Add a step", "添加步骤"),
            Button::Quiet,
            true,
        );
        let mut chosen = None;
        Popup::menu(&add).show(|ui| {
            for kind in next {
                if ui
                    .button(format!("{}  {}", kind_icon(kind), kind_title(kind)))
                    .on_hover_text(kind_about(kind))
                    .clicked()
                {
                    chosen = Some(kind);
                }
            }
        });
        if let Some(kind) = chosen
            && let Some(pick) = world.with(|cx| w.suggest(kind, cx))
        {
            let mut step = Step::new(kind, pick);
            if kind == Kind::Translate {
                let target = self.cfg.outgoing.flow.target_lang.clone();
                // La langue d'arrivée : celle de « Ma voix », si elle change
                // quelque chose.
                let current = w.language_at(w.steps.len());
                step.to = (target.primary() != current.primary()).then_some(target);
            }
            w.steps.push(step);
        }
    }

    /// Une étape : son moteur, ce qui lui est propre, ses secours.
    fn workflow_step(
        &mut self,
        ui: &mut Ui,
        world: &World,
        w: &mut Workflow,
        i: usize,
        removed: &mut Option<usize>,
    ) {
        let kind = w.steps[i].kind;
        kit::group(ui, |ui| {
            let title = format!("{} · {}", i + 1, kind_title(kind));
            kit::row(ui, kind_icon(kind), &title, kind_about(kind), 40.0, |ui| {
                let remove = tr!("Retirer cette étape", "Remove this step", "移除此步骤");
                if kit::button(ui, icons::X, "", Button::Small, true)
                    .on_hover_text(remove)
                    .clicked()
                {
                    *removed = Some(i);
                }
            });
            kit::divider(ui);
            let pick = w.steps[i].pick.clone();
            kit::row(
                ui,
                icons::CUBE,
                tr!("Moteur", "Engine", "引擎"),
                engine_detail(activity_of(kind), &pick.engine),
                CONTROL,
                |ui| {
                    if let Some(p) = self.workflow_engine(ui, world, w, i, Choosing::Main) {
                        w.steps[i].pick = p;
                    }
                },
            );
            match kind {
                Kind::Listen => listen_options(ui, &mut w.steps[i]),
                Kind::Translate => {
                    kit::divider(ui);
                    kit::row(
                        ui,
                        icons::GLOBE_SIMPLE,
                        tr!("Vers", "Into", "译为"),
                        "",
                        220.0,
                        |ui| {
                            let none = tr!("à choisir", "to choose", "请选择");
                            let salt = format!("workflow_vers_{i}");
                            languages::optional_lang_combo(ui, &salt, &mut w.steps[i].to, none);
                        },
                    );
                }
                Kind::Instruct => instruction_field(ui, &mut w.steps[i], i),
                Kind::Speak => self.workflow_voice(ui, w, i),
            }
            // La traduction n'a qu'un moteur essayé : pas de secours.
            if kind != Kind::Translate {
                self.workflow_backups(ui, world, w, i);
            }
        });
    }

    fn workflow_backups(&mut self, ui: &mut Ui, world: &World, w: &mut Workflow, i: usize) {
        let mut dropped = None;
        for j in 0..w.steps[i].backups.len() {
            kit::divider(ui);
            kit::row(
                ui,
                icons::SHIELD_CHECK,
                tr!("En secours", "Backup", "备用"),
                tr!(
                    "Sert si ce qui précède ne répond pas.",
                    "Used if what comes before doesn't answer.",
                    "前面的选项无响应时使用。",
                ),
                CONTROL,
                |ui| {
                    let remove = tr!("Retirer ce secours", "Remove this backup", "移除此备用");
                    if kit::button(ui, icons::X, "", Button::Small, true)
                        .on_hover_text(remove)
                        .clicked()
                    {
                        dropped = Some(j);
                    }
                    if let Some(p) = self.workflow_engine(ui, world, w, i, Choosing::Backup(j)) {
                        w.steps[i].backups[j] = p;
                    }
                },
            );
        }
        if let Some(j) = dropped {
            w.steps[i].backups.remove(j);
        }
        let step = &w.steps[i];
        let any = world.with(|cx| {
            choices(step.kind, cx).iter().any(|p| {
                !step.picks().any(|used| used.same_choice(p))
                    && selectable(&w.availability(i, p, cx))
            })
        });
        if !any {
            return;
        }
        kit::divider(ui);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(18, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(p) = self.workflow_engine(ui, world, w, i, Choosing::NewBackup) {
                    w.steps[i].backups.push(p);
                }
            });
    }

    /// Le bouton d'un moteur et sa liste ; le choix pris.
    fn workflow_engine(
        &mut self,
        ui: &mut Ui,
        world: &World,
        w: &Workflow,
        i: usize,
        choosing: Choosing,
    ) -> Option<Pick> {
        let step = &w.steps[i];
        let kind = step.kind;
        let current = match choosing {
            Choosing::Main => Some(step.pick.clone()),
            Choosing::Backup(j) => step.backups.get(j).cloned(),
            Choosing::NewBackup => None,
        };
        // Un secours ne redit pas ce qui précède.
        let taken: Vec<Pick> = match choosing {
            Choosing::Main => Vec::new(),
            _ => step
                .picks()
                .filter(|p| !current.as_ref().is_some_and(|c| c.same_choice(p)))
                .cloned()
                .collect(),
        };
        let offers: Vec<Offer> = world.with(|cx| {
            choices(kind, cx)
                .into_iter()
                .filter(|p| !taken.iter().any(|t| t.same_choice(p)))
                .map(|pick| Offer {
                    availability: w.availability(i, &pick, cx),
                    sink: pick.sink(cx.services),
                    changes: Vec::new(),
                    pick,
                })
                .collect()
        });
        let langs = w.langs_at(i);
        let button = match &current {
            Some(pick) => {
                let label = short(&self.pick_name(pick));
                let button = kit::button(ui, icons::CARET_UP_DOWN, &label, Button::Quiet, true);
                // Où vont les données, ou ce qui manque à ce choix.
                let availability = world.with(|cx| w.availability(i, pick, cx));
                let badge = match &availability {
                    a if a.usable() => Some(place_badge(&pick.sink(&self.cfg.services))),
                    other => self.availability_badge(other, slot_of(kind), &langs),
                };
                if let Some(badge) = badge {
                    badge.show(ui);
                }
                button
            }
            None => kit::button(
                ui,
                icons::PLUS,
                tr!("Ajouter un secours", "Add a backup", "添加备用"),
                Button::Small,
                true,
            ),
        };
        let mut chosen = None;
        Popup::from_toggle_button_response(&button)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .align(RectAlign::BOTTOM_END)
            .gap(6.0)
            .frame(kit::popup_frame())
            .width(POPUP_WIDTH)
            .show(|ui| {
                ui.set_width(POPUP_WIDTH);
                ui.spacing_mut().item_spacing.y = 2.0;
                kit::popup_title(ui, kind_title(kind), kind_about(kind));
                let opened = opened_now(ui, "workflow_moteurs");
                let max = (ui.ctx().content_rect().height() * 0.45).max(120.0);
                let listed = self.offer_groups(
                    ui,
                    egui::Id::new(("workflow_moteurs", i, choosing)),
                    offers,
                    current.as_ref(),
                    opened,
                    |_| max,
                    |engine| engine_detail(activity_of(kind), engine),
                    |app, ui, offer, row| {
                        if app.workflow_offer(ui, kind, &langs, offer, current.as_ref(), &row) {
                            chosen = Some(offer.pick.clone());
                            ui.close();
                        }
                    },
                    |_, _| {},
                );
                self.untried_line(ui, &listed.untried);
            });
        chosen
    }

    fn workflow_offer(
        &mut self,
        ui: &mut Ui,
        kind: Kind,
        langs: &Langs,
        offer: &Offer,
        current: Option<&Pick>,
        row: &RowView,
    ) -> bool {
        let detail = if row.repeated {
            ""
        } else {
            engine_detail(activity_of(kind), &offer.pick.engine)
        };
        self.offer_choice(
            ui,
            offer,
            &offer.availability,
            current,
            row,
            detail,
            None,
            slot_of(kind),
            langs,
        )
    }

    /// La voix d'une étape « Dire » (celle du moteur choisi).
    fn workflow_voice(&mut self, ui: &mut Ui, w: &mut Workflow, i: usize) {
        let pick = w.steps[i].pick.clone();
        if !matches!(
            pick.engine,
            EngineId::Pocket | EngineId::Gemini(_) | EngineId::Service(_)
        ) {
            return;
        }
        let lang = w.language_at(i);
        let mut voiced = catalog::Step::new(Slot::Voice, pick.clone());
        voiced.voices = w.steps[i].voices.clone();
        let current = voiced
            .voice_or_default(&pick, &self.cfg.services)
            .unwrap_or_default();
        let label = match &pick.engine {
            _ if current.is_empty() => tr!("à choisir", "to choose", "请选择").to_owned(),
            EngineId::Pocket => local_models::pocket_voice_label(&current),
            _ => current.clone(),
        };
        let mut chosen = None;
        kit::divider(ui);
        kit::row(
            ui,
            icons::USER_SOUND,
            tr!("Voix", "Voice", "声音"),
            "",
            CONTROL,
            |ui| {
                let button = kit::button(
                    ui,
                    icons::CARET_UP_DOWN,
                    &short(&label),
                    Button::Quiet,
                    true,
                );
                Popup::from_toggle_button_response(&button)
                    .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                    .align(RectAlign::BOTTOM_END)
                    .gap(6.0)
                    .frame(kit::popup_frame())
                    .width(POPUP_WIDTH)
                    .show(|ui| {
                        ui.set_width(POPUP_WIDTH);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        kit::popup_title(ui, tr!("Voix", "Voice", "声音"), "");
                        let typed = matches!(pick.engine, EngineId::Service(_))
                            && catalog::service_model(&pick, &self.cfg.services)
                                .is_none_or(|m| m.voices.is_empty());
                        chosen = match &pick.engine {
                            EngineId::Pocket => pocket_voice_list(
                                ui,
                                "workflow_voix",
                                Language::from_code(lang.as_str()),
                                &current,
                            )
                            .map(str::to_owned),
                            EngineId::Gemini(_) => self
                                .gemini_voice_list(ui, "workflow_voix", &lang, &current)
                                .flatten(),
                            _ => self.service_voice_list(ui, "workflow_voix", &voiced, &pick),
                        };
                        // Un nom qu'on écrit : la liste reste ouverte.
                        if chosen.is_some() && !typed {
                            ui.close();
                        }
                    });
            },
        );
        if let Some(voice) = chosen {
            voiced.set_voice(&pick, voice);
            w.steps[i].voices = voiced.voices;
        }
    }

    /// Ce qui empêche de le lancer, et comment y remédier ; vrai quand rien
    /// n'empêche.
    fn workflow_status(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        world: &World,
        w: &Workflow,
    ) -> bool {
        let p = pal();
        let problems = w.check();
        let mut ready = problems.is_empty();
        for problem in &problems {
            kit::callout(ui, p.warn, &problem_text(problem));
        }
        let mut missing: Vec<LocalModel> = Vec::new();
        for (i, step) in w.steps.iter().enumerate() {
            // Déjà dit plus haut.
            if problems.iter().any(|p| step_of(p) == Some(i)) {
                continue;
            }
            let states: Vec<Availability> = world.with(|cx| {
                step.picks()
                    .map(|pick| w.availability(i, pick, cx))
                    .collect()
            });
            if states.iter().any(Availability::usable) {
                continue;
            }
            ready = false;
            let n = i + 1;
            let name = self.pick_name(&step.pick);
            match states.first() {
                Some(Availability::Download(parts)) => {
                    for model in parts.iter().flat_map(|&part| LocalModel::of_part(part)) {
                        if !self.local_model_present(model) && !missing.contains(&model) {
                            missing.push(model);
                        }
                    }
                }
                Some(Availability::Model(State::NoKey)) => {
                    let why = self.no_key_for(&step.pick);
                    kit::callout(
                        ui,
                        p.warn,
                        &tr!(
                            format!("Étape {n} : {why}."),
                            format!("Step {n}: {why}."),
                            format!("第 {n} 步：{why}。"),
                        ),
                    );
                    self.add_key_button(ui, Some(&step.pick));
                }
                Some(other) => {
                    let why = self
                        .availability_badge(other, slot_of(step.kind), &w.langs_at(i))
                        .map_or_else(String::new, |badge| badge.text);
                    kit::callout(
                        ui,
                        p.warn,
                        &tr!(
                            format!("Étape {n}, {name} : {why}."),
                            format!("Step {n}, {name}: {why}."),
                            format!("第 {n} 步，{name}：{why}。"),
                        ),
                    );
                }
                None => {}
            }
        }
        if !missing.is_empty() {
            self.download_box(ui, ctx, &missing, Need::Required);
        }
        ready
    }

    fn delete_workflow_confirm(&mut self, ctx: &egui::Context) {
        if !self.workflows.deleting {
            return;
        }
        let Some(w) = self.workflows.selected() else {
            self.workflows.deleting = false;
            return;
        };
        let (id, name) = (w.id.clone(), title_of(w));
        let answer = kit::confirm(
            ctx,
            "supprimer_workflow",
            tr!(
                "Supprimer ce workflow ?",
                "Delete this workflow?",
                "删除此工作流？",
            ),
            tr!("Supprimer", "Delete", "删除"),
            |ui| {
                kit::modal_text(
                    ui,
                    &tr!(
                        format!("« {name} » sera retiré. Les fichiers qu'il a écrits restent."),
                        format!("“{name}” will be removed. The files it wrote stay."),
                        format!("将删除“{name}”。它写出的文件会保留。"),
                    ),
                    false,
                );
            },
        );
        match answer {
            Some(true) => {
                self.workflows.store.workflows.list.retain(|x| x.id != id);
                self.workflows.selected = None;
                self.workflows.changed_at = Some(Instant::now());
                self.workflows.deleting = false;
            }
            Some(false) => self.workflows.deleting = false,
            None => {}
        }
    }
}

/// Étape visée par un empêchement.
fn step_of(problem: &Problem) -> Option<usize> {
    match problem {
        Problem::Misplaced { step }
        | Problem::NoTarget { step }
        | Problem::NoInstruction { step }
        | Problem::WrongEngine { step, .. }
        | Problem::Language { step, .. } => Some(*step),
        Problem::Empty | Problem::Unfed { .. } => None,
    }
}

/// L'empêchement, la langue nommée en toutes lettres.
fn problem_text(problem: &Problem) -> String {
    match problem {
        Problem::Language { step, lang, .. } if !lang.is_auto() => {
            let (n, name) = (step + 1, languages::lang_name(lang));
            tr!(
                format!("Étape {n} : un moteur ne gère pas cette langue ({name})."),
                format!("Step {n}: an engine doesn't handle this language ({name})."),
                format!("第 {n} 步：某引擎不支持该语言（{name}）。"),
            )
        }
        other => {
            let text = crate::workflow::describe(other);
            let mut chars = text.chars();
            let first = chars.next().map(char::to_uppercase);
            format!(
                "{}{}.",
                first.map_or_else(String::new, |c| c.to_string()),
                chars.as_str()
            )
        }
    }
}

/// Le texte d'une étape, à relire et à copier.
fn result_card(ui: &mut Ui, step: usize, kind: Kind, text: &str) {
    kit::group(ui, |ui| {
        let title = format!("{} · {}", step + 1, kind_title(kind));
        kit::row(ui, kind_icon(kind), &title, "", 90.0, |ui| {
            if kit::button(ui, "", tr!("Copier", "Copy", "复制"), Button::Small, true).clicked() {
                ui.ctx().copy_text(text.to_owned());
            }
        });
        kit::divider(ui);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(18, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt(("workflow_resultat", step))
                    .max_height(260.0)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let shown = RichText::new(text).font(regular(14.5)).color(pal().text);
                        ui.add(egui::Label::new(shown).wrap().selectable(true));
                    });
            });
    });
}

/// Les fichiers écrits, et leur dossier à ouvrir.
fn saved_files(ui: &mut Ui, saved: &[PathBuf]) {
    let p = pal();
    for path in saved {
        let name = path.display().to_string();
        kit::status_line(ui, icons::FLOPPY_DISK, p.sub, &name);
    }
    if let Some(folder) = saved.first().and_then(|p| p.parent())
        && kit::button(
            ui,
            icons::ARROW_SQUARE_OUT,
            tr!("Ouvrir le dossier", "Open the folder", "打开文件夹"),
            Button::Small,
            true,
        )
        .clicked()
        && let Err(e) = crate::open_outside(&folder.display().to_string())
    {
        eprintln!("voxbridge : {e}");
    }
}

fn listen_options(ui: &mut Ui, step: &mut Step) {
    kit::divider(ui);
    let about = match step.speakers {
        None => tr!("Une seule voix.", "One voice.", "单一声音。"),
        Some(SpeakerEngine::Precise) => tr!(
            "Précise : les voix suivies sur tout le son.",
            "Precise: voices followed through the whole sound.",
            "精确：在整段声音中跟踪各个说话人。",
        ),
        Some(SpeakerEngine::Light) => tr!(
            "Légère : une voix par phrase.",
            "Light: one voice per sentence.",
            "轻量：每句一个声音。",
        ),
    };
    kit::row(
        ui,
        icons::USERS,
        tr!("Interlocuteurs", "Speakers", "说话人"),
        about,
        280.0,
        |ui| {
            analysis::speakers_choice(ui, &mut step.speakers);
        },
    );
}

fn instruction_field(ui: &mut Ui, step: &mut Step, i: usize) {
    kit::divider(ui);
    egui::Frame::new()
        .inner_margin(Margin::symmetric(18, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(tr!("Consigne", "Instruction", "指令"))
                    .font(regular(15.0))
                    .color(pal().text),
            );
            ui.add_space(6.0);
            let mut text = step.instruction.clone().unwrap_or_default();
            let hint = tr!(
                "Résume l'essentiel en quelques points.",
                "Summarize the essentials in a few points.",
                "用几个要点总结主要内容。",
            );
            let field = egui::TextEdit::multiline(&mut text)
                .id_salt(("workflow_consigne", i))
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 6))
                .hint_text(hint);
            if ui.add(field).changed() {
                step.instruction = (!text.is_empty()).then_some(text);
            }
        });
}

/// Ce qu'on fait du résultat, parmi ce que les étapes peuvent nourrir.
fn workflow_outputs(ui: &mut Ui, w: &mut Workflow) {
    let fed: Vec<Output> = Output::ALL.into_iter().filter(|&o| w.feeds(o)).collect();
    if fed.is_empty() || w.steps.is_empty() {
        return;
    }
    ui.add_space(24.0);
    kit::section_head(
        ui,
        tr!("À la fin", "At the end", "完成后"),
        tr!(
            "Le résultat s'affiche toujours ici ; en plus :",
            "The result is always shown here; in addition:",
            "结果总会显示在此；另外：",
        ),
        0.0,
        |_| {},
    );
    ui.add_space(12.0);
    kit::group(ui, |ui| {
        ui.add_space(4.0);
        for output in fed {
            let on = w.outputs.contains(&output);
            let (title, about) = output_title(output);
            if kit::check(ui, on, title, about, true).clicked() {
                if on {
                    w.outputs.retain(|&o| o != output);
                } else {
                    w.outputs.push(output);
                    w.outputs
                        .sort_by_key(|o| Output::ALL.iter().position(|x| x == o));
                }
            }
        }
        ui.add_space(4.0);
    });
}
