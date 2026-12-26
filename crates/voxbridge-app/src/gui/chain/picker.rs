//! Listes de choix d'une étape : recherche, flèches du clavier, lignes des
//! moteurs, modèles, voix et secours.

use eframe::egui::{self, Align, Margin, Ui};
use voxbridge_core::catalog::{self, Activity, Availability, EngineId, Langs, Offer, Pick, Slot};
use voxbridge_core::config::{HibikiWeights, Lang};
use voxbridge_core::usages::Sink;
use voxbridge_pocket::Language;

use super::status::place_badge;
use super::{
    ChainState, RowView, engine_detail, fixed_part_id, hibiki_version, opened_now, selectable,
    stage_name, stage_role,
};
use crate::gui::VoxApp;
use crate::gui::local_models::{self, LocalModel};
use crate::gui::search::Search;
use crate::gui::text_models::{fold, natural};
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Badge};
use crate::theme::pal;

/// Au-delà de ce nombre de choix, la liste a un champ de recherche.
const SEARCH_FROM: usize = 8;

/// Longue liste de choix d'un menu (voix, relais) : cherchée au-delà de
/// [`SEARCH_FROM`] lignes, bornée en hauteur ; le choix en place revient en
/// vue à l'ouverture ; les flèches et Entrée quand son champ a le focus.
pub(in crate::gui) struct SearchedList<'a> {
    /// Nom de la liste : son état et sa recherche.
    pub(in crate::gui) key: &'a str,
    pub(in crate::gui) hint: &'a str,
    /// Dit quand rien ne correspond à la recherche.
    pub(in crate::gui) none: &'a str,
    pub(in crate::gui) height: f32,
    /// Seule liste cherchée de sa fenêtre : son champ prend le focus à
    /// l'ouverture.
    pub(in crate::gui) take_focus: bool,
}

/// Ce qu'une ligne est, pour une [`SearchedList`].
#[derive(Clone, Copy)]
pub(in crate::gui) struct Line {
    /// Le choix en place.
    pub(in crate::gui) selected: bool,
    /// En surbrillance (flèches du clavier).
    pub(in crate::gui) lit: bool,
}

impl SearchedList<'_> {
    /// `text` : ce que la recherche lit d'un élément ; `selected` : le choix
    /// en place ; `usable` : les lignes que les flèches parcourent ; `row`
    /// dessine sa ligne. Rend l'élément cliqué (ou choisi par Entrée).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::gui) fn show<'t, T>(
        &self,
        ui: &mut Ui,
        items: &'t [T],
        text: impl Fn(&T) -> String,
        selected: impl Fn(&T) -> bool,
        usable: impl Fn(&T) -> bool,
        mut row: impl FnMut(&mut Ui, &T, Line) -> egui::Response,
    ) -> Option<&'t T> {
        let opened = opened_now(ui, self.key);
        let search = (items.len() > SEARCH_FROM).then(|| self.search(ui));
        let shown: Vec<&T> = items
            .iter()
            .filter(|item| search.as_ref().is_none_or(|s| s.matches(&text(item))))
            .collect();
        let (lit, moved) = match &search {
            Some(search) => {
                let order: Vec<usize> = (0..shown.len()).filter(|&i| usable(shown[i])).collect();
                let start = order.iter().position(|&i| selected(shown[i]));
                let (at, moved) = search.cursor(ui, order.len(), start);
                (at.map(|at| order[at]), moved)
            }
            None => (None, false),
        };
        let enter = search.as_ref().is_some_and(Search::enter);
        let mut clicked = None;
        // Cherchée, elle garde sa hauteur pendant la frappe : la fenêtre
        // surgissante qui rapetisse serait replacée ailleurs à chaque lettre.
        egui::ScrollArea::vertical()
            .id_salt(("liste_cherchee", self.key))
            .auto_shrink([true, search.is_none()])
            .max_height(self.height)
            .show(ui, |ui| {
                for (i, &item) in shown.iter().enumerate() {
                    let line = Line {
                        selected: selected(item),
                        lit: lit == Some(i),
                    };
                    let response = row(ui, item, line);
                    if (line.selected && opened) || (line.lit && moved) {
                        response.scroll_to_me(Some(Align::Center));
                    }
                    if response.clicked() || (line.lit && enter) {
                        clicked = Some(item);
                    }
                }
                if shown.is_empty() {
                    kit::list_note(ui, self.none);
                }
            });
        clicked
    }

    fn search(&self, ui: &mut Ui) -> Search {
        let id = ui.id().with(("recherche", self.key));
        let search = egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                Search::show(ui, id, self.take_focus, |ui, query, field| {
                    ui.add(
                        egui::TextEdit::singleline(query)
                            .id(field)
                            .hint_text(self.hint)
                            .desired_width(f32::INFINITY),
                    )
                })
            })
            .inner;
        ui.add_space(4.0);
        search
    }
}

