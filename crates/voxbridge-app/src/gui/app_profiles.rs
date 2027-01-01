//! Dictée : le profil de chaque application. Au raccourci, la dictée prend
//! celui de l'application active ([`crate::dictation::focus`]).

use eframe::egui::{self, Ui};
use voxbridge_core::catalog::{self, Activity};
use voxbridge_core::config::{DictationOutput, Lang};
use voxbridge_core::usages::{self, LocalPart, Usage};

use super::VoxApp;
use super::keys::Trouble;
use crate::dictation::{AppProfile, DictationSettings, Listener, focus};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::listen_setup;
use crate::secrets::KeyId;
use crate::theme::pal;

const ACTIVITY: Activity = Activity::Dictation;
const POPUP_WIDTH: f32 = 290.0;

impl VoxApp {
    /// Les réglages que la dictée fait tourner : ceux de la page, et les
    /// profils que des applications prennent.
    pub(super) fn running_dictation_settings(&mut self) -> DictationSettings {
        let mut settings = DictationSettings::new(&self.cfg, &self.chain(ACTIVITY));
        let found = self.profiles.for_apps(ACTIVITY, &self.cfg, &self.stored);
        settings.per_app = found
            .iter()
            .map(|p| {
                let chain = catalog::chain_of(&p.settings.cfg, &p.settings.chains, ACTIVITY);
                AppProfile {
                    name: p.name.clone(),
                    apps: p.apps.clone(),
                    settings: DictationSettings::new(&p.settings.cfg, &chain),
                }
            })
            .collect();
        settings
    }

    /// La frappe peut servir : la page la demande, ou le profil d'une
    /// application.
    pub(super) fn dictation_may_type(&mut self) -> bool {
        let typing = |output| output == DictationOutput::Type;
        typing(self.cfg.dictation.output)
            || self
                .profiles
                .for_apps(ACTIVITY, &self.cfg, &self.stored)
                .iter()
                .any(|p| typing(p.settings.cfg.dictation.output))
    }

    /// Modèles dont les profils d'application se servent en plus de la page.
    pub(super) fn app_profile_parts(&mut self) -> Vec<LocalPart> {
        self.profiles
            .for_apps(ACTIVITY, &self.cfg, &self.stored)
            .iter()
            .flat_map(|p| usages::dictation_extra_parts(&p.settings.cfg, &p.settings.chains))
            .collect()
    }

    /// Ce que les profils d'application envoient autrement que la page
    /// (`page`), chacun avec son nom.
    pub(super) fn app_profile_usages(&mut self, page: &[Usage]) -> Vec<(String, Usage)> {
        self.profiles
            .for_apps(ACTIVITY, &self.cfg, &self.stored)
            .iter()
            .flat_map(|p| {
                let theirs = usages::usages_once_dictating(&p.settings.cfg, &p.settings.chains);
                usages::added_by_app_profile(page, theirs)
                    .into_iter()
                    .map(|u| (p.name.clone(), u))
            })
            .collect()
    }

