//! Langues de la traduction (Gemini Live Translate) et de la parole (dictée,
//! sous-titres) : les listes, et leur
//! sélecteur avec recherche. L'API ne publie pas cette liste (ni `models.get`
//! ni son schéma, vérifié le 2026-12-16) : elle est recopiée de
//! <https://aistudio.google.com/docs/live-api/live-translate>. Une langue
//! absente se choisit en tapant son code dans le champ de recherche.

use eframe::egui;
use voxbridge_core::config::{Lang, LocalAsr};

use super::text_models::{Rows, fold, step};
use crate::theme;

/// Codes BCP-47 et noms, par ordre alphabétique des noms. Chinois et
/// portugais sans variante (`zh`, `pt`) n'y sont pas : le résultat dépend du
/// modèle (essai du 2026-12-16 : `zh` simplifié avec Gemini 3.5, traditionnel
/// avec Gemini 4).
const LANGUAGES: &[(&str, &str)] = &[
    ("af", "afrikaans"),
    ("ak", "akan"),
    ("sq", "albanais"),
    ("de", "allemand"),
    ("am", "amharique"),
    ("en", "anglais"),
    ("ar", "arabe"),
    ("hy", "arménien"),
    ("az", "azerbaïdjanais"),
    ("eu", "basque"),
    ("bn", "bengali"),
    ("be", "biélorusse"),
    ("my", "birman"),
    ("bg", "bulgare"),
    ("ca", "catalan"),
    ("zh-Hans", "chinois simplifié"),
    ("zh-Hant", "chinois traditionnel"),
    ("si", "cingalais"),
    ("ko", "coréen"),
    ("hr", "croate"),
    ("da", "danois"),
    ("es", "espagnol"),
    ("et", "estonien"),
    ("fil", "filipino"),
    ("fi", "finnois"),
    ("fr", "français"),
    ("gl", "galicien"),
    ("ka", "géorgien"),
    ("el", "grec"),
    ("gu", "gujarati"),
    ("ha", "haoussa"),
    ("he", "hébreu"),
    ("hi", "hindi"),
    ("hu", "hongrois"),
    ("id", "indonésien"),
    ("is", "islandais"),
    ("it", "italien"),
    ("ja", "japonais"),
    ("jv", "javanais"),
    ("kn", "kannada"),
    ("kk", "kazakh"),
    ("km", "khmer"),
    ("rw", "kinyarwanda"),
    ("lo", "lao"),
    ("lv", "letton"),
    ("lt", "lituanien"),
    ("mk", "macédonien"),
    ("ms", "malais"),
    ("ml", "malayalam"),
    ("mr", "marathi"),
    ("mn", "mongol"),
    ("nl", "néerlandais"),
    ("ne", "népalais"),
    ("no", "norvégien"),
    ("ur", "ourdou"),
    ("uz", "ouzbek"),
    ("pa", "pendjabi"),
    ("fa", "persan"),
    ("pl", "polonais"),
    ("pt-BR", "portugais du Brésil"),
    ("pt-PT", "portugais du Portugal"),
    ("ro", "roumain"),
    ("ru", "russe"),
    ("sr", "serbe"),
    ("sd", "sindhi"),
    ("sk", "slovaque"),
    ("sl", "slovène"),
    ("su", "soundanais"),
    ("sv", "suédois"),
    ("sw", "swahili"),
    ("ta", "tamoul"),
    ("cs", "tchèque"),
    ("te", "télougou"),
    ("th", "thaï"),
    ("tr", "turc"),
    ("uk", "ukrainien"),
    ("vi", "vietnamien"),
    ("zu", "zoulou"),
];
/// Langues parlées : codes de la transcription en direct de Gemini, d'après
/// <https://aistudio.google.com/docs/live-api/live-transcribe> (la même liste
/// que Gemini 3.5 Transcribe). `es-ES` n'est que dans ses exemples, mais marche
/// (essayé le 2026-12-17).
const SPEECH: &[(&str, &str)] = &[
    ("af-ZA", "afrikaans"),
    ("de-DE", "allemand"),
    ("am-ET", "amharique"),
    ("en-US", "anglais (États-Unis)"),
    ("en-IN", "anglais (Inde)"),
    ("en-GB", "anglais (Royaume-Uni)"),
    ("ar-EG", "arabe"),
    ("hy-AM", "arménien"),
    ("rup-BG", "aroumain"),
    ("as-IN", "assamais"),
    ("az-AZ", "azerbaïdjanais"),
    ("bn-BD", "bengali (Bangladesh)"),
    ("bn-IN", "bengali (Inde)"),
    ("be-BY", "biélorusse"),
    ("my-MM", "birman"),
    ("bs-BA", "bosniaque"),
    ("bg-BG", "bulgare"),
    ("yue-Hant-HK", "cantonais"),
    ("kea-CV", "cap-verdien"),
    ("ca-ES", "catalan"),
    ("ceb", "cebuano"),
    ("cmn-Hans-CN", "chinois mandarin"),
    ("ko-KR", "coréen"),
    ("hr-HR", "croate"),
    ("da-DK", "danois"),
    ("es-419", "espagnol (Amérique latine)"),
    ("es-ES", "espagnol (Espagne)"),
    ("es-US", "espagnol (États-Unis)"),
    ("et-EE", "estonien"),
    ("fil-PH", "filipino"),
    ("fi-FI", "finnois"),
    ("fr-FR", "français"),
    ("gl-ES", "galicien"),
    ("ka-GE", "géorgien"),
    ("el-GR", "grec"),
    ("gu-IN", "gujarati"),
    ("ha-NG", "haoussa"),
    ("he-IL", "hébreu"),
    ("hi-IN", "hindi"),
    ("hu-HU", "hongrois"),
    ("id-ID", "indonésien"),
    ("is-IS", "islandais"),
    ("it-IT", "italien"),
    ("ja-JP", "japonais"),
    ("jv-ID", "javanais"),
    ("kn-IN", "kannada"),
    ("kk-KZ", "kazakh"),
    ("km-KH", "khmer"),
    ("ky-KG", "kirghize"),
    ("lv-LV", "letton"),
    ("ln-CD", "lingala"),
    ("lt-LT", "lituanien"),
    ("mk-MK", "macédonien"),
    ("ms-MY", "malais"),
    ("ml-IN", "malayalam"),
    ("mt-MT", "maltais"),
    ("mr-IN", "marathi"),
    ("mn-MN", "mongol"),
    ("nl-NL", "néerlandais"),
    ("ne-NP", "népalais"),
    ("nb-NO", "norvégien"),
    ("or-IN", "odia"),
    ("uz-UZ", "ouzbek"),
    ("pa-IN", "pendjabi"),
    ("pa-Guru-IN", "pendjabi (gourmoukhi)"),
    ("fa-IR", "persan"),
    ("pl-PL", "polonais"),
    ("pt-BR", "portugais (Brésil)"),
    ("pt-PT", "portugais (Portugal)"),
    ("ro-RO", "roumain"),
    ("ru-RU", "russe"),
    ("sr-RS", "serbe"),
    ("sd-Arab-IN", "sindhi"),
    ("sk-SK", "slovaque"),
    ("sl-SI", "slovène"),
    ("sv-SE", "suédois"),
    ("sw-KE", "swahili"),
    ("tg-TJ", "tadjik"),
    ("cs-CZ", "tchèque"),
    ("te-IN", "télougou"),
    ("th-TH", "thaï"),
    ("tr-TR", "turc"),
    ("uk-UA", "ukrainien"),
    ("vi-VN", "vietnamien"),
];
/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 240.0;

