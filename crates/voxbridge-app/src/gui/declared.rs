//! Services en ligne déclarés par l'utilisateur sur la page « Modèles et
//! services » : Google Gemini (sa clé suffit) et les services à une adresse
//! (compatibles OpenAI ou Anthropic, System One). Leur ligne ([`rows`]), la
//! fenêtre d'ajout ou de modification ([`dialog`]), la liste de leurs modèles
//! et ses essais ([`model_list`]), leur retrait ([`remove`]).

mod dialog;
mod model_list;
mod remove;
mod rows;

pub(super) use dialog::{add_gemini_label, add_server_label};
pub(super) use rows::RowView;

use std::collections::HashMap;

use eframe::egui;
use voxbridge_core::config::{ServiceConfig, TriageProtocol};
use voxbridge_core::usages::{self, Sink};

use dialog::{Kind, ServiceDialog, kind_name};
use model_list::{DiscoverySlot, ModelList, TrialKey, spawn_discovery};

use super::VoxApp;
use crate::i18n::{colon, tr};
use crate::services::discovery::{self, Discovery};

/// Ce qui se déclare dans « En ligne » : Google Gemini, dont la clé suffit,
/// ou un service à son adresse (identifiant).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Declared {
    Gemini,
    Service(String),
}

/// Le moteur `e` passe par ce qui est déclaré.
fn declared_serves(declared: &Declared, e: &usages::Engine) -> bool {
    match declared {
        Declared::Gemini => e.sink == Sink::Google,
        Declared::Service(id) => e.service.as_deref() == Some(id.as_str()),
    }
}

/// `s` est un serveur de cet ordinateur (adresse de boucle locale).
fn is_here(s: &ServiceConfig) -> bool {
    usages::sink_of(&s.base_url) == Sink::Local
}

/// Services en ligne de la page : fenêtre d'ajout, retrait, découvertes.
#[derive(Default)]
pub(super) struct ServicesUi {
    dialog: Option<ServiceDialog>,
    /// Retrait demandé, en attente de confirmation.
    remove: Option<Declared>,
    /// Découvertes relancées depuis une carte, par identifiant.
    rediscover: HashMap<String, DiscoverySlot>,
    /// Liste des modèles de chaque carte, par identifiant.
    lists: HashMap<String, ModelList>,
    /// Dernier échec de chaque service (trousseau, relecture) : il tient
    /// jusqu'à ce que ce service soit relu, enregistré ou retiré.
    messages: Vec<(Declared, String)>,
    /// Le navigateur n'a pas pu ouvrir la page des clés Gemini.
    link_error: Option<String>,
}

impl ServicesUi {
    /// Ce qu'on dit de `of` ; rien : ce qui en était dit s'efface.
    fn tell(&mut self, of: Declared, what: Option<String>) {
        self.messages.retain(|(d, _)| *d != of);
        self.messages.extend(what.map(|m| (of, m)));
    }

    /// Les échecs des services de cet ordinateur (`here`), ou des autres.
    fn said(&self, services: &[ServiceConfig], here: bool) -> Vec<String> {
        let name = |of: &Declared| match of {
            Declared::Gemini => (!here).then_some(kind_name(Kind::Gemini)),
            Declared::Service(id) => {
                let service = services.iter().find(|s| s.id == *id);
                let service = service.filter(|s| is_here(s) == here);
                service.map(|s| s.name.as_str())
            }
        };
        self.messages
            .iter()
            .filter_map(|(of, m)| Some(format!("{}{}{m}", name(of)?, colon())))
            .collect()
    }

    /// Range dans `services` les découvertes et les essais finis ; renvoie les
    /// services dont l'un a fini.
    fn collect(&mut self, services: &mut [ServiceConfig]) -> Vec<Declared> {
        let done: Vec<(String, Result<Discovery, String>)> = self
            .rediscover
            .iter()
            .filter_map(|(id, slot)| Some((id.clone(), slot.result()?)))
            .collect();
        let mut changed = Vec::new();
        for (id, result) in done {
            self.rediscover.remove(&id);
            let message = match result {
                Ok(mut d) => {
                    let mut unread = None;
                    if let Some(s) = services.iter_mut().find(|s| s.id == id) {
                        // Essais finis pendant la découverte.
                        d.keep_trials(&s.models, true);
                        if let Some(why) = &d.audio_unread {
                            discovery::keep_audio(&mut d.models, &s.models);
                            unread = Some(tr!("services_discovery.audio_lists_unread"));
                        }
                        s.models = d.models;
                    }
                    changed.push(Declared::Service(id.clone()));
                    unread
                }
                Err(e) => Some(e),
            };
            self.tell(Declared::Service(id), message);
        }
        for s in services {
            if let Some(list) = self.lists.get_mut(&s.id)
                && list.collect(&mut s.models)
            {
                changed.push(Declared::Service(s.id.clone()));
            }
        }
        changed
    }
}

impl VoxApp {
    /// Ouvre la fenêtre « Ajouter un service » (Google Gemini parmi les
    /// types s'il n'est pas déclaré).
    pub(super) fn open_add_service(&mut self) {
        self.open_service_dialog(ServiceDialog::add(self.gemini_source().is_some()));
    }

