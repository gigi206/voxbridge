//! Garder la séance : l'enregistrer (choix de ce qu'on y met), savoir ce
//! qui ne l'est pas encore, et le proposer avant de l'effacer ou de quitter.
//! Rien n'est écrit sur le disque sans que l'utilisateur le demande.
//!
//! Une seule règle : « non enregistré » est ce qu'un compte rendu écrirait,
//! les cases cochées, moins ce que les fichiers écrits ont reçu.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Align, Layout, RichText, Ui, vec2};
use voxbridge_core::config::{Side, TranslatedView};
use voxbridge_core::minutes::{self, Minutes, Note};
use voxbridge_core::recap;
use voxbridge_core::transcript::{Track, Transcript, display_label};

use super::VoxApp;
use super::assistant::about_reply;
use super::assistant_page::card_kind;
use super::conversation_page::popup_under;
use super::subtitles::Phase;
use crate::files::{create_free, documents, file_error};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::overlay::AnswerState;
use crate::seance::lock_transcript;
use crate::theme::{pal, regular};

/// Fichier d'une séance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// Tout ce qui est choisi, à relire.
    Text,
    /// Les phrases seulement, horodatées.
    Srt,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Format::Text => "txt",
            Format::Srt => "srt",
        }
    }
}

/// Ce que contient une séance, ou un fichier qu'on en a fait, en
/// empreintes.
#[derive(Debug, Clone, Default, PartialEq)]
struct Contents {
    /// Phrases et noms des voix ; `None` : aucune phrase.
    sentences: Option<u64>,
    /// Résumés et réponses aux questions, finis.
    exchanges: HashSet<u64>,
    /// Propositions de l'assistant.
    notes: HashSet<u64>,
}

impl Contents {
    /// Rien ici qui ne soit déjà dans `kept`.
    fn within(&self, kept: &Contents) -> bool {
        (self.sentences.is_none() || self.sentences == kept.sentences)
            && self.exchanges.is_subset(&kept.exchanges)
            && self.notes.is_subset(&kept.notes)
    }

    /// Ce qu'un fichier en reçoit : les sous-titres, les phrases seules ; un
    /// compte rendu, aussi ce qui est coché.
    fn written(&self, format: Format, recap: bool, assistant: bool) -> Contents {
        let take = |set: &HashSet<u64>, on: bool| {
            if format == Format::Text && on {
                set.clone()
            } else {
                HashSet::new()
            }
        };
        Contents {
            sentences: self.sentences,
            exchanges: take(&self.exchanges, recap),
            notes: take(&self.notes, assistant),
        }
    }

    /// Un fichier a reçu `written`.
    fn add(&mut self, written: Contents) {
        self.sentences = written.sentences;
        self.exchanges.extend(written.exchanges);
        self.notes.extend(written.notes);
    }
}

/// « Quitter », quand la séance n'est pas toute enregistrée.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Quit {
    #[default]
    No,
    /// La question est posée.
    Asked,
    /// Enregistrer dès que plus rien n'écrit, puis quitter.
    Saving,
}

/// Ce qui attend, pour commencer, que la séance soit gardée ou effacée :
/// elle ne peut pas la continuer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Then {
    /// Analyser des fichiers.
    Analyze,
    /// Traduire en direct, après le texte d'un fichier.
    Translate(Side),
    /// La Conversation, après le texte d'un fichier.
    Converse,
}

/// Ce que « Enregistrer et quitter » fait à cette image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Quelque chose écrit encore dans la séance, ou un résumé arrive.
    Wait,
    /// Tout est dans un fichier, ou plus rien n'est là.
    Quit,
    Save,
}

fn quit_step(busy: bool, unsaved: bool) -> Step {
    match (busy, unsaved) {
        (true, _) => Step::Wait,
        (false, false) => Step::Quit,
        (false, true) => Step::Save,
    }
}

/// Ce que le fichier nommé à l'écran a de la séance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Saved {
    /// Rien : c'est celui d'une séance d'avant.
    Previous,
    Partly,
    All,
}

fn saved_state(kept: &Contents, unsaved: bool) -> Saved {
    if *kept == Contents::default() {
        Saved::Previous
    } else if unsaved {
        Saved::Partly
    } else {
        Saved::All
    }
}

#[derive(Default)]
pub(super) struct Keep {
    /// Dernier enregistrement : son chemin, ou pourquoi il a échoué.
    last: Option<Result<PathBuf, String>>,
    /// Ce que les enregistrements de la séance contiennent.
    kept: Contents,
    /// Le fichier de `last` n'a pas pu s'ouvrir.
    open_error: Option<String>,
    /// Une bulle vient de dire l'échec : la ligne sous les boutons se tait.
    told: bool,
    quit: Quit,
    /// La question posée avant de remplacer la séance.
    then: Option<Then>,
}

