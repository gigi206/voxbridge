//! Champ de recherche d'une liste de choix : vidé à chaque ouverture ; tant
//! qu'il a le focus, ↑ et ↓ promènent la surbrillance et Entrée choisit.

use eframe::egui::{self, Key, Modifiers, Ui};

use super::text_models::{fold, step};

/// Ce que le champ garde d'une image à l'autre.
#[derive(Clone, Default)]
struct State {
    query: String,
    /// Image où il a été montré en dernier, et celle de son ouverture.
    seen: u64,
    opened: u64,
    /// Ligne en surbrillance.
    cursor: Option<usize>,
}

/// Clavier de la liste, à cette image.
struct Nav {
    /// La liste vient de s'ouvrir : la surbrillance part du choix actuel.
    fresh: bool,
    /// Le texte cherché a changé : la surbrillance revient en tête, ou au
    /// choix actuel quand il est effacé.
    changed: bool,
    searching: bool,
    down: usize,
    up: usize,
    enter: bool,
}

/// Le champ à cette image.
pub(super) struct Search {
    id: egui::Id,
    nav: Nav,
    query: String,
    words: Vec<String>,
}

impl Search {
    /// Montre le champ tenu par `id` (`add` le dessine, avec l'identifiant
    /// donné) ; `take_focus` : il prend le focus à l'ouverture.
    pub(super) fn show(
        ui: &mut Ui,
        id: egui::Id,
        take_focus: bool,
        add: impl FnOnce(&mut Ui, &mut String, egui::Id) -> egui::Response,
    ) -> Self {
        let field = id.with("champ");
        let frame = ui.ctx().cumulative_frame_nr();
        // Pas montré à l'image d'avant : la liste vient de s'ouvrir.
        let mut state = ui
            .data(|d| d.get_temp::<State>(id))
            .filter(|s| s.seen + 1 >= frame)
            .unwrap_or_else(|| State {
                opened: frame,
                ..State::default()
            });
        state.seen = frame;
        // Les touches prises avant le champ : il garderait les flèches pour
        // son curseur, et perdrait le focus sur Entrée.
        let (down, up, enter) = if ui.memory(|m| m.has_focus(field)) {
            ui.input_mut(|i| {
                (
                    i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                )
            })
        } else {
            (0, 0, false)
        };
        let response = add(ui, &mut state.query, field);
        if take_focus && state.opened == frame {
            response.request_focus();
        }
        let words = words(&state.query);
        let search = Self {
            id,
            nav: Nav {
                // Deux images : une fenêtre surgissante mesure d'abord.
                fresh: frame <= state.opened + 1,
                changed: response.changed(),
                searching: !words.is_empty(),
                down,
                up,
                enter,
            },
            query: state.query.clone(),
            words,
        };
        ui.data_mut(|d| d.insert_temp(id, state));
        search
    }

    /// Texte tapé.
    pub(super) fn query(&self) -> &str {
        &self.query
    }

    pub(super) fn searching(&self) -> bool {
        self.nav.searching
    }

    /// La liste vient de s'ouvrir.
    pub(super) fn fresh(&self) -> bool {
        self.nav.fresh
    }

    /// Entrée choisit la ligne en surbrillance.
    pub(super) fn enter(&self) -> bool {
        self.nav.enter
    }

    /// `text` contient-il chacun des mots cherchés ?
    pub(super) fn matches(&self, text: &str) -> bool {
        found(&self.words, text)
    }

    /// Ligne en surbrillance parmi `len`, partie de `start` (le choix
    /// actuel) ; vrai si elle vient de bouger (à amener en vue).
    pub(super) fn cursor(
        &self,
        ui: &Ui,
        len: usize,
        start: Option<usize>,
    ) -> (Option<usize>, bool) {
        let mut state: State = ui.data(|d| d.get_temp(self.id)).unwrap_or_default();
        let (cursor, moved) = cursor_after(state.cursor, start, &self.nav, len);
        state.cursor = cursor;
        ui.ctx().data_mut(|d| d.insert_temp(self.id, state));
        (cursor, moved)
    }
}

/// Les mots cherchés dans `query`, sans accents ni majuscules.
pub(super) fn words(query: &str) -> Vec<String> {
    fold(query).split_whitespace().map(str::to_owned).collect()
}

