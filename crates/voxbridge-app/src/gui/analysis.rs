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

use eframe::egui::{self, RichText, Ui};
use voxbridge_core::catalog::{EngineId, Pick};
use voxbridge_core::config::{AnalysisEngine, LocalAsr, ServiceConfig, SpeakerEngine};
use voxbridge_core::offers;
use voxbridge_core::transcript::Voice;
use voxbridge_core::usages::{self, LocalPart, Online};
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::chain::Need;
use super::conversation_page::Place;
use super::file_list::FileList;
use super::keep::Then;
use super::local_models::LocalModel;
use super::shell::Page;
use super::{VoxApp, languages, wake};
use crate::analyze::{self, Job, Progress, Sound, Speakers};
use crate::dictation::listeners::Listener;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::listen_setup::installed;
use crate::record::{Recorded, recorded};
use crate::subtitles::local_translation;
use crate::theme::{pal, semibold};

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
    /// Modèles qu'elle charge, tels qu'au lancement.
    parts: Vec<LocalPart>,
    /// Ce qu'elle envoie, tel qu'au lancement.
    online: Online,
}

#[derive(Default)]
pub(super) struct Analysis {
    list: FileList,
    run: Option<Run>,
    /// Fin de la dernière analyse : phrases écrites, ou pourquoi elle a
    /// échoué ; `cancelled` : arrêtée par « Annuler ».
    outcome: Option<Result<usize, String>>,
    /// Cette liste a été analysée : jusqu'au bout, ou non. Reste vrai quand la
    /// séance s'efface, avec ce qu'on en disait.
    treated: Option<bool>,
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

    /// La liste a changé, ou repart : plus rien n'est dit de celle d'avant.
    fn forget_treated(&mut self) {
        self.treated = None;
        self.forget_outcome();
    }

    fn end(&mut self, result: Result<usize, String>) {
        self.treated = Some(!self.cancelled && result.is_ok());
        // La cause de l'échec, déjà dite en avis, ne l'est pas deux fois.
        if let Err(why) = &result {
            self.notices.retain(|n| n != why);
        }
        self.outcome = Some(result);
    }

    pub(super) fn running(&self) -> bool {
        self.run.is_some()
    }

    /// Où part le son de l'analyse en cours.
    pub(super) fn online(&self) -> Option<&Online> {
        self.run.as_ref().map(|r| &r.online)
    }

    /// Modèles de cette machine dont l'analyse en cours a besoin.
    pub(super) fn parts_in_use(&self) -> &[LocalPart] {
        self.run.as_ref().map_or(&[], |r| &r.parts)
    }

    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::Relaxed);
            self.cancelled = true;
        }
    }

    fn take(&mut self, files: Vec<PathBuf>) {
        if self.list.take(files, self.run.is_some()) {
            self.forget_treated();
        }
    }

    /// La liste est analysée jusqu'au bout.
    fn over(&self) -> bool {
        self.treated == Some(true)
    }
}

/// Choix de la distinction des interlocuteurs, de la plus légère à la plus
/// précise ; vrai s'il a changé.
pub(super) fn speakers_choice(ui: &mut Ui, value: &mut Option<SpeakerEngine>) -> bool {
    kit::segmented(
        ui,
        value,
        &[
            (None, tr!("analysis.no")),
            (Some(SpeakerEngine::Light), tr!("analysis.light")),
            (Some(SpeakerEngine::Precise), tr!("analysis.precise")),
        ],
    )
}

/// Prises enregistrées dans `dir`, les plus récentes d'abord.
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

/// « 2026-12-22-09h34m05 » tel qu'il se lit, avec les secondes si `seconds`.
fn shown_date(started: &str, seconds: bool) -> String {
    let parts: Vec<&str> = started.split('-').collect();
    match parts[..] {
        [y, m, d, time] => {
            let (h, rest) = time.split_once('h').unwrap_or((time, "00"));
            match rest.split_once('m') {
                Some((min, s)) if seconds => tr!("analysis.at_seconds"),
                split => {
                    let min = split.map_or(rest, |(min, _)| min);
                    tr!("analysis.at")
                }
            }
        }
        _ => started.to_owned(),
    }
}

