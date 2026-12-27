//! Profils de chaque activité : la liste déroulante à côté du titre de sa
//! page (passer de l'un à l'autre, en créer un), la fenêtre « Gérer »
//! (renommer, supprimer), le nom d'un profil, et ce dont les profils
//! inactifs se servent (« Sert aussi au profil … »). Les fichiers :
//! [`crate::settings::ProfileStore`].

use eframe::egui::{self, Align2, CornerRadius, Key, Sense, Stroke, Ui, pos2, vec2};
use voxbridge_core::catalog::{Activity, Chains};
use voxbridge_core::config::AppConfig;
use voxbridge_core::settings::{self as file, NameProblem};
use voxbridge_core::usages::{self, Usage};

use super::VoxApp;
use super::models_page::usage_page;
use super::shell::Page;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{self, pal, regular, semibold};

/// Largeur de la liste des profils.
const POPUP_WIDTH: f32 = 290.0;
/// Le nom du profil dans le bouton de la liste : au plus, avant « … ».
const CHIP_TEXT_MAX: f32 = 190.0;

#[derive(Default)]
pub(super) struct ProfileUi {
    naming: Option<Naming>,
    /// Activité dont la fenêtre « Gérer » est ouverte.
    managing: Option<Activity>,
    /// Profil dont la suppression attend sa confirmation.
    deleting: Option<(Activity, String)>,
    /// Profil vers lequel passer remplacerait des réglages sans nom : à
    /// confirmer.
    replacing: Option<(Activity, String)>,
    /// Un changement refusé parce que cette activité travaillait : dit tant
    /// qu'elle travaille.
    stop_first: Option<Activity>,
    /// Dernier échec, montré sur la page de son activité.
    error: Option<(Activity, String)>,
}

/// Fenêtre du nom d'un profil.
struct Naming {
    activity: Activity,
    /// Profil renommé ; aucun : nouveau profil.
    renaming: Option<String>,
    name: String,
    focused: bool,
}

/// Un profil inactif : les réglages courants avec son activité à lui, et
/// ce dont cette activité se sert.
pub(super) struct Other {
    pub(super) name: String,
    pub(super) page: Page,
    pub(super) cfg: AppConfig,
    pub(super) chains: Chains,
    /// Usages de sa page seulement : le reste est celui des réglages
    /// courants.
    pub(super) list: Vec<Usage>,
}

/// Ce qui se sert des modèles et des services : les activités des réglages
/// courants, puis les profils inactifs.
pub(super) struct Uses {
    pub(super) list: Vec<Usage>,
    pub(super) others: Vec<Other>,
}

impl Uses {
    /// « Sert aussi au profil « Réunion » (Conversation). » : les profils
    /// inactifs pour lesquels `uses` est vrai ; aucun : `None`.
    pub(super) fn also(&self, uses: impl Fn(&Other) -> bool) -> Option<String> {
        let profiles: Vec<(&str, Page)> = self
            .others
            .iter()
            .filter(|o| uses(o))
            .map(|o| (o.name.as_str(), o.page))
            .collect();
        also_text(&profiles)
    }

    /// `used` (« Sert à : … »), puis les profils inactifs que `uses` désigne.
    pub(super) fn with_others(
        &self,
        used: Option<String>,
        uses: impl Fn(&Other) -> bool,
    ) -> Option<String> {
        match (used, self.also(uses)) {
            (Some(used), Some(also)) => Some(format!("{used} {also}")),
            (used, also) => used.or(also),
        }
    }
}

/// « Sert aussi au profil « A » (Dictée). », « Sert aussi aux profils « A »
/// (Dictée) et « B » (Conversation). »
fn also_text(profiles: &[(&str, Page)]) -> Option<String> {
    let named: Vec<String> = profiles
        .iter()
        .map(|(n, p)| tr!("profiles.named_on_page", n = n, page = p.label()))
        .collect();
    match named.as_slice() {
        [] => None,
        [one] => Some(tr!("profiles.also_used_by_one", one = one)),
        [first @ .., last] => {
            let first = first.join(tr!("common.list_comma"));
            let list = tr!("common.list_and", first = first, last = last);
            Some(tr!("profiles.also_used_by_several", list = list))
        }
    }
}

