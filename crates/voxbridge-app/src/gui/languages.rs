//! Sélecteur de langue avec recherche, pour la traduction (Gemini Live
//! Translate) et la parole (dictée, sous-titres) ; les codes et les noms sont
//! dans [`crate::language_names`]. Une langue absente de la liste se choisit
//! en tapant son code dans le champ de recherche.

use eframe::egui;
use voxbridge_core::catalog::EngineId;
use voxbridge_core::config::{Lang, LocalAsr};

use super::search::{self, Search};
use super::text_models::{Rows, fold};
use crate::fonts::Script;
use crate::i18n::{self, Ui, language_order, tr};
use crate::kit;
use crate::language_names::{Entry, LANGUAGES, List, find};
use crate::theme::{self, pal};

/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 240.0;

/// Les langues de `list` dans l'ordre alphabétique de l'interface.
fn ordered(list: List) -> Vec<Entry> {
    ordered_in(i18n::ui(), list)
}

/// L'ordre imposé par le catalogue (pinyin, kana), sinon celui des noms sans
/// accents.
fn ordered_in(lang: Ui, list: List) -> Vec<Entry> {
    let mut rows: Vec<Entry> = list.entries().collect();
    match language_order(lang, list.key()) {
        Some(order) => rows.sort_by_key(|r| {
            let at = order.iter().position(|c| *c == r.code);
            at.unwrap_or(usize::MAX)
        }),
        None => rows.sort_by_cached_key(|r| fold(r.name_in(lang))),
    }
    rows
}

/// « français (fr) » ; le code seul pour une langue absente de la liste.
pub(super) fn lang_label(value: &Lang) -> String {
    label_in(List::Translated, value)
}

fn label_in(list: List, value: &Lang) -> String {
    find(list, value).map_or_else(
        || value.to_string(),
        |e| format!("{} ({})", e.name(), e.code),
    )
}

/// Langues dont un nom (dans n'importe quelle langue de l'interface) ou le
/// code contient chaque mot de `query` ; d'abord celles dont c'est le code
/// (« fr » : le français, pas l'afrikaans).
fn matching(list: &[Entry], query: &str) -> Vec<Entry> {
    let words = search::words(query);
    let code = query.trim();
    let mut found: Vec<Entry> = list
        .iter()
        .filter(|entry| {
            let names = Ui::ALL.map(|lang| entry.name_in(lang)).join(" ");
            search::found(&words, &format!("{} {names}", entry.code))
        })
        .copied()
        .collect();
    found.sort_by_key(|entry| {
        let primary = entry.code.split('-').next().unwrap_or_default();
        (
            !entry.code.eq_ignore_ascii_case(code),
            !primary.eq_ignore_ascii_case(code),
        )
    });
    found
}

/// Code tapé dans la recherche et absent de la liste, avec la casse d'usage
/// (`ZH-hant-tw` → `zh-Hant-TW`).
fn typed_code(query: &str) -> Option<Lang> {
    let query = query.trim();
    if !Lang::new(query).is_well_formed() {
        return None;
    }
    let parts: Vec<String> = query
        .split('-')
        .enumerate()
        .map(|(i, p)| match p.len() {
            2 if i > 0 => p.to_ascii_uppercase(),
            4 if i > 0 => p[..1].to_ascii_uppercase() + &p[1..].to_ascii_lowercase(),
            _ => p.to_ascii_lowercase(),
        })
        .collect();
    let code = parts.join("-");
    (!LANGUAGES.contains(&code.as_str())).then(|| Lang::new(code))
}

/// Au survol de `language` : ce que son texte a de particulier à l'écran.
fn note_on_hover(response: egui::Response, language: &Lang) -> egui::Response {
    // La police ne se cherche qu'au survol : une recherche par écriture.
    let script = Script::of_language(language).filter(|_| response.hovered());
    let Some(script) = script else {
        return response;
    };
    if script.missing() {
        response.on_hover_text(tr!("language_picker.no_font_writes_it"))
    } else if script.right_to_left() {
        response.on_hover_text(tr!("language_picker.words_shown_in_reverse_order"))
    } else {
        response
    }
}

