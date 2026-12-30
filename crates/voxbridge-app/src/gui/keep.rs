//! Garder la séance : l'enregistrer (choix de ce qu'on y met), savoir ce
//! qui ne l'est pas encore, et le proposer avant de l'effacer ou de quitter.
//! Rien n'est écrit sur le disque sans que l'utilisateur le demande.
//!
//! Une seule règle : « non enregistré » est ce qu'un compte rendu écrirait,
//! les cases cochées et le texte choisi, moins ce que les fichiers écrits
//! ont reçu.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText, Ui, vec2};
use jiff::civil::DateTime;
use voxbridge_core::config::{Side, TranslatedView};
use voxbridge_core::minutes::{self, Minutes, Note};
use voxbridge_core::recap;
use voxbridge_core::transcript::{Track, Transcript};

use super::VoxApp;
use super::assistant::about_reply;
use super::assistant_page::card_kind;
use super::conversation_page::popup_under;
use super::subtitles::Phase;
use crate::clock;
use crate::files::{documents, save_new};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::logout;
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
    /// Le compte rendu en Markdown.
    Markdown,
    /// Les phrases seulement, en WebVTT.
    Vtt,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Format::Text => "txt",
            Format::Srt => "srt",
            Format::Markdown => "md",
            Format::Vtt => "vtt",
        }
    }

    /// Un compte rendu (résumés et assistant compris), pas des sous-titres.
    fn minutes(self) -> bool {
        matches!(self, Format::Text | Format::Markdown)
    }
}

/// Ce que contient une séance, ou un fichier qu'on en a fait, en
/// empreintes.
#[derive(Debug, Clone, Default, PartialEq)]
struct Contents {
    /// Textes des phrases, avec le nom de leur voix
    /// ([`Transcript::written_pieces`]) ; `None` : aucune phrase.
    sentences: Option<HashSet<u64>>,
    /// Résumés et réponses aux questions, finis.
    exchanges: HashSet<u64>,
    /// Propositions de l'assistant.
    notes: HashSet<u64>,
}

impl Contents {
    /// Rien ici qui ne soit déjà dans `kept`.
    fn within(&self, kept: &Contents) -> bool {
        self.sentences
            .as_ref()
            .is_none_or(|s| kept.sentences.as_ref().is_some_and(|k| s.is_subset(k)))
            && self.exchanges.is_subset(&kept.exchanges)
            && self.notes.is_subset(&kept.notes)
    }

    /// Ce qu'un fichier en reçoit : les sous-titres, les phrases seules ; un
    /// compte rendu, aussi ce qui est coché.
    fn written(&self, format: Format, recap: bool, assistant: bool) -> Contents {
        let take = |set: &HashSet<u64>, on: bool| {
            if format.minutes() && on {
                set.clone()
            } else {
                HashSet::new()
            }
        };
        Contents {
            sentences: self.sentences.clone(),
            exchanges: take(&self.exchanges, recap),
            notes: take(&self.notes, assistant),
        }
    }

    /// Un fichier a reçu `written`.
    fn add(&mut self, written: Contents) {
        if let Some(sentences) = written.sentences {
            self.sentences.get_or_insert_default().extend(sentences);
        }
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

impl Then {
    /// Une activité en marche l'empêche de prendre la suite : du texte
    /// s'écrit dans la séance (`written`) ; l'analyse attend aussi l'arrêt d'une
    /// traduction sans texte (`translating`).
    fn held(self, written: bool, translating: bool) -> bool {
        written || (self == Self::Analyze && translating)
    }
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

/// Rythme auquel on regarde s'il faut retenir la fin de session : lire toute
/// la séance à chaque image coûterait.
const LOGOUT_CHECK: Duration = Duration::from_secs(1);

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
    /// Fin de session retenue, et quand on a regardé s'il le fallait.
    logout: logout::Hold,
    logout_checked: Option<Instant>,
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
        (true, false) => Some(tr!("keep.the_summary_and_questions_are_not")),
        (false, true) => Some(tr!("keep.the_assistants_suggestions_are_not_ticked")),
        (true, true) => Some(tr!("keep.the_summary_questions_and_assistants_suggestions")),
    }
}

/// Nom du texte d'une séance qu'on garde : date et heure de son début.
pub(super) fn file_stem(started: Option<DateTime>) -> String {
    let stem = crate::record::session_word();
    started.map_or_else(
        || stem.to_owned(),
        |t| format!("{stem}-{}", clock::stamp(t)),
    )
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
        let name = |neutral: &str| recap::shown_name(t, neutral, false);
        let launched = self.assistant.launched();
        self.assistant.read_view(|view| {
            let answers = view
                .given
                .iter()
                .filter(|g| g.answer.state != AnswerState::Failed)
                .map(|g| {
                    let about = g.about.as_ref().map_or_else(
                        || tr!("common.what_to_say").to_owned(),
                        |r| about_reply(&name(&r.name), &r.text),
                    );
                    let unfinished = match g.answer.state {
                        AnswerState::Streaming if launched => Some(tr!("keep.in_progress")),
                        // Arrêté, il finit en arrière-plan : la suite ne viendra pas.
                        AnswerState::Incomplete | AnswerState::Streaming => {
                            Some(tr!("keep.incomplete"))
                        }
                        _ => None,
                    };
                    Note {
                        at: Some(g.at),
                        about: match unfinished {
                            Some(mark) => format!("{about} [{mark}]"),
                            None => about,
                        },
                        text: recap::with_names(t, &g.answer.text),
                    }
                });
            let cards = view.cards.iter().map(|c| Note {
                at: None,
                about: format!("{} · {}", card_kind(c.kind), name(&c.name)),
                text: recap::with_names(t, &c.text),
            });
            answers
                .chain(cards)
                .filter(|n| !n.text.trim().is_empty())
                .collect()
        })
    }