/// « français » ; le code pour une langue absente de la liste.
pub(super) fn lang_name(value: &Lang) -> String {
    LANGUAGES
        .iter()
        .chain(SPEECH)
        .find(|(c, _)| *c == value.as_str())
        .map_or_else(|| value.to_string(), |(_, n)| (*n).to_owned())
}

/// « français (fr) » ; le code seul pour une langue absente de la liste.
pub(super) fn lang_label(value: &Lang) -> String {
    label_in(LANGUAGES, value)
}

fn label_in(list: &[(&str, &str)], value: &Lang) -> String {
    list.iter()
        .find(|(c, _)| *c == value.as_str())
        .map_or_else(|| value.to_string(), |(c, n)| format!("{n} ({c})"))
}

/// Code BCP-47 et nom.
type Entry = (&'static str, &'static str);

/// Langues dont le nom ou le code contient chaque mot de `query`.
fn matching(list: &[Entry], query: &str) -> Vec<Entry> {
    let query = fold(query);
    list.iter()
        .filter(|(code, name)| {
            let haystack = format!("{} {}", fold(name), fold(code));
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
    (!LANGUAGES.iter().any(|(c, _)| *c == code)).then(|| Lang::new(code))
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
                        "rechercher une langue, ou taper un code"
                    } else {
                        "rechercher une langue"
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
            all.extend(found.iter().map(|(c, _)| Some(Lang::new(*c))));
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
                    for (code, name) in &found {
                        rows.row(ui, format!("{name} ({code})"), None);
                    }
                    if let Some(code) = &typed {
                        rows.row(
                            ui,
                            format!("utiliser le code « {code} »"),
                            Some("Langue absente de la liste : le traducteur (Gemini ou Hy-MT3) peut la refuser."),
                        );
                    }
                    if all.is_empty() {
                        ui.label(theme::hint("aucune langue trouvée"));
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
    combo(ui, id, &mut choice, None, (LANGUAGES, true), label);
    if let Some(lang) = choice {
        *value = lang;
    }
}

/// Langue parmi celles dont le code primaire est dans `codes` (« pt » :
/// portugais du Brésil et du Portugal).
pub(super) fn lang_combo_among(ui: &mut egui::Ui, id: &str, value: &mut Lang, codes: &[&str]) {
    let list: Vec<Entry> = LANGUAGES
        .iter()
        .filter(|(code, _)| codes.contains(&Lang::new(*code).primary().as_str()))
        .copied()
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
    combo(ui, id, value, Some(none), (LANGUAGES, true), label)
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
    let label = if value.is_auto() {
        "automatique".to_owned()
    } else {
        label_in(SPEECH, value)
    };
    let none = detects.then_some("automatique");
    combo(ui, id, &mut choice, none, (&list, false), label);
    *value = choice.unwrap_or(automatic);
}

fn knows(engines: &[LocalAsr], lang: &Lang) -> bool {
    engines.iter().all(|e| e.language(lang).is_some())
}

fn speech_languages(engines: &[LocalAsr]) -> Vec<Entry> {
    SPEECH
        .iter()
        .filter(|(code, _)| knows(engines, &Lang::new(*code)))
        .copied()
        .collect()
}

/// Avertissement si le moteur ne transcrit pas la langue choisie, ou si son
/// relais local `relay` ne la connaît pas.
pub(super) fn speech_lang_note(
    ui: &mut egui::Ui,
    lang: &Lang,
    engines: &[LocalAsr],
    relays: &[LocalAsr],
) {
    let refused = |e: &LocalAsr| crate::dictation::local::language(*e, lang).err();
    let note = match engines.iter().find_map(refused) {
        Some(e) => Some(format!("{e}.")),
        // Un seul relais qui connaît la langue suffit.
        None => relays
            .iter()
            .map(refused)
            .collect::<Option<Vec<_>>>()
            .and_then(|mut refusals| refusals.pop())
            .map(|e| format!("Pas de relais si Gemini échoue : {e}.")),
    };
    if let Some(note) = note {
        ui.label(theme::hint(note).color(theme::col::warning()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(query: &str) -> Vec<&'static str> {
        matching(LANGUAGES, query)
            .into_iter()
            .map(|(c, _)| c)
            .collect()
    }

    #[test]
    fn the_list_is_sorted_and_every_code_is_valid_and_unique() {
        for (list, count) in [(LANGUAGES, 78), (SPEECH, 84)] {
            assert_eq!(list.len(), count);
            let names: Vec<_> = list.iter().map(|(_, n)| fold(n)).collect();
            assert!(names.is_sorted(), "{names:?}");
            let unique: std::collections::HashSet<_> = list.iter().map(|(c, _)| c).collect();
            assert_eq!(unique.len(), list.len());
            for (code, _) in list {
                assert!(Lang::new(*code).is_well_formed(), "{code}");
            }
        }
    }

    #[test]
    fn spoken_languages_depend_on_the_engine() {
        let codes = |engines: &[LocalAsr]| -> Vec<&str> {
            speech_languages(engines).iter().map(|(c, _)| *c).collect()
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
