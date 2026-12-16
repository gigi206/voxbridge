//! Langues de la traduction (Gemini Live Translate) : la liste, et son
//! sélecteur avec recherche. L'API ne publie pas cette liste (ni `models.get`
//! ni son schéma, vérifié le 2026-12-16) : elle est recopiée de
//! <https://aistudio.google.com/docs/live-api/live-translate>. Une langue
//! absente se choisit en tapant son code dans le champ de recherche.

use eframe::egui;
use voxbridge_core::config::Lang;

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
/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 240.0;

/// « français (fr) » ; le code seul pour une langue absente de la liste.
pub(super) fn lang_label(value: &Lang) -> String {
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == value.as_str())
        .map_or_else(|| value.to_string(), |(c, n)| format!("{n} ({c})"))
}

/// Langues dont le nom ou le code contient chaque mot de `query`.
fn matching(query: &str) -> Vec<(&'static str, &'static str)> {
    let query = fold(query);
    LANGUAGES
        .iter()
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
/// qui vaut `None`, cachée pendant une recherche.
fn combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut Option<Lang>,
    none: Option<&str>,
) -> egui::Response {
    let selected = value
        .as_ref()
        .map_or_else(|| none.unwrap_or_default().to_owned(), lang_label);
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
                    .hint_text("rechercher une langue, ou taper un code")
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
            let found = matching(&search.query);
            let typed = typed_code(&search.query);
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
                            Some("Langue absente de la liste : Gemini peut la refuser."),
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
    combo(ui, id, &mut choice, None);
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
    combo(ui, id, value, Some(none))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(query: &str) -> Vec<&'static str> {
        matching(query).into_iter().map(|(c, _)| c).collect()
    }

    #[test]
    fn the_list_is_sorted_and_every_code_is_valid_and_unique() {
        assert_eq!(LANGUAGES.len(), 78);
        let names: Vec<_> = LANGUAGES.iter().map(|(_, n)| fold(n)).collect();
        assert!(names.is_sorted(), "{names:?}");
        let unique: std::collections::HashSet<_> = LANGUAGES.iter().map(|(c, _)| c).collect();
        assert_eq!(unique.len(), LANGUAGES.len());
        for (code, _) in LANGUAGES {
            assert!(Lang::new(*code).is_well_formed(), "{code}");
        }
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

    /// Sélecteur dans une fenêtre sans écran : `events` par image.
    fn drive(value: &mut Option<Lang>, frames: Vec<Vec<egui::Event>>) {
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
            let mut output = ctx.run_ui(input, |ui| {
                optional_lang_combo(ui, "essai", value, "aucune");
            });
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
