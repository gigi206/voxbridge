//! Listes de choix d'une étape : recherche, flèches du clavier, lignes des
//! moteurs, modèles, voix et secours.

use eframe::egui::{self, Align, Margin, RichText, Sense, Ui};
use voxbridge_core::catalog::{self, Activity, Availability, EngineId, Langs, Offer, Pick, Slot};
use voxbridge_core::config::{HibikiWeights, Lang};
use voxbridge_core::usages::Sink;
use voxbridge_pocket::Language;

use super::status::place_badge;
use super::{
    ChainState, Listed, Nav, RowView, engine_detail, fixed_part_id, hibiki_version, opened_now,
    selectable, stage_name, stage_role,
};
use crate::gui::VoxApp;
use crate::gui::local_models::{self, LocalModel};
use crate::gui::text_models::{fold, natural, step};
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Badge};
use crate::theme::{pal, regular};

/// Au-delà de ce nombre de choix, la liste a un champ de recherche.
const SEARCH_FROM: usize = 8;

/// Les mots cherchés dans `query`, sans accents ni majuscules.
fn search_words(query: &str) -> Vec<String> {
    fold(query).split_whitespace().map(str::to_owned).collect()
}

/// `text` contient-il chacun des mots cherchés, dans n'importe quel ordre ?
fn found(words: &[String], text: &str) -> bool {
    let text = fold(text);
    words.iter().all(|w| text.contains(w.as_str()))
}

/// Longue liste de choix d'un menu (voix, relais) : cherchée au-delà de
/// [`SEARCH_FROM`] lignes, bornée en hauteur ; le choix en place revient en
/// vue à l'ouverture.
pub(in crate::gui) struct SearchedList<'a> {
    /// Nom de la liste : son état et sa recherche.
    pub(in crate::gui) key: &'a str,
    pub(in crate::gui) hint: &'a str,
    /// Dit quand rien ne correspond à la recherche.
    pub(in crate::gui) none: &'a str,
    pub(in crate::gui) height: f32,
}

impl SearchedList<'_> {
    /// `text` : ce que la recherche lit d'un élément ; `row` dessine sa
    /// ligne et dit si c'est le choix en place. Rend l'élément cliqué.
    pub(in crate::gui) fn show<'t, T>(
        &self,
        ui: &mut Ui,
        items: &'t [T],
        text: impl Fn(&T) -> String,
        mut row: impl FnMut(&mut Ui, &T) -> (egui::Response, bool),
    ) -> Option<&'t T> {
        let fresh = opened_now(ui, self.key);
        let searched = items.len() > SEARCH_FROM;
        let words = if searched {
            self.search(ui, fresh)
        } else {
            Vec::new()
        };
        let mut clicked = None;
        // Cherchée, elle garde sa hauteur pendant la frappe : la fenêtre
        // surgissante qui rapetisse serait replacée ailleurs à chaque lettre.
        egui::ScrollArea::vertical()
            .id_salt(("liste_cherchee", self.key))
            .auto_shrink([true, !searched])
            .max_height(self.height)
            .show(ui, |ui| {
                let mut any = false;
                for item in items {
                    if !found(&words, &text(item)) {
                        continue;
                    }
                    any = true;
                    let (response, selected) = row(ui, item);
                    if selected && fresh {
                        response.scroll_to_me(Some(Align::Center));
                    }
                    if response.clicked() {
                        clicked = Some(item);
                    }
                }
                if !any {
                    kit::list_note(ui, self.none);
                }
            });
        clicked
    }

    /// Le champ de recherche ; les mots cherchés, sans accents ni
    /// majuscules.
    fn search(&self, ui: &mut Ui, fresh: bool) -> Vec<String> {
        let id = ui.id().with(("recherche", self.key));
        let mut query: String = if fresh {
            String::new()
        } else {
            ui.data(|d| d.get_temp(id)).unwrap_or_default()
        };
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text(self.hint)
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(4.0);
        let words = search_words(&query);
        ui.data_mut(|d| d.insert_temp(id, query));
        words
    }
}

/// Indication de la recherche d'une liste de relais.
pub(in crate::gui) fn relay_search_hint() -> &'static str {
    tr!("chain.search_a_backup")
}