impl Keep {
    /// Nouvelle séance. Le fichier reste nommé, comme celui de la séance
    /// effacée, seulement s'il l'avait toute (`saved`) ; une erreur s'oublie.
    pub(super) fn new_seance(&mut self, saved: bool) {
        if !saved || matches!(self.last, Some(Err(_))) {
            self.last = None;
        }
        self.kept = Contents::default();
        self.open_error = None;
    }
}

fn hash(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Empreinte des phrases, avec le nom de leur voix ; `None` : aucune phrase.
fn sentences(t: &Transcript) -> Option<u64> {
    if t.entries().iter().all(|e| e.text.trim().is_empty()) {
        return None;
    }
    let mut h = DefaultHasher::new();
    for e in t.entries() {
        (e.track, e.id, &e.text, &e.original, t.label(e)).hash(&mut h);
    }
    Some(h.finish())
}

/// Une phrase est en train de se dire, ou de se traduire.
fn in_progress(t: &Transcript) -> bool {
    Track::ALL.into_iter().any(|track| {
        let partial = t.partial(track).map(|p| p.text.as_str());
        t.speaking(track).is_some()
            || [partial, t.original_partial(track)]
                .into_iter()
                .flatten()
                .any(|text| !text.trim().is_empty())
    })
}

/// Ce qui n'est pas coché et n'est dans aucun fichier, à dire avant
/// d'effacer (`recap` : résumé et questions ; `notes` : propositions).
fn left_out_text(recap: bool, notes: bool) -> Option<&'static str> {
    match (recap, notes) {
        (false, false) => None,
        (true, false) => Some(tr(
            "Le résumé et les questions ne sont pas cochés dans « Enregistrer » : ils s'effacent aussi.",
            "The summary and questions are not ticked in “Save”: they are cleared too.",
            "“保存”中未勾选摘要与提问：它们也会被清除。",
        )),
        (false, true) => Some(tr(
            "Les propositions de l'assistant ne sont pas cochées dans « Enregistrer » : elles s'effacent aussi.",
            "The assistant's suggestions are not ticked in “Save”: they are cleared too.",
            "“保存”中未勾选助手的建议：它们也会被清除。",
        )),
        (true, true) => Some(tr(
            "Le résumé, les questions et les propositions de l'assistant ne sont pas cochés dans « Enregistrer » : ils s'effacent aussi.",
            "The summary, questions and assistant's suggestions are not ticked in “Save”: they are cleared too.",
            "“保存”中未勾选摘要、提问和助手的建议：它们也会被清除。",
        )),
    }
}

/// Nom d'un enregistrement : date et heure du début de la séance.
pub(super) fn file_stem(started: Option<chrono::DateTime<chrono::Local>>) -> String {
    let stem = tr("séance", "session", "会话");
    started.map_or_else(
        || stem.to_owned(),
        |t| format!("{stem}-{}", t.format("%Y-%m-%d-%Hh%M")),
    )
}

/// Écrit `content` dans `dir` sous un nom libre (`stem`.srt, `stem`-2.srt…) :
/// jamais par-dessus un fichier existant.
fn save_new(dir: &Path, stem: &str, ext: &str, content: &str) -> Result<PathBuf, String> {
    let (mut file, path) = create_free(dir, stem, ext)?;
    match file.write_all(content.as_bytes()) {
        Ok(()) => Ok(path),
        Err(e) => {
            // Un fichier tronqué ne reste pas sous ce nom.
            let _ = std::fs::remove_file(&path);
            Err(file_error(&path, &e))
        }
    }
}

impl VoxApp {
    /// Résumés et réponses finis, tels qu'ils se lisent (noms donnés, heures
    /// citées).
    fn kept_exchanges(&self, t: &Transcript) -> Vec<minutes::Exchange> {
        self.subtitles
            .recap
            .exchanges
            .iter()
            .filter_map(|e| {
                let a = e.recap.answer();
                if !matches!(a.done, Some(Ok(_))) || a.text.trim().is_empty() {
                    return None;
                }
                Some(minutes::Exchange {
                    question: e.question.clone(),
                    text: e.readable(t, &a.text),
                })
            })
            .collect()
    }

    /// Ce que l'assistant a proposé : ses réponses « à dire » (les échecs
    /// n'en sont pas), puis ses fiches.
    fn kept_notes(&self, t: &Transcript) -> Vec<Note> {
        let view = self.assistant.view();
        let name = |neutral: &str| display_label(&recap::with_names(t, neutral), false);
        let answers = view
            .given
            .iter()
            .filter(|g| g.answer.state != AnswerState::Failed)
            .map(|g| {
                let about = g.about.as_ref().map_or_else(
                    || tr("À dire", "What to say", "回答建议").to_owned(),
                    |r| about_reply(&name(&r.name), &r.text),
                );
                let unfinished = match g.answer.state {
                    AnswerState::Incomplete => Some(tr("incomplète", "incomplete", "不完整")),
                    AnswerState::Streaming => Some(tr("en cours", "in progress", "进行中")),
                    _ => None,
                };
                Note {
                    at: Some(g.at),
                    about: match unfinished {
                        Some(mark) => format!("{about} [{mark}]"),
                        None => about,
                    },
                    text: g.answer.text.clone(),
                }
            });
        let cards = view.cards.iter().map(|c| Note {
            at: None,
            about: format!("{} · {}", card_kind(c.kind), name(&c.name)),
            text: c.text.clone(),
        });
        answers
            .chain(cards)
            .filter(|n| !n.text.trim().is_empty())
            .collect()
    }

