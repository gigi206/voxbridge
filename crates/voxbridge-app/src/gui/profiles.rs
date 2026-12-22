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
    let fr: Vec<String> = profiles
        .iter()
        .map(|(n, p)| format!("« {n} » ({})", p.label()))
        .collect();
    let en: Vec<String> = profiles
        .iter()
        .map(|(n, p)| format!("“{n}” ({})", p.label()))
        .collect();
    let zh: Vec<String> = profiles
        .iter()
        .map(|(n, p)| format!("“{n}”（{}）", p.label()))
        .collect();
    match profiles {
        [] => None,
        [_] => Some(tr!(
            format!("Sert aussi au profil {}.", fr[0]),
            format!("Also used by the profile {}.", en[0]),
            format!("方案{}也在使用。", zh[0]),
        )),
        _ => Some(tr!(
            format!("Sert aussi aux profils {}.", joined(&fr, "et")),
            format!("Also used by the profiles {}.", joined(&en, "and")),
            format!("方案{}也在使用。", zh.join("、")),
        )),
    }
}

/// « a, b et c ».
fn joined(items: &[String], and: &str) -> String {
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} {and} {last}", rest.join(", ")),
    }
}

fn stopped_first() -> &'static str {
    tr!(
        "Arrêtez cette page pour changer de profil.",
        "Stop this page to switch profiles.",
        "请先停止本页再切换方案。",
    )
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
    resp.on_hover_text(tr!(
        "Profils de cette page",
        "This page's profiles",
        "本页方案",
    ))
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

    /// Enregistre tout de suite ce qui attend de l'être.
    fn settle(&mut self) -> Result<(), String> {
        if !self.unsaved() {
            return Ok(());
        }
        self.changed_at = None;
        let saved = self.save();
        self.save_error = saved.clone().err();
        saved
    }

    fn profile_result(&mut self, activity: Activity, done: Result<(), String>) {
        self.profile_ui.error = done.err().map(|e| (activity, e));
    }

    /// Passe `activity` au profil `name` (elle ne travaille pas) : ses
    /// réglages remplacent ceux de la page d'un coup, comme au lancement ;
    /// les autres pages ne changent pas.
    fn use_profile(&mut self, ctx: &egui::Context, activity: Activity, name: &str) {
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
                if crate::i18n::config_needs_cjk(&self.cfg) {
                    theme::need_cjk(ctx);
                }
                self.profile_ui.error = None;
            }
            Err(e) => self.profile_ui.error = Some((activity, e)),
        }
    }

    /// Choisi dans la liste : des réglages sans nom seraient perdus, à
    /// confirmer.
    fn pick_profile(&mut self, ctx: &egui::Context, activity: Activity, name: String) {
        if self.stored.profile(activity).is_none() {
            self.profile_ui.replacing = Some((activity, name));
        } else {
            self.use_profile(ctx, activity, &name);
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
            .unwrap_or_else(|| tr!("Sans profil", "No profile", "无方案").to_owned());
        let resp = chip(ui, &label, active.is_some());
        let busy = self.activity_busy(activity);
        let locked = self.profiles.locked.clone();
        let unreadable: Vec<bool> = names
            .iter()
            .map(|n| self.profiles.unreadable(activity, n).is_some())
            .collect();
        // Un profil où aller : sans lui, « Arrêtez cette page » ne dit rien.
        let elsewhere = names.iter().any(|n| active.as_deref() != Some(n.as_str()));
        let (mut picked, mut new, mut manage) = (None, false, false);
        egui::Popup::from_toggle_button_response(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .align(egui::RectAlign::BOTTOM_START)
            .gap(6.0)
            .frame(kit::popup_frame())
            .width(POPUP_WIDTH)
            .show(|ui| {
                ui.set_width(POPUP_WIDTH);
                ui.spacing_mut().item_spacing.y = 2.0;
                let sub = match (&locked, busy) {
                    (Some(why), _) => why.as_str(),
                    (None, true) if elsewhere => stopped_first(),
                    _ => tr!(
                        "Chacun garde les réglages de cette page. Services et modèles restent \
                         communs.",
                        "Each one keeps this page's settings. Services and models stay shared.",
                        "每个方案保存本页的设置。服务和模型为共用。",
                    ),
                };
                kit::popup_title(ui, tr!("Profils", "Profiles", "方案"), sub);
                ui.add_space(4.0);
                if active.is_none() && !names.is_empty() {
                    let current = tr!("Réglages actuels", "Current settings", "当前设置");
                    let note = tr!("Sans nom", "Unnamed", "未命名");
                    if kit::choice(ui, true, current, "", None, Some(note), true).clicked() {
                        ui.close();
                    }
                }
                for (name, &unreadable) in names.iter().zip(&unreadable) {
                    let selected = active.as_deref() == Some(name.as_str());
                    let enabled = selected || (!busy && locked.is_none() && !unreadable);
                    let note = unreadable.then(|| tr!("Illisible", "Unreadable", "无法读取"));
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
                    let label = tr!("Nouveau profil", "New profile", "新建方案");
                    if kit::button(ui, icons::PLUS, label, Button::Small, locked.is_none())
                        .clicked()
                    {
                        new = true;
                        ui.close();
                    }
                    if !names.is_empty() {
                        let label = tr!("Gérer", "Manage", "管理");
                        if kit::button(ui, icons::PENCIL_SIMPLE, label, Button::Small, true)
                            .clicked()
                        {
                            manage = true;
                            ui.close();
                        }
                    }
                });
            });
        if let Some(name) = picked {
            self.pick_profile(ui.ctx(), activity, name);
        }
        if new {
            self.open_naming(activity, None);
        }
        if manage {
            self.profile_ui.managing = Some(activity);
        }
    }

    /// Le dernier échec d'un profil de `activity`, sous le titre de sa page.
    pub(super) fn profile_error(&self, ui: &mut Ui, activity: Activity) {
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
        let title = tr!(
            format!("Profils de « {page} »"),
            format!("“{page}” profiles"),
            format!("“{page}”的方案"),
        );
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
                        let unreadable = self.profiles.unreadable(activity, name);
                        let sub = match (unreadable, is_active) {
                            (_, true) => tr!(
                                "Actif : vos changements y sont gardés.",
                                "Active: your changes are kept in it.",
                                "当前方案：您的更改会保存在其中。",
                            ),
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
                            let delete = tr!("Supprimer", "Delete", "删除");
                            if kit::button(ui, icons::TRASH, delete, Button::Small, writable)
                                .clicked()
                            {
                                deleting = Some(name.clone());
                            }
                            let rename = tr!("Renommer", "Rename", "重命名");
                            if readable
                                && kit::button(ui, "", rename, Button::Small, writable).clicked()
                            {
                                renaming = Some(name.clone());
                            }
                        });
                    }
                });
            },
            |ui| kit::button(ui, "", tr!("Fermer", "Close", "关闭"), Button::Quiet, true).clicked(),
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
        let taken = names
            .iter()
            .copied()
            .filter(|t| Some(*t) != n.renaming.as_deref());
        let checked = file::profile_name(&n.name, taken);
        let active = self.stored.profile(activity).map(str::to_owned);
        let page = Page::of(activity).label();
        let title = match &n.renaming {
            None => tr!("Nouveau profil", "New profile", "新建方案").to_owned(),
            Some(old) => tr!(
                format!("Renommer « {old} »"),
                format!("Rename “{old}”"),
                format!("重命名“{old}”"),
            ),
        };
        let mut entered = false;
        let ((ok, cancel), closed) = kit::modal(
            ctx,
            "nom-profil",
            420.0,
            &title,
            |ui| {
                if n.renaming.is_none() {
                    let mut text = tr!(
                        format!(
                            "Les réglages actuels de « {page} », sous ce nom. Il devient le profil \
                             actif de la page : vos changements y seront gardés."
                        ),
                        format!(
                            "The current “{page}” settings, under this name. It becomes the \
                             page's active profile: your changes will be kept in it."
                        ),
                        format!(
                            "以此名称保存“{page}”的当前设置。它将成为本页的当前方案：您的更改会保存在其中。"
                        ),
                    );
                    if let Some(a) = &active {
                        text.push(' ');
                        text.push_str(&tr!(
                            format!("« {a} » reste tel qu'il est maintenant."),
                            format!("“{a}” stays as it is now."),
                            format!("“{a}”保持当前状态。"),
                        ));
                    }
                    kit::modal_text(ui, &text, false);
                    ui.add_space(4.0);
                }
                ui.label(
                    egui::RichText::new(tr!("Nom", "Name", "名称"))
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
                    Err(NameProblem::TooLong) => Some(tr!(
                        format!("{} caractères au plus.", file::NAME_MAX),
                        format!("{} characters at most.", file::NAME_MAX),
                        format!("最多 {} 个字符。", file::NAME_MAX),
                    )),
                    Err(NameProblem::Taken(t)) => Some(tr!(
                        format!("« {t} » existe déjà sur cette page."),
                        format!("“{t}” already exists on this page."),
                        format!("本页已有“{t}”。"),
                    )),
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
                    None => tr!("Créer", "Create", "创建"),
                    Some(_) => tr!("Renommer", "Rename", "重命名"),
                };
                let ok = kit::button(ui, "", action, Button::Confirm, checked.is_ok()).clicked();
                let cancel = kit::button(
                    ui,
                    "",
                    tr!("Annuler", "Cancel", "取消"),
                    Button::Quiet,
                    true,
                )
                .clicked();
                (ok, cancel)
            },
        );
        let renaming = n.renaming.clone();
        if cancel || closed {
            self.profile_ui.naming = None;
            return;
        }
        let Ok(name) = checked else {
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
            &tr!(
                format!("Supprimer le profil « {name} » ?"),
                format!("Delete the “{name}” profile?"),
                format!("删除方案“{name}”？"),
            ),
            tr!("Supprimer", "Delete", "删除"),
            |ui| {
                let text = if active {
                    tr!(
                        "Les réglages de cette page restent tels qu'ils sont, sans nom de profil.",
                        "This page's settings stay as they are, without a profile name.",
                        "本页设置保持不变，只是不再属于任何方案。",
                    )
                } else {
                    tr!(
                        "Ses réglages seront perdus. Les autres profils, les services et les \
                         modèles ne changent pas.",
                        "Its settings will be lost. Other profiles, services and models don't \
                         change.",
                        "其设置将丢失。其他方案、服务和模型不受影响。",
                    )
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
            &tr!(
                format!("Passer au profil « {name} » ?"),
                format!("Switch to the “{name}” profile?"),
                format!("切换到方案“{name}”？"),
            ),
            tr!("Remplacer", "Replace", "替换"),
            |ui| {
                kit::modal_text(
                    ui,
                    &tr!(
                        format!(
                            "Les réglages actuels de cette page ne sont gardés dans aucun \
                             profil : ceux de « {name} » les remplaceront. Pour les garder, \
                             créez d'abord un profil."
                        ),
                        format!(
                            "This page's current settings are kept in no profile: those of \
                             “{name}” will replace them. To keep them, create a profile first."
                        ),
                        format!(
                            "本页当前设置未保存在任何方案中：将被“{name}”的设置替换。如需保留，请先新建方案。"
                        ),
                    ),
                    false,
                );
            },
        );
        match answer {
            None => {}
            Some(false) => self.profile_ui.replacing = None,
            Some(true) => {
                self.profile_ui.replacing = None;
                self.use_profile(ctx, activity, &name);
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
            Some("Sert aussi au profil « Réunion » (Conversation).")
        );
        assert_eq!(
            also_text(&[
                ("A", Page::Dictation),
                ("B", Page::Dictation),
                ("C", Page::Conversation)
            ])
            .as_deref(),
            Some("Sert aussi aux profils « A » (Dictée), « B » (Dictée) et « C » (Conversation).")
        );
    }
}