/// Relais d'une étape parmi les choix `offers` que `kind` retient : ceux qui
/// peuvent servir, et celui en place (`current`) même s'il ne le peut plus
/// (grisé, ou ajouté s'il n'est plus proposé) ; jamais le choix principal.
pub(in crate::gui) fn relay_choices(
    offers: Vec<Offer>,
    main: Option<&Pick>,
    current: Option<&Pick>,
    kind: impl Fn(&Pick) -> bool,
) -> Vec<(Pick, bool)> {
    let same = |a: Option<&Pick>, p: &Pick| a.is_some_and(|a| a.same_choice(p));
    let mut out: Vec<(Pick, bool)> = offers
        .into_iter()
        .filter(|o| kind(&o.pick))
        .map(|o| {
            let usable = selectable(&o.availability);
            (o.pick, usable)
        })
        .filter(|(pick, usable)| (*usable || same(current, pick)) && !same(main, pick))
        .collect();
    if let Some(current) = current
        && !same(main, current)
        && !out.iter().any(|(p, _)| p.same_choice(current))
    {
        out.push((current.clone(), false));
    }
    out
}

/// Indication de la recherche d'une liste de relais.
pub(in crate::gui) fn relay_search_hint() -> &'static str {
    tr!("chain.search_a_backup")
}

/// Les seules langues d'Hibiki : du français vers l'anglais.
fn hibiki_pair() -> (Lang, Lang) {
    (Lang::new("fr"), Lang::new("en"))
}