    /// Ce que contient la séance en ce moment.
    fn contents(&self) -> Contents {
        let t = self.seance.transcript();
        let t = lock_transcript(&t);
        let finished = |e: &super::recap::Exchange| {
            let a = e.recap.answer();
            matches!(a.done, Some(Ok(_))).then(|| hash((&e.question, &a.text)))
        };
        let note = |n: Note| hash((n.at.map(f64::to_bits), n.about, n.text));
        Contents {
            sentences: sentences(&t),
            exchanges: self
                .subtitles
                .recap
                .exchanges
                .iter()
                .filter_map(finished)
                .collect(),
            notes: self.kept_notes(&t).into_iter().map(note).collect(),
        }
    }

    /// Un résumé ou une réponse coché arrive encore : il manquerait au
    /// fichier.
    pub(super) fn recap_awaited(&self) -> bool {
        self.cfg.subtitles.export_recap && self.subtitles.recap.running()
    }

    /// Il y a dans la séance quelque chose à écrire qui n'est dans aucun
    /// fichier, phrase en cours comprise.
    pub(super) fn seance_unsaved(&self) -> bool {
        // Le verrou est rendu avant que `contents` le prenne.
        let speaking = {
            let t = self.seance.transcript();
            in_progress(&lock_transcript(&t))
        };
        let s = &self.cfg.subtitles;
        let wanted = self
            .contents()
            .written(Format::Text, s.export_recap, s.export_assistant);
        speaking || self.recap_awaited() || !wanted.within(&self.keep.kept)
    }