/// Surbrillance d'une longue liste de `len` lignes après les touches de
/// `nav` : `kept` celle d'avant, `start` le choix actuel. Rend la ligne, et
/// si elle vient de bouger (à amener en vue).
fn cursor_after(
    kept: Option<usize>,
    start: Option<usize>,
    nav: &Nav,
    len: usize,
) -> (Option<usize>, bool) {
    let mut cursor = if nav.fresh { start } else { kept };
    if nav.changed {
        cursor = (len > 0).then_some(0);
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

/// Les seules langues d'Hibiki : du français vers l'anglais. Vrai si
/// quelque chose a changé.
pub(in crate::gui) fn hibiki_languages(flow: &mut voxbridge_core::config::FlowConfig) -> bool {
    let (fr, en) = (Lang::new("fr"), Lang::new("en"));
    let changed = flow.source_lang.as_ref() != Some(&fr) || flow.target_lang != en;
    flow.source_lang = Some(fr);
    flow.target_lang = en;
    changed
}

impl VoxApp {
    /// Secours d'une étape (l'assistant) : aucun, ou un autre des choix
    /// possibles ; il sert quand le choix ne répond pas.
    pub(super) fn backup_list(&mut self, ui: &mut Ui, cs: &ChainState, slot: Slot, opened: bool) {
        kit::popup_title(
            ui,
            tr!("common.backup"),
            tr!("chain.answers_when_the_chosen_model_doesnt"),
        );
        self.backup_rows(ui, cs, slot, true, opened);
    }

    /// « Aucun », puis les autres choix possibles : le secours de l'étape.
    /// `alone` : seule liste de sa fenêtre (tuile « Secours ») ; elle prend
    /// le focus et se ferme sur un choix. Sinon (dans « Tri »), la fenêtre
    /// reste ouverte : le seuil du secours apparaît dessous.
    pub(in crate::gui) fn backup_rows(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        alone: bool,
        opened: bool,
    ) {
        // Relue telle qu'écrite : rien de ce que la page montre à la place.
        let chain = self.chain(cs.activity);
        let Some(step) = chain.step(slot).cloned() else {
            return;
        };
        let mut offers: Vec<Offer> = cs
            .world
            .with(|cx| catalog::offers(cs.activity, slot, &chain, &cs.langs, cs.app, cx));
        offers.retain(|o| selectable(&o.availability) && !o.pick.same_choice(&step.pick));
        let nav = self.offer_search(ui, ("secours", cs.activity, slot), &mut offers, alone);
        let current = step.backups.first().cloned();
        let (lit, scroll) = match &nav {
            Some(nav) => {
                let order: Vec<&Offer> = offers.iter().collect();
                let key = ("secours", cs.activity, slot);
                Self::nav_cursor(ui, key, nav, &order, current.as_ref())
            }
            None => (None, false),
        };
        let enter = nav.as_ref().is_some_and(|n| n.enter);
        let mut chosen: Option<Option<Pick>> = None;
        let none = if slot == Slot::Triage {
            tr!("chain.if_the_model_doesnt_answer_the")
        } else {
            tr!("chain.a_failed_request_isnt_retried_elsewhere")
        };
        if kit::choice(
            ui,
            current.is_none(),
            tr!("common.none"),
            none,
            None,
            None,
            true,
        )
        .clicked()
        {
            chosen = Some(None);
        }
        let max = ui.ctx().content_rect().height() * 0.4;
        egui::ScrollArea::vertical()
            .id_salt(("secours", slot))
            .max_height(max)
            .show(ui, |ui| {
                for offer in &offers {
                    let selected = current.as_ref().is_some_and(|c| c.same_choice(&offer.pick));
                    let lit = lit.as_ref().is_some_and(|p| p.same_choice(&offer.pick));
                    let badge = place_badge(&offer.sink);
                    let name = self.pick_name(&offer.pick);
                    let resp =
                        kit::choice_lit(ui, selected, lit, &name, "", Some(&badge), None, true);
                    if (selected && opened) || (lit && scroll) {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    // Le secours déjà choisi garde ses réglages (son seuil).
                    if (resp.clicked() || (lit && enter)) && !selected {
                        chosen = Some(Some(offer.pick.clone()));
                    }
                    if selected && lit && enter && alone {
                        ui.close();
                    }
                }
            });
        if let Some(pick) = chosen {
            self.set_backup(cs.activity, &chain, slot, pick);
            if alone {
                ui.close();
            }
        }
    }

    /// Fournisseur d'un choix, pour trier une longue liste.
    fn provider(&self, pick: &Pick) -> String {
        match &pick.engine {
            EngineId::Service(id) => self
                .cfg
                .services
                .iter()
                .find(|s| &s.id == id)
                .map_or_else(|| id.clone(), |s| s.name.clone()),
            EngineId::Gemini(_) => "Google".to_owned(),
            other => format!("{other:?}"),
        }
    }

    /// Ce que la recherche lit d'un choix : nom, identifiant, alias,
    /// fournisseur.
    pub(in crate::gui) fn searched(&self, pick: &Pick) -> String {
        let model = pick.model.as_deref().unwrap_or_default();
        let aliases = match &pick.engine {
            EngineId::Service(id) => self
                .cfg
                .services
                .iter()
                .find(|s| &s.id == id)
                .and_then(|s| s.models.iter().find(|m| m.id == model))
                .map(|m| m.aliases.join(" "))
                .unwrap_or_default(),
            _ => String::new(),
        };
        format!(
            "{} {model} {aliases} {}",
            self.pick_name(pick),
            self.provider(pick)
        )
    }

    /// Longue liste (modèles de texte) : triée par fournisseur puis par nom
    /// (« 3b » avant « 14b »), un champ pour la réduire, vidé chaque fois que
    /// la liste revient à l'écran, et les flèches du clavier tant que ce champ
    /// a le focus. `take_focus` : seule liste de sa fenêtre, son champ prend
    /// le focus à l'ouverture. Rien pour une liste courte.
    fn offer_search(
        &self,
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        offers: &mut Vec<Offer>,
        take_focus: bool,
    ) -> Option<Nav> {
        if offers.len() <= SEARCH_FROM {
            return None;
        }
        offers.sort_by(|a, b| {
            fold(&self.provider(&a.pick))
                .cmp(&fold(&self.provider(&b.pick)))
                .then_with(|| {
                    natural(
                        &fold(&self.pick_name(&a.pick)),
                        &fold(&self.pick_name(&b.pick)),
                    )
                })
        });
        let id = ui.id().with(("recherche", key));
        let field_id = id.with("champ");
        // Pas montrée à l'image d'avant : la fenêtre vient de s'ouvrir.
        let frame = ui.ctx().cumulative_frame_nr();
        let seen: Option<u64> = ui.data_mut(|d| d.get_temp(id.with("vue")));
        let fresh = seen.is_none_or(|f| f + 1 < frame);
        ui.data_mut(|d| d.insert_temp(id.with("vue"), frame));
        let mut query: String = if fresh {
            String::new()
        } else {
            ui.data_mut(|d| d.get_temp(id)).unwrap_or_default()
        };
        // Les touches vont à la liste dont le champ a le focus, prises avant
        // lui : il garderait les flèches pour son curseur, et perdrait le
        // focus sur Entrée.
        let keys = ui.memory(|m| m.has_focus(field_id));
        let (down, up, enter) = if keys {
            ui.input_mut(|i| {
                (
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            })
        } else {
            (0, 0, false)
        };
        ui.add_space(4.0);
        let field = ui.add(
            egui::TextEdit::singleline(&mut query)
                .id(field_id)
                .hint_text(tr!("chain.search_a_model_a_service"))
                .desired_width(f32::INFINITY),
        );
        if fresh && take_focus {
            field.request_focus();
        }
        ui.add_space(4.0);
        let words = search_words(&query);
        if !words.is_empty() {
            offers.retain(|o| found(&words, &self.searched(&o.pick)));
            if offers.is_empty() {
                kit::hint(ui, &tr!("chain.no_choice_matches", query.trim()));
            }
        }
        let changed = field.changed();
        ui.data_mut(|d| d.insert_temp(id, query));
        Some(Nav {
            fresh,
            changed,
            down,
            up,
            enter,
        })
    }

    /// Ligne en surbrillance d'une longue liste (flèches du clavier), parmi
    /// `order` (les choix possibles, dans l'ordre affiché) ; `scroll` : elle
    /// vient de bouger, à amener en vue.
    fn nav_cursor(
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        nav: &Nav,
        order: &[&Offer],
        current: Option<&Pick>,
    ) -> (Option<Pick>, bool) {
        let id = ui.id().with(("curseur", key));
        let kept: Option<usize> = ui.data_mut(|d| d.get_temp(id)).flatten();
        let start = order
            .iter()
            .position(|o| current.is_some_and(|c| c.same_choice(&o.pick)));
        let (cursor, scroll) = cursor_after(kept, start, nav, order.len());
        ui.data_mut(|d| d.insert_temp(id, cursor));
        (cursor.map(|c| order[c].pick.clone()), scroll)
    }

    /// `top` : ce que la page met sous le titre, avant les choix ;
    /// `opened` : la liste vient de s'ouvrir.
    pub(super) fn engine_list(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        opened: bool,
        top: impl FnOnce(&mut VoxApp, &mut Ui),
    ) {
        kit::popup_title(ui, &stage_name(slot), stage_role(cs.activity, slot));
        top(self, ui);
        let offers: Vec<Offer> = cs
            .world
            .with(|cx| catalog::offers(cs.activity, slot, &cs.chain, &cs.langs, cs.app, cx));
        let current = match cs.shown_pick.iter().find(|(s, _)| *s == slot) {
            Some((_, pick)) => pick.clone(),
            None => cs.chain.step(slot).map(|s| s.pick.clone()),
        };
        // Une longue liste se réduit par la recherche : moins haute, la
        // fenêtre garde la place des réglages de la page. Jamais plus haute
        // que ce que laisse le reste de la fenêtre surgissante.
        let height = ui.ctx().content_rect().height();
        let id = fixed_part_id(cs.activity, slot);
        let fixed: f32 = ui.ctx().data(|d| d.get_temp(id)).unwrap_or(0.0);
        let listed = self.offer_groups(
            ui,
            egui::Id::new(("liste_etape", cs.activity, slot)),
            offers,
            current.as_ref(),
            opened,
            |long| {
                let share = if long { 0.4 } else { 0.6 };
                (height * share).min(height - 24.0 - fixed).max(120.0)
            },
            |engine| engine_detail(cs.activity, engine),
            |app, ui, offer, row| app.offer_row(ui, cs, slot, offer, current.as_ref(), row),
            |app, ui| {
                let engine = current.as_ref().map(|c| &c.engine);
                if cs.activity == Activity::AppAudio
                    && slot == Slot::Voice
                    && engine == Some(&EngineId::Pocket)
                {
                    app.pocket_voices(ui);
                }
                if engine == Some(&EngineId::Hibiki) {
                    app.hibiki_versions(ui);
                }
            },
        );
        ui.ctx()
            .data_mut(|d| d.insert_temp(id.with("défile"), listed.scrolled));
        self.untried_line(ui, &listed.untried);
    }

    /// Choix de moteurs : cherchables, « Sur cet ordinateur » puis « En
    /// ligne », les flèches du clavier comprises ; `row` dessine chaque
    /// choix, `tail` ajoute en fin de liste, `max_height` borne ce qui
    /// défile (selon que la liste est longue). Les choix jamais essayés sont
    /// rendus, pour être dits en une ligne ([`Self::untried_line`]).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::gui) fn offer_groups(
        &mut self,
        ui: &mut Ui,
        id: egui::Id,
        mut offers: Vec<Offer>,
        current: Option<&Pick>,
        opened: bool,
        max_height: impl FnOnce(bool) -> f32,
        detail_of: impl Fn(&EngineId) -> &'static str,
        mut row: impl FnMut(&mut VoxApp, &mut Ui, &Offer, RowView),
        tail: impl FnOnce(&mut VoxApp, &mut Ui),
    ) -> Listed {
        let long = offers.len() > SEARCH_FROM;
        let nav = self.offer_search(ui, id, &mut offers, opened);
        // Jamais essayés ici : une ligne en bas, pas une rangée chacun (ils
        // ne peuvent pas servir avant un essai).
        let (untried, shown): (Vec<Offer>, Vec<Offer>) = offers
            .into_iter()
            .filter(|o| o.availability != Availability::Reserved)
            .partition(|o| {
                // Les services de l'utilisateur restent en vue, grisés.
                o.availability == Availability::Untried
                    && !matches!(o.pick.engine, EngineId::Service(_))
                    && !current.is_some_and(|c| c.same_choice(&o.pick))
            });
        let (local, online): (Vec<&Offer>, Vec<&Offer>) = shown
            .iter()
            // Rangé d'après où partent les données (un serveur à soi peut
            // tourner sur cet ordinateur), comme sa pastille.
            .partition(|o| o.sink == Sink::Local);
        let (lit, scroll) = match &nav {
            Some(nav) => {
                let order: Vec<&Offer> = local
                    .iter()
                    .chain(&online)
                    .copied()
                    .filter(|o| selectable(&o.availability))
                    .collect();
                Self::nav_cursor(ui, id, nav, &order, current)
            }
            None => (None, false),
        };
        let enter = nav.as_ref().is_some_and(|n| n.enter);
        let shown = egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(max_height(long))
            .show(ui, |ui| {
                for (title, group) in [
                    (tr!("common.on_this_computer"), local),
                    (tr!("common.online"), online),
                ] {
                    if group.is_empty() {
                        continue;
                    }
                    kit::list_label(ui, title);
                    // L'explication commune à plusieurs lignes (vingt modèles
                    // de Google) se dit une fois, au-dessus d'elles : sous la
                    // première, elle semblerait ne valoir que pour elle.
                    let details: Vec<&str> =
                        group.iter().map(|o| detail_of(&o.pick.engine)).collect();
                    for (i, offer) in group.iter().enumerate() {
                        let detail = details[i];
                        let first = i == 0 || details[i - 1] != detail;
                        let shared =
                            first && !detail.is_empty() && details.get(i + 1) == Some(&detail);
                        if shared {
                            kit::list_note(ui, detail);
                        }
                        let lit = lit.as_ref().is_some_and(|p| p.same_choice(&offer.pick));
                        let view = RowView {
                            repeated: !first || shared,
                            opened,
                            lit,
                            scroll: lit && scroll,
                            enter: lit && enter,
                        };
                        row(self, ui, offer, view);
                    }
                }
                tail(self, ui);
            });
        Listed {
            scrolled: shown.inner_rect.height(),
            untried,
        }
    }

    /// Les choix jamais essayés, en une ligne ; leurs noms au survol.
    pub(in crate::gui) fn untried_line(&self, ui: &mut Ui, untried: &[Offer]) {
        if untried.is_empty() {
            return;
        }
        let names: Vec<String> = untried.iter().map(|o| self.pick_name(&o.pick)).collect();
        let n = names.len();
        ui.add_space(6.0);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                let text = if n == 1 {
                    tr!("chain.one_other_choice_not_tried_in").to_owned()
                } else {
                    tr!("chain.other_choices_not_tried_in_this")
                };
                ui.add(
                    egui::Label::new(RichText::new(text).font(regular(12.5)).color(pal().faint))
                        .wrap()
                        .sense(Sense::hover()),
                )
                .on_hover_text(names.join("\n"));
            });
    }

    fn offer_row(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        offer: &Offer,
        current: Option<&Pick>,
        row: RowView,
    ) {
        // Hibiki ne traduit que du français vers l'anglais : le choisir
        // règle les langues, et la ligne le dit.
        let hibiki_langs = cs.activity == Activity::MyVoice
            && offer.pick.engine == EngineId::Hibiki
            && offer.availability == Availability::Language;
        let availability = if hibiki_langs {
            &Availability::Ready
        } else {
            &offer.availability
        };
        let mut changes: Vec<String> = offer
            .changes
            .iter()
            .filter_map(|c| self.change_text(c))
            .collect();
        if hibiki_langs {
            changes.push(tr!("chain.switches_the_translation_to_french_english").to_owned());
        }
        let note = (!changes.is_empty()).then(|| changes.join(" "));
        let detail = if row.repeated {
            ""
        } else {
            engine_detail(cs.activity, &offer.pick.engine)
        };
        let taken = self.offer_choice(
            ui,
            offer,
            availability,
            current,
            &row,
            detail,
            note.as_deref(),
            slot,
            &cs.langs,
        );
        if taken {
            let mut base = self.cfg.clone();
            if hibiki_langs {
                hibiki_languages(&mut base.outgoing.flow);
            }
            let (next, changes) = catalog::choose(cs.activity, &cs.chain, slot, offer.pick.clone());
            self.apply_chain_on(base, cs.activity, &next, &changes);
            ui.close();
        }
    }

    /// Une ligne de choix jugée `availability` : où vont les données s'il
    /// peut servir, sinon ce qui manque ; `current` coché. Vrai quand on le
    /// prend (clic, ou Entrée).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::gui) fn offer_choice(
        &mut self,
        ui: &mut Ui,
        offer: &Offer,
        availability: &Availability,
        current: Option<&Pick>,
        row: &RowView,
        detail: &str,
        note: Option<&str>,
        slot: Slot,
        langs: &Langs,
    ) -> bool {
        let selected = current.is_some_and(|c| c.same_choice(&offer.pick));
        let enabled = selectable(availability);
        let badge = self.choice_badge(availability, &offer.sink, slot, langs);
        let name = self.pick_name(&offer.pick);
        let resp = kit::choice_lit(
            ui,
            selected,
            row.lit,
            &name,
            detail,
            badge.as_ref(),
            note,
            enabled,
        );
        if (selected && row.opened) || row.scroll {
            resp.scroll_to_me(Some(egui::Align::Center));
        }
        if selected && row.enter {
            ui.close();
        }
        (resp.clicked() || (row.enter && enabled)) && !selected
    }

    /// Hibiki : la version des poids (présente, ou sa taille à télécharger).
    fn hibiki_versions(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr!("chain.version"));
        for w in HibikiWeights::ALL {
            let (name, detail) = hibiki_version(w);
            let model = LocalModel::Hibiki(w);
            let badge = if self.local_model_present(model) {
                Badge::new(icons::DESKTOP, tr!("chain.present"), pal().local)
            } else {
                let size = model.sizes().map(|(d, _)| i18n::size(d));
                Badge::new(
                    icons::DOWNLOAD_SIMPLE,
                    size.unwrap_or_else(|| tr!("chain.to_download").into()),
                    pal().warn,
                )
            };
            let selected = self.cfg.hibiki.weights == w;
            if kit::choice(ui, selected, &name, detail, Some(&badge), None, true).clicked() {
                self.cfg.hibiki.weights = w;
            }
        }
    }

    /// Voix Pocket : laquelle, celles de la langue de la traduction d'abord.
    fn pocket_voices(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr!("common.voice"));
        let language = Language::from_code(self.cfg.incoming.flow.target_lang.as_str());
        for voice in local_models::voices_for(language) {
            let selected = self.cfg.incoming.local_voice == voice;
            let label = local_models::pocket_voice_label(voice);
            if kit::choice(ui, selected, &label, "", None, None, true).clicked() {
                self.cfg.incoming.local_voice = voice.to_owned();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_wants_every_word_in_any_order_without_accents() {
        let words = search_words("  Fran ESTEL ");
        assert_eq!(words, ["fran", "estel"]);
        assert!(found(&words, "Estelle · français"));
        assert!(!found(&words, "Estelle · anglais"));
        assert!(found(&search_words("é"), "voix grave, éteinte"));
        assert!(found(
            &search_words("kokoro openrouter"),
            "hexgrad/kokoro-82m · openrouter openrouter.ai"
        ));
        assert!(!found(
            &search_words("kokoro google"),
            "hexgrad/kokoro-82m · openrouter"
        ));
        // Rien de cherché : tout reste.
        assert!(found(&search_words(" "), "n'importe quoi"));
    }

    /// Flèches d'une longue liste : à l'ouverture, la surbrillance part du
    /// choix actuel ; une recherche la ramène en tête ; elle s'arrête aux
    /// deux bouts ; sans rien d'allumé, ↓ allume la première ligne.
    #[test]
    fn the_lit_row_follows_the_keys() {
        let nav = |fresh, changed, down, up| Nav {
            fresh,
            changed,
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
            cursor_after(Some(5), None, &nav(false, true, 1, 0), 0),
            (None, false)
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
