//! La ligne de chaque service déclaré : sa clé, ce qui s'en sert, ses
//! boutons.

use eframe::egui;
use voxbridge_core::config::{ServiceConfig, ServiceModel};
use voxbridge_core::usages::{self, Sink, sink_of};

use super::dialog::{ServiceDialog, protocol_name};
use super::model_list::usable;
use super::{Declared, declared_serves};
use crate::gui::VoxApp;
use crate::gui::chain::key_missing_badge;
use crate::gui::keys::Trouble;
use crate::gui::models_page::{block, line, unused, used_by, used_pages};
use crate::gui::profiles::Uses;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::secrets::{self, KeyId, KeySource};
use crate::theme::pal;

/// Ce qu'une ligne de « En ligne » dit, calculé sans dessiner.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::gui) struct RowView {
    declared: Declared,
    icon: &'static str,
    name: String,
    sub: String,
    /// Où est la clé, et comment elle se termine.
    key: String,
    /// Précision sous la clé.
    note: Option<&'static str>,
    /// Pourquoi « Retirer » ne peut pas servir ici ; aucun : il sert.
    locked: Option<&'static str>,
}

impl RowView {
    /// Google Gemini, déclaré par sa clé (trousseau ou variable
    /// d'environnement) ; sans clé, pas de ligne.
    fn gemini(key: Option<KeySource>, tail: &str, env: bool) -> Option<Self> {
        let (line, note, locked) = match key? {
            KeySource::Keyring => (
                keyring_line(tail),
                env.then(|| tr!("options.the_gemini_api_key_variable_would")),
                None,
            ),
            KeySource::Environment => (
                tr!("options.key_read_from_the_gemini_api"),
                Some(tr!("options.a_key_saved_here_edit_comes")),
                Some(tr!("options.this_key_comes_from_the_gemini")),
            ),
        };
        Some(Self {
            declared: Declared::Gemini,
            icon: icons::CLOUD,
            name: "Google Gemini".into(),
            sub: tr!("options.googles_live_translation_listening_voices_and").into(),
            key: line,
            note,
            locked,
        })
    }

    /// Un service à son adresse (son hôte ; sur cet ordinateur, son port
    /// aussi) ; `tail` : la fin de sa clé, si on la connaît ; `keyring` : ce
    /// qui empêche de la lire.
    fn service(s: &ServiceConfig, tail: Option<&str>, keyring: Option<&Trouble>) -> Self {
        let (icon, address) = match sink_of(&s.base_url) {
            Sink::Remote(host) => (icons::GLOBE_SIMPLE, host),
            _ => (icons::DESKTOP, usages::authority(&s.base_url).to_owned()),
        };
        let key = match tail {
            Some(tail) => keyring_line(tail),
            None if !s.needs_key() => tr!("options.no_key").into(),
            None => keyring
                .map_or(tr!("options.key_not_found_in_the_keyring"), Trouble::short)
                .into(),
        };
        Self {
            declared: Declared::Service(s.id.clone()),
            icon,
            name: s.name.clone(),
            sub: format!("{} · {address}", protocol_name(s.protocol)),
            key,
            note: None,
            locked: None,
        }
    }
}

/// « Clé dans le trousseau du système ; elle se termine par « abcd ». »
fn keyring_line(tail: &str) -> String {
    tr!("options.key_in_the_system_keyring_it")
}

/// Pastille d'un service : ses modèles utilisables, ou ce qui manque. Sans
/// la clé qu'il lui faut (`has_key`), aucun de ses modèles ne sert.
fn service_badge(service: &ServiceConfig, has_key: bool, keyring: Option<&Trouble>) -> Badge {
    if service.needs_key() && !has_key {
        return key_missing_badge(keyring);
    }
    let p = pal();
    let usable = service.models.iter().filter(|m| usable(m)).count();
    match (service.models.is_empty(), usable) {
        (true, ..) => Badge::new(icons::CLOCK, tr!("options.not_tried_yet"), p.faint),
        (false, 0) if !service.models.iter().any(ServiceModel::tried) => {
            Badge::new(icons::WARNING, tr!("options.models_to_try"), p.warn)
        }
        (false, 0) => Badge::new(icons::WARNING, tr!("options.no_usable_model"), p.warn),
        (false, 1) => Badge::new(icons::CHECK_CIRCLE, tr!("options.1_usable_model"), p.local),
        (false, n) => Badge::new(icons::CHECK_CIRCLE, tr!("options.usable_models"), p.local),
    }
}