    /// Ce qu'effacer perdrait sans le compter : non coché, et dans aucun
    /// fichier.
    pub(super) fn left_out(&self) -> Option<&'static str> {
        let all = self.contents();
        let s = &self.cfg.subtitles;
        left_out_text(
            !s.export_recap && !all.exchanges.is_subset(&self.keep.kept.exchanges),
            !s.export_assistant && !all.notes.is_subset(&self.keep.kept.notes),
        )
    }

    /// Enregistre la séance, avec les choix de la bulle ; faux : rien n'est
    /// écrit (le pourquoi d'un raté est gardé pour l'écran).
    fn save_seance(&mut self, format: Format) -> bool {
        let contents = self.contents();
        if contents.sentences.is_none() {
            return false;
        }
        let started = self.seance.started_at();
        let s = &self.cfg.subtitles;
        let written = contents.written(format, s.export_recap, s.export_assistant);
        let content = {
            let t = self.seance.transcript();
            let t = lock_transcript(&t);
            match format {
                Format::Srt => t.to_srt(s.export_text),
                Format::Text => Minutes {
                    started: started.map(|at| {
                        let day = tr("%d/%m/%Y à %H:%M", "%Y-%m-%d %H:%M", "%Y-%m-%d %H:%M");
                        at.format(day).to_string()
                    }),
                    transcript: &t,
                    view: s.export_text,
                    exchanges: if s.export_recap {
                        self.kept_exchanges(&t)
                    } else {
                        Vec::new()
                    },
                    notes: if s.export_assistant {
                        self.kept_notes(&t)
                    } else {
                        Vec::new()
                    },
                }
                .to_text(),
            }
        };
        let saved = documents()
            .ok_or_else(crate::i18n::no_home)
            .and_then(|dir| save_new(&dir, &file_stem(started), format.extension(), &content))
            .map_err(|e| {
                tr(
                    format!("Enregistrement impossible : {e}"),
                    format!("Could not save: {e}"),
                    format!("无法保存：{e}"),
                )
            });
        let ok = saved.is_ok();
        self.keep.last = Some(saved);
        self.keep.open_error = None;
        if ok {
            self.keep.kept.add(written);
        }
        ok
    }

    /// Pourquoi le dernier enregistrement a échoué.
    pub(super) fn save_error(&self) -> Option<&str> {
        match &self.keep.last {
            Some(Err(e)) => Some(e),
            _ => None,
        }
    }

    /// Enregistre le compte rendu (.txt) ; faux : rien n'est écrit.
    pub(super) fn save_text(&mut self) -> bool {
        self.save_seance(Format::Text)
    }

    /// La transcription est complète (pas en train de s'ouvrir ou de
    /// s'arrêter) et a de quoi être enregistrée.
    fn can_save(&self, total: usize) -> bool {
        total > 0 && matches!(self.subtitles.phase(), Phase::Idle | Phase::Running)
    }

    /// « Enregistrer » : ce qu'on y met, puis le fichier voulu. `total` :
    /// phrases de la séance ; `translated` : certaines ont deux textes.
    pub(super) fn save_button(&mut self, ui: &mut Ui, total: usize, translated: bool) {
        let resp = kit::button(
            ui,
            icons::FLOPPY_DISK,
            tr("Enregistrer", "Save", "保存"),
            Button::Quiet,
            self.can_save(total),
        );
        popup_under(&resp, |ui| {
            kit::popup_title(
                ui,
                tr("Enregistrer la séance", "Save the session", "保存会话"),
                tr(
                    "Dans Documents (sinon le dossier personnel), sans rien remplacer.",
                    "In Documents (or else the home folder), without replacing anything.",
                    "保存在“文档”中（否则为主目录），不会覆盖任何文件。",
                ),
            );
            if translated {
                self.export_text_choice(ui);
            }
            self.export_contents(ui);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                let text = kit::button(
                    ui,
                    "",
                    tr("Compte rendu (.txt)", "Minutes (.txt)", "记录 (.txt)"),
                    Button::Confirm,
                    true,
                );
                let srt = kit::button(
                    ui,
                    "",
                    tr("Sous-titres (.srt)", "Subtitles (.srt)", "字幕 (.srt)"),
                    Button::Quiet,
                    true,
                )
                .on_hover_text(tr(
                    "Les phrases seulement, horodatées pour un lecteur vidéo.",
                    "The sentences only, timed for a video player.",
                    "仅含句子，带时间轴，适用于视频播放器。",
                ));
                let wanted = [(text, Format::Text), (srt, Format::Srt)]
                    .into_iter()
                    .find_map(|(button, format)| button.clicked().then_some(format));
                if let Some(format) = wanted {
                    self.save_seance(format);
                    ui.close();
                }
            });
            ui.add_space(6.0);
        });
    }

    /// Texte des phrases traduites dans le fichier : comme à l'écran.
    fn export_text_choice(&mut self, ui: &mut Ui) {
        kit::list_label(
            ui,
            tr("Phrases traduites", "Translated sentences", "已翻译的句子"),
        );
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            kit::segmented(
                ui,
                &mut self.cfg.subtitles.export_text,
                &[
                    (TranslatedView::Both, tr("Les deux", "Both", "两者")),
                    (
                        TranslatedView::Translated,
                        tr("La traduction", "The translation", "译文"),
                    ),
                    (
                        TranslatedView::Original,
                        tr("L'original", "The original", "原文"),
                    ),
                ],
            );
        });
    }

    /// Ce que le compte rendu contient en plus des phrases ; ce qui
    /// n'existe pas encore se choisit quand même (pour la suite).
    fn export_contents(&mut self, ui: &mut Ui) {
        let (exchanges, notes) = {
            let t = self.seance.transcript();
            let t = lock_transcript(&t);
            (self.kept_exchanges(&t).len(), self.kept_notes(&t).len())
        };
        let count = |n: usize| match n {
            0 => tr("Rien pour l'instant.", "Nothing yet.", "暂时没有。").to_owned(),
            n => tr(
                format!("{n} dans cette séance."),
                format!("{n} in this session."),
                format!("本次会话中有 {n} 条。"),
            ),
        };
        kit::list_label(
            ui,
            tr(
                "Dans le compte rendu, avec les phrases",
                "In the minutes, with the sentences",
                "记录中除句子外还包含",
            ),
        );
        let s = &mut self.cfg.subtitles;
        for (on, name, n) in [
            (
                &mut s.export_recap,
                tr("Résumé et questions", "Summary and questions", "摘要与提问"),
                exchanges,
            ),
            (
                &mut s.export_assistant,
                tr(
                    "Propositions de l'assistant",
                    "The assistant's suggestions",
                    "助手的建议",
                ),
                notes,
            ),
        ] {
            if kit::check(ui, *on, name, &count(n), true).clicked() {
                *on = !*on;
            }
        }
    }

    /// « Nouvelle séance », confirmée dans sa bulle, qui propose
    /// d'enregistrer ce qui ne l'est pas ; rien tant que rien n'a tourné.
    pub(super) fn new_seance_button(&mut self, ui: &mut Ui) {
        if self.seance.started_at().is_none() {
            return;
        }
        let resp = kit::button(
            ui,
            icons::PLUS,
            tr("Nouvelle séance", "New session", "新会话"),
            Button::Quiet,
            !self.seance_busy(),
        )
        .on_disabled_hover_text(tr(
            "Arrêtez d'abord la conversation, les traductions et l'analyse : d'ici là, la séance continue.",
            "Stop the conversation, the translations and the analysis first: until then, the session goes on.",
            "请先停止对话、翻译和分析：在此之前，会话会继续。",
        ));
        let mut clear = false;
        popup_under(&resp, |ui| {
            let unsaved = self.seance_unsaved();
            let awaited = self.recap_awaited();
            kit::popup_title(
                ui,
                tr("Nouvelle séance", "New session", "新会话"),
                if unsaved {
                    tr(
                        "Celle-ci s'efface de la mémoire, et tout n'en est pas enregistré.",
                        "This one is cleared from memory, and not all of it is saved.",
                        "当前会话将从内存中清除，且尚未全部保存。",
                    )
                } else {
                    tr(
                        "Celle-ci s'efface de la mémoire ; ce qui est enregistré reste.",
                        "This one is cleared from memory; what is saved stays.",
                        "当前会话将从内存中清除；已保存的内容会保留。",
                    )
                },
            );
            if let Some(text) = self.left_out() {
                kit::list_note(ui, text);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                if unsaved {
                    clear = kit::button(
                        ui,
                        "",
                        tr("Enregistrer et effacer", "Save and clear", "保存并清除"),
                        Button::Confirm,
                        !awaited,
                    )
                    .on_disabled_hover_text(tr(
                        "Un résumé ou une réponse arrive : attendez-le, ou effacez.",
                        "A summary or an answer is coming: wait for it, or clear.",
                        "摘要或回答即将生成：请等待，或直接清除。",
                    ))
                    .clicked()
                        && self.save_seance(Format::Text);
                }
                let label = if unsaved {
                    tr("Effacer", "Clear", "清除")
                } else {
                    tr(
                        "Effacer et repartir de zéro",
                        "Clear and start over",
                        "清除并重新开始",
                    )
                };
                clear |= kit::button(ui, "", label, Button::Danger, true).clicked();
            });
            if let Some(Err(e)) = &self.keep.last {
                ui.add_space(6.0);
                kit::callout(ui, pal().warn, e);
                self.keep.told = true;
            }
            ui.add_space(6.0);
            if clear {
                ui.close();
            }
        });
        // Une traduction a pu démarrer pendant que la bulle était ouverte.
        if clear && !self.seance_busy() {
            self.new_seance();
        }
    }

    /// Cette séance a déjà un enregistrement (celui de la précédente ne
    /// compte pas).
    pub(super) fn saved_once(&self) -> bool {
        self.keep.kept != Contents::default()
    }

    /// Où est le dernier enregistrement, et s'il a toute la séance ; rien
    /// tant qu'il n'y en a pas eu.
    pub(super) fn saved_line(&mut self, ui: &mut Ui) {
        let path = match &self.keep.last {
            None => return,
            Some(Err(e)) => {
                // Une fois suffit : la bulle ou la question de quitter, devant
                // la page, le disent déjà.
                let told = std::mem::take(&mut self.keep.told);
                if !told && self.keep.quit == Quit::No {
                    ui.add_space(6.0);
                    kit::callout(ui, pal().warn, e);
                }
                return;
            }
            Some(Ok(path)) => path.clone(),
        };
        let shown = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let text = match saved_state(&self.keep.kept, self.seance_unsaved()) {
            Saved::Previous => tr(
                format!("Séance précédente enregistrée : {shown}"),
                format!("Previous session saved: {shown}"),
                format!("上一个会话已保存：{shown}"),
            ),
            Saved::Partly => tr(
                format!("Enregistré, mais pas tout : {shown}"),
                format!("Saved, but not all of it: {shown}"),
                format!("已保存（不完整）：{shown}"),
            ),
            Saved::All => tr(
                format!("Enregistré : {shown}"),
                format!("Saved: {shown}"),
                format!("已保存：{shown}"),
            ),
        };
        ui.add_space(6.0);
        let row = vec2(ui.available_width(), 26.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            let open = kit::button(ui, "", tr("Ouvrir", "Open", "打开"), Button::Small, true);
            if open.clicked() {
                self.keep.open_error = crate::open_outside(&path.to_string_lossy()).err();
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let text = RichText::new(text).font(regular(12.8)).color(pal().faint);
                ui.add(egui::Label::new(text).truncate())
                    .on_hover_text(path.display().to_string());
            });
        });
        if let Some(e) = &self.keep.open_error {
            kit::callout(ui, pal().warn, e);
        }
    }

    // ---- Remplacer la séance ----

    /// `then` remplace la séance : tout de suite si rien ne s'y perd, sinon
    /// après la question, dans la fenêtre principale.
    pub(super) fn replace_seance(&mut self, then: Then, ctx: &egui::Context) {
        if self.seance_unsaved() || self.left_out().is_some() {
            self.show_main(ctx);
            self.keep.then = Some(then);
        } else {
            self.go_on(then, ctx);
        }
    }

    /// Le texte d'un fichier ne se continue pas en direct (les heures se
    /// mêleraient) ; vrai : `then` a pris la suite.
    pub(super) fn leaves_file(&mut self, then: Then, ctx: &egui::Context) -> bool {
        let file = self.seance.holds_file();
        if file {
            self.replace_seance(then, ctx);
        }
        file
    }

    fn go_on(&mut self, then: Then, ctx: &egui::Context) {
        self.keep.then = None;
        if self.seance_busy() {
            return;
        }
        match then {
            // Elle ouvre elle-même sa séance, si elle peut partir.
            Then::Analyze => self.start_analysis(ctx),
            Then::Translate(side) => {
                self.new_seance();
                self.start(side, ctx);
            }
            Then::Converse => {
                self.new_seance();
                self.start_conversation(ctx);
            }
        }
    }

    /// La question de [`Self::replace_seance`].
    pub(super) fn replace_modal(&mut self, ctx: &egui::Context) {
        let Some(then) = self.keep.then else {
            return;
        };
        let analyze = then == Then::Analyze;
        let unsaved = self.seance_unsaved();
        // Une réponse ou un résumé encore attendu : il manquerait au fichier.
        let writable = !self.recap_awaited();
        let left_out = self.left_out();
        let error = self.save_error().map(str::to_owned);
        let ((save, go, cancel), closed) = kit::modal(
            ctx,
            "remplacer_seance",
            560.0,
            if analyze {
                tr(
                    "Garder la séance avant d'analyser ?",
                    "Keep the session before analyzing?",
                    "分析前要保存当前会话吗？",
                )
            } else {
                tr(
                    "Garder le texte du fichier avant d'écouter en direct ?",
                    "Keep the file's text before listening live?",
                    "实时收听前要保存文件文字吗？",
                )
            },
            |ui| {
                let what = if analyze {
                    tr(
                        "Le texte du fichier prend la place de la séance.",
                        "The text of the file takes the place of the session.",
                        "文件文字将取代当前会话。",
                    )
                } else {
                    tr(
                        "Le direct ouvre une nouvelle séance.",
                        "Live listening opens a new session.",
                        "实时收听将开始新的会话。",
                    )
                };
                kit::modal_text(ui, what, false);
                if unsaved {
                    kit::modal_text(
                        ui,
                        tr(
                            "Tout n'en est pas enregistré.",
                            "Not all of it is saved.",
                            "当前会话尚未全部保存。",
                        ),
                        false,
                    );
                }
                if let Some(text) = left_out {
                    kit::modal_text(ui, text, true);
                }
                if let Some(e) = &error {
                    kit::modal_warning(ui, e);
                }
            },
            |ui| {
                let save = unsaved
                    && kit::button(
                        ui,
                        "",
                        if analyze {
                            tr(
                                "Enregistrer puis analyser",
                                "Save, then analyze",
                                "保存后分析",
                            )
                        } else {
                            tr(
                                "Enregistrer puis démarrer",
                                "Save, then start",
                                "保存后开始",
                            )
                        },
                        Button::Confirm,
                        writable,
                    )
                    .clicked();
                let label = match (analyze, unsaved) {
                    (true, true) => tr(
                        "Analyser sans enregistrer",
                        "Analyze without saving",
                        "不保存直接分析",
                    ),
                    (true, false) => tr("Analyser", "Analyze", "分析"),
                    (false, true) => tr(
                        "Démarrer sans enregistrer",
                        "Start without saving",
                        "不保存直接开始",
                    ),
                    (false, false) => tr("Démarrer", "Start", "开始"),
                };
                let kind = if unsaved {
                    Button::Danger
                } else {
                    Button::Confirm
                };
                let go = kit::button(ui, "", label, kind, true).clicked();
                let cancel =
                    kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                        .clicked();
                (save, go, cancel)
            },
        );
        if (save && self.save_text()) || go {
            self.go_on(then, ctx);
        } else if cancel || closed {
            self.keep.then = None;
        }
    }

    // ---- Quitter ----

    /// « Quitter » : tout de suite si la séance est gardée ou vide, sinon la
    /// question se pose dans la fenêtre principale, réaffichée.
    pub(super) fn ask_to_quit(&mut self, ctx: &egui::Context) {
        if self.seance_unsaved() {
            self.show_main(ctx);
            if self.keep.quit == Quit::No {
                self.keep.quit = Quit::Asked;
            }
        } else {
            self.quit_now(ctx);
        }
    }

    /// Enregistrer et quitter : une fois que plus rien n'écrit dans la
    /// séance et que le résumé attendu est là.
    pub(super) fn finish_quit(&mut self, ctx: &egui::Context) {
        if self.keep.quit != Quit::Saving {
            return;
        }
        let busy = self.seance_busy() || self.recap_awaited();
        match quit_step(busy, self.seance_unsaved()) {
            Step::Wait => {}
            Step::Quit => {
                self.keep.quit = Quit::No;
                self.quit_now(ctx);
            }
            Step::Save => {
                // La fermeture prend une image de plus : ne pas enregistrer
                // deux fois.
                self.keep.quit = Quit::No;
                if self.save_seance(Format::Text) {
                    self.quit_now(ctx);
                } else {
                    // La raison est dans la fenêtre de la question, devant.
                    self.show_main(ctx);
                    self.keep.quit = Quit::Asked;
                }
            }
        }
    }

    /// La question de « Quitter », et l'attente de l'arrêt.
    pub(super) fn quit_modal(&mut self, ctx: &egui::Context) {
        if self.keep.quit == Quit::No {
            return;
        }
        let saving = self.keep.quit == Quit::Saving;
        let error = match &self.keep.last {
            Some(Err(e)) if !saving => Some(e.clone()),
            _ => None,
        };
        let busy = self.seance_busy();
        let awaited = self.recap_awaited();
        let left_out = self.left_out();
        // Effacée ou enregistrée depuis la Séance, la question posée. Pas
        // tant que quelque chose écrit : entre deux phrases, la réponse
        // changerait.
        let nothing = !busy && !saving && !self.seance_unsaved();
        let ((save, leave, cancel), closed) = kit::modal(
            ctx,
            "quitter_seance",
            560.0,
            tr(
                "Garder la séance avant de quitter ?",
                "Keep the session before quitting?",
                "退出前要保存会话吗？",
            ),
            |ui| {
                let state = if nothing {
                    tr(
                        "Il n'y a plus rien à enregistrer.",
                        "There is nothing left to save.",
                        "已没有需要保存的内容。",
                    )
                } else {
                    tr(
                        "Tout n'en est pas enregistré, et quitter l'efface.",
                        "Not all of it is saved, and quitting clears it.",
                        "会话尚未全部保存，退出会将其清除。",
                    )
                };
                kit::modal_text(ui, state, false);
                if let Some(text) = left_out {
                    kit::modal_text(ui, text, true);
                }
                if saving {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let text = if busy {
                            tr(
                                "Arrêt en cours, pour écrire les dernières phrases…",
                                "Stopping, to write the last sentences…",
                                "正在停止，以写入最后的句子…",
                            )
                        } else {
                            tr(
                                "Un résumé ou une réponse arrive, pour l'écrire aussi…",
                                "A summary or an answer is coming, to write it too…",
                                "摘要或回答即将生成，以一并写入…",
                            )
                        };
                        kit::modal_text(ui, text, true);
                    });
                } else if busy {
                    kit::modal_text(
                        ui,
                        tr(
                            "Ce qui tourne s'arrête d'abord, pour garder les dernières phrases.",
                            "What is running stops first, to keep the last sentences.",
                            "正在运行的内容会先停止，以保留最后的句子。",
                        ),
                        true,
                    );
                } else if awaited {
                    kit::modal_text(
                        ui,
                        tr(
                            "Un résumé ou une réponse arrive : « Enregistrer et quitter » l'attend.",
                            "A summary or an answer is coming: “Save and quit” waits for it.",
                            "摘要或回答即将生成：“保存并退出”会等待它。",
                        ),
                        true,
                    );
                }
                if let Some(e) = &error {
                    kit::callout(ui, pal().warn, e);
                }
            },
            |ui| {
                let save = kit::button(
                    ui,
                    "",
                    tr("Enregistrer et quitter", "Save and quit", "保存并退出"),
                    Button::Confirm,
                    !saving,
                )
                .clicked();
                let leave = kit::button(
                    ui,
                    "",
                    tr(
                        "Quitter sans enregistrer",
                        "Quit without saving",
                        "不保存直接退出",
                    ),
                    Button::Danger,
                    true,
                )
                .clicked();
                let cancel =
                    kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                        .clicked();
                (save, leave, cancel)
            },
        );
        if save {
            self.keep.quit = Quit::Saving;
            self.stop_writers();
        } else if leave {
            self.quit_now(ctx);
        } else if cancel || closed {
            self.keep.quit = Quit::No;
        }
    }

    /// Arrête tout ce qui écrit dans la séance.
    fn stop_writers(&mut self) {
        self.analysis.cancel();
        self.subtitles.request_stop();
        for side in [Side::Outgoing, Side::Incoming] {
            self.flow_mut(side).restart_pending = false;
            if self.flow_ui(side).running {
                self.stop(side);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::stt::SttEvent;
    use voxbridge_core::transcript::Voice;

    #[test]
    fn saving_never_overwrites_an_existing_file() {
        let dir = std::env::temp_dir().join(format!("voxbridge-st-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = save_new(&dir, "séance", "srt", "un").unwrap();
        let second = save_new(&dir, "séance", "srt", "deux").unwrap();
        assert_eq!(first.file_name().unwrap(), "séance.srt");
        assert_eq!(second.file_name().unwrap(), "séance-2.srt");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "un");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "deux");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_names_carry_the_session_start() {
        use chrono::TimeZone as _;
        let t = chrono::Local
            .with_ymd_and_hms(2026, 10, 19, 23, 5, 0)
            .unwrap();
        assert_eq!(file_stem(Some(t)), "séance-2026-10-19-23h05");
        assert_eq!(file_stem(None), "séance");
    }

    fn fin(id: u64, text: &str) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(id as f64),
            end: Some(id as f64 + 0.5),
            provisional: false,
        }
    }

    /// Une phrase de plus, un texte réécrit, une voix reconnue ou nommée :
    /// la séance n'est plus celle du fichier ; une phrase qui se dit non plus.
    #[test]
    fn what_a_file_lacks_is_noticed() {
        let mut t = Transcript::new();
        assert_eq!(sentences(&t), None);
        t.apply(Voice::Them, &fin(0, "  "), 1.0);
        assert_eq!(sentences(&t), None);
        let mut seen = HashSet::new();
        t.apply(Voice::Them, &fin(1, "Bonjour."), 2.0);
        seen.insert(sentences(&t).unwrap());
        t.apply(Voice::Them, &fin(1, "Bonsoir."), 3.0);
        seen.insert(sentences(&t).unwrap());
        t.apply(Voice::Me, &fin(2, "Oui."), 4.0);
        seen.insert(sentences(&t).unwrap());
        t.speaker_span(Voice::Them, 1.0, 1.5, 0);
        t.speaker_span(Voice::Them, 5.0, 6.0, 1);
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        // Voix reconnue après coup, sans texte changé.
        seen.insert(sentences(&t).unwrap());
        t.name_speaker(Voice::Them, 1, "Paul");
        seen.insert(sentences(&t).unwrap());
        assert_eq!(seen.len(), 5);

        assert!(!in_progress(&t));
        t.speech(Voice::Me, true, 4.5);
        assert!(in_progress(&t));
        t.speech(Voice::Me, false, 4.8);
        let partial = SttEvent::Partial {
            id: 3,
            text: "Et si".into(),
        };
        t.apply(Voice::Me, &partial, 5.0);
        assert!(in_progress(&t));
    }

    fn contents(sentences: u64, exchanges: &[u64], notes: &[u64]) -> Contents {
        Contents {
            sentences: Some(sentences),
            exchanges: exchanges.iter().copied().collect(),
            notes: notes.iter().copied().collect(),
        }
    }

    /// Ne compte comme gardé que ce qu'un fichier a reçu : des sous-titres
    /// n'ont pas le résumé, un compte rendu seulement les cases cochées.
    #[test]
    fn only_what_a_file_received_is_kept() {
        let session = contents(7, &[1], &[9]);
        let wanted = |recap, notes| session.written(Format::Text, recap, notes);
        let mut kept = Contents::default();
        kept.add(session.written(Format::Srt, true, true));
        assert_eq!(kept, contents(7, &[], &[]));
        assert!(wanted(false, false).within(&kept));
        assert!(!wanted(true, false).within(&kept));
        assert!(!wanted(false, true).within(&kept));
        kept.add(session.written(Format::Text, false, false));
        assert!(!wanted(true, false).within(&kept), "décoché : pas écrit");
        kept.add(session.written(Format::Text, true, true));
        assert!(wanted(true, true).within(&kept));
        // Une phrase de plus : de nouveau incomplet ; un résumé effacé, non.
        assert!(!contents(8, &[1], &[9]).within(&kept));
        assert!(contents(7, &[], &[]).within(&kept));
        assert!(Contents::default().within(&Contents::default()));
    }

    #[test]
    fn save_and_quit_waits_then_writes_only_what_is_missing() {
        assert_eq!(quit_step(true, true), Step::Wait);
        assert_eq!(quit_step(true, false), Step::Wait);
        assert_eq!(quit_step(false, true), Step::Save);
        // Tout écrit, ou séance effacée entre-temps : pas de fichier vide.
        assert_eq!(quit_step(false, false), Step::Quit);
    }

    #[test]
    fn the_named_file_is_said_complete_only_if_it_is() {
        let none = Contents::default();
        let some = contents(7, &[], &[]);
        assert_eq!(saved_state(&none, false), Saved::Previous);
        assert_eq!(saved_state(&some, true), Saved::Partly);
        assert_eq!(saved_state(&some, false), Saved::All);
    }

    #[test]
    fn a_cleared_session_keeps_only_a_complete_file_named() {
        let mut keep = Keep {
            last: Some(Ok(PathBuf::from("a.txt"))),
            kept: contents(7, &[], &[]),
            ..Keep::default()
        };
        keep.new_seance(true);
        assert!(keep.last.is_some() && keep.kept == Contents::default());
        keep.new_seance(false);
        assert!(keep.last.is_none());
        keep.last = Some(Err("disque plein".into()));
        keep.new_seance(true);
        assert!(keep.last.is_none());
    }
}
