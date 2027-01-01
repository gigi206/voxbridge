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

use eframe::egui::{self, Margin, Popup, RectAlign, RichText, Ui};
use voxbridge_core::catalog::{self, Activity, Availability, EngineId, Langs, Offer, Pick, Slot};
use voxbridge_core::config::{Lang, LocalAsr, ServiceConfig, SpeakerEngine};
use voxbridge_core::offers::State;
use voxbridge_core::text::capitalized;
use voxbridge_core::usages::{self, LocalPart, Online};
use voxbridge_core::workflow::{
    Heard, Kind, Output, Problem, Source, Step, Template, Workflow, choices,
};
use voxbridge_pocket::Language;

use super::chain::{Need, RowView, World, engine_detail, opened_now, selectable};
use super::file_list::FileList;
use super::local_models::{self, LocalModel, pocket_voice_of};
use super::reading::{VoiceList, voice_for};
use super::reading_page::pocket_voice_list;
use super::{SAVE_DELAY, SAVE_RETRY, VoxApp, analysis, languages, wake};
use crate::analyze;
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::language_names::lang_name;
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
    /// Prise au micro en cours.
    take: Option<Take>,
    /// La dernière prise traitée : relancée sans reparler.
    last_take: Option<LastTake>,
    take_error: Option<String>,
    /// Workflows supprimés : leur identifiant ressert, pas l'historique
    /// (Ctrl+Z) de leurs champs.
    deleted: usize,
    /// Étapes ajoutées ou retirées : le rang d'une consigne ressert aussi.
    reshaped: usize,
    /// L'écoute et la langue parlée des workflows passés à « Texte », pour un
    /// retour au son.
    heard: BTreeMap<String, Heard>,
}

/// Une prise au micro en cours.
struct Take {
    /// Le workflow qu'elle lancera.
    workflow: String,
    /// Le micro ou le son du système a disparu un moment : une partie manque.
    cut: bool,
    samples: MicTake,
}

/// Une prise finie.
struct LastTake {
    workflow: String,
    samples: Arc<Vec<f32>>,
    cut: bool,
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
    /// Il traite la liste de fichiers.
    files: bool,
    /// Modèles qu'il charge et où part ce qu'il traite, tels qu'au
    /// lancement.
    parts: Vec<LocalPart>,
    online: Online,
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
    /// Le dossier des fichiers écrits ne s'est pas ouvert.
    open_error: Option<String>,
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

    /// Modèles de cette machine dont le lancement, ou la prise qui le
    /// précède, a besoin.
    pub(super) fn parts_in_use(&self, services: &[ServiceConfig]) -> Vec<LocalPart> {
        if let Some(run) = &self.run {
            return run.parts.clone();
        }
        let taken = self.take.as_ref().map(|t| &t.workflow);
        self.store
            .workflows
            .list
            .iter()
            .find(|w| Some(&w.id) == taken)
            .map_or_else(Vec::new, |w| usages::workflow_parts(w, services))
    }

    /// Où part ce que traite le lancement en cours.
    pub(super) fn online(&self) -> Option<&Online> {
        self.run.as_ref().map(|r| &r.online)
    }

    /// Le workflow `id` est pris au micro ou lancé.
    fn busy(&self, id: &str) -> bool {
        self.take.as_ref().is_some_and(|t| t.workflow == id)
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
        self.files.take(files, self.reading_files());
    }

    /// Un lancement traite la liste de fichiers.
    fn reading_files(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.files)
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

    /// Pourquoi la dernière écriture a échoué.
    pub(super) fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// Écrit ce qui a changé, après une pause (`now` : tout de suite) ;
    /// vrai tant qu'un changement attend.
    pub(super) fn save(&mut self, now: bool) -> bool {
        if self
            .changed_at
            .is_some_and(|t| now || t.elapsed() >= SAVE_DELAY)
        {
            self.save_error = self.store.save().err();
            // Raté (disque plein…) : nouvel essai plus tard.
            self.changed_at = self
                .save_error
                .is_some()
                .then(|| Instant::now() + SAVE_RETRY - SAVE_DELAY);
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
        tr!("common.untitled").to_owned()
    } else {
        name.to_owned()
    }
}

fn kind_title(kind: Kind) -> &'static str {
    match kind {
        Kind::Listen => tr!("workflow_page.transcribe"),
        Kind::Translate => tr!("workflow_page.translate"),
        Kind::Instruct => tr!("workflow_page.apply_an_instruction"),
        Kind::Speak => tr!("workflow_page.say_it_aloud"),
    }
}