/// Pastille de Google Gemini : d'où vient sa clé.
fn gemini_badge(key: Option<KeySource>) -> Badge {
    let text = match key {
        Some(KeySource::Environment) => tr!("options.key_from_the_environment"),
        _ => tr!("options.key_saved"),
    };
    Badge::new(icons::KEY, text, pal().local)
}

impl VoxApp {
    /// Fin de la clé d'un service.
    fn service_tail(&mut self, id: &str) -> Option<String> {
        self.keys
            .get(&KeyId::Service(id.to_owned()))
            .map(|(key, _)| secrets::key_tail(key))
    }

    /// Les lignes de « En ligne » : Google Gemini s'il est déclaré, puis
    /// les services hors de cet ordinateur.
    pub(in crate::gui) fn online_rows(&mut self) -> Vec<RowView> {
        let tail = self.gemini_tail().unwrap_or_default();
        let gemini = RowView::gemini(self.gemini_source(), &tail, self.key_env);
        let rows = self.service_rows(false);
        gemini.into_iter().chain(rows).collect()
    }

    /// Les serveurs sur cet ordinateur (adresse de boucle locale).
    pub(in crate::gui) fn here_rows(&mut self) -> Vec<RowView> {
        self.service_rows(true)
    }

    fn service_rows(&mut self, here: bool) -> Vec<RowView> {
        let services: Vec<ServiceConfig> = self
            .cfg
            .services
            .iter()
            .filter(|s| (sink_of(&s.base_url) == Sink::Local) == here)
            .cloned()
            .collect();
        services
            .iter()
            .map(|s| {
                let tail = (!s.keyless).then(|| self.service_tail(&s.id)).flatten();
                let trouble = self.keys.trouble(&KeyId::Service(s.id.clone()));
                RowView::service(s, tail.as_deref(), trouble.as_ref())
            })
            .collect()
    }

    /// Une ligne de Google Gemini ou d'un service (en ligne ou sur cet
    /// ordinateur) : la clé, ce qui s'en sert, puis Relire ses modèles,
    /// Modifier, Retirer.
    pub(in crate::gui) fn online_row(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        row: &RowView,
        uses: &Uses,
    ) {
        let p = pal();
        let service = match &row.declared {
            Declared::Service(id) => self.cfg.services.iter().find(|s| s.id == *id).cloned(),
            Declared::Gemini => None,
        };
        let badge = match &service {
            Some(s) => {
                let has_key = self.service_tail(&s.id).is_some();
                service_badge(s, has_key, self.keys.any_trouble().as_ref())
            }
            None => gemini_badge(self.gemini_source()),
        };
        let serves = |e: &usages::Engine| declared_serves(&row.declared, e);
        let used = uses.with_others(used_by(&uses.list, serves), |o| {
            used_pages(&o.list, serves).is_some()
        });
        let open_id = egui::Id::new(("service_ouvert", &row.declared));
        let mut open: bool = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
        let running = match &row.declared {
            Declared::Gemini => self.models.state().1,
            Declared::Service(id) => self.services_ui.rediscover.contains_key(id),
        };
        block(ui, row.icon, &row.name, &row.sub, Some(&badge), |ui| {
            ui.add_space(4.0);
            line(ui, &row.key, p.sub);
            if let Some(note) = row.note {
                line(ui, note, p.faint);
            }
            line(ui, used.as_deref().unwrap_or(unused()), p.sub);
            if row.declared == Declared::Gemini {
                self.google_models_line(ui);
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(s) = service.as_ref().filter(|s| !s.models.is_empty()) {
                    let n = s.models.len();
                    let caret = if open {
                        icons::CARET_DOWN
                    } else {
                        icons::CARET_RIGHT
                    };
                    let label = tr!("options.models");
                    if kit::button(ui, caret, &label, Button::Quiet, true).clicked() {
                        open = !open;
                    }
                }
                let reread = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr!("options.read_its_models_again"),
                    Button::Quiet,
                    !running,
                )
                .on_hover_text(match &service {
                    None => tr!("options.reads_again_from_google_the_models"),
                    Some(_) => tr!("options.asks_the_service_for_its_model"),
                });
                if reread.clicked() {
                    match &service {
                        None => self.refresh_models(ctx),
                        Some(s) => self.rediscover(s, ctx),
                    }
                }
                if running {
                    ui.spinner();
                }
                if kit::button(
                    ui,
                    icons::PENCIL_SIMPLE,
                    tr!("options.edit"),
                    Button::Quiet,
                    true,
                )
                .clicked()
                {
                    let dialog = match &service {
                        None => ServiceDialog::edit_gemini(),
                        Some(s) => {
                            // Pas lue : elle est peut-être là.
                            let id = KeyId::Service(s.id.clone());
                            ServiceDialog::edit(s, !s.keyless && self.keys.may_exist(&id))
                        }
                    };
                    self.open_service_dialog(dialog);
                }
                let remove = kit::button(
                    ui,
                    icons::TRASH,
                    tr!("common.remove"),
                    Button::Quiet,
                    row.locked.is_none(),
                )
                .on_hover_text(match &service {
                    None => tr!("options.removes_google_gemini_its_key_is"),
                    Some(_) => tr!("options.removes_the_service_and_its_key"),
                })
                .on_disabled_hover_text(row.locked.unwrap_or_default());
                if remove.clicked() {
                    self.services_ui.remove = Some(row.declared.clone());
                }
            });
            if let Some(service) = service.as_ref().filter(|s| open && !s.models.is_empty()) {
                ui.add_space(8.0);
                self.service_models(ui, ctx, service);
            }
        });
        ui.data_mut(|d| d.insert_temp(open_id, open));
    }
}