/// Libellé de la liste fermée, large de `width` : sans le code quand il n'y
/// tient pas.
fn closed_label<'a>(ui: &egui::Ui, label: &'a str, width: f32) -> &'a str {
    let spacing = ui.spacing();
    let room = width - 2.0 * spacing.button_padding.x - spacing.icon_spacing - spacing.icon_width;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, egui::Color32::PLACEHOLDER);
    match label.rsplit_once(" (") {
        Some((name, _)) if text.size().x > room => name,
        _ => label,
    }
}

/// Liste des langues avec un champ de recherche ; ↑ et ↓ passent d'une langue
/// à l'autre, Entrée ou un clic choisit. `none` : libellé d'une entrée en tête
/// qui vaut `None`, cachée pendant une recherche. `typed` : un code hors de
/// `list` peut être tapé. `selected` : libellé de la liste fermée.
fn combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut Option<Lang>,
    none: Option<&str>,
    (list, typed): (&[Entry], bool),
    selected: String,
) -> egui::Response {
    let search_id = ui.make_persistent_id((id_salt, "recherche"));
    let width = theme::field_width(ui);
    let closed = closed_label(ui, &selected, width);
    let shortened = closed.len() < selected.len();
    let response = egui::ComboBox::from_id_salt(id_salt)
        .width(width)
        // Jamais plus large que sa place dans la rangée.
        .truncate()
        // Plus haute que son contenu : seule la liste défile, pas le champ.
        .height(LIST_HEIGHT + 200.0)
        // Un clic dans le champ ne ferme pas la liste ; un choix la ferme.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(closed)
        .show_ui(ui, |ui| {
            crate::kit::list_look(ui);
            let search = Search::show(ui, search_id, true, |ui, query, field| {
                ui.add(
                    theme::field(query)
                        .id(field)
                        .hint_text(if typed {
                            tr!("language_picker.search_for_a_language_or_type")
                        } else {
                            tr!("language_picker.search_for_a_language")
                        })
                        .desired_width(width),
                )
            });
            let searching = search.searching();
            let none = none.filter(|_| !searching);
            let found = matching(list, search.query());
            let typed = typed.then(|| typed_code(search.query())).flatten();
            let mut all: Vec<Option<Lang>> = Vec::new();
            all.extend(none.map(|_| None));
            all.extend(found.iter().map(|r| Some(Lang::new(r.code))));
            all.extend(typed.iter().cloned().map(Some));
            // Choix absent de la liste (code tapé) : rien n'est allumé, Entrée
            // le garde.
            let current = all.iter().position(|l| l == value);
            let (cursor, moved) = search.cursor(ui, all.len(), current);
            let mut rows = Rows::new(cursor, search.fresh() || moved);
            if let Some(label) = none {
                rows.row(ui, label, None);
            }
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    for row in &found {
                        let r = rows.row(ui, format!("{} ({})", row.name(), row.code), None);
                        note_on_hover(r, &Lang::new(row.code));
                    }
                    if let Some(code) = &typed {
                        rows.row(
                            ui,
                            tr!("language_picker.use_the_code"),
                            Some(tr!("language_picker.not_in_the_list_the_translator")),
                        );
                    }
                    if all.is_empty() {
                        ui.label(theme::hint(tr!("language_picker.no_language_found")));
                    }
                });
            let picked = rows.clicked().or(cursor.filter(|_| search.enter()));
            if let Some(choice) = picked.and_then(|i| all.get(i)) {
                value.clone_from(choice);
                ui.close();
            }
        })
        .response;
    let response = if shortened {
        response.on_hover_text(selected)
    } else {
        response
    };
    match value {
        Some(language) => note_on_hover(response, language),
        None => response,
    }
}

/// Largeur d'une liste de langue dans une rangée, et sa hauteur.
pub(super) const LANG_W: f32 = 190.0;
const LANG_H: f32 = 30.0;

