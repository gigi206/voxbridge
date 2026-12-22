//! Langues de la traduction (Gemini Live Translate) et de la parole (dictée,
//! sous-titres) : les listes, et leur
//! sélecteur avec recherche. L'API ne publie pas cette liste (ni `models.get`
//! ni son schéma, vérifié le 2026-12-16) : elle est recopiée de
//! <https://aistudio.google.com/docs/live-api/live-translate>. Une langue
//! absente se choisit en tapant son code dans le champ de recherche.

//!
//! Les noms sont dans les catalogues de `voxbridge-i18n/lang/`, ici seulement
//! les codes.

use eframe::egui;
use voxbridge_core::config::{Lang, LocalAsr};

use super::text_models::{Rows, fold, step};
use crate::i18n::{self, Ui, language_order, spoken_name, tr, translated_name};
use crate::theme;

/// Langues de la traduction (codes BCP-47). Chinois et portugais sans
/// variante (`zh`, `pt`) n'y sont pas : le résultat dépend du modèle (essai
/// du 2026-12-16 : `zh` simplifié avec Gemini 3.5, traditionnel avec
/// Gemini 4).
const LANGUAGES: &[&str] = &[
    "af", "ak", "sq", "de", "am", "en", "ar", "hy", "az", "eu", "bn", "be", "my", "bg", "ca",
    "zh-Hans", "zh-Hant", "si", "ko", "hr", "da", "es", "et", "fil", "fi", "fr", "gl", "ka", "el",
    "gu", "ha", "he", "hi", "hu", "id", "is", "it", "ja", "jv", "kn", "kk", "km", "rw", "lo", "lv",
    "lt", "mk", "ms", "ml", "mr", "mn", "nl", "ne", "no", "ur", "uz", "pa", "fa", "pl", "pt-BR",
    "pt-PT", "ro", "ru", "sr", "sd", "sk", "sl", "su", "sv", "sw", "ta", "cs", "te", "th", "tr",
    "uk", "vi", "zu",
];
/// Langues parlées : codes de la transcription en direct de Gemini, d'après
/// <https://aistudio.google.com/docs/live-api/live-transcribe> (la même liste
/// que Gemini 3.5 Transcribe). `es-ES` n'est que dans ses exemples, mais marche
/// (essayé le 2026-12-17).
const SPEECH: &[&str] = &[
    "af-ZA",
    "de-DE",
    "am-ET",
    "en-US",
    "en-IN",
    "en-GB",
    "ar-EG",
    "hy-AM",
    "rup-BG",
    "as-IN",
    "az-AZ",
    "bn-BD",
    "bn-IN",
    "be-BY",
    "my-MM",
    "bs-BA",
    "bg-BG",
    "yue-Hant-HK",
    "kea-CV",
    "ca-ES",
    "ceb",
    "cmn-Hans-CN",
    "ko-KR",
    "hr-HR",
    "da-DK",
    "es-419",
    "es-ES",
    "es-US",
    "et-EE",
    "fil-PH",
    "fi-FI",
    "fr-FR",
    "gl-ES",
    "ka-GE",
    "el-GR",
    "gu-IN",
    "ha-NG",
    "he-IL",
    "hi-IN",
    "hu-HU",
    "id-ID",
    "is-IS",
    "it-IT",
    "ja-JP",
    "jv-ID",
    "kn-IN",
    "kk-KZ",
    "km-KH",
    "ky-KG",
    "lv-LV",
    "ln-CD",
    "lt-LT",
    "mk-MK",
    "ms-MY",
    "ml-IN",
    "mt-MT",
    "mr-IN",
    "mn-MN",
    "nl-NL",
    "ne-NP",
    "nb-NO",
    "or-IN",
    "uz-UZ",
    "pa-IN",
    "pa-Guru-IN",
    "fa-IR",
    "pl-PL",
    "pt-BR",
    "pt-PT",
    "ro-RO",
    "ru-RU",
    "sr-RS",
    "sd-Arab-IN",
    "sk-SK",
    "sl-SI",
    "sv-SE",
    "sw-KE",
    "tg-TJ",
    "cs-CZ",
    "te-IN",
    "th-TH",
    "tr-TR",
    "uk-UA",
    "vi-VN",
];

/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 240.0;

/// Les deux listes. Une langue peut se nommer autrement dans l'une et dans
/// l'autre (les catalogues le disent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum List {
    Translated,
    Spoken,
}

impl List {
    fn codes(self) -> &'static [&'static str] {
        match self {
            Self::Translated => LANGUAGES,
            Self::Spoken => SPEECH,
        }
    }

    /// Son nom dans les catalogues (`[order]`).
    fn key(self) -> &'static str {
        match self {
            Self::Translated => "translated",
            Self::Spoken => "spoken",
        }
    }

    fn entries(self) -> impl Iterator<Item = Entry> {
        self.codes()
            .iter()
            .map(move |&code| Entry { list: self, code })
    }

    fn entry(self, code: &str) -> Option<Entry> {
        self.entries().find(|e| e.code == code)
    }
}

/// Une langue d'une liste.
#[derive(Debug, Clone, Copy)]
struct Entry {
    list: List,
    code: &'static str,
}

impl Entry {
    /// Nom en `lang` ; le code si aucun catalogue ne le nomme.
    fn name_in(self, lang: Ui) -> &'static str {
        let name = match self.list {
            List::Translated => translated_name(lang, self.code),
            List::Spoken => spoken_name(lang, self.code),
        };
        name.unwrap_or(self.code)
    }

    /// Nom dans la langue de l'interface.
    fn name(self) -> &'static str {
        self.name_in(i18n::ui())
    }
}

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

