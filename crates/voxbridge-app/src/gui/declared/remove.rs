//! « Retirer » un service ou Google Gemini : ce que cela arrête, puis la
//! confirmation.

use eframe::egui;
use voxbridge_core::usages::{self, Sink};

use super::{Declared, declared_serves};
use crate::gui::VoxApp;
use crate::gui::models_page::used_pages;
use crate::i18n::tr;
use crate::kit;
use crate::secrets::{self, KeyId};

/// Usages dont « Retirer le service » dit la conséquence à part.
fn explained_below(usage: &str) -> bool {
    [
        usages::ASSISTANT_TEXT,
        usages::ASSISTANT_CARDS,
        usages::ASSISTANT_ASK,
        usages::ASSISTANT_TRIAGE,
        usages::RECAP,
    ]
    .contains(&usage)
}

/// Le résumé et les questions passent par `declared`, même quand ils suivent
/// le modèle de l'assistant.
fn recap_uses(list: &[usages::Usage], declared: &Declared) -> bool {
    list.iter()
        .any(|u| u.name == usages::RECAP && declared_serves(declared, &u.choice))
}

impl VoxApp {
    /// « Retirer le service ? » : sa clé, s'il en a une, quitte le
    /// trousseau ; le tri et l'assistant qui s'en servent gardent leur choix
    /// et disent pourquoi il ne peut plus servir.
    pub(in crate::gui) fn service_remove_modal(&mut self, ctx: &egui::Context) {
        let id = match self.services_ui.remove.clone() {
            None => return,
            Some(Declared::Gemini) => return self.gemini_remove_modal(ctx),
            Some(Declared::Service(id)) => id,
        };
        let Some((name, keyless)) = self
            .cfg
            .services
            .iter()
            .find(|s| s.id == id)
            .map(|s| (s.name.clone(), s.keyless))
        else {
            self.services_ui.remove = None;
            return;
        };
        let a = &self.cfg.assistant;
        let is = |s: Option<&String>| s.map(String::as_str) == Some(id.as_str());
        let used = is(a.triage.service.as_ref())
            || is(a.triage.backup.as_ref().and_then(|b| b.service.as_ref()));
        let text_used = is(a.service.as_ref()) || (a.per_mode && is(a.ask_service.as_ref()));
        // Seulement le secours : c'est lui qui disparaît.
        let backup_only = !text_used && is(a.backup_service.as_ref());
        let declared = Declared::Service(id.clone());
        let uses = self.uses();
        let recap_used = recap_uses(&uses.list, &declared);
        // L'assistant et le résumé ont leurs propres lignes.
        let others: Vec<usages::Usage> = uses
            .list
            .iter()
            .filter(|u| !explained_below(u.name))
            .cloned()
            .collect();
        let pages = used_pages(&others, |e| declared_serves(&declared, e));
        let also = uses.also(|o| used_pages(&o.list, |e| declared_serves(&declared, e)).is_some());
        let warn = kit::modal_warning;
        let answer = kit::confirm(
            ctx,
            "retirer-service",
            &tr!("options.remove"),
            tr!("common.remove"),
            |ui| {
                let gone = if keyless {
                    tr!("options.the_service_disappears")
                } else {
                    tr!("options.the_service_disappears_from_the_list")
                };
                kit::modal_text(ui, gone, false);
                if used {
                    warn(ui, tr!("options.triage_uses_it_your_choice_will"));
                }
                if text_used {
                    warn(ui, tr!("options.the_assistant_uses_it_for_text"));
                }
                if backup_only {
                    warn(ui, tr!("options.it_is_the_assistants_backup_there"));
                }
                if recap_used {
                    warn(ui, tr!("options.the_summary_and_questions_use_it"));
                }
                if let Some(pages) = &pages {
                    warn(ui, &tr!("options.used_by_these_choices_will_stay_service"));
                }
                if let Some(also) = &also {
                    warn(ui, also);
                }
            },
        );
        if answer == Some(true) {
            match secrets::delete_service_key(&id) {
                // Sans clé, rien à effacer : un trousseau absent ne le garde pas.
                Err(e) if !keyless => {
                    self.services_ui
                        .tell(declared, Some(tr!("options.system_keyring")));
                }
                _ => {
                    self.services_ui.tell(declared.clone(), None);
                    self.cfg.services.retain(|s| s.id != id);
                    self.keys.forget(&KeyId::Service(id.clone()));
                    self.services_ui.rediscover.remove(&id);
                    self.service_key_changed(&declared);
                }
            }
        }
        if answer.is_some() {
            self.services_ui.remove = None;
        }
    }

    /// « Retirer Google Gemini ? » : sa clé quitte le trousseau ; les
    /// activités qui le choisissent gardent leur choix et attendent une clé
    /// (ou passent à leurs relais).
    fn gemini_remove_modal(&mut self, ctx: &egui::Context) {
        let tail = self.gemini_tail().unwrap_or_default();
        let env = self.key_env;
        let uses = self.uses();
        let pages = used_pages(&uses.list, |e| e.sink == Sink::Google);
        let also = uses.also(|o| used_pages(&o.list, |e| e.sink == Sink::Google).is_some());
        let answer = kit::confirm(
            ctx,
            "retirer-gemini",
            tr!("options.remove_google_gemini"),
            tr!("common.remove"),
            |ui| {
                kit::modal_text(ui, &tr!("options.its_key_ending_with_is_erased"), false);
                if env {
                    kit::modal_text(ui, tr!("options.the_gemini_api_key_variable_will"), true);
                } else {
                    if let Some(pages) = &pages {
                        kit::modal_warning(ui, &tr!("options.used_by_these_choices_will_stay"));
                    }
                    if let Some(also) = &also {
                        kit::modal_warning(ui, also);
                    }
                }
            },
        );
        if answer == Some(true) {
            match secrets::delete_gemini_api_key() {
                Ok(()) => {
                    crate::reader::forget_gemini_quotas();
                    self.refresh_key();
                    self.assistant.service_changed(&Declared::Gemini);
                    self.services_ui.tell(Declared::Gemini, None);
                }
                Err(e) => {
                    let why = tr!("options.system_keyring");
                    self.services_ui.tell(Declared::Gemini, Some(why));
                }
            }
        }
        if answer.is_some() {
            self.services_ui.remove = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use voxbridge_core::catalog::Chains;
    use voxbridge_core::config::{AppConfig, ServiceModel};

    use super::*;

    #[test]
    fn a_summary_that_follows_the_assistant_is_named() {
        let mut service = crate::gui::declared::tests::hosted();
        service.models = vec![ServiceModel {
            id: "m1".into(),
            ..Default::default()
        }];
        let mut cfg = AppConfig {
            services: vec![service],
            ..AppConfig::default()
        };
        let declared = Declared::Service("s1".into());
        let uses = |cfg: &AppConfig| {
            let list = usages::usages(cfg, &Chains::from_config(cfg));
            recap_uses(&list, &declared)
        };
        assert!(!uses(&cfg));
        // Comme « À dire », donc comme les fiches.
        cfg.assistant.model = "m1".into();
        cfg.assistant.service = Some("s1".into());
        assert!(uses(&cfg));
        // Son propre modèle, ailleurs.
        cfg.assistant.recap_model = "gemini-3.5-flash".into();
        assert!(!uses(&cfg));
    }
}