    pub(super) fn app_profiles_section(&mut self, ui: &mut Ui) {
        ui.add_space(26.0);
        let sub = tr!("dictation_page.the_shortcut_takes_the_profile");
        kit::section(ui, tr!("dictation_page.by_application"), sub);
        ui.add_space(12.0);
        let names: Vec<String> = self
            .profiles
            .names(ACTIVITY, &self.stored)
            .into_iter()
            .map(str::to_owned)
            .collect();
        if names.is_empty() {
            kit::hint(ui, tr!("dictation_page.create_a_profile_for_apps"));
            return;
        }
        let locked = self.profiles.locked.is_some();
        // L'application cochée ou décochée, et le profil qu'elle prend.
        let mut assigned: Option<(String, Option<String>)> = None;
        kit::group(ui, |ui| {
            for (n, name) in names.iter().enumerate() {
                if n > 0 {
                    kit::divider(ui);
                }
                let apps = self.profiles.apps(ACTIVITY, name);
                let sub = if apps.is_empty() {
                    tr!("dictation_page.no_application_yet").to_owned()
                } else {
                    apps.join(tr!("common.list_comma"))
                };
                let unreadable = self.profiles.unreadable(ACTIVITY, name, &self.stored);
                let readable = unreadable.is_none();
                let seen = &mut self.dictation.open_apps;
                kit::row(ui, icons::SLIDERS_HORIZONTAL, name, &sub, 180.0, |ui| {
                    let label = tr!("dictation_page.applications");
                    let enabled = !locked && readable;
                    let button = kit::button(ui, icons::APP_WINDOW, label, Button::Small, enabled);
                    if button.clicked() {
                        *seen = focus::open();
                    }
                    kit::popup(&button, egui::RectAlign::BOTTOM_END, POPUP_WIDTH, |ui| {
                        let hint = tr!("dictation_page.check_those_that_take_it");
                        kit::popup_title(ui, label, hint);
                        ui.add_space(4.0);
                        // Les ouvertes, et celles déjà choisies.
                        let mut list = seen.clone();
                        list.extend(apps.iter().filter(|a| !seen.contains(a)).cloned());
                        list.sort_by_key(|a| a.to_lowercase());
                        if list.is_empty() {
                            kit::hint(ui, tr!("dictation_page.no_application_recognized"));
                        }
                        for app in &list {
                            let mine = apps.contains(app);
                            let other = names.iter().find(|other| {
                                *other != name && self.profiles.apps(ACTIVITY, other).contains(app)
                            });
                            let detail = other.map_or_else(String::new, |profile| {
                                tr!("dictation_page.in_profile")
                            });
                            if kit::check(ui, mine, app, &detail, true).clicked() {
                                let to = (!mine).then(|| name.clone());
                                assigned = Some((app.clone(), to));
                            }
                        }
                    });
                });
            }
        });
        // Un profil garde sa langue, pas son moteur d'écoute. Une clé encore
        // demandée au trousseau est attendue.
        let reading = self.keys.trouble(&KeyId::Gemini) == Some(Trouble::Reading);
        let key = reading || self.gemini_value().is_some();
        let settings = self.dictation_settings();
        let listen = settings.listener(key).ok().map(|(listen, _)| listen);
        let theirs = self.profiles.for_apps(ACTIVITY, &self.cfg, &self.stored);
        for found in theirs {
            let (profile, dictation) = (&found.name, &found.settings.cfg.dictation);
            if let Some(why) = refuses(listen, &dictation.language) {
                ui.add_space(8.0);
                kit::callout(ui, pal().warn, &tr!("dictation.under_profile"));
            }
        }
        if let Some((app, to)) = assigned {
            let done =
                self.profiles
                    .assign_app(ACTIVITY, &app, to.as_deref(), &self.cfg, &self.stored);
            self.profile_result(ACTIVITY, done);
        }
    }
}

/// Pourquoi ce qui écoute pour la page (`listen`) n'écrirait rien dans
/// cette langue, s'il y a lieu.
fn refuses(listen: Option<&Listener>, lang: &Lang) -> Option<String> {
    listen_setup::language(listen?.local()?, lang).err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::LocalAsr;

    /// Le profil d'une application parle une langue que l'écoute de la page ne
    /// connaît pas : la page le dit avant le premier appui.
    #[test]
    fn a_profile_tells_when_the_page_engine_cannot_hear_it() {
        let refused =
            |listen: Listener, lang: &str| refuses(Some(&listen), &Lang::new(lang)).is_some();
        assert!(refused(Listener::Local(LocalAsr::Cohere), "uk"));
        assert!(refused(Listener::Local(LocalAsr::Cohere), "auto"));
        assert!(!refused(Listener::Local(LocalAsr::Cohere), "fr"));
        assert!(!refused(Listener::Local(LocalAsr::Nemotron), "uk"));
        assert!(!refused(Listener::Gemini("modèle".into()), "uk"));
        assert_eq!(refuses(None, &Lang::new("uk")), None);
    }
}