/// Première liste qui connaît ce code, en commençant par `first` (« en »
/// gardé d'une ancienne version parmi les langues parlées, qui ont toutes
/// leur région).
fn find(first: List, value: &Lang) -> Option<Entry> {
    [first, List::Translated, List::Spoken]
        .into_iter()
        .find_map(|list| list.entry(value.as_str()))
}

/// « français » ; le code pour une langue absente de la liste.
pub(crate) fn lang_name(value: &Lang) -> String {
    find(List::Translated, value).map_or_else(|| value.to_string(), |e| e.name().to_owned())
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
/// code contient chaque mot de `query`.
fn matching(list: &[Entry], query: &str) -> Vec<Entry> {
    let query = fold(query);
    list.iter()
        .filter(|entry| {
            let mut haystack = fold(entry.code);
            for lang in Ui::ALL {
                haystack.push(' ');
                haystack.push_str(&fold(entry.name_in(lang)));
            }
            query.split_whitespace().all(|w| haystack.contains(w))
        })
        .copied()
        .collect()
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

/// Texte cherché et ligne en surbrillance, tant que la liste est ouverte.
#[derive(Clone, Default)]
struct Search {
    query: String,
    /// Aucune : à placer.
    cursor: Option<usize>,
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
    let open = egui::ComboBox::from_id_salt(id_salt)
        .width(width)
        // Plus haute que son contenu : seule la liste défile, pas le champ.
        .height(LIST_HEIGHT + 200.0)
        // Un clic dans le champ ne ferme pas la liste ; un choix la ferme.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            crate::kit::list_look(ui);
            let search = ui.data(|d| d.get_temp::<Search>(search_id));
            let opening = search.is_none();
            let mut search = search.unwrap_or_default();
            // Avant le champ : il garderait les flèches pour son curseur, et
            // perdrait le focus sur Entrée.
            let (down, up, enter) = ui.input_mut(|i| {
                (
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            });
            let field = ui.add(
                theme::field(&mut search.query)
                    .hint_text(if typed {
                        tr!("language_picker.search_for_a_language_or_type")
                    } else {
                        tr!("language_picker.search_for_a_language")
                    })
                    .desired_width(width),
            );
            if opening {
                field.request_focus();
            }
            if field.changed() {
                search.cursor = None;
            }
            let searching = !search.query.trim().is_empty();
            let none = none.filter(|_| !searching);
            let found = matching(list, &search.query);
            let typed = typed.then(|| typed_code(&search.query)).flatten();
            let mut all: Vec<Option<Lang>> = Vec::new();
            all.extend(none.map(|_| None));
            all.extend(found.iter().map(|r| Some(Lang::new(r.code))));
            all.extend(typed.iter().cloned().map(Some));
            let cursor = search.cursor.unwrap_or_else(|| {
                let current = all.iter().position(|l| l == value);
                current.filter(|_| !searching).unwrap_or(0)
            });
            let cursor = step(cursor, all.len(), down, up);
            search.cursor = Some(cursor);
            let mut rows = Rows::new(cursor, opening || field.changed() || down + up > 0);
            ui.data_mut(|d| d.insert_temp(search_id, search));
            if let Some(label) = none {
                rows.row(ui, label, None);
            }
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    for row in &found {
                        rows.row(ui, format!("{} ({})", row.name(), row.code), None);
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
            let picked = rows.clicked().or(enter.then_some(cursor));
            if let Some(choice) = picked.and_then(|i| all.get(i)) {
                value.clone_from(choice);
                ui.close();
            }
        });
    if open.inner.is_none() {
        ui.data_mut(|d| d.remove::<Search>(search_id));
    }
    open.response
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

    fn codes(query: &str) -> Vec<&'static str> {
        let all: Vec<Entry> = List::Translated.entries().collect();
        matching(&all, query).into_iter().map(|r| r.code).collect()
    }

    #[test]
    fn every_code_is_valid_unique_and_named_in_every_language() {
        for (list, count) in [(List::Translated, 78), (List::Spoken, 84)] {
            assert_eq!(list.codes().len(), count);
            let unique: std::collections::HashSet<_> = list.codes().iter().collect();
            assert_eq!(unique.len(), count);
            for entry in list.entries() {
                assert!(Lang::new(entry.code).is_well_formed(), "{}", entry.code);
                for lang in Ui::ALL {
                    assert_ne!(entry.name_in(lang), entry.code, "{lang:?}");
                }
            }
        }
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
        // Inconnue de Cohere ; code hors liste refusé : rien ne change.
        assert_eq!(pick("fr-FR", "ukrainien", &[LocalAsr::Cohere]), "fr-FR");
        assert_eq!(pick("fr-FR", "cy", &[]), "fr-FR");
        // « automatique » gardé par Gemini reste affiché avec Cohere.
        assert_eq!(pick("auto", "klingon", &[LocalAsr::Cohere]), "auto");
    }

    #[test]
    fn typing_then_enter_chooses_and_typing_alone_changes_nothing() {
        let start = Some(Lang::new("fr"));
        let pick = |text: &str, down: usize, enter: bool| {
            let mut value = start.clone();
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
        assert_eq!(pick("suédois", 0, true).as_deref(), Some("sv"));
        assert_eq!(pick("chinois", 1, true).as_deref(), Some("zh-Hant"));
        // Langue hors liste, par son code.
        assert_eq!(pick("cy", 0, true).as_deref(), Some("cy"));
        // Rien n'est appliqué avant le choix ; recherche sans résultat.
        assert_eq!(pick("suédois", 0, false).as_deref(), Some("fr"));
        assert_eq!(pick("klingon", 0, true).as_deref(), Some("fr"));
        // Entrée sans recherche : le choix actuel est gardé.
        assert_eq!(pick("", 0, true).as_deref(), Some("fr"));
    }
}