/// `text` contient-il chacun des mots cherchés, dans n'importe quel ordre ?
pub(super) fn found(words: &[String], text: &str) -> bool {
    let text = fold(text);
    words.iter().all(|w| text.contains(w.as_str()))
}

/// Surbrillance après les touches de `nav` : `kept` celle d'avant.
fn cursor_after(
    kept: Option<usize>,
    start: Option<usize>,
    nav: &Nav,
    len: usize,
) -> (Option<usize>, bool) {
    let mut cursor = if nav.fresh { start } else { kept };
    if nav.changed {
        cursor = if nav.searching {
            (len > 0).then_some(0)
        } else {
            start
        };
    }
    let mut moved = false;
    if nav.down + nav.up > 0 && len > 0 {
        cursor = Some(match cursor {
            Some(c) => step(c, len, nav.down, nav.up),
            // Rien en surbrillance : ↓ allume la première ligne.
            None => step(0, len, nav.down.saturating_sub(1), nav.up),
        });
        moved = true;
    }
    (cursor.filter(|&c| c < len), moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_wants_every_word_in_any_order_without_accents() {
        let words = words("  Fran ESTEL ");
        assert_eq!(words, ["fran", "estel"]);
        assert!(found(&words, "Estelle · français"));
        assert!(!found(&words, "Estelle · anglais"));
        assert!(found(&super::words("é"), "voix grave, éteinte"));
        assert!(found(
            &super::words("kokoro openrouter"),
            "hexgrad/kokoro-82m · openrouter openrouter.ai"
        ));
        assert!(!found(
            &super::words("kokoro google"),
            "hexgrad/kokoro-82m · openrouter"
        ));
        // Rien de cherché : tout reste.
        assert!(found(&super::words(" "), "n'importe quoi"));
    }

    /// Flèches d'une liste : à l'ouverture, la surbrillance part du choix
    /// actuel ; une recherche la ramène en tête, effacée elle revient au
    /// choix ; elle s'arrête aux deux bouts ; sans rien d'allumé, ↓ allume
    /// la première ligne.
    #[test]
    fn the_lit_row_follows_the_keys() {
        let nav = |fresh, changed, down, up| Nav {
            fresh,
            changed,
            searching: true,
            down,
            up,
            enter: false,
        };
        // Ouverture sur le 3e choix, rien d'appuyé : il est allumé, sans défiler.
        assert_eq!(
            cursor_after(Some(7), Some(2), &nav(true, false, 0, 0), 10),
            (Some(2), false)
        );
        // Ensuite la ligne gardée compte, plus le choix actuel.
        assert_eq!(
            cursor_after(Some(5), Some(2), &nav(false, false, 1, 0), 10),
            (Some(6), true)
        );
        assert_eq!(
            cursor_after(Some(9), None, &nav(false, false, 3, 0), 10),
            (Some(9), true)
        );
        assert_eq!(
            cursor_after(Some(1), None, &nav(false, false, 0, 4), 10),
            (Some(0), true)
        );
        // Recherche tapée : en tête ; liste vide : rien.
        assert_eq!(
            cursor_after(Some(5), None, &nav(false, true, 0, 0), 4),
            (Some(0), false)
        );
        assert_eq!(
            cursor_after(Some(5), None, &nav(false, true, 0, 0), 0),
            (None, false)
        );
        // Recherche effacée : retour au choix actuel.
        let cleared = Nav {
            searching: false,
            ..nav(false, true, 0, 0)
        };
        assert_eq!(
            cursor_after(Some(5), Some(3), &cleared, 10),
            (Some(3), false)
        );
        // Aucun choix actuel dans la liste : ↓ allume la première, ↓↓ la deuxième.
        assert_eq!(
            cursor_after(None, None, &nav(true, false, 1, 0), 10),
            (Some(0), true)
        );
        assert_eq!(
            cursor_after(None, None, &nav(false, false, 2, 0), 10),
            (Some(1), true)
        );
        // Liste réduite sous la ligne gardée : plus rien d'allumé.
        assert_eq!(
            cursor_after(Some(8), None, &nav(false, false, 0, 0), 3),
            (None, false)
        );
    }
}