/// Rangée « libellé, liste… » d'une page : haute comme une liste dès le
/// premier libellé, qui se placerait sinon plus haut que les suivants.
pub(super) fn lang_row<R>(
    ui: &mut egui::Ui,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    ui.horizontal(|ui| {
        ui.set_min_height(LANG_H);
        ui.spacing_mut().item_spacing.x = 8.0;
        add(ui)
    })
}

/// La place d'une liste de langue dans une rangée.
pub(super) fn lang_field(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui(egui::vec2(LANG_W, LANG_H), add);
}

/// Langue imposée.
pub(super) fn lang_combo(ui: &mut egui::Ui, id: &str, value: &mut Lang) {
    let mut choice = Some(value.clone());
    let label = lang_label(value);
    let list = ordered(List::Translated);
    combo(ui, id, &mut choice, None, (&list, true), label);
    if let Some(lang) = choice {
        *value = lang;
    }
}

/// Langue parmi celles dont le code primaire est dans `codes` (« pt » :
/// portugais du Brésil et du Portugal).
pub(super) fn lang_combo_among(ui: &mut egui::Ui, id: &str, value: &mut Lang, codes: &[&str]) {
    let list: Vec<Entry> = ordered(List::Translated)
        .into_iter()
        .filter(|r| codes.contains(&Lang::new(r.code).primary().as_str()))
        .collect();
    let mut choice = Some(value.clone());
    let label = lang_label(value);
    combo(ui, id, &mut choice, None, (&list, false), label);
    if let Some(lang) = choice {
        *value = lang;
    }
}

/// Langue, ou l'entrée `none` (`None`).
pub(super) fn optional_lang_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Option<Lang>,
    none: &str,
) -> egui::Response {
    let label = value.as_ref().map_or_else(|| none.to_owned(), lang_label);
    let list = ordered(List::Translated);
    combo(ui, id, value, Some(none), (&list, true), label)
}

/// Sous une traduction : `engine` n'annonce pas la langue d'origine. Elle se
/// fait quand même, à relire.
pub(super) fn unannounced_note(ui: &mut egui::Ui, engine: &EngineId, spoken: &Lang) {
    if engine.hears(spoken) {
        return;
    }
    let language = label_in(List::Spoken, spoken);
    ui.add_space(6.0);
    kit::callout(
        ui,
        pal().warn,
        &tr!("common.the_translation_model_does_not_announce"),
    );
}

/// Langue parlée : celles que tous les moteurs locaux `engines` connaissent
/// (toutes pour Gemini, sans moteur local), et « automatique » s'ils la
/// détectent.
pub(super) fn speech_lang_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Lang,
    engines: &[LocalAsr],
) {
    let list = speech_languages(engines);
    let automatic = Lang::new(Lang::AUTO);
    let detects = knows(engines, &automatic);
    let mut choice = (!value.is_auto()).then(|| value.clone());
    let automatic_label = tr!("language_picker.automatic");
    let label = if value.is_auto() {
        automatic_label.to_owned()
    } else {
        label_in(List::Spoken, value)
    };
    let none = detects.then_some(automatic_label);
    combo(ui, id, &mut choice, none, (&list, false), label);
    *value = choice.unwrap_or(automatic);
}

fn knows(engines: &[LocalAsr], lang: &Lang) -> bool {
    engines.iter().all(|e| e.language(lang).is_some())
}