#[cfg(test)]
mod tests {
    use voxbridge_core::config::TriageProtocol;

    use super::super::tests::hosted;
    use super::*;

    /// Un service dont la clé manque le dit, quels que soient ses modèles ;
    /// sans clé à avoir, ses modèles comptent.
    #[test]
    fn a_service_without_its_key_is_not_shown_usable() {
        let mut service = hosted();
        assert_eq!(service_badge(&service, false, None).icon, icons::KEY);
        assert_ne!(service_badge(&service, true, None).icon, icons::KEY);
        service.keyless = true;
        assert_ne!(service_badge(&service, false, None).icon, icons::KEY);
    }

    /// Une ligne par service déclaré : Google Gemini seulement avec une
    /// clé ; celle de la variable d'environnement ne se retire pas d'ici.
    #[test]
    fn each_declared_service_has_its_row() {
        assert_eq!(RowView::gemini(None, "", true), None);
        let stored = RowView::gemini(Some(KeySource::Keyring), "abcd", false).unwrap();
        assert_eq!(stored.declared, Declared::Gemini);
        assert!(stored.key.contains("«\u{a0}abcd\u{a0}»"), "{}", stored.key);
        assert_eq!((stored.note, stored.locked), (None, None));
        let both = RowView::gemini(Some(KeySource::Keyring), "abcd", true).unwrap();
        assert!(both.note.is_some_and(|n| n.contains("GEMINI_API_KEY")));
        assert_eq!(both.locked, None);
        let env = RowView::gemini(Some(KeySource::Environment), "wxyz", true).unwrap();
        assert!(env.key.contains("GEMINI_API_KEY") && env.key.contains("«\u{a0}wxyz\u{a0}»"));
        assert!(
            env.locked.is_some(),
            "retirée là où la variable est définie"
        );

        let row = RowView::service(&hosted(), None, None);
        assert_eq!(row.declared, Declared::Service("s1".into()));
        assert_eq!(row.sub, "Compatible Anthropic · h.example");
        assert_eq!(row.icon, icons::GLOBE_SIMPLE);
        assert!(row.key.starts_with("Clé introuvable"), "{}", row.key);
        assert_eq!(row.locked, None);
        // Trousseau fermé : elle y est peut-être, la recoller ne servirait à
        // rien.
        let closed = Trouble::Unreadable("fermé".into());
        let row = RowView::service(&hosted(), None, Some(&closed));
        assert_eq!(row.key, closed.short());
        // Un serveur sur cet ordinateur, déclaré sans clé : son port dit
        // lequel.
        let here = ServiceConfig {
            base_url: "http://127.0.0.1:8931/v1".into(),
            protocol: TriageProtocol::Chat,
            keyless: true,
            ..hosted()
        };
        let row = RowView::service(&here, None, None);
        assert_eq!(row.sub, "Compatible OpenAI · 127.0.0.1:8931");
        assert_eq!(row.icon, icons::DESKTOP);
        assert_eq!(row.key, "Sans clé.");
        assert!(
            RowView::service(&hosted(), Some("efgh"), None)
                .key
                .contains("«\u{a0}efgh\u{a0}»")
        );
    }
}
