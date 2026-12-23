//! Les mots de l'utilisateur ([`voxbridge_core::words`]), en bas des pages
//! Dictée et Lecture : une ligne par mot, ce qui est cherché puis ce qui le
//! remplace.

use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Id, Margin, RichText, Ui};
use voxbridge_core::words::Word;

use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{self, pal};

/// Largeur du champ du remplacement.
const TO_WIDTH: f32 = 220.0;
/// Largeur de la flèche entre les deux champs.
const ARROW_WIDTH: f32 = 16.0;
/// Intervalle entre les contrôles d'une ligne.
const GAP: f32 = 10.0;

/// Laquelle des deux listes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum List {
    Dictation,
    Reading,
}

impl List {
    /// Titre, explication, puis ce que montrent les deux champs vides.
    fn texts(self) -> [&'static str; 4] {
        match self {
            Self::Dictation => [
                tr!("words_list.my_words"),
                tr!("words_list.what_dictation_gets_wrong"),
                tr!("words_list.written_wrong"),
                tr!("words_list.the_right_word"),
            ],
            Self::Reading => [
                tr!("words_list.pronunciation"),
                tr!("words_list.the_voice_reads_each_word"),
                tr!("words_list.word_in_the_text"),
                tr!("words_list.how_to_say_it"),
            ],
        }
    }
}

/// La liste `list`, modifiable.
pub(super) fn section(ui: &mut Ui, list: List, words: &mut Vec<Word>) {
    let [title, sub, from, to] = list.texts();
    ui.add_space(26.0);
    kit::section(ui, title, sub);
    ui.add_space(12.0);
    // Identifiants fixes : une ligne ou un bandeau qui apparaît au-dessus ne
    // fait pas perdre la saisie.
    let id = |part: &str, i: usize| Id::new(("mots", list, part, i));
    let focus = id("focus", 0);
    let wanted = ui.data_mut(|d| d.remove_temp::<usize>(focus));
    let mut removed = None;
    kit::group(ui, |ui| {
        for (i, word) in words.iter_mut().enumerate() {
            if i > 0 {
                kit::divider(ui);
            }
            line(ui, |ui| {
                // Ce que laissent la flèche, l'autre champ et le bouton.
                let button = kit::button_width(ui, icons::X, "", Button::Small);
                let taken = ARROW_WIDTH + TO_WIDTH + button + 3.0 * GAP;
                let rest = (ui.available_width() - taken).max(140.0);
                let field = ui.add(
                    theme::field(&mut word.from)
                        .id(id("from", i))
                        .hint_text(from)
                        .desired_width(rest),
                );
                if wanted == Some(i) {
                    field.request_focus();
                }
                let arrow = egui::Label::new(RichText::new(icons::ARROW_RIGHT).color(pal().sub));
                ui.add_sized([ARROW_WIDTH, field.rect.height()], arrow);
                ui.add(
                    theme::field(&mut word.to)
                        .id(id("to", i))
                        .hint_text(to)
                        .desired_width(TO_WIDTH),
                );
                if kit::button(ui, icons::X, "", Button::Small, true)
                    .on_hover_text(tr!("common.remove"))
                    .clicked()
                {
                    removed = Some(i);
                }
            });
            // Un mot chinois ou japonais : sa police avant qu'il s'affiche.
            theme::note_text(ui.ctx(), &word.from);
            theme::note_text(ui.ctx(), &word.to);
        }
        if !words.is_empty() {
            kit::divider(ui);
        }
        line(ui, |ui| {
            let add = tr!("words_list.add_a_word");
            if kit::button(ui, icons::PLUS, add, Button::Small, true).clicked() {
                ui.data_mut(|d| d.insert_temp(focus, words.len()));
                words.push(Word::default());
            }
        });
    });
    if let Some(i) = removed {
        // Les lignes suivantes prennent la place d'au-dessus : leurs champs
        // oublient ce qu'on pouvait y annuler.
        ui.data_mut(|d| {
            for row in i..words.len() {
                for part in ["from", "to"] {
                    d.remove::<TextEditState>(id(part, row));
                }
            }
        });
        words.remove(i);
    }
}

/// Une ligne du groupe.
fn line(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                add(ui);
            });
        });
}