    /// Ouvre la fenêtre du service `s`, pour y coller sa clé.
    pub(super) fn open_service_key(&mut self, s: &ServiceConfig) {
        self.open_service_dialog(ServiceDialog::edit(s, false));
    }

    /// Ouvre la fenêtre « Ajouter un serveur » (sur cet ordinateur).
    pub(super) fn open_add_server(&mut self) {
        self.open_service_dialog(ServiceDialog::add_here());
    }

    /// Ouvre la fenêtre « Ajouter Google Gemini » : sa clé seule.
    pub(super) fn open_add_gemini(&mut self) {
        self.open_service_dialog(ServiceDialog::add_gemini());
    }

    fn open_service_dialog(&mut self, dialog: ServiceDialog) {
        self.services_ui.dialog = Some(dialog);
    }

    /// Ce qui a échoué, service par service (trousseau, relecture) : ceux de
    /// cet ordinateur (`here`), ou les services en ligne.
    pub(super) fn services_messages(&self, here: bool) -> Vec<String> {
        self.services_ui.said(&self.cfg.services, here)
    }

    /// Découvertes et essais finis : leurs modèles rejoignent les services,
    /// quelle que soit la page affichée.
    pub(super) fn collect_service_results(&mut self) {
        for of in self.services_ui.collect(&mut self.cfg.services) {
            self.assistant.service_changed(&of);
        }
    }

    /// « Relire ses modèles » d'un service : une découverte, sa clé à lui.
    fn rediscover(&mut self, service: &ServiceConfig, ctx: &egui::Context) {
        let model = (service.protocol == TriageProtocol::SystemOne)
            .then(|| service.models.first().map(|m| m.id.clone()))
            .flatten();
        let declared = service.models.iter().filter(|m| m.declared).cloned();
        let declared = declared.collect();
        let slot = spawn_discovery(
            service.protocol,
            service.base_url.clone(),
            TrialKey::Of(service.clone()),
            model,
            declared,
            ctx,
        );
        self.services_ui
            .tell(Declared::Service(service.id.clone()), None);
        self.services_ui.rediscover.insert(service.id.clone(), slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn hosted() -> ServiceConfig {
        ServiceConfig {
            id: "s1".into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Anthropic,
            base_url: "https://h.example/v1".into(),
            models: Vec::new(),
            keyless: false,
        }
    }

    /// Une découverte finie rejoint son service, sans la page qui l'a
    /// demandée ; ratée, elle dit pourquoi.
    #[test]
    fn a_finished_discovery_joins_its_service() {
        let mut ui = ServicesUi::default();
        let mut services = [hosted()];
        assert!(ui.collect(&mut services).is_empty());
        let found = Discovery {
            models: vec![voxbridge_core::config::ServiceModel {
                id: "m1".into(),
                ..Default::default()
            }],
            errors: Vec::new(),
            passing: Vec::new(),
            untested: 0,
            without_chat: 0,
            audio_unread: None,
        };
        ui.rediscover
            .insert("s1".into(), DiscoverySlot::done(Some(Ok(found))));
        let of = Declared::Service("s1".into());
        assert_eq!(ui.collect(&mut services), [of]);
        assert_eq!(services[0].models[0].id, "m1");
        assert!(ui.rediscover.is_empty() && ui.messages.is_empty());
        ui.rediscover
            .insert("s1".into(), DiscoverySlot::done(Some(Err("panne".into()))));
        assert!(ui.collect(&mut services).is_empty());
        assert_eq!(services[0].models.len(), 1);
        assert_eq!(ui.messages.len(), 1);
    }

    /// L'échec d'un service s'efface avec lui seul.
    #[test]
    fn a_failure_belongs_to_its_service() {
        let mut ui = ServicesUi::default();
        let of = |id: &str| Declared::Service(id.to_owned());
        ui.tell(of("a"), Some("panne".into()));
        ui.tell(of("b"), Some("clé".into()));
        ui.tell(of("b"), None);
        assert_eq!(ui.messages, [(of("a"), "panne".to_owned())]);
        ui.tell(of("a"), Some("encore".into()));
        assert_eq!(ui.messages, [(of("a"), "encore".to_owned())]);
        // Chacun sous sa ligne : « En ligne », ou « Vos serveurs ».
        let named = |id: &str, name: &str, base_url: &str| ServiceConfig {
            id: id.into(),
            name: name.into(),
            base_url: base_url.into(),
            ..hosted()
        };
        let services = [
            named("a", "Maison", "http://127.0.0.1:8931/v1"),
            named("b", "Hébergeur", "https://h.example/v1"),
        ];
        ui.tell(of("b"), Some("clé".into()));
        ui.tell(Declared::Gemini, Some("trousseau".into()));
        let (here, online) = (ui.said(&services, true), ui.said(&services, false));
        assert!(here.len() == 1 && here[0].starts_with("Maison"), "{here:?}");
        assert!(
            online.len() == 2 && online[0].starts_with("Hébergeur"),
            "{online:?}"
        );
    }
}