    /// Ce que contient la séance en ce moment.
    fn contents(&self) -> Contents {
        let t = self.seance.transcript();
        let t = lock_transcript(&t);
        let finished = |e: &super::recap::Exchange| {
            e.recap
                .read(|a| matches!(a.done, Some(Ok(_))).then(|| hash((&e.question, &a.text))))
        };
        let note = |n: Note| hash((n.at.map(f64::to_bits), n.about, n.text));
        Contents {
            sentences: t
                .written_pieces(self.cfg.subtitles.export_text)
                .map(|p| (*p).clone()),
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
        self.still_writing() || self.lacks(&self.contents())
    }

    /// [`Self::seance_unsaved`], et ce qu'effacer perdrait sans le compter :
    /// non coché, et dans aucun fichier. La séance n'est lue qu'une fois.
    pub(super) fn seance_state(&self) -> (bool, Option<&'static str>) {
        let contents = self.contents();
        let s = &self.cfg.subtitles;
        let left_out = left_out_text(
            !s.export_recap && !contents.exchanges.is_subset(&self.keep.kept.exchanges),
            !s.export_assistant && !contents.notes.is_subset(&self.keep.kept.notes),
        );
        (self.still_writing() || self.lacks(&contents), left_out)
    }

    /// Une phrase se dit, ou une réponse cochée arrive : un fichier fait
    /// maintenant n'aurait pas tout.
    fn still_writing(&self) -> bool {
        let t = self.seance.transcript();
        let speaking = in_progress(&lock_transcript(&t));
        speaking || self.recap_awaited()
    }

    /// Une partie de `contents` qu'on veut écrite ne l'est dans aucun fichier.
    fn lacks(&self, contents: &Contents) -> bool {
        let s = &self.cfg.subtitles;
        let wanted = contents.written(Format::Text, s.export_recap, s.export_assistant);
        !wanted.within(&self.keep.kept)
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
                Format::Vtt => t.to_vtt(s.export_text),
                Format::Text | Format::Markdown => {
                    let minutes = Minutes {
                        started: started.map(|at| {
                            let day = tr!("keep.date_time_format");
                            at.strftime(day).to_string()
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
                    };
                    if format == Format::Markdown {
                        minutes.to_markdown()
                    } else {
                        minutes.to_text()
                    }
                }
            }
        };
        let saved = documents()
            .ok_or_else(crate::i18n::no_home)
            .and_then(|dir| save_new(&dir, &file_stem(started), format.extension(), &content))
            .map_err(|e| tr!("keep.could_not_save"));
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
            tr!("common.save"),
            Button::Quiet,
            self.can_save(total),
        );
        popup_under(&resp, |ui| {
            kit::popup_title(
                ui,
                tr!("keep.save_the_session"),
                tr!("keep.in_documents_or_else_the_home"),
            );
            if translated {
                self.export_text_choice(ui);
            }
            self.export_contents(ui);
            let rows = [
                (
                    tr!("keep.minutes"),
                    [
                        (".txt", Format::Text, Button::Confirm),
                        (".md", Format::Markdown, Button::Quiet),
                    ],
                ),
                (
                    tr!("keep.subtitles"),
                    [
                        (".srt", Format::Srt, Button::Quiet),
                        (".vtt", Format::Vtt, Button::Quiet),
                    ],
                ),
            ];
            let mut wanted = None;
            for (title, formats) in rows {
                kit::list_label(ui, title);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    for (name, format, style) in formats {
                        let mut button = kit::button(ui, "", name, style, true);
                        if !format.minutes() {
                            button =
                                button.on_hover_text(tr!("keep.the_sentences_only_timed_for_a"));
                        }
                        if button.clicked() {
                            wanted = Some(format);
                        }
                    }
                });
            }
            if let Some(format) = wanted {
                self.save_seance(format);
                ui.close();
            }
            ui.add_space(6.0);
        });
    }

    /// Texte des phrases traduites dans le fichier : comme à l'écran.
    fn export_text_choice(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr!("common.translated_sentences"));
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            kit::segmented(
                ui,
                &mut self.cfg.subtitles.export_text,
                &[
                    (TranslatedView::Both, tr!("common.both")),
                    (TranslatedView::Translated, tr!("common.the_translation")),
                    (TranslatedView::Original, tr!("common.the_original")),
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
            0 => tr!("keep.nothing_yet").to_owned(),
            n => tr!("keep.in_this_session"),
        };
        kit::list_label(ui, tr!("keep.in_the_minutes_with_the_sentences"));
        let s = &mut self.cfg.subtitles;
        for (on, name, n) in [
            (
                &mut s.export_recap,
                tr!("common.summary_and_questions"),
                exchanges,
            ),
            (
                &mut s.export_assistant,
                tr!("keep.the_assistants_suggestions"),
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
            tr!("keep.new_session"),
            Button::Quiet,
            !self.seance_written(),
        )
        .on_disabled_hover_text(tr!("keep.stop_the_conversation_the_translations_and"));
        let mut clear = false;
        popup_under(&resp, |ui| {
            let (unsaved, left_out) = self.seance_state();
            let awaited = self.recap_awaited();
            kit::popup_title(
                ui,
                tr!("keep.new_session"),
                if unsaved {
                    tr!("keep.this_one_is_cleared_from_memory")
                } else {
                    tr!("keep.this_one_is_cleared_from_memory_2")
                },
            );
            if let Some(text) = left_out {
                kit::list_note(ui, text);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                if unsaved {
                    clear = kit::button(
                        ui,
                        "",
                        tr!("keep.save_and_clear"),
                        Button::Confirm,
                        !awaited,
                    )
                    .on_disabled_hover_text(tr!("keep.a_summary_or_an_answer_is"))
                    .clicked()
                        && self.save_seance(Format::Text);
                }
                let label = if unsaved {
                    tr!("common.clear")
                } else {
                    tr!("keep.clear_and_start_over")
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
        if clear && !self.seance_written() {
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
                // Une fois suffit : la bulle ou la question (quitter, remplacer
                // la séance), devant la page, le disent déjà.
                let told = std::mem::take(&mut self.keep.told);
                if !told && self.keep.quit == Quit::No && self.keep.then.is_none() {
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
            Saved::Previous => tr!("keep.previous_session_saved"),
            Saved::Partly => tr!("keep.saved_but_not_all_of_it"),
            Saved::All => tr!("keep.saved"),
        };
        ui.add_space(6.0);
        let row = vec2(ui.available_width(), 26.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            let open = kit::button(ui, "", tr!("keep.open"), Button::Small, true);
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
        let (unsaved, left_out) = self.seance_state();
        if unsaved || left_out.is_some() {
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
        if then.held(self.seance_written(), self.writers_busy()) {
            return;
        }
        match then {
            // Elle ouvre elle-même sa séance, si elle peut partir.
            Then::Analyze => self.start_analysis(ctx),
            Then::Translate(side) => {
                self.new_seance();
                self.start_or_restart(side, ctx);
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
        let (unsaved, left_out) = self.seance_state();
        // Une réponse ou un résumé encore attendu : il manquerait au fichier.
        let writable = !self.recap_awaited();
        let error = self.save_error().map(str::to_owned);
        let ((save, go, cancel), closed) = kit::modal(
            ctx,
            "remplacer_seance",
            560.0,
            if analyze {
                tr!("keep.keep_the_session_before_analyzing")
            } else {
                tr!("keep.keep_the_files_text_before_listening")
            },
            |ui| {
                let what = if analyze {
                    tr!("keep.the_text_of_the_file_takes")
                } else {
                    tr!("keep.live_listening_opens_a_new_session")
                };
                kit::modal_text(ui, what, false);
                if unsaved {
                    kit::modal_text(ui, tr!("keep.not_all_of_it_is_saved"), false);
                    if !writable {
                        kit::modal_text(ui, tr!("keep.a_summary_or_an_answer_is_4"), true);
                    }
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
                            tr!("keep.save_then_analyze")
                        } else {
                            tr!("keep.save_then_start")
                        },
                        Button::Confirm,
                        writable,
                    )
                    .clicked();
                let label = match (analyze, unsaved) {
                    (true, true) => tr!("keep.analyze_without_saving"),
                    (true, false) => tr!("common.analyze"),
                    (false, true) => tr!("keep.start_without_saving"),
                    (false, false) => tr!("common.start"),
                };
                let kind = if unsaved {
                    Button::Danger
                } else {
                    Button::Confirm
                };
                let go = kit::button(ui, "", label, kind, true).clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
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
        if self.quitting_loses() {
            self.show_main(ctx);
            if self.keep.quit == Quit::No {
                self.keep.quit = Quit::Asked;
            }
        } else {
            self.quit_now(ctx);
        }
    }

    /// Retient la fin de session tant que quitter ferait perdre quelque
    /// chose, ou la laisse aller.
    pub(super) fn guard_logout(&mut self, ctx: &egui::Context) {
        let left = self.keep.logout_checked.map_or(Duration::ZERO, |at| {
            LOGOUT_CHECK.saturating_sub(at.elapsed())
        });
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        self.keep.logout_checked = Some(Instant::now());
        let reason = self.work_lost().map(|(_, lost)| lost).or_else(|| {
            self.seance_unsaved()
                .then(|| tr!("keep.the_session_would_be_lost"))
        });
        self.keep.logout.set(reason);
    }

    /// Séance non gardée, ou workflow en cours (sa prise au micro comprise).
    pub(super) fn quitting_loses(&self) -> bool {
        self.seance_unsaved() || self.work_lost().is_some()
    }

    /// Ce qu'une fermeture arrêterait sans rien en garder : (titre de la
    /// question, ce qui est perdu). L'un empêche l'autre de démarrer.
    fn work_lost(&self) -> Option<(&'static str, &'static str)> {
        if self.workflows.running() {
            Some((
                tr!("keep.quit_during_a_workflow"),
                tr!("keep.a_workflow_is_lost"),
            ))
        } else if self.analysis.running() {
            Some((
                tr!("keep.quit_during_an_analysis"),
                tr!("keep.an_analysis_is_lost"),
            ))
        } else {
            None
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
        // Effacée ou enregistrée depuis la Séance, la question posée. Pas
        // tant que quelque chose écrit : entre deux phrases, la réponse
        // changerait.
        let (unsaved, left_out) = self.seance_state();
        let nothing = !self.writers_busy() && !saving && !unsaved;
        let work = self.work_lost();
        // Rien à enregistrer, mais un travail en cours à perdre.
        if nothing && let Some(work) = work {
            return self.quit_work_modal(ctx, work);
        }
        let ((save, leave, cancel), closed) = kit::modal(
            ctx,
            "quitter_seance",
            560.0,
            tr!("keep.keep_the_session_before_quitting"),
            |ui| {
                let state = if nothing {
                    tr!("keep.there_is_nothing_left_to_save")
                } else {
                    tr!("keep.not_all_of_it_is_saved_2")
                };
                kit::modal_text(ui, state, false);
                if let Some(text) = left_out {
                    kit::modal_text(ui, text, true);
                }
                if let Some((_, lost)) = work {
                    kit::modal_text(ui, lost, true);
                }
                if saving {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let text = if busy {
                            tr!("keep.stopping_to_write_the_last_sentences")
                        } else {
                            tr!("keep.a_summary_or_an_answer_is_2")
                        };
                        kit::modal_text(ui, text, true);
                    });
                } else if busy {
                    kit::modal_text(ui, tr!("keep.what_is_running_stops_first_to"), true);
                } else if awaited {
                    kit::modal_text(ui, tr!("keep.a_summary_or_an_answer_is_3"), true);
                }
                if let Some(e) = &error {
                    kit::callout(ui, pal().warn, e);
                }
            },
            |ui| {
                let save = kit::button(ui, "", tr!("keep.save_and_quit"), Button::Confirm, !saving)
                    .clicked();
                let leave = kit::button(
                    ui,
                    "",
                    tr!("keep.quit_without_saving"),
                    Button::Danger,
                    true,
                )
                .clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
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

    /// La question de « Quitter » quand seul un travail en cours serait perdu
    /// ([`Self::work_lost`]).
    fn quit_work_modal(&mut self, ctx: &egui::Context, (title, lost): (&str, &str)) {
        let ((leave, cancel), closed) = kit::modal(
            ctx,
            "quitter_travail",
            560.0,
            title,
            |ui| kit::modal_text(ui, lost, false),
            |ui| {
                let leave = kit::button(ui, "", tr!("tray.quit"), Button::Danger, true).clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
                (leave, cancel)
            },
        );
        if leave {
            self.quit_now(ctx);
        } else if cancel || closed {
            self.keep.quit = Quit::No;
        }
    }

    /// Arrête tout ce qui écrit dans la séance.
    fn stop_writers(&mut self) {
        self.analysis.cancel();
        self.stop_listening();
    }

    /// Arrête la Conversation et les traductions.
    pub(super) fn stop_listening(&mut self) {
        self.subtitles.request_stop();
        for side in [Side::Outgoing, Side::Incoming] {
            self.stop(side);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::tr_all;
    use jiff::civil::date;
    use voxbridge_core::stt::SttEvent;
    use voxbridge_core::transcript::Voice;

    /// Hibiki, qui n'écrit pas dans la séance, ne retient que l'analyse.
    #[test]
    fn a_translation_without_text_does_not_hold_the_seance() {
        let translate = Then::Translate(Side::Incoming);
        for then in [Then::Converse, translate] {
            assert!(!then.held(false, true), "{then:?}");
            assert!(then.held(true, true), "{then:?}");
        }
        assert!(Then::Analyze.held(false, true));
        assert!(!Then::Analyze.held(false, false));
    }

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
        let t = date(2026, 10, 19).at(23, 5, 0, 0);
        assert_eq!(file_stem(Some(t)), "séance-2026-10-19-23h05");
        assert_eq!(file_stem(None), "séance");
    }

    #[test]
    fn every_language_writes_its_date() {
        let t = date(2026, 10, 19).at(23, 5, 0, 0);
        // Ce que `jiff` ne comprend pas d'un format, il le recopie : un
        // catalogue mal écrit ne se verrait qu'en lisant le compte rendu.
        for format in tr_all!("keep.date_time_format") {
            let day = t.strftime(format).to_string();
            assert!(!day.contains('%'), "{format} : {day}");
            for part in ["2026", "10", "19", "23:05"] {
                assert!(day.contains(part), "{format} : {day}");
            }
        }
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
        let fingerprint = |t: &Transcript| {
            t.written_pieces(TranslatedView::Both).map(|p| {
                let mut p: Vec<u64> = p.iter().copied().collect();
                p.sort_unstable();
                p
            })
        };
        let mut t = Transcript::default();
        assert_eq!(fingerprint(&t), None);
        t.apply(Voice::Them, &fin(0, "  "), 1.0);
        assert_eq!(fingerprint(&t), None);
        let mut seen = HashSet::new();
        t.apply(Voice::Them, &fin(1, "Bonjour."), 2.0);
        seen.insert(fingerprint(&t).unwrap());
        t.apply(Voice::Them, &fin(1, "Bonsoir."), 3.0);
        seen.insert(fingerprint(&t).unwrap());
        t.apply(Voice::Me, &fin(2, "Oui."), 4.0);
        seen.insert(fingerprint(&t).unwrap());
        t.speaker_span(Voice::Them, 1.0, 1.5, 0);
        t.speaker_span(Voice::Them, 5.0, 6.0, 1);
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        // Voix reconnue après coup, sans texte changé.
        seen.insert(fingerprint(&t).unwrap());
        t.name_speaker(Voice::Them, 1, "Paul");
        seen.insert(fingerprint(&t).unwrap());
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
            sentences: Some(HashSet::from([sentences])),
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

    /// Enregistrée « La traduction » seule, les originaux d'une séance
    /// traduite manquent encore ; « Les deux » couvre chaque vue ; une phrase
    /// sans original est la même dans toutes.
    #[test]
    fn a_file_keeps_only_the_texts_it_wrote() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(1, "Hello."), 1.0);
        let original = SttEvent::Original {
            id: 1,
            text: "Bonjour.".into(),
        };
        t.apply(Voice::Them, &original, 1.5);
        t.apply(Voice::Me, &fin(2, "Oui."), 2.0);
        let view = |v| Contents {
            sentences: t.written_pieces(v).map(|p| (*p).clone()),
            ..Contents::default()
        };
        let mut kept = Contents::default();
        kept.add(view(TranslatedView::Translated));
        assert!(!view(TranslatedView::Original).within(&kept));
        assert!(!view(TranslatedView::Both).within(&kept));
        kept = Contents::default();
        kept.add(view(TranslatedView::Both));
        assert!(view(TranslatedView::Translated).within(&kept));
        assert!(view(TranslatedView::Original).within(&kept));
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