/// Le bouton de la liste, à côté du titre : le profil actif (ou « Sans
/// profil ») et une flèche.
fn chip(ui: &mut Ui, label: &str, named: bool) -> egui::Response {
    let p = pal();
    let (font, color) = if named {
        (semibold(13.5), p.text)
    } else {
        (regular(13.5), p.sub)
    };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(CHIP_TEXT_MAX);
    let galley = ui.painter().layout_job(job);
    let (left, right) = (34.0, 30.0);
    let size = vec2(left + galley.size().x + right, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    let fill = if open || resp.hovered() {
        kit::mix(p.surface, p.hover, 0.7)
    } else {
        p.surface
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(8),
        fill,
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.left_center() + vec2(11.0, 0.0),
        Align2::LEFT_CENTER,
        icons::SLIDERS_HORIZONTAL,
        regular(15.0),
        p.sub,
    );
    painter.text(
        rect.right_center() - vec2(10.0, 0.0),
        Align2::RIGHT_CENTER,
        icons::CARET_UP_DOWN,
        regular(13.0),
        p.faint,
    );
    painter.galley(
        pos2(rect.left() + left, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    resp.on_hover_text(tr!("profiles.this_pages_profiles"))
}

impl VoxApp {
    /// Ce dont se servent les activités, puis les profils inactifs (chacun
    /// sur les réglages courants : services d'aujourd'hui, autres activités
    /// telles qu'elles sont).
    pub(super) fn uses(&self) -> Uses {
        let others = self
            .profiles
            .others(&self.cfg, &self.stored)
            .into_iter()
            .map(|(activity, name, s)| {
                let page = Page::of(activity);
                let list = usages::usages(&s.cfg, &s.chains)
                    .into_iter()
                    .filter(|u| usage_page(u.name) == Some(page))
                    .collect();
                Other {
                    name: name.to_owned(),
                    page,
                    list,
                    cfg: s.cfg,
                    chains: s.chains,
                }
            })
            .collect();
        let mut list = usages::usages(&self.cfg, &self.chains);
        // Les enchaînements enregistrés s'en servent aussi.
        list.extend(usages::of_workflows(
            self.workflows.list(),
            &self.cfg.services,
        ));
        Uses { list, others }
    }

    /// L'activité travaille : son profil ne change pas. Comme le gel de sa
    /// page (séance ouverte, dictée en cours), plus ce qui tourne sans geler
    /// la page : un flux, l'assistant, le résumé, une lecture. La dictée
    /// prête, ou qui charge son modèle, ne compte pas : ses réglages se
    /// changent aussi à la main (le point de la barre latérale, lui, dit
    /// qu'elle est prête).
    fn activity_busy(&self, activity: Activity) -> bool {
        match activity {
            Activity::MyVoice => self.outgoing.running(),
            Activity::AppAudio => self.incoming.running(),
            Activity::Conversation => {
                self.subtitles.busy() || self.assistant.busy() || self.subtitles.recap.running()
            }
            Activity::Dictation => self.dictation.dictating(),
            Activity::Reading => self.reading.running(),
        }
    }

    /// Ce qui empêche `activity` de changer de profil ([`Self::activity_busy`]).
    /// L'assistant et un résumé tournent aussi sans la conversation : sa page
    /// n'a alors rien d'autre à arrêter.
    fn stopped_first(&self, activity: Activity) -> &'static str {
        if activity != Activity::Conversation || self.subtitles.busy() {
            tr!("profiles.stop_this_page_to_switch_profiles")
        } else if self.assistant.busy() {
            tr!("profiles.stop_the_assistant_to_switch_profiles")
        } else {
            tr!("profiles.wait_for_the_answer_to_switch_profiles")
        }
    }

    /// Enregistre tout de suite ce qui attend de l'être.
    fn settle(&mut self) -> Result<(), String> {
        if !self.unsaved() && self.save_error.is_none() {
            return Ok(());
        }
        self.write()
    }

    pub(super) fn profile_result(&mut self, activity: Activity, done: Result<(), String>) {
        self.profile_ui.error = done.err().map(|e| (activity, e));
    }

    /// Passe `activity` au profil `name` (elle ne travaille pas) : ses
    /// réglages remplacent ceux de la page d'un coup, comme au lancement ;
    /// les autres pages ne changent pas.
    fn use_profile(&mut self, activity: Activity, name: &str) {
        let switched = self.settle().and_then(|()| {
            self.profiles
                .switch(activity, name, &self.cfg, &mut self.stored)
        });
        match switched {
            Ok((live, warning)) => {
                self.cfg = live.cfg;
                self.chains = live.chains;
                self.saved_cfg = self.cfg.clone();
                self.saved_chains = self.chains.clone();
                self.changed_at = None;
                if warning.is_some() {
                    self.load_warning = warning;
                }
                *self.chain_views.get(activity) = Default::default();
                self.profile_ui.error = None;
            }
            Err(e) => self.profile_ui.error = Some((activity, e)),
        }
    }

    /// Choisi dans la liste : des réglages sans nom seraient perdus, à
    /// confirmer.
    fn pick_profile(&mut self, activity: Activity, name: String) {
        if self.stored.profile(activity).is_none() {
            self.profile_ui.replacing = Some((activity, name));
        } else {
            self.use_profile(activity, &name);
        }
    }

    fn open_naming(&mut self, activity: Activity, renaming: Option<String>) {
        self.profile_ui.naming = Some(Naming {
            activity,
            name: renaming.clone().unwrap_or_default(),
            renaming,
            focused: false,
        });
    }

    /// Noms des profils de `activity`, l'actif compris.
    fn profile_names(&self, activity: Activity) -> Vec<String> {
        self.profiles
            .names(activity, &self.stored)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Le profil actif de `activity`, et la liste pour en changer ou en
    /// créer un : à côté du titre de sa page, même sans profil.
    pub(super) fn profile_picker(&mut self, ui: &mut Ui, activity: Activity) {
        let names = self.profile_names(activity);
        let active = self.stored.profile(activity).map(str::to_owned);
        let label = active
            .clone()
            .unwrap_or_else(|| tr!("profiles.no_profile").to_owned());
        let resp = chip(ui, &label, active.is_some());
        let busy = self.activity_busy(activity);
        let locked = self.profiles.locked.clone();
        let unreadable: Vec<bool> = names
            .iter()
            .map(|n| {
                let why = self.profiles.unreadable(activity, n, &self.stored);
                why.is_some()
            })
            .collect();
        let stopped_first = self.stopped_first(activity);
        // Un profil où aller : sans lui, « Arrêtez cette page » ne dit rien.
        let elsewhere = names.iter().any(|n| active.as_deref() != Some(n.as_str()));
        let (mut picked, mut new, mut manage) = (None, false, false);
        kit::popup(&resp, egui::RectAlign::BOTTOM_START, POPUP_WIDTH, |ui| {
            let sub = match (&locked, busy) {
                (Some(why), _) => why.as_str(),
                (None, true) if elsewhere => stopped_first,
                _ => tr!("profiles.each_one_keeps_this_pages_settings"),
            };
            kit::popup_title(ui, tr!("profiles.profiles"), sub);
            ui.add_space(4.0);
            if active.is_none() && !names.is_empty() {
                let current = tr!("profiles.current_settings");
                let note = tr!("profiles.unnamed");
                if kit::choice(ui, true, current, "", None, Some(note), true).clicked() {
                    ui.close();
                }
            }
            for (name, &unreadable) in names.iter().zip(&unreadable) {
                let selected = active.as_deref() == Some(name.as_str());
                let enabled = selected || (!busy && locked.is_none() && !unreadable);
                let note = unreadable.then(|| tr!("profiles.unreadable"));
                if kit::choice(ui, selected, name, "", None, note, enabled).clicked() {
                    if !selected {
                        picked = Some(name.clone());
                    }
                    ui.close();
                }
            }
            ui.add_space(if names.is_empty() { 2.0 } else { 8.0 });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let label = tr!("profiles.new_profile");
                if kit::button(ui, icons::PLUS, label, Button::Small, locked.is_none()).clicked() {
                    new = true;
                    ui.close();
                }
                if !names.is_empty() {
                    let label = tr!("profiles.manage");
                    if kit::button(ui, icons::PENCIL_SIMPLE, label, Button::Small, true).clicked() {
                        manage = true;
                        ui.close();
                    }
                }
            });
        });
        if let Some(name) = picked {
            self.pick_profile(activity, name);
        }
        if new {
            self.open_naming(activity, None);
        }
        if manage {
            self.profile_ui.managing = Some(activity);
        }
    }

    /// Le dernier échec d'un profil de `activity`, sous le titre de sa page.
    pub(super) fn profile_error(&mut self, ui: &mut Ui, activity: Activity) {
        if self.profile_ui.stop_first == Some(activity) {
            if self.activity_busy(activity) {
                ui.add_space(12.0);
                kit::callout(ui, pal().live, self.stopped_first(activity));
            } else {
                self.profile_ui.stop_first = None;
            }
        }
        if let Some((a, e)) = &self.profile_ui.error
            && *a == activity
        {
            ui.add_space(12.0);
            kit::callout(ui, pal().live, e);
        }
    }

    /// Fenêtres des profils, ouvertes de toute page.
    pub(super) fn profile_modals(&mut self, ctx: &egui::Context) {
        self.manage_profiles_modal(ctx);
        self.naming_modal(ctx);
        self.delete_profile_modal(ctx);
        self.replace_settings_modal(ctx);
    }

    /// « Gérer » : les profils d'une activité, à renommer ou supprimer.
    fn manage_profiles_modal(&mut self, ctx: &egui::Context) {
        let Some(activity) = self.profile_ui.managing else {
            return;
        };
        let names = self.profile_names(activity);
        if names.is_empty() {
            self.profile_ui.managing = None;
            return;
        }
        let active = self.stored.profile(activity).map(str::to_owned);
        let writable = self.profiles.locked.is_none();
        let page = Page::of(activity).label();
        let (mut renaming, mut deleting) = (None, None);
        let title = tr!("profiles.profiles_2");
        let (close, closed) = kit::modal(
            ctx,
            "gerer-profils",
            520.0,
            &title,
            |ui| {
                if let Some(why) = &self.profiles.locked {
                    kit::modal_warning(ui, why);
                }
                kit::group(ui, |ui| {
                    for (i, name) in names.iter().enumerate() {
                        if i > 0 {
                            kit::divider(ui);
                        }
                        let is_active = active.as_deref() == Some(name.as_str());
                        let unreadable = self.profiles.unreadable(activity, name, &self.stored);
                        let sub = match (unreadable, is_active) {
                            (_, true) => tr!("profiles.active_your_changes_are_kept_in"),
                            (Some(why), false) => why,
                            (None, false) => "",
                        };
                        let icon = if is_active {
                            icons::CHECK_CIRCLE
                        } else {
                            icons::SLIDERS_HORIZONTAL
                        };
                        let readable = unreadable.is_none();
                        kit::row(ui, icon, name, sub, 200.0, |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            // De droite à gauche.
                            let delete = tr!("common.delete");
                            if kit::button(ui, icons::TRASH, delete, Button::Small, writable)
                                .clicked()
                            {
                                deleting = Some(name.clone());
                            }
                            let rename = tr!("profiles.rename");
                            if readable
                                && kit::button(ui, "", rename, Button::Small, writable).clicked()
                            {
                                renaming = Some(name.clone());
                            }
                        });
                    }
                });
            },
            |ui| kit::button(ui, "", tr!("common.close"), Button::Quiet, true).clicked(),
        );
        if close || closed {
            self.profile_ui.managing = None;
        }
        if let Some(name) = renaming {
            self.open_naming(activity, Some(name));
        }
        if let Some(name) = deleting {
            self.profile_ui.deleting = Some((activity, name));
        }
    }

    /// Nom d'un nouveau profil, ou nouveau nom d'un profil.
    fn naming_modal(&mut self, ctx: &egui::Context) {
        let Some(n) = &mut self.profile_ui.naming else {
            return;
        };
        let p = pal();
        let activity = n.activity;
        let names = self.profiles.names(activity, &self.stored);
        let renaming = n.renaming.clone();
        let check = |name: &str| {
            let taken = names
                .iter()
                .copied()
                .filter(|t| Some(*t) != renaming.as_deref());
            file::profile_name(name, taken)
        };
        let checked = check(&n.name);
        let active = self.stored.profile(activity).map(str::to_owned);
        let page = Page::of(activity).label();
        let title = match &n.renaming {
            None => tr!("profiles.new_profile").to_owned(),
            Some(old) => tr!("profiles.rename_2"),
        };
        let mut entered = false;
        let ((ok, cancel), closed) = kit::modal(
            ctx,
            "nom-profil",
            420.0,
            &title,
            |ui| {
                if n.renaming.is_none() {
                    let mut text = tr!("profiles.the_current_settings_under_this_name");
                    if let Some(a) = &active {
                        text.push(' ');
                        text.push_str(&tr!("profiles.stays_as_it_is_now"));
                    }
                    kit::modal_text(ui, &text, false);
                    ui.add_space(4.0);
                }
                ui.label(
                    egui::RichText::new(tr!("common.name"))
                        .font(regular(13.0))
                        .color(p.sub),
                );
                let field = ui.add(theme::field(&mut n.name).desired_width(f32::INFINITY));
                if !n.focused {
                    theme::focus_all(ui.ctx(), &field, &n.name);
                    n.focused = true;
                }
                entered = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let problem = match &checked {
                    Err(NameProblem::TooLong) => {
                        Some(tr!("profiles.characters_at_most", file::NAME_MAX))
                    }
                    Err(NameProblem::Taken(t)) => Some(tr!("profiles.already_exists_on_this_page")),
                    Err(NameProblem::Empty) | Ok(_) => None,
                };
                if let Some(problem) = problem {
                    ui.label(
                        egui::RichText::new(problem)
                            .font(regular(12.8))
                            .color(p.warn),
                    );
                }
            },
            |ui| {
                let action = match n.renaming {
                    None => tr!("profiles.create"),
                    Some(_) => tr!("profiles.rename"),
                };
                let ok = kit::button(ui, "", action, Button::Confirm, checked.is_ok()).clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
                (ok, cancel)
            },
        );
        if cancel || closed {
            self.profile_ui.naming = None;
            return;
        }
        // Relu après le champ : Entrée dans la même image que la dernière
        // frappe validerait le nom d'avant.
        let Ok(name) = check(&n.name) else {
            return;
        };
        if !(ok || entered) {
            return;
        }
        self.profile_ui.naming = None;
        let done = self.settle().and_then(|()| match &renaming {
            None => {
                self.profiles
                    .create(activity, &name, &self.cfg, &self.chains, &mut self.stored)
            }
            Some(old) => self.profiles.rename(
                activity,
                old,
                &name,
                &self.cfg,
                &self.chains,
                &mut self.stored,
            ),
        });
        self.profile_result(activity, done);
    }

    /// Suppression d'un profil, à confirmer.
    fn delete_profile_modal(&mut self, ctx: &egui::Context) {
        let Some((activity, name)) = self.profile_ui.deleting.clone() else {
            return;
        };
        let active = self.stored.profile(activity) == Some(name.as_str());
        let answer = kit::confirm(
            ctx,
            "supprimer-profil",
            &tr!("profiles.delete_the_profile"),
            tr!("common.delete"),
            |ui| {
                let text = if active {
                    tr!("profiles.this_pages_settings_stay_as_they")
                } else {
                    tr!("profiles.its_settings_will_be_lost_other")
                };
                kit::modal_text(ui, text, false);
            },
        );
        match answer {
            None => {}
            Some(false) => self.profile_ui.deleting = None,
            Some(true) => {
                self.profile_ui.deleting = None;
                let done = self.settle().and_then(|()| {
                    self.profiles
                        .delete(activity, &name, &self.cfg, &self.chains, &mut self.stored)
                });
                self.profile_result(activity, done);
            }
        }
    }

    /// Passer à un profil quand les réglages de la page n'en ont aucun : ils
    /// seraient perdus.
    fn replace_settings_modal(&mut self, ctx: &egui::Context) {
        let Some((activity, name)) = self.profile_ui.replacing.clone() else {
            return;
        };
        let answer = kit::confirm(
            ctx,
            "remplacer-reglages",
            &tr!("profiles.switch_to_the_profile"),
            tr!("profiles.replace"),
            |ui| {
                kit::modal_text(
                    ui,
                    &tr!("profiles.this_pages_current_settings_are_kept"),
                    false,
                );
            },
        );
        match answer {
            None => {}
            Some(false) => self.profile_ui.replacing = None,
            Some(true) => {
                self.profile_ui.replacing = None;
                // Une séance a pu démarrer pendant la question.
                if self.activity_busy(activity) {
                    self.profile_ui.stop_first = Some(activity);
                } else {
                    self.use_profile(activity, &name);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_profiles_are_named_with_their_page() {
        assert_eq!(also_text(&[]), None);
        assert_eq!(
            also_text(&[("Réunion", Page::Conversation)]).as_deref(),
            Some("Sert aussi au profil «\u{a0}Réunion\u{a0}» (Conversation).")
        );
        assert_eq!(
            also_text(&[
                ("A", Page::Dictation),
                ("B", Page::Dictation),
                ("C", Page::Conversation)
            ])
            .as_deref(),
            Some(
                "Sert aussi aux profils «\u{a0}A\u{a0}» (Dictée), «\u{a0}B\u{a0}» (Dictée) et «\u{a0}C\u{a0}» (Conversation)."
            )
        );
    }
}