/// Les débuts de prises tels qu'ils se lisent : les secondes seulement pour
/// départager celles d'une même minute.
fn shown_dates(started: &[&str]) -> Vec<String> {
    let short: Vec<String> = started.iter().map(|s| shown_date(s, false)).collect();
    short
        .iter()
        .zip(started)
        .map(|(date, start)| {
            if short.iter().filter(|other| *other == date).count() > 1 {
                shown_date(start, true)
            } else {
                date.clone()
            }
        })
        .collect()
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
            tr!("analysis.on_this_computer_the_most_accurate"),
        ),
        (
            AnalysisEngine::Nemotron,
            LocalAsr::Nemotron,
            tr!("analysis.on_this_computer_faster_and_lighter"),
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
                    tr!("analysis.your_server_on_this_computer")
                } else {
                    tr!("analysis.online_the_sound_is_sent_to")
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

    /// Une voix est à distinguer dans ces fichiers (dans ceux de votre
    /// micro, il n'y a que vous).
    fn voices_to_tell(&self) -> bool {
        let files = self.analysis.list.files();
        self.cfg.analysis.speakers && files.iter().any(|(_, v)| *v == Voice::Them)
    }

    /// Modèles que cette analyse chargerait et qui ne sont pas là ; sans
    /// fichier encore, ceux que demandent les réglages.
    fn analysis_missing(&mut self) -> Vec<LocalModel> {
        let mut a = self.cfg.analysis.clone();
        a.speakers &= self.analysis.list.is_empty() || self.voices_to_tell();
        self.absent_models(voxbridge_core::usages::analysis_parts(&a))
    }

    /// Le service choisi pour transcrire, si sa clé manque.
    fn analysis_without_key(&mut self) -> Option<Pick> {
        let AnalysisEngine::Service { id, model } = self.cfg.analysis.engine.clone() else {
            return None;
        };
        let ready = self.service_keys().get(&id).copied();
        (ready == Some(false)).then(|| Pick::new(EngineId::Service(id), Some(model)))
    }

    /// Pourquoi « Analyser » ne peut pas partir.
    fn analysis_blocked(&mut self) -> Option<String> {
        if self.analysis.list.is_empty() {
            return Some(tr!("common.add_a_file_first").to_owned());
        }
        if self.workflows.running() {
            return Some(tr!("analysis.a_workflow_is_running_wait_for").to_owned());
        }
        if self.writers_busy() {
            return Some(tr!("analysis.stop_the_conversation_and_the_translations").to_owned());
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
                if kind.language(&self.cfg.analysis.language).is_none() {
                    return Some(tr!("analysis.doesnt_know_the_chosen_language", kind.name()));
                }
            }
            Listener::Unavailable { why, .. } => return Some(why),
            Listener::Gemini(_) | Listener::Service(_) => {
                if let Some(e) = missing(AsrModel::Silero) {
                    return Some(e);
                }
                if let Some(pick) = self.analysis_without_key() {
                    return Some(self.no_key_for(&pick));
                }
            }
        }
        let a = &self.cfg.analysis;
        if self.voices_to_tell() {
            let model = match a.speaker_engine {
                SpeakerEngine::Precise => AsrModel::Diarizer,
                SpeakerEngine::Light => AsrModel::Speakers,
            };
            if let Some(e) = missing(model) {
                return Some(e);
            }
        }
        a.target().and_then(local_translation::missing_now)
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
            translate: a.target().cloned(),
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
        let parts = usages::analysis_parts(&self.cfg.analysis);
        let online = self.online(&[usages::ANALYSIS]);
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
                let result =
                    analyze::run(&job, &transcript, &stop, &report).map(|done| done.segments);
                let _ = tx.send(Msg::Done(result));
                wake(&ctx);
            });
        let a = &mut self.analysis;
        a.forget_treated();
        a.cancelled = false;
        match spawned {
            Ok(_) => {
                a.run = Some(Run {
                    rx,
                    cancel,
                    progress: None,
                    parts,
                    online,
                })
            }
            Err(e) => a.end(Err(e.to_string())),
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
                .filter(|p| p.is_file() || p.is_dir())
                .collect()
        });
        if !dropped.is_empty() {
            if self.page == Page::Workflows && self.workflows.takes_files() {
                self.workflows.add_files(dropped);
            } else {
                // Une analyse ratée ou arrêtée est à refaire : ses fichiers
                // restent.
                self.open_files(dropped, self.analysis.over());
            }
        }
        let a = &mut self.analysis;
        if a.list.poll(a.run.is_some()) {
            a.forget_treated();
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
                    break Some(Err(
                        tr!("analysis.the_analysis_stopped_unexpectedly").to_owned()
                    ));
                }
            }
        };
        if let Some(result) = done {
            a.run = None;
            a.end(result);
            a.recent = None;
        }
    }

    /// « Analyser » après un enregistrement : lui, et non ce qu'on analysait
    /// avant.
    pub(super) fn analyze_recording(&mut self, files: Vec<PathBuf>) {
        self.open_files(files, self.analysis.treated.is_some());
    }

    /// Ouvre la page avec ces fichiers ; `alone` : à la place des autres, s'il
    /// y en a à prendre.
    fn open_files(&mut self, files: Vec<PathBuf>, alone: bool) {
        if alone && files.iter().any(|f| f.is_file()) {
            self.analysis.list.clear();
        }
        self.analysis.take(files);
        self.page = Page::Files;
    }

    pub(super) fn analysis_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        kit::page_title(
            ui,
            tr!("common.files"),
            tr!("analysis.text_subtitles_speakers_and_translation_from"),
        );
        let running = self.analysis.running();
        ui.add_space(20.0);
        self.analysis_sources(ui);
        ui.add_space(20.0);
        ui.add_enabled_ui(!running, |ui| self.analysis_options(ui));
        ui.add_space(16.0);
        self.analysis_action(ui, ctx);
        if self.seance.holds_file() {
            ui.add_space(24.0);
            self.analysis_result(ui, ctx);
        }
    }

    fn analysis_sources(&mut self, ui: &mut Ui) {
        let together = tr!("analysis.analyzed_together_these_files_are_taken");
        let running = self.analysis.running();
        if self.analysis.list.show(ui, together, running) {
            self.analysis.forget_treated();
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
        let offered: Vec<(&str, String, Vec<PathBuf>)> = self
            .analysis
            .recent
            .iter()
            .flat_map(|(_, found)| found)
            // Un fichier encore en écriture serait analysé tronqué.
            .filter(|r| !r.files.iter().any(|(p, _)| self.being_recorded(p)))
            .filter(|r| !r.files.iter().all(|(p, _)| chosen(p)))
            .map(|r| {
                let labels: Vec<&str> = r.files.iter().map(|(_, i)| i.label.as_str()).collect();
                (
                    r.started.as_str(),
                    labels.join(tr!("common.list_comma")),
                    r.files.iter().map(|(p, _)| p.clone()).collect(),
                )
            })
            .collect();
        if offered.is_empty() {
            return;
        }
        ui.add_space(14.0);
        ui.label(
            RichText::new(tr!("analysis.recent_recordings"))
                .font(semibold(14.0))
                .color(pal().sub),
        );
        ui.add_space(6.0);
        let dates = shown_dates(&offered.iter().map(|o| o.0).collect::<Vec<_>>());
        let mut added = None;
        kit::group(ui, |ui| {
            for (i, ((_, labels, files), date)) in offered.iter().zip(&dates).enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                kit::row(ui, icons::RECORD, date, labels, 90.0, |ui| {
                    if kit::button(ui, "", tr!("common.add"), Button::Small, true).clicked() {
                        added = Some(files.clone());
                    }
                });
            }
        });
        if let Some(files) = added {
            self.analysis.take(files);
        }
    }

    fn analysis_options(&mut self, ui: &mut Ui) {
        let engines = engines(&self.cfg.services);
        let chosen = engines.iter().find(|e| e.value == self.cfg.analysis.engine);
        let (name, detail) = chosen.map_or_else(
            || (tr!("analysis.removed_service").to_owned(), String::new()),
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
                tr!("analysis.transcription"),
                &detail,
                320.0,
                |ui| {
                    egui::ComboBox::from_id_salt("analyse_moteur")
                        .width(300.0)
                        .truncate()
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
                tr!("common.spoken_language"),
                "",
                220.0,
                |ui| languages::speech_lang_combo(ui, "analyse_langue", &mut a.language, &local),
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::USERS,
                tr!("common.speakers"),
                match (a.speakers, a.speaker_engine) {
                    (false, _) => tr!("analysis.one_voice_per_file"),
                    (true, SpeakerEngine::Precise) => {
                        tr!("analysis.precise_other_voices_followed_through_the")
                    }
                    (true, SpeakerEngine::Light) => tr!("common.light_one_voice_per_sentence"),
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
                tr!("common.translation"),
                tr!("analysis.on_this_computer_the_original_kept"),
                320.0,
                |ui| {
                    if a.translate {
                        languages::lang_combo(ui, "analyse_vers", &mut a.translate_language);
                        ui.add_space(8.0);
                    }
                    kit::segmented(
                        ui,
                        &mut a.translate,
                        &[(false, tr!("analysis.no")), (true, tr!("analysis.to"))],
                    );
                },
            );
        });
        match a.target() {
            Some(to) if local_translation::missing_now(to).is_none() => {
                languages::unannounced_note(ui, &EngineId::HyMt3, &a.language);
            }
            None if a.translate => {
                kit::list_note(ui, tr!("common.already_in_this_language_nothing_to"));
            }
            _ => {}
        }
    }

    fn analysis_action(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        if let Some(run) = &self.analysis.run {
            let (text, fraction) = progress_text(run.progress.as_ref());
            if kit::running_row(ui, text, fraction, self.analysis.cancelled) {
                self.analysis.cancel();
            }
        } else {
            let missing = self.analysis_missing();
            if !missing.is_empty() {
                self.download_box(ui, ctx, &missing, Need::Required);
                ui.add_space(12.0);
            }
            let without_key = self.analysis_without_key();
            if let Some(pick) = &without_key {
                kit::callout_with(ui, p.warn, &self.no_key_for(pick), |ui| {
                    self.add_key_button(ui, Some(pick));
                });
                ui.add_space(12.0);
            }
            let blocked = self.analysis_blocked();
            let go = kit::gated_button(
                ui,
                icons::WAVEFORM,
                tr!("common.analyze"),
                blocked.is_none(),
                blocked.as_deref().filter(|_| without_key.is_none()),
            )
            .clicked();
            if go {
                self.replace_seance(Then::Analyze, ctx);
            }
        }
        match &self.analysis.outcome {
            Some(Ok(n)) => {
                ui.add_space(10.0);
                let text = match (*n, self.analysis.cancelled) {
                    (0, true) => tr!("analysis.analysis_cancelled_nothing_was_written").to_owned(),
                    (1, true) => {
                        tr!("analysis.analysis_cancelled_1_sentence_written_before").to_owned()
                    }
                    (n, true) => tr!("analysis.analysis_cancelled_sentences_written_before"),
                    (0, false) => tr!("analysis.no_speech_found_in_these_files").to_owned(),
                    (1, false) => tr!("analysis.analysis_done_1_sentence").to_owned(),
                    (n, false) => tr!("analysis.analysis_done_sentences"),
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
                kit::callout(ui, p.warn, &tr!("analysis.could_not_analyze"));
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
        kit::card(ui, |ui| {
            self.recap_row(ui, ctx);
            self.recap_answers(ui);
        });
    }
}

/// Étape en cours, et sa fraction quand elle se compte.
pub(super) fn progress_text(progress: Option<&Progress>) -> (String, Option<f32>) {
    let loading = || tr!("analysis.loading_the_model").to_owned();
    match progress {
        None => (tr!("common.starting").to_owned(), None),
        Some(Progress::Reading { name, part }) => (tr!("analysis.reading"), *part),
        Some(Progress::Speakers) => (tr!("analysis.finding_the_speakers").to_owned(), None),
        Some(Progress::Loading) | Some(Progress::Notice(_)) => (loading(), None),
        Some(Progress::Transcribing { done, total }) => (
            tr!("analysis.transcribing_of"),
            Some(*done as f32 / (*total).max(1) as f32),
        ),
        Some(Progress::Translating) => (tr!("analysis.last_translations").to_owned(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_list_forgets_what_was_said_of_the_former_one() {
        let mut a = Analysis {
            notices: vec![
                "Phrases non transcrites : 3.".into(),
                "modèle illisible".into(),
            ],
            ..Analysis::default()
        };
        a.list.add("/x/a.mp3".into());
        a.end(Err("modèle illisible".into()));
        assert_eq!(a.notices, ["Phrases non transcrites : 3."]);
        // Ratée : à refaire avec le fichier ajouté.
        assert!(!a.over());
        a.take(vec!["/x/b.mp3".into()]);
        assert_eq!(a.list.files().len(), 2);
        assert!(a.outcome.is_none() && a.notices.is_empty() && a.treated.is_none());
        a.end(Ok(12));
        assert!(a.over());
        // La séance s'efface : la liste reste analysée, la suivante la remplace.
        a.forget_outcome();
        assert!(a.outcome.is_none() && a.over());
        a.take(vec!["/x/c.mp3".into()]);
        assert!(!a.over());
        a.cancelled = true;
        a.end(Ok(12));
        assert!(!a.over() && a.treated.is_some());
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
            // Deux prises de la même minute : deux lignes.
            "séance-2026-12-23-10h00m07-micro.opus",
            "séance-2026-12-23-10h00m41-micro.opus",
        ] {
            std::fs::write(dir.join(name), b"").expect("fichier");
        }
        let found = recordings(&dir);
        std::fs::remove_dir_all(&dir).expect("ménage");
        let summary: Vec<(&str, usize)> = found
            .iter()
            .map(|r| (r.started.as_str(), r.files.len()))
            .collect();
        assert_eq!(
            summary,
            [
                ("2026-12-23-10h00m41", 1),
                ("2026-12-23-10h00m07", 1),
                ("2026-12-22-09h34", 2),
                ("2026-12-21-18h00", 1),
            ]
        );
        // Les secondes ne se lisent que pour départager.
        let starts: Vec<&str> = summary.iter().map(|s| s.0).collect();
        let dates = shown_dates(&starts);
        assert_ne!(dates[0], dates[1]);
        assert!(
            dates[0].ends_with(":41") && dates[1].ends_with(":07"),
            "{dates:?}"
        );
        assert_eq!(dates[2], shown_date("2026-12-22-09h34", true));
        assert_eq!(dates[2], shown_date("2026-12-22-09h34", false));
    }
}