/// Règle les langues sur celles d'Hibiki. Vrai si quelque chose a changé.
pub(in crate::gui) fn hibiki_languages(flow: &mut voxbridge_core::config::FlowConfig) -> bool {
    let (fr, en) = hibiki_pair();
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
        let offers: Vec<Offer> = cs
            .world
            .with(|cx| catalog::offers(cs.activity, slot, &chain, &cs.langs, cs.app, cx));
        let current = step.backups.first().cloned();
        let mut relays = relay_choices(offers, Some(&step.pick), current.as_ref(), |_| true);
        let key = ("secours", cs.activity, slot);
        let search = self.offer_search(ui, key, &mut relays, |(p, _)| p, alone);
        let (lit, scroll) = match &search {
            Some(search) => {
                let order: Vec<&Pick> = relays.iter().filter(|(_, u)| *u).map(|(p, _)| p).collect();
                Self::nav_cursor(ui, search, &order, current.as_ref())
            }
            None => (None, false),
        };
        let enter = search.as_ref().is_some_and(Search::enter);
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
                for (pick, usable) in &relays {
                    let selected = current.as_ref().is_some_and(|c| c.same_choice(pick));
                    let lit = lit.as_ref().is_some_and(|p| p.same_choice(pick));
                    let badge = place_badge(&pick.sink(&self.cfg.services));
                    let name = self.pick_name(pick);
                    let enabled = *usable || selected;
                    let resp =
                        kit::choice_lit(ui, selected, lit, &name, "", Some(&badge), None, enabled);
                    if (selected && opened) || (lit && scroll) {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    // Le secours déjà choisi garde ses réglages (son seuil).
                    if (resp.clicked() || (lit && enter)) && !selected {
                        chosen = Some(Some(pick.clone()));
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
    /// (« 3b » avant « 14b »), un champ pour la réduire, et les flèches du
    /// clavier. `take_focus` : seule liste de sa fenêtre, son champ prend le
    /// focus à l'ouverture. Rien pour une liste courte.
    fn offer_search<T>(
        &self,
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        items: &mut Vec<T>,
        pick_of: impl Fn(&T) -> &Pick,
        take_focus: bool,
    ) -> Option<Search> {
        if items.len() <= SEARCH_FROM {
            return None;
        }
        items.sort_by(|a, b| {
            let (a, b) = (pick_of(a), pick_of(b));
            fold(&self.provider(a))
                .cmp(&fold(&self.provider(b)))
                .then_with(|| natural(&fold(&self.pick_name(a)), &fold(&self.pick_name(b))))
        });
        let id = ui.id().with(("recherche", key));
        ui.add_space(4.0);
        let search = Search::show(ui, id, take_focus, |ui, query, field| {
            ui.add(
                egui::TextEdit::singleline(query)
                    .id(field)
                    .hint_text(tr!("chain.search_a_model_a_service"))
                    .desired_width(f32::INFINITY),
            )
        });
        ui.add_space(4.0);
        if search.searching() {
            items.retain(|item| search.matches(&self.searched(pick_of(item))));
            if items.is_empty() {
                kit::hint(ui, &tr!("chain.no_choice_matches", search.query().trim()));
            }
        }
        Some(search)
    }

    /// Ligne en surbrillance d'une longue liste (flèches du clavier), parmi
    /// `order` (les choix possibles, dans l'ordre affiché) ; vrai si elle
    /// vient de bouger, à amener en vue.
    fn nav_cursor(
        ui: &Ui,
        search: &Search,
        order: &[&Pick],
        current: Option<&Pick>,
    ) -> (Option<Pick>, bool) {
        let start = order
            .iter()
            .position(|p| current.is_some_and(|c| c.same_choice(p)));
        let (cursor, moved) = search.cursor(ui, order.len(), start);
        (cursor.map(|c| order[c].clone()), moved)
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
        let scrolled = self.offer_groups(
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
            .data_mut(|d| d.insert_temp(id.with("défile"), scrolled));
    }

    /// Choix de moteurs : cherchables, « Sur cet ordinateur » puis « En
    /// ligne », les flèches du clavier comprises ; `row` dessine chaque
    /// choix, `tail` ajoute en fin de liste, `max_height` borne ce qui
    /// défile (selon que la liste est longue). Rend la hauteur de ce qui
    /// défile.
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
    ) -> f32 {
        // Un choix jamais essayé ici ne peut pas servir : ni rangée ni
        // recherche, sauf s'il vient d'un service de l'utilisateur (grisé) ou
        // s'il est celui en place.
        offers.retain(|o| {
            o.availability != Availability::Reserved
                && (o.availability != Availability::Untried
                    || matches!(o.pick.engine, EngineId::Service(_))
                    || current.is_some_and(|c| c.same_choice(&o.pick)))
        });
        let long = offers.len() > SEARCH_FROM;
        let search = self.offer_search(ui, id, &mut offers, |o| &o.pick, opened);
        let (local, online): (Vec<&Offer>, Vec<&Offer>) = offers
            .iter()
            // Rangé d'après où partent les données (un serveur à soi peut
            // tourner sur cet ordinateur), comme sa pastille.
            .partition(|o| o.sink == Sink::Local);
        let (lit, scroll) = match &search {
            Some(search) => {
                let order: Vec<&Pick> = local
                    .iter()
                    .chain(&online)
                    .filter(|o| selectable(&o.availability))
                    .map(|o| &o.pick)
                    .collect();
                Self::nav_cursor(ui, search, &order, current)
            }
            None => (None, false),
        };
        let enter = search.as_ref().is_some_and(Search::enter);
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
        shown.inner_rect.height()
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
        // règle les langues ; la ligne le dit, et le juge dans celles-là.
        let hibiki_langs = cs.activity == Activity::MyVoice
            && offer.pick.engine == EngineId::Hibiki
            && offer.availability == Availability::Language;
        let own = hibiki_langs.then(|| {
            let (fr, en) = hibiki_pair();
            let langs = Langs {
                spoken: vec![fr],
                target: Some(en),
            };
            cs.availability_in(slot, &offer.pick, &langs)
        });
        let availability = own.as_ref().unwrap_or(&offer.availability);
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

    fn offer(id: &str, availability: Availability) -> Offer {
        Offer {
            pick: Pick::new(EngineId::Service("s".into()), Some(id.into())),
            sink: Sink::Local,
            availability,
            changes: Vec::new(),
        }
    }

    /// Le relais en place reste montré quand il ne peut plus servir, même
    /// quand il n'est plus proposé ; le choix principal n'est jamais relais.
    #[test]
    fn the_relay_in_place_stays_listed() {
        let model = |id: &str| Pick::new(EngineId::Service("s".into()), Some(id.into()));
        let gone = Availability::Model(voxbridge_core::offers::State::Refused);
        let offers = vec![
            offer("main", Availability::Ready),
            offer("good", Availability::Ready),
            offer("refused", gone.clone()),
        ];
        let ids = |current: &str| -> Vec<(String, bool)> {
            relay_choices(
                offers.clone(),
                Some(&model("main")),
                Some(&model(current)),
                |_| true,
            )
            .into_iter()
            .map(|(p, usable)| (p.model.unwrap_or_default(), usable))
            .collect()
        };
        assert_eq!(ids("good"), [("good".into(), true)]);
        assert_eq!(
            ids("refused"),
            [("good".into(), true), ("refused".into(), false)]
        );
        assert_eq!(
            ids("removed"),
            [("good".into(), true), ("removed".into(), false)]
        );
        assert_eq!(ids("main"), [("good".into(), true)]);
    }

    /// Une liste cherchée se parcourt au clavier : ↓ saute les lignes
    /// grisées, Entrée choisit.
    #[test]
    fn a_searched_list_is_picked_with_the_keyboard() {
        let items: Vec<String> = (0..12).map(|i| format!("voix {i}")).collect();
        let list = SearchedList {
            key: "essai",
            hint: "",
            none: "",
            height: 400.0,
            take_focus: true,
        };
        let pick = |events: Vec<Vec<egui::Event>>| -> Option<String> {
            let ctx = egui::Context::default();
            let mut picked = None;
            for events in events {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 800.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    let chosen = list.show(
                        ui,
                        &items,
                        String::clone,
                        |v| v == "voix 1",
                        |v| v != "voix 2",
                        |ui, v, line| {
                            kit::choice_lit(ui, line.selected, line.lit, v, "", None, None, true)
                        },
                    );
                    picked = picked.take().or(chosen.cloned());
                });
                output.textures_delta.clear();
            }
            picked
        };
        let key = |key| {
            vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };
        let open = || vec![vec![], vec![]];
        let down_enter = [
            open(),
            vec![key(egui::Key::ArrowDown), key(egui::Key::Enter)],
        ]
        .concat();
        // Parti de « voix 1 », la suivante utilisable est « voix 3 ».
        assert_eq!(pick(down_enter).as_deref(), Some("voix 3"));
        let searched = [
            open(),
            vec![
                vec![egui::Event::Text("voix 1".into())],
                key(egui::Key::Enter),
            ],
        ]
        .concat();
        assert_eq!(pick(searched).as_deref(), Some("voix 1"));
    }
}