fn speech_languages(engines: &[LocalAsr]) -> Vec<Entry> {
    ordered(List::Spoken)
        .into_iter()
        .filter(|r| knows(engines, &Lang::new(r.code)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_names::SPEECH;

    fn codes(query: &str) -> Vec<&'static str> {
        let all: Vec<Entry> = List::Translated.entries().collect();
        matching(&all, query).into_iter().map(|r| r.code).collect()
    }

    #[test]
    fn each_interface_language_has_its_own_order() {
        for list in [List::Translated, List::Spoken] {
            for lang in Ui::ALL {
                let rows = ordered_in(lang, list);
                if let Some(order) = language_order(lang, list.key()) {
                    // L'ordre imposé place chaque langue, une fois.
                    let mut placed = order.to_vec();
                    placed.sort_unstable();
                    let mut codes = list.codes().to_vec();
                    codes.sort_unstable();
                    assert_eq!(placed, codes, "{lang:?}");
                } else {
                    let names: Vec<_> = rows.iter().map(|r| fold(r.name_in(lang))).collect();
                    assert!(names.is_sorted(), "{names:?}");
                }
            }
        }
        let first = |lang| ordered_in(lang, List::Translated)[0].code;
        // Albanais : « Albanian », « 阿尔巴尼亚语 » (ā), « アイスランド語 ».
        assert_eq!(
            (first(Ui::En), first(Ui::Zh), first(Ui::Ja)),
            ("af", "sq", "is")
        );
    }

    #[test]
    fn spoken_languages_depend_on_the_engine() {
        let codes = |engines: &[LocalAsr]| -> Vec<&str> {
            speech_languages(engines).iter().map(|r| r.code).collect()
        };
        assert_eq!(codes(&[]).len(), SPEECH.len());
        let cohere = codes(&[LocalAsr::Cohere]);
        assert!(cohere.contains(&"cmn-Hans-CN") && cohere.contains(&"el-GR"));
        assert!(!cohere.contains(&"uk-UA") && !cohere.contains(&"yue-Hant-HK"));
        assert!(codes(&[LocalAsr::Nemotron]).contains(&"uk-UA"));
    }

    #[test]
    fn the_search_reads_names_and_codes() {
        assert_eq!(codes("").len(), LANGUAGES.len());
        // Accents et majuscules ignorés.
        assert_eq!(codes("SUEDOIS"), ["sv"]);
        assert_eq!(codes("chinois"), ["zh-Hans", "zh-Hant"]);
        assert_eq!(codes("portugais bresil"), ["pt-BR"]);
        assert_eq!(codes("pt-pt"), ["pt-PT"]);
        assert!(codes("klingon").is_empty());
        // Les noms de toutes les langues, quelle que soit celle de l'interface.
        assert_eq!(codes("swedish"), ["sv"]);
        assert_eq!(codes("瑞典"), ["sv"]);
        assert_eq!(codes("brazilian"), ["pt-BR"]);
    }

    #[test]
    fn an_unlisted_code_can_be_typed() {
        assert_eq!(typed_code(" CY "), Some(Lang::new("cy")));
        assert_eq!(typed_code("ZH-hant-tw"), Some(Lang::new("zh-Hant-TW")));
        // Déjà dans la liste, ou pas un code.
        assert_eq!(typed_code("zh-hans"), None);
        assert_eq!(typed_code("gallois"), None);
        assert_eq!(typed_code(""), None);
    }

    #[test]
    fn labels() {
        assert_eq!(lang_label(&Lang::new("sv")), "suédois (sv)");
        assert_eq!(lang_label(&Lang::new("cy")), "cy");
    }

    /// La liste fermée garde sa largeur : le code s'en va d'abord, puis la
    /// fin du nom.
    #[test]
    fn a_long_language_never_widens_its_row() {
        for code in ["fr", "en-US", "cmn-Hans-CN", "zh-Hant"] {
            for list in [List::Translated, List::Spoken] {
                let label = label_in(list, &Lang::new(code));
                let mut width = 0.0;
                drive_ui(vec![vec![], vec![]], |ui| {
                    lang_field(ui, |ui| {
                        let mut value = None;
                        let rows = (&[][..], false);
                        let shown = combo(ui, "large", &mut value, None, rows, label.clone());
                        width = shown.rect.width();
                    });
                });
                assert!((width - LANG_W).abs() < 1.0, "{label} : {width}");
            }
        }
        drive_ui(vec![vec![]], |ui| {
            let long = "anglais (États-Unis) (en-US)";
            assert_eq!(closed_label(ui, long, 400.0), long);
            assert_eq!(closed_label(ui, long, 100.0), "anglais (États-Unis)");
            assert_eq!(closed_label(ui, "automatique", 20.0), "automatique");
        });
    }

    fn drive(value: &mut Option<Lang>, frames: Vec<Vec<egui::Event>>) {
        drive_ui(frames, |ui| {
            optional_lang_combo(ui, "essai", value, "aucune");
        });
    }

    /// Sélecteur dans une fenêtre sans écran : `events` par image.
    fn drive_ui(frames: Vec<Vec<egui::Event>>, mut show: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        for events in frames {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, &mut show);
            output.textures_delta.clear();
        }
    }

    fn click() -> Vec<Vec<egui::Event>> {
        let pos = egui::pos2(60.0, 12.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![
            vec![],
            vec![egui::Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
            vec![],
        ]
    }

    fn key(key: egui::Key) -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn a_spoken_language_is_searched_among_those_of_the_engine() {
        let pick = |start: &str, text: &str, engines: &[LocalAsr]| {
            let mut value = Lang::new(start);
            let mut frames = click();
            if !text.is_empty() {
                frames.push(vec![egui::Event::Text(text.to_owned())]);
            }
            frames.push(key(egui::Key::Enter));
            frames.push(vec![]);
            drive_ui(frames, |ui| {
                speech_lang_combo(ui, "parole", &mut value, engines);
            });
            value.to_string()
        };
        assert_eq!(pick("fr-FR", "ukrainien", &[]), "uk-UA");
        assert_eq!(pick("auto", "", &[]), "auto");
        assert_eq!(pick("auto", "francais", &[]), "fr-FR");
        assert_eq!(pick("auto", "fr", &[]), "fr-FR");
        assert_eq!(pick("auto", "IT", &[]), "it-IT");
        // Inconnue de Cohere ; code hors liste refusé : rien ne change.
        assert_eq!(pick("fr-FR", "ukrainien", &[LocalAsr::Cohere]), "fr-FR");
        assert_eq!(pick("fr-FR", "cy", &[]), "fr-FR");
        // « automatique » gardé par Gemini reste affiché avec Cohere.
        assert_eq!(pick("auto", "klingon", &[LocalAsr::Cohere]), "auto");
        assert_eq!(pick("auto", "", &[LocalAsr::Cohere]), "auto");
    }

    #[test]
    fn typing_then_enter_chooses_and_typing_alone_changes_nothing() {
        let pick_from = |start: &str, text: &str, down: usize, enter: bool| {
            let mut value = Some(Lang::new(start));
            let mut frames = click();
            if !text.is_empty() {
                frames.push(vec![egui::Event::Text(text.to_owned())]);
            }
            frames.extend((0..down).map(|_| key(egui::Key::ArrowDown)));
            if enter {
                frames.push(key(egui::Key::Enter));
            }
            frames.push(vec![]);
            drive(&mut value, frames);
            value.map(|l| l.to_string())
        };
        let pick = |text: &str, down, enter| pick_from("fr", text, down, enter);
        assert_eq!(pick("suédois", 0, true).as_deref(), Some("sv"));
        assert_eq!(pick("chinois", 1, true).as_deref(), Some("zh-Hant"));
        // Un code passe devant les noms qui en contiennent les lettres
        // (« albanese », « tradizionale »).
        for code in ["es", "it", "ar", "ru", "en", "zh-Hant"] {
            assert_eq!(pick(code, 0, true).as_deref(), Some(code));
        }
        // Langue hors liste, par son code.
        assert_eq!(pick("cy", 0, true).as_deref(), Some("cy"));
        // Rien n'est appliqué avant le choix ; recherche sans résultat.
        assert_eq!(pick("suédois", 0, false).as_deref(), Some("fr"));
        assert_eq!(pick("klingon", 0, true).as_deref(), Some("fr"));
        // Entrée sans recherche : le choix actuel est gardé.
        assert_eq!(pick("", 0, true).as_deref(), Some("fr"));
        // Même un choix absent de la liste ; ↓ y entre par la première ligne
        // (« reconnu tout seul »).
        assert_eq!(pick_from("cy", "", 0, true).as_deref(), Some("cy"));
        assert_eq!(pick_from("cy", "", 1, true), None);
    }
}