fn kind_about(kind: Kind) -> &'static str {
    match kind {
        Kind::Listen => tr!("workflow_page.sound_becomes_text_sentence_by_sentence"),
        Kind::Translate => tr!("workflow_page.the_text_goes_into_another_language"),
        Kind::Instruct => tr!("workflow_page.summarize_rephrase_extract_following_your"),
        Kind::Speak => tr!("workflow_page.the_text_becomes_a_voice_nothing"),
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
            tr!("workflow_page.copy_the_text"),
            tr!("workflow_page.to_the_clipboard_at_the_end"),
        ),
        Output::Save => (
            tr!("workflow_page.save_the_text"),
            tr!("workflow_page.a_txt_file_plus_srt_subtitles"),
        ),
        Output::Play => (
            tr!("workflow_page.play_the_voice"),
            tr!("workflow_page.on_the_read_aloud_output"),
        ),
        Output::SaveSound => (
            tr!("workflow_page.save_the_voice"),
            tr!("workflow_page.a_sound_file_in_the_recording"),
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
            tr!("common.workflows"),
            tr!("workflow_page.your_own_chains_from_a_mic"),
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
                &tr!("workflow_page.workflows_not_shown_written_by_a"),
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
            tr!("workflow_page.composition"),
            tr!("workflow_page.where_it_starts_the_steps_in"),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        ui.add_enabled_ui(editable, |ui| {
            // La prise en cours est pour lui : il part du micro.
            let taken = self.workflows.busy(&edited.id);
            ui.add_enabled_ui(!taken, |ui| self.workflow_source(ui, &world, &mut edited));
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
                let together = tr!("workflow_page.processed_together_these_files_are_taken");
                let busy = self.workflows.reading_files();
                self.workflows.files.show(ui, together, busy);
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
                    let hint = tr!("workflow_page.type_or_paste_the_text");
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
            tr!("workflow_page.type_or_paste_a_text_first")
        } else if w.source == Source::Files && self.workflows.files.is_empty() {
            tr!("common.add_a_file_first")
        } else if self.analysis.running() {
            tr!("workflow_page.a_file_analysis_is_running_files")
        } else if w.outputs.contains(&Output::Play) && self.reading.running() {
            tr!("workflow_page.reading_aloud_is_running_stop_it")
        } else if w.outputs.contains(&Output::Play) && self.reading_output_absent() {
            // PipeWire la jouerait sur la sortie par défaut, peut-être les
            // haut-parleurs.
            tr!("workflow_page.the_output_of_reading_aloud_isnt")
        } else {
            return None;
        };
        Some(why.to_owned())
    }

    fn workflow_action(&mut self, ui: &mut Ui, ctx: &egui::Context, w: &Workflow, ready: bool) {
        if let Some(run) = &self.workflows.run {
            let (text, fraction) = self.run_progress(run);
            let cancelling = self.workflows.results.as_ref().is_some_and(|r| r.cancelled);
            if kit::running_row(ui, text, fraction, cancelling) {
                self.workflows.cancel();
            }
            return;
        }
        if w.source == Source::Microphone || self.workflows.take.is_some() {
            self.workflow_take(ui, ctx, w, ready);
            return;
        }
        let blocked = self.workflow_blocked(w);
        let go = kit::gated_button(
            ui,
            icons::PLAY,
            tr!("workflow_page.run"),
            ready && blocked.is_none(),
            blocked.as_deref().filter(|_| ready),
        )
        .clicked();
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
        if let Some(take) = &self.workflows.take {
            let elapsed = take.samples.elapsed();
            let seconds = elapsed.as_secs();
            let name = self
                .workflows
                .list()
                .iter()
                .find(|x| x.id == take.workflow)
                .map_or_else(String::new, title_of);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icons::RECORD)
                        .font(regular(16.0))
                        .color(p.live),
                );
                let time = format!("{}:{:02}", seconds / 60, seconds % 60);
                let text = tr!("workflow_page.recording_for");
                ui.label(RichText::new(text).font(regular(14.0)).color(p.text));
            });
            if take.cut {
                kit::callout(ui, p.warn, mic_was_cut());
            }
            if elapsed >= TAKE_MOST {
                kit::callout(
                    ui,
                    p.warn,
                    tr!("workflow_page.the_recording_reached_its_maximum_length"),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if kit::button(
                    ui,
                    icons::PLAY,
                    tr!("workflow_page.stop_and_run"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    order = Some(TakeOrder::Finish);
                }
                if kit::button(ui, "", tr!("workflow_page.discard"), Button::Quiet, true).clicked()
                {
                    order = Some(TakeOrder::Abandon);
                }
            });
            ctx.request_repaint_after(Duration::from_millis(250));
        } else {
            let mic = self.take_mic();
            let held = self.workflow_blocked(w);
            // La dernière prise est déjà là : elle se passe du micro.
            let can_rerun = ready && held.is_none();
            let blocked = held.or_else(|| {
                if mic.is_none() {
                    Some(i18n::no_mic().to_owned())
                } else if self.mic_unplugged(mic.as_ref()) {
                    Some(tr!("workflow_page.the_microphone_chosen_in_settings_is").to_owned())
                } else {
                    None
                }
            });
            let again = self
                .workflows
                .last_take
                .as_ref()
                .is_some_and(|t| t.workflow == w.id);
            ui.horizontal(|ui| {
                if kit::button(
                    ui,
                    icons::RECORD,
                    tr!("workflow_page.record"),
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
                        tr!("workflow_page.run_the_last_recording_again"),
                        Button::Quiet,
                        can_rerun,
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
                    tr!("common.settings")
                } else {
                    tr!("workflow_page.system")
                };
                kit::hint(ui, &tr!("workflow_page.microphone"));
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
                self.refresh_nodes_now();
                let Some(mic) = self.take_mic() else {
                    return;
                };
                match MicTake::start(&self.pw, &mic) {
                    Ok(samples) => {
                        self.workflows.take = Some(Take {
                            workflow: w.id.clone(),
                            cut: false,
                            samples,
                        });
                        self.workflows.results = None;
                    }
                    Err(e) => self.workflows.take_error = Some(e),
                }
            }
            TakeOrder::Abandon => self.workflows.take = None,
            TakeOrder::Finish => {
                self.watch_take();
                let Some(take) = self.workflows.take.take() else {
                    return;
                };
                let last = LastTake {
                    workflow: take.workflow,
                    samples: Arc::new(take.samples.finish()),
                    cut: take.cut,
                };
                self.run_take(last, ctx);
            }
            TakeOrder::Again => {
                if let Some(last) = self.workflows.last_take.take() {
                    self.run_take(last, ctx);
                }
            }
        }
    }

    /// Lance le workflow de la prise, gardée pour la relancer.
    fn run_take(&mut self, take: LastTake, ctx: &egui::Context) {
        let mut list = self.workflows.list().iter();
        let Some(w) = list.find(|x| x.id == take.workflow).cloned() else {
            return;
        };
        // Son résultat s'affiche, même si on en regardait un autre.
        self.workflows.selected = Some(w.id.clone());
        let (samples, cut) = (take.samples.clone(), take.cut);
        self.workflows.last_take = Some(take);
        // Une lecture a pu démarrer pendant la prise : elle est gardée, et la
        // page dit pourquoi le workflow attend.
        if self.workflow_blocked(&w).is_none() {
            self.start_workflow(&w, Input::Take(samples), ctx);
            if let Some(results) = self.workflows.results.as_mut().filter(|_| cut) {
                results.notices.push(mic_was_cut().to_owned());
            }
        }
    }

    /// Le micro d'une prise a disparu (débranché, son du système arrêté) :
    /// noté même si on regarde une autre page.
    fn watch_take(&mut self) {
        if let Some(take) = &mut self.workflows.take {
            take.cut |= self.pw_lost.load(Ordering::Relaxed) || take.samples.cut();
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
        let text = tr!("workflow_page.step_of");
        (text, fraction)
    }

    fn start_workflow(&mut self, w: &Workflow, input: Input, ctx: &egui::Context) {
        let plays = w.outputs.contains(&Output::Play);
        let files = matches!(input, Input::Files(_));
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
            open_error: None,
        };
        match spawned {
            Ok(_) => {
                let steps = usages::of_workflows(std::slice::from_ref(w), &self.cfg.services);
                self.workflows.run = Some(Running {
                    parts: usages::workflow_parts(w, &self.cfg.services),
                    online: self.online_of(steps, &[usages::WORKFLOWS]),
                    rx,
                    cancel,
                    name: title_of(w),
                    listening: None,
                    step: 0,
                    files,
                });
            }
            Err(e) => results.end = Some(Err(e.to_string())),
        }
        self.workflows.results = Some(results);
    }

    /// Messages du lancement et du sélecteur de fichiers : à chaque image.
    pub(super) fn poll_workflow(&mut self, ctx: &egui::Context) {
        self.watch_take();
        let ui = &mut self.workflows;
        ui.files.poll(ui.run.as_ref().is_some_and(|r| r.files));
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
                    break Some(Err(
                        tr!("workflow_page.the_workflow_stopped_unexpectedly").to_owned()
                    ));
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
            if let Err(why) = &end {
                results.notices.retain(|n| n != why);
            }
            results.end = Some(end);
            ui.run = None;
        }
    }

    /// Ce qu'a rendu le dernier lancement de ce workflow.
    fn workflow_results(&mut self, ui: &mut Ui, w: &Workflow) {
        let p = pal();
        let Some(results) = self.workflows.results.as_mut().filter(|r| r.id == w.id) else {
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
                    kit::hint(ui, tr!("workflow_page.stopped_before_the_end"));
                }
                if let Some(why) = &outcome.failure {
                    kit::callout(ui, p.warn, why);
                    ui.add_space(8.0);
                }
                if outcome.copy.is_some() {
                    kit::status_line(
                        ui,
                        icons::CHECK_CIRCLE,
                        p.local,
                        tr!("workflow_page.text_copied_to_the_clipboard"),
                    );
                }
                if let Some(opened) = saved_files(ui, &outcome.saved) {
                    results.open_error = opened.err();
                }
                if let Some(e) = &results.open_error {
                    kit::callout(ui, p.warn, e);
                }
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
                                "workflow_page.a_workflow_chains_what_voxbridge_can"
                            ))
                            .font(regular(14.0))
                            .color(p.text),
                        )
                        .wrap(),
                    );
                    ui.label(
                        RichText::new(tr!("workflow_page.start_from_a_template"))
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

    pub(super) fn new_workflow(&mut self, template: Template) {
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
            let title = tr!("workflow_page.workflow");
            kit::row(ui, icons::FLOW_ARROW, title, "", CONTROL, |ui| {
                let delete = tr!("workflow_page.delete_this_workflow");
                // Lancé ou pris au micro : il se supprime après.
                let busy = self.workflows.busy(&edited.id);
                if kit::button(ui, icons::TRASH, "", Button::Small, editable && !busy)
                    .on_hover_text(delete)
                    .on_disabled_hover_text(if busy {
                        tr!("workflow_page.cancel_this_workflow_first")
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
                    tr!("workflow_page.new"),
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
                tr!("common.name"),
                "",
                CONTROL,
                |ui| {
                    // Un champ par workflow : Ctrl+Z ne reprend pas le nom
                    // d'un autre.
                    let salt = ("workflow_nom", edited.id.clone(), self.workflows.deleted);
                    ui.add_enabled(
                        editable,
                        theme::field(&mut edited.name)
                            .id_salt(salt)
                            .desired_width(280.0),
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
                    tr!("workflow_page.a_mic_take_you_speak_then"),
                ),
                Source::Files => (
                    icons::FILE_AUDIO,
                    tr!("workflow_page.audio_or_video_files_chosen_at"),
                ),
                Source::Text => (
                    icons::TEXT_AA,
                    tr!("workflow_page.a_text_typed_or_pasted_at"),
                ),
            };
            kit::row(
                ui,
                icon,
                tr!("workflow_page.starts_from"),
                about,
                CONTROL,
                |ui| {
                    let mut source = w.source;
                    let options = [
                        (Source::Microphone, tr!("workflow_page.mic")),
                        (Source::Files, tr!("common.files")),
                        (Source::Text, tr!("workflow_page.text")),
                    ];
                    if kit::segmented(ui, &mut source, &options) {
                        let mut aside = self.workflows.heard.remove(&w.id);
                        let written = &self.cfg.reader.language;
                        world.with(|cx| w.set_source(source, &mut aside, written, cx));
                        let aside = aside.map(|heard| (w.id.clone(), heard));
                        self.workflows.heard.extend(aside);
                        // L'écoute partie ou revenue a décalé les étapes.
                        self.workflows.reshaped += 1;
                    }
                },
            );
            kit::divider(ui);
            let text = w.source == Source::Text;
            let title = if text {
                tr!("workflow_page.text_language")
            } else {
                tr!("common.spoken_language")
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
            self.workflows.reshaped += 1;
        }
        let next = w.next_kinds();
        if next.is_empty() {
            return;
        }
        ui.add_space(12.0);
        let add = kit::button(
            ui,
            icons::PLUS,
            tr!("workflow_page.add_a_step"),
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
            w.add_step(step);
            self.workflows.reshaped += 1;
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
                let remove = tr!("workflow_page.remove_this_step");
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
                tr!("workflow_page.engine"),
                engine_detail(activity_of(kind), &pick.engine),
                CONTROL,
                |ui| {
                    if let Some(p) = self.workflow_engine(ui, world, w, i, Choosing::Main) {
                        w.steps[i].choose(p);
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
                        tr!("workflow_page.into"),
                        "",
                        220.0,
                        |ui| {
                            let none = tr!("workflow_page.to_choose");
                            let salt = format!("workflow_vers_{i}");
                            languages::optional_lang_combo(ui, &salt, &mut w.steps[i].to, none);
                        },
                    );
                }
                Kind::Instruct => {
                    // Le même rang dans un autre workflow, ou après un retrait,
                    // est un autre champ.
                    let (deleted, reshaped) = (self.workflows.deleted, self.workflows.reshaped);
                    let salt = egui::Id::new(("workflow_consigne", &w.id, i, deleted, reshaped));
                    instruction_field(ui, &mut w.steps[i], salt);
                }
                Kind::Speak => self.workflow_voice(ui, w, i),
            }
            // La traduction n'a qu'un moteur essayé : pas de secours.
            if kind != Kind::Translate {
                self.workflow_backups(ui, world, w, i);
            }
        });
        // Sous la carte de l'étape : traduite quand même, à relire.
        let pick = &w.steps[i].pick;
        if kind == Kind::Translate && world.with(|cx| w.availability(i, pick, cx)).usable() {
            languages::unannounced_note(ui, &pick.engine, &w.language_at(i));
        }
    }

    fn workflow_backups(&mut self, ui: &mut Ui, world: &World, w: &mut Workflow, i: usize) {
        let mut dropped = None;
        for j in 0..w.steps[i].backups.len() {
            kit::divider(ui);
            kit::row(
                ui,
                icons::ARROWS_CLOCKWISE,
                tr!("workflow_page.backup"),
                tr!("workflow_page.used_if_what_comes_before_doesnt"),
                CONTROL,
                |ui| {
                    let remove = tr!("workflow_page.remove_this_backup");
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
                let sink = pick.sink(&self.cfg.services);
                let badge = self.choice_badge(&availability, &sink, slot_of(kind), &langs);
                if let Some(badge) = badge {
                    badge.show(ui);
                }
                button
            }
            None => kit::button(
                ui,
                icons::PLUS,
                tr!("workflow_page.add_a_backup"),
                Button::Small,
                true,
            ),
        };
        let mut chosen = None;
        kit::popup(&button, RectAlign::BOTTOM_END, POPUP_WIDTH, |ui| {
            kit::popup_title(ui, kind_title(kind), kind_about(kind));
            let opened = opened_now(ui, "workflow_moteurs");
            let max = (ui.ctx().content_rect().height() * 0.45).max(120.0);
            self.offer_groups(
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

    /// La voix Gemini d'une étape « Dire », ou de ses secours, parle la langue
    /// du texte, comme sur la page Lecture.
    fn settle_workflow_voice(&mut self, ctx: &egui::Context, w: &mut Workflow, i: usize) {
        let lang = w.language_at(i);
        let step = &w.steps[i];
        let mut picks = std::iter::once(&step.pick).chain(&step.backups);
        let Some(pick) = picks.find(|p| matches!(p.engine, EngineId::Gemini(_))) else {
            return;
        };
        self.load_voices(ctx);
        let VoiceList::Ready(voices) = &self.reading.voices else {
            return;
        };
        let mut voiced = step.voiced();
        let current = voiced.voice_or_default(pick, &self.cfg.services);
        if let Some(voice) = voice_for(voices, &lang, &current.unwrap_or_default()) {
            voiced.set_voice(pick, voice.to_owned());
            w.steps[i].voices = voiced.voices;
        }
    }

    /// La voix d'une étape « Dire » (celle du moteur choisi).
    fn workflow_voice(&mut self, ui: &mut Ui, w: &mut Workflow, i: usize) {
        self.settle_workflow_voice(ui.ctx(), w, i);
        let pick = w.steps[i].pick.clone();
        if !matches!(
            pick.engine,
            EngineId::Pocket | EngineId::Gemini(_) | EngineId::Service(_)
        ) {
            return;
        }
        let lang = w.language_at(i);
        let mut voiced = w.steps[i].voiced();
        let current = voiced
            .voice_or_default(&pick, &self.cfg.services)
            .unwrap_or_default();
        let label = match &pick.engine {
            _ if current.is_empty() => tr!("workflow_page.to_choose").to_owned(),
            EngineId::Pocket => local_models::pocket_voice_label(&current),
            _ => current.clone(),
        };
        let mut chosen = None;
        let list = format!("workflow_voix_{}_{i}", w.id);
        kit::divider(ui);
        kit::row(
            ui,
            icons::USER_SOUND,
            tr!("common.voice"),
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
                kit::popup(&button, RectAlign::BOTTOM_END, POPUP_WIDTH, |ui| {
                    kit::popup_title(ui, tr!("common.voice"), "");
                    let typed = matches!(pick.engine, EngineId::Service(_))
                        && catalog::service_model(&pick, &self.cfg.services)
                            .is_none_or(|m| m.voices.is_empty());
                    chosen = match &pick.engine {
                        EngineId::Pocket => pocket_voice_list(
                            ui,
                            &list,
                            Language::from_code(lang.as_str()),
                            &current,
                        )
                        .map(str::to_owned),
                        EngineId::Gemini(_) => {
                            self.gemini_voice_list(ui, &list, &lang, &current).flatten()
                        }
                        _ => self.service_voice_list(ui, &list, &voiced, &pick),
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
            // La voix Pocket choisie se vérifie à part de sa langue.
            let voices: Vec<Option<LocalModel>> = step
                .picks()
                .map(|pick| self.missing_voice(w, i, pick))
                .collect();
            let services = &self.cfg.services;
            let mut picks = step.picks().zip(&states).zip(&voices);
            if picks.any(|((pick, state), voice)| {
                state.usable() && voice.is_none() && !w.needs_voice(i, pick, services)
            }) {
                continue;
            }
            ready = false;
            let n = i + 1;
            let name = self.pick_name(&step.pick);
            match states.first() {
                Some(Availability::Download(parts)) => {
                    for model in self.absent_models(parts.iter().copied()) {
                        if !missing.contains(&model) {
                            missing.push(model);
                        }
                    }
                }
                Some(Availability::Model(State::NoKey)) => {
                    let why = self.no_key_for(&step.pick);
                    kit::callout_with(ui, p.warn, &tr!("workflow_page.step"), |ui| {
                        self.add_key_button(ui, Some(&step.pick));
                    });
                }
                // Sa voix exceptée, le choix est prêt.
                Some(other) if other.usable() => {
                    if w.needs_voice(i, &step.pick, &self.cfg.services) {
                        let why = tr!("reader.no_voice_chosen_for");
                        kit::callout(ui, p.warn, &tr!("workflow_page.step"));
                    }
                }
                Some(other) => {
                    let why = self
                        .availability_badge(other, slot_of(step.kind), &w.langs_at(i))
                        .map_or_else(String::new, |badge| badge.text);
                    kit::callout(ui, p.warn, &tr!("workflow_page.step_2"));
                }
                None => {}
            }
            if let Some(Some(voice)) = voices.first()
                && !missing.contains(voice)
            {
                // Elle apporte sa langue si besoin.
                missing.retain(|m| {
                    matches!(m, LocalModel::PocketVoice(..))
                        || m.pocket_language() != voice.pocket_language()
                });
                missing.push(*voice);
            }
        }
        if !missing.is_empty() {
            self.download_box(ui, ctx, &missing, Need::Required);
        }
        ready
    }

    /// La voix Pocket que ce choix de l'étape « Dire » emploierait, si elle
    /// n'est pas téléchargée.
    fn missing_voice(&mut self, w: &Workflow, i: usize, pick: &Pick) -> Option<LocalModel> {
        pocket_voice_of(w, i, pick, &self.cfg.services).filter(|&m| !self.local_model_present(m))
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
            tr!("workflow_page.delete_this_workflow_2"),
            tr!("common.delete"),
            |ui| {
                kit::modal_text(
                    ui,
                    &tr!("workflow_page.will_be_removed_the_files_it"),
                    false,
                );
            },
        );
        match answer {
            Some(true) => {
                self.workflows.store.workflows.list.retain(|x| x.id != id);
                // Son identifiant resservira : rien de lui ne reste.
                self.workflows.results.take_if(|r| r.id == id);
                self.workflows.last_take.take_if(|t| t.workflow == id);
                self.workflows.heard.remove(&id);
                self.workflows.deleted += 1;
                self.workflows.take_error = None;
                self.workflows.selected = None;
                self.workflows.changed_at = Some(Instant::now());
                self.workflows.deleting = false;
            }
            Some(false) => self.workflows.deleting = false,
            None => {}
        }
    }
}

fn mic_was_cut() -> &'static str {
    tr!("workflow_page.the_mic_went_away_during_the")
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
            let (n, name) = (step + 1, lang_name(lang));
            tr!("workflow_page.step_an_engine_doesnt_handle_this")
        }
        other => format!("{}.", capitalized(&crate::workflow::describe(other))),
    }
}

/// Le texte d'une étape, à relire et à copier.
fn result_card(ui: &mut Ui, step: usize, kind: Kind, text: &str) {
    kit::group(ui, |ui| {
        let title = format!("{} · {}", step + 1, kind_title(kind));
        kit::row(ui, kind_icon(kind), &title, "", 90.0, |ui| {
            if kit::button(ui, "", tr!("common.copy"), Button::Small, true).clicked() {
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

/// Les fichiers écrits, et leur dossier à ouvrir ; ce que l'ouverture a
/// donné, si on l'a demandée.
fn saved_files(ui: &mut Ui, saved: &[PathBuf]) -> Option<Result<(), String>> {
    let p = pal();
    for path in saved {
        let name = path.display().to_string();
        kit::status_line(ui, icons::FLOPPY_DISK, p.sub, &name);
    }
    let folder = saved.first().and_then(|p| p.parent())?;
    let open = tr!("common.open_the_folder");
    kit::button(ui, icons::ARROW_SQUARE_OUT, open, Button::Small, true)
        .clicked()
        .then(|| crate::open_outside(&folder.display().to_string()))
}

fn listen_options(ui: &mut Ui, step: &mut Step) {
    kit::divider(ui);
    let about = match step.speakers {
        None => tr!("workflow_page.one_voice"),
        Some(SpeakerEngine::Precise) => {
            tr!("workflow_page.precise_voices_followed_through_the_whole")
        }
        Some(SpeakerEngine::Light) => tr!("common.light_one_voice_per_sentence"),
    };
    kit::row(
        ui,
        icons::USERS,
        tr!("common.speakers"),
        about,
        280.0,
        |ui| {
            analysis::speakers_choice(ui, &mut step.speakers);
        },
    );
}

fn instruction_field(ui: &mut Ui, step: &mut Step, salt: egui::Id) {
    kit::divider(ui);
    egui::Frame::new()
        .inner_margin(Margin::symmetric(18, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(tr!("workflow_page.instruction"))
                    .font(regular(15.0))
                    .color(pal().text),
            );
            ui.add_space(6.0);
            let mut text = step.instruction.clone().unwrap_or_default();
            let hint = tr!("common.summarize_the_essentials_in_a_few");
            let field = egui::TextEdit::multiline(&mut text)
                .id_salt(salt)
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
        tr!("workflow_page.at_the_end"),
        tr!("workflow_page.the_result_is_always_shown_here"),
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
                    w.add_output(output);
                }
            }
        }
        ui.add_space(4.0);
    });
    if w.speaks() && !w.voice_goes_out() {
        ui.add_space(8.0);
        kit::hint(ui, tr!("workflow_page.the_voice_goes_nowhere"));
    }
}
