//! Onglet « Options » : ce qui fait tourner voxbridge. Services en ligne
//! (clé Gemini), modèles sur cette machine (Télécharger, Supprimer) et, pour
//! chaque fonction, le moteur choisi, ses secours et où partent les données
//! (`voxbridge_core::usages`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use voxbridge_core::config::{
    Capability, HibikiWeights, LocalVoice, ServiceConfig, ServiceModel, TriageProtocol,
};
use voxbridge_core::usages::{self, Sink, Usage, sink_of};
use voxbridge_fetch::human_size;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::local_models::LocalModel;
use crate::assistant::triage::{self, DISCOVER_MAX, Discovery};
use crate::secrets::{self, KeySource};
use crate::theme;

/// Découverte en cours (« Tester et découvrir ») : vide tant qu'elle tourne.
type DiscoverySlot = Arc<Mutex<Option<Result<Discovery, String>>>>;

/// Services en ligne de l'onglet : fenêtre d'ajout, retrait, découvertes.
#[derive(Default)]
pub(super) struct ServicesUi {
    dialog: Option<ServiceDialog>,
    /// Retrait demandé (identifiant), en attente de confirmation.
    remove: Option<String>,
    /// Découvertes relancées depuis une carte, par identifiant.
    rediscover: HashMap<String, DiscoverySlot>,
    /// Fin de la clé de chaque service (trousseau lu une fois).
    tails: HashMap<String, Option<String>>,
    message: Option<String>,
}

/// « Ajouter un service » ou « Modifier le service ».
struct ServiceDialog {
    /// Service modifié ; aucun : ajout.
    editing: Option<String>,
    name: String,
    protocol: TriageProtocol,
    base_url: String,
    /// Saisie ; vide en modification : la clé enregistrée reste.
    key: String,
    /// System One : le modèle (pas de liste à lire).
    model: String,
    discovery: Option<DiscoverySlot>,
    /// Adresse et protocole au moment de l'ouverture (modification).
    original: Option<(TriageProtocol, String)>,
}

impl ServiceDialog {
    fn add() -> Self {
        Self {
            editing: None,
            name: String::new(),
            protocol: TriageProtocol::Chat,
            base_url: String::new(),
            key: String::new(),
            model: String::new(),
            discovery: None,
            original: None,
        }
    }

    fn edit(s: &ServiceConfig) -> Self {
        Self {
            editing: Some(s.id.clone()),
            name: s.name.clone(),
            protocol: s.protocol,
            base_url: s.base_url.clone(),
            key: String::new(),
            model: s.models.first().map(|m| m.id.clone()).unwrap_or_default(),
            discovery: None,
            original: Some((s.protocol, s.base_url.clone())),
        }
    }

    fn result(&self) -> Option<Result<Discovery, String>> {
        self.discovery.as_ref().and_then(|d| d.lock().ok()?.clone())
    }
}

/// Lance une découverte dans son fil ; `key` absente : celle du service `id`.
fn spawn_discovery(
    protocol: TriageProtocol,
    base_url: String,
    key: Option<String>,
    id: Option<String>,
    model: Option<String>,
    ctx: &egui::Context,
) -> DiscoverySlot {
    let slot = DiscoverySlot::default();
    let (out, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let key = key.or_else(|| id.as_deref().and_then(secrets::service_key));
        let result = triage::discover(protocol, &base_url, key.as_deref(), model.as_deref());
        if let Ok(mut r) = out.lock() {
            *r = Some(result);
        }
        ctx.request_repaint();
    });
    slot
}

fn capability_label(m: &ServiceModel) -> (&'static str, egui::Color32) {
    if m.refused {
        return ("refusé pour cette clé", theme::ERROR);
    }
    match m.capability {
        Capability::Decision => ("décision", theme::SUCCESS),
        Capability::Text => ("texte", theme::SUCCESS),
        Capability::Unknown => ("pas essayé", theme::TEXT_FAINT),
    }
}

/// Nom d'un modèle et ses alias (le premier, les autres au survol).
fn model_name(ui: &mut egui::Ui, m: &ServiceModel) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(&m.id).monospace().color(theme::TEXT));
        match m.aliases.as_slice() {
            [] => {}
            [one] => {
                ui.label(theme::hint(format!("alias {one}")));
            }
            [first, rest @ ..] => {
                ui.label(theme::hint(format!(
                    "alias {first} et {} autres",
                    rest.len()
                )))
                .on_hover_text(m.aliases.join("\n"));
            }
        }
    });
}

fn protocol_label(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => "compatible OpenAI",
        TriageProtocol::SystemOne => "System One",
    }
}

/// Résultat d'une découverte : modèles, ce qu'ils savent faire, échecs.
fn discovery_view(ui: &mut egui::Ui, d: &Discovery) {
    egui::Grid::new(ui.next_auto_id())
        .num_columns(2)
        .spacing([16.0, 6.0])
        .show(ui, |ui| {
            for m in &d.models {
                model_name(ui, m);
                let error = d.errors.iter().find(|(id, _)| *id == m.id).map(|(_, e)| e);
                match error.filter(|_| !m.refused) {
                    Some(e) => ui.label(theme::hint(format!("pas de réponse : {e}"))),
                    None => {
                        let (text, color) = capability_label(m);
                        let label = ui.label(RichText::new(text).size(12.5).color(color));
                        match error {
                            Some(why) => label.on_hover_text(why),
                            None => label,
                        }
                    }
                };
                ui.end_row();
            }
        });
    if d.untested > 0 {
        ui.label(theme::hint(format!(
            "{} modèles de plus, pas essayés (au plus {DISCOVER_MAX} par essai : chacun est un appel).",
            d.untested
        )));
    }
    if d.without_chat > 0 {
        ui.label(theme::hint(format!(
            "{} sans conversation d'après le service (plongements, OCR, transcription, voix…) : \
             pas essayés.",
            d.without_chat
        )));
    }
}

/// Modèles locaux, dans l'ordre de la page.
const LOCAL_MODELS: [LocalModel; 12] = [
    LocalModel::Asr(AsrModel::Cohere),
    LocalModel::Asr(AsrModel::CohereNano),
    LocalModel::Asr(AsrModel::Nemotron),
    LocalModel::Voice(LocalVoice::Pocket),
    LocalModel::Voice(LocalVoice::Siwis),
    LocalModel::Asr(AsrModel::Speakers),
    LocalModel::Asr(AsrModel::Diarizer),
    LocalModel::Asr(AsrModel::Silero),
    LocalModel::Hibiki(HibikiWeights::Q8),
    LocalModel::Hibiki(HibikiWeights::Q6k),
    LocalModel::D3Mini,
    LocalModel::LlamaCpp,
];

/// Nom court, pour le tableau.
fn title(model: LocalModel) -> String {
    match model {
        LocalModel::Hibiki(w) => w.label().to_owned(),
        LocalModel::Voice(v) => format!("Voix {}", v.label()),
        LocalModel::Asr(AsrModel::Nemotron) => "Nemotron 3.5".into(),
        LocalModel::Asr(AsrModel::Cohere) => "Cohere Transcribe 2.0".into(),
        LocalModel::Asr(AsrModel::CohereNano) => "Cohere Transcribe 2.0 Nano (direct)".into(),
        LocalModel::Asr(AsrModel::Silero) => "Silero (détection de la parole)".into(),
        LocalModel::Asr(AsrModel::Speakers) => "TitaNet small (empreinte de voix)".into(),
        LocalModel::Asr(AsrModel::Diarizer) => "Nemotron 3 Diarization (suivi des voix)".into(),
        LocalModel::D3Mini => "d3-mini (tri de l'assistant)".into(),
        LocalModel::LlamaCpp => "llama.cpp (serveur de d3-mini)".into(),
    }
}

/// Encadré d'un service.
fn service_frame(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::SURFACE_2)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
}

/// Petite étiquette (type de service, usage).
fn chip(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .fill(theme::SURFACE_3)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(color));
        });
}

/// Usages actifs qui passent par `matches` : nom, « (secours) » pour un relais.
fn served(list: &[Usage], matches: impl Fn(&usages::Engine) -> bool) -> Vec<String> {
    list.iter()
        .filter(|u| u.active)
        .filter_map(|u| {
            if matches(&u.choice) {
                Some(u.name.to_owned())
            } else if u.backups.iter().any(&matches) {
                Some(format!("{} (secours)", u.name))
            } else {
                None
            }
        })
        .collect()
}

fn sink_text(sink: &Sink) -> (String, egui::Color32) {
    match sink {
        Sink::Google => ("Google".into(), theme::WARNING),
        Sink::Local => ("cette machine".into(), theme::SUCCESS),
        Sink::Remote(host) => (host.clone(), theme::WARNING),
        Sink::Nowhere => ("—".into(), theme::TEXT_FAINT),
    }
}

impl VoxApp {
    pub(super) fn options_card(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Options")
                    .font(theme::semibold(17.0))
                    .color(theme::TEXT),
            );
            ui.add_space(8.0);
            ui.label(theme::sub(
                "Ce qui fait tourner voxbridge : services en ligne, modèles sur cette machine, \
                 et ce qui sert à quoi.",
            ));
        });
        let list = usages::usages(&self.cfg);
        theme::section(ui, "Services en ligne");
        service_frame(ui, |ui| self.gemini_service(ui, &list));
        self.services_cards(ui, &list);
        theme::section(ui, "Modèles sur cette machine");
        self.local_models_table(ui, &list);
        theme::section(ui, "Usages");
        usages_table(ui, &list);
        ui.label(theme::hint(
            "Les onglets gardent leurs choix ; ce tableau montre d'un coup ce qui part sur Internet.",
        ));
    }

    fn gemini_service(&mut self, ui: &mut egui::Ui, list: &[Usage]) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Gemini")
                    .font(theme::semibold(15.0))
                    .color(theme::TEXT),
            );
            chip(ui, "API Gemini · Google", theme::TEXT_SUB);
            match self.key {
                Some(KeySource::Keyring) => theme::pill(ui, theme::SUCCESS, "clé enregistrée"),
                Some(KeySource::Environment) => {
                    theme::pill(ui, theme::SUCCESS, "clé de la variable")
                }
                None => theme::pill(ui, theme::ERROR, "clé absente"),
            };
        });
        self.key_panel(ui);
        let used = served(list, |e| e.sink == Sink::Google);
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::hint("Sert à"));
            if used.is_empty() {
                ui.label(theme::hint("aucun usage actif"));
            }
            for name in &used {
                chip(ui, name, theme::TEXT);
            }
        });
        ui.label(theme::hint(
            "Avec Gemini, l'audio et le texte de ces usages sont envoyés à Google.",
        ));
    }

    /// Services ajoutés par l'utilisateur, puis « Ajouter un service ».
    fn services_cards(&mut self, ui: &mut egui::Ui, list: &[Usage]) {
        let ctx = ui.ctx().clone();
        // Découvertes relancées depuis une carte : leurs modèles sont gardés.
        let done: Vec<(String, Result<Discovery, String>)> = self
            .services_ui
            .rediscover
            .iter()
            .filter_map(|(id, slot)| Some((id.clone(), slot.lock().ok()?.clone()?)))
            .collect();
        for (id, result) in done {
            self.services_ui.rediscover.remove(&id);
            match result {
                Ok(d) => {
                    if let Some(s) = self.cfg.services.iter_mut().find(|s| s.id == id) {
                        s.models = d.models;
                    }
                    self.assistant.keys_changed();
                }
                Err(e) => self.services_ui.message = Some(e),
            }
        }
        for service in self.cfg.services.clone() {
            service_frame(ui, |ui| self.service_card(ui, &service, list, &ctx));
        }
        if let Some(m) = &self.services_ui.message {
            theme::callout(ui, theme::WARNING, m);
        }
        if ui
            .button("+ Ajouter un service")
            .on_hover_text("passerelle compatible OpenAI ou serveur System One")
            .clicked()
        {
            self.services_ui.dialog = Some(ServiceDialog::add());
        }
        self.service_dialog(&ctx);
        self.service_remove_modal(&ctx);
    }

    fn service_card(
        &mut self,
        ui: &mut egui::Ui,
        service: &ServiceConfig,
        list: &[Usage],
        ctx: &egui::Context,
    ) {
        let usable = |c: Capability| {
            service
                .models
                .iter()
                .filter(|m| !m.refused && m.capability == c)
                .count()
        };
        let (decision, text) = (usable(Capability::Decision), usable(Capability::Text));
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&service.name)
                    .font(theme::semibold(15.0))
                    .color(theme::TEXT),
            );
            chip(ui, protocol_label(service.protocol), theme::TEXT_SUB);
            let plural = |n: usize| if n > 1 { "s" } else { "" };
            match (service.models.is_empty(), decision, text) {
                (true, ..) => theme::pill(ui, theme::TEXT_FAINT, "pas encore essayé"),
                (false, 0, 0) => theme::pill(ui, theme::WARNING, "aucun modèle utilisable"),
                (false, 0, t) => theme::pill(
                    ui,
                    theme::TEXT_SUB,
                    &format!("{t} modèle{} de texte", plural(t)),
                ),
                (false, n, _) => theme::pill(
                    ui,
                    theme::SUCCESS,
                    &format!("{n} modèle{} de décision", plural(n)),
                ),
            };
        });
        let tail = self
            .services_ui
            .tails
            .entry(service.id.clone())
            .or_insert_with(|| secrets::service_key(&service.id).map(|k| secrets::key_tail(&k)))
            .clone();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(&service.base_url)
                    .monospace()
                    .color(theme::TEXT),
            );
            ui.label(theme::sub(match &tail {
                Some(t) => format!("· clé : trousseau, se termine par « {t} »"),
                None => "· aucune clé".to_owned(),
            }));
        });
        if !service.models.is_empty() {
            egui::Grid::new(("service_modeles", &service.id))
                .num_columns(2)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    for m in &service.models {
                        model_name(ui, m);
                        let (text, color) = capability_label(m);
                        ui.label(RichText::new(text).size(12.5).color(color));
                        ui.end_row();
                    }
                });
        }
        let used = served(list, |e| e.service.as_deref() == Some(service.id.as_str()));
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::hint("Sert à"));
            if used.is_empty() {
                ui.label(theme::hint("aucun usage actif"));
            }
            for name in &used {
                chip(ui, name, theme::TEXT);
            }
        });
        if let Sink::Remote(host) = sink_of(&service.base_url) {
            ui.label(theme::hint(format!(
                "Ce qui est envoyé à ce service part vers {host}."
            )));
        }
        let running = self.services_ui.rediscover.contains_key(&service.id);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!running, egui::Button::new("Tester et découvrir"))
                .on_hover_text("liste ses modèles et essaie chacun avec une phrase d'essai")
                .clicked()
            {
                let model = (service.protocol == TriageProtocol::SystemOne)
                    .then(|| service.models.first().map(|m| m.id.clone()))
                    .flatten();
                let slot = spawn_discovery(
                    service.protocol,
                    service.base_url.clone(),
                    None,
                    Some(service.id.clone()),
                    model,
                    ctx,
                );
                self.services_ui.message = None;
                self.services_ui.rediscover.insert(service.id.clone(), slot);
            }
            if running {
                ui.spinner();
            }
            if ui.button("Modifier").clicked() {
                self.services_ui.dialog = Some(ServiceDialog::edit(service));
            }
            if theme::danger_button(ui, true, "Retirer").clicked() {
                self.services_ui.remove = Some(service.id.clone());
            }
        });
    }

    /// Fenêtre « Ajouter un service » / « Modifier le service ».
    fn service_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.services_ui.dialog.take() else {
            return;
        };
        let mut close = false;
        let mut save = false;
        let response = egui::Modal::new(egui::Id::new("service-dialogue")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(if d.editing.is_some() {
                    "Modifier le service"
                } else {
                    "Ajouter un service"
                })
                .font(theme::semibold(16.0))
                .color(theme::TEXT),
            );
            theme::segmented(
                ui,
                &mut d.protocol,
                &[
                    (TriageProtocol::Chat, "Compatible OpenAI", None),
                    (TriageProtocol::SystemOne, "System One", None),
                ],
            );
            egui::Grid::new("service_dialogue_champs")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(theme::sub("Nom"));
                    ui.add(
                        theme::field(&mut d.name)
                            .hint_text("nom affiché")
                            .desired_width(300.0),
                    );
                    ui.end_row();
                    ui.label(theme::sub("Adresse"));
                    ui.add(
                        theme::field(&mut d.base_url)
                            .hint_text("https://…/v1")
                            .desired_width(300.0),
                    );
                    ui.end_row();
                    ui.label(theme::sub("Clé API"));
                    ui.add(
                        theme::field(&mut d.key)
                            .password(true)
                            .hint_text(if d.editing.is_some() {
                                "vide : la clé enregistrée reste"
                            } else {
                                "coller la clé (si le service en demande une)"
                            })
                            .desired_width(300.0),
                    );
                    ui.end_row();
                    if d.protocol == TriageProtocol::SystemOne {
                        ui.label(theme::sub("Modèle"));
                        ui.add(
                            theme::field(&mut d.model)
                                .hint_text("nom du modèle")
                                .desired_width(300.0),
                        );
                        ui.end_row();
                    }
                });
            ui.label(theme::hint(
                "La clé reste dans le trousseau système, jamais dans un fichier. « Tester » \
                 envoie seulement une phrase d'essai.",
            ));
            let result = d.result();
            let testing = d.discovery.is_some() && result.is_none();
            ui.horizontal(|ui| {
                let ready = !d.base_url.trim().is_empty();
                if ui
                    .add_enabled(ready && !testing, egui::Button::new("Tester et découvrir"))
                    .clicked()
                {
                    let key = Some(d.key.trim().to_owned()).filter(|k| !k.is_empty());
                    let model = (d.protocol == TriageProtocol::SystemOne)
                        .then(|| d.model.trim().to_owned());
                    d.discovery = Some(spawn_discovery(
                        d.protocol,
                        d.base_url.trim().to_owned(),
                        key,
                        d.editing.clone(),
                        model,
                        ui.ctx(),
                    ));
                }
                if testing {
                    ui.spinner();
                }
            });
            match &result {
                Some(Ok(found)) => discovery_view(ui, found),
                Some(Err(e)) => theme::callout(ui, theme::ERROR, e),
                None => {}
            }
            theme::callout(
                ui,
                theme::WARNING,
                match d.protocol {
                    TriageProtocol::SystemOne => {
                        "Ce que ce service recevra : le texte de chaque réplique jugée (tri)."
                    }
                    TriageProtocol::Chat => {
                        "Ce que ce service recevra : le texte de chaque réplique jugée (tri), et \
                         s'il sert l'assistant, le texte de la conversation de chaque demande \
                         (fiches, réponse « à dire »)."
                    }
                },
            );
            let unchanged = d
                .original
                .as_ref()
                .is_some_and(|(p, url)| *p == d.protocol && url.trim() == d.base_url.trim());
            let tested = matches!(result, Some(Ok(_)));
            let can_save =
                !d.name.trim().is_empty() && !d.base_url.trim().is_empty() && (tested || unchanged);
            ui.horizontal(|ui| {
                let label = if d.editing.is_some() {
                    "Enregistrer"
                } else {
                    "Ajouter"
                };
                save = theme::primary_button(ui, can_save, label)
                    .on_disabled_hover_text("nom, adresse, puis « Tester et découvrir »")
                    .clicked();
                close = ui.button("Annuler").clicked();
            });
        });
        if save {
            let id = d.editing.clone().unwrap_or_else(|| self.new_service_id());
            let key = d.key.trim();
            let stored = if key.is_empty() {
                Ok(())
            } else {
                secrets::save_service_key(&id, key)
            };
            match stored {
                Err(e) => {
                    self.services_ui.message = Some(format!("trousseau : {e}"));
                    self.services_ui.dialog = Some(d);
                }
                Ok(()) => {
                    let models = match d.result() {
                        Some(Ok(found)) => found.models,
                        _ => self
                            .cfg
                            .services
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| s.models.clone())
                            .unwrap_or_default(),
                    };
                    let service = ServiceConfig {
                        id: id.clone(),
                        name: d.name.trim().to_owned(),
                        protocol: d.protocol,
                        base_url: d.base_url.trim().to_owned(),
                        models,
                    };
                    match self.cfg.services.iter_mut().find(|s| s.id == id) {
                        Some(s) => *s = service,
                        None => self.cfg.services.push(service),
                    }
                    self.services_ui.tails.remove(&id);
                    self.services_ui.message = None;
                    self.assistant.keys_changed();
                }
            }
        } else if !(close || response.should_close()) {
            self.services_ui.dialog = Some(d);
        }
    }

    fn new_service_id(&self) -> String {
        let base = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut n = base;
        while self.cfg.services.iter().any(|s| s.id == format!("s{n:x}")) {
            n += 1;
        }
        format!("s{n:x}")
    }

    /// « Retirer le service ? » : sa clé quitte le trousseau ; le tri et
    /// l'assistant qui s'en servent gardent leur choix et disent pourquoi il
    /// ne peut plus servir.
    fn service_remove_modal(&mut self, ctx: &egui::Context) {
        let Some(id) = self.services_ui.remove.clone() else {
            return;
        };
        let Some(name) = self
            .cfg
            .services
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
        else {
            self.services_ui.remove = None;
            return;
        };
        let a = &self.cfg.assistant;
        let is = |s: Option<&String>| s.map(String::as_str) == Some(id.as_str());
        let used = is(a.triage.service.as_ref())
            || is(a.triage.backup.as_ref().and_then(|b| b.service.as_ref()));
        let text_used = is(a.service.as_ref())
            || is(a.backup_service.as_ref())
            || (a.per_mode && is(a.ask_service.as_ref()));
        let recap_used = is(a.recap_service.as_ref());
        let response = egui::Modal::new(egui::Id::new("retirer-service")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(format!("Retirer « {name} » ?"))
                    .font(theme::semibold(16.0))
                    .color(theme::TEXT),
            );
            ui.label(theme::sub("Sa clé sera retirée du trousseau système."));
            if used {
                ui.label(
                    theme::hint(
                        "Le tri s'en sert : ton choix restera, et ce serveur ne répondra plus \
                         jusqu'à ce que tu en choisisses un autre.",
                    )
                    .color(theme::WARNING),
                );
            }
            if text_used {
                ui.label(
                    theme::hint(
                        "L'assistant s'en sert pour le texte : ton choix restera ; le secours \
                         prendra le relais s'il y en a un, sinon l'assistant ne démarrera pas \
                         jusqu'à ce que tu choisisses un autre modèle.",
                    )
                    .color(theme::WARNING),
                );
            }
            if recap_used {
                ui.label(
                    theme::hint(
                        "Les résumés et les questions s'en servent : ton choix restera ; le \
                         secours prendra le relais s'il y en a un.",
                    )
                    .color(theme::WARNING),
                );
            }
            ui.horizontal(|ui| {
                let remove = theme::danger_button(ui, true, "Retirer").clicked();
                let cancel = ui.button("Annuler").clicked();
                (remove, cancel)
            })
            .inner
        });
        let (remove, cancel) = response.inner;
        if remove {
            match secrets::delete_service_key(&id) {
                Ok(()) => {
                    self.cfg.services.retain(|s| s.id != id);
                    self.services_ui.tails.remove(&id);
                    self.services_ui.rediscover.remove(&id);
                    self.assistant.keys_changed();
                }
                Err(e) => self.services_ui.message = Some(format!("trousseau : {e}")),
            }
        }
        if remove || cancel || response.should_close() {
            self.services_ui.remove = None;
        }
    }

    fn local_models_table(&mut self, ui: &mut egui::Ui, list: &[Usage]) {
        // Fichiers de voxbridge seulement (pas ceux d'un autre programme).
        let total: u64 = LOCAL_MODELS
            .iter()
            .filter(|&&m| self.local_models.present(m))
            .filter_map(|m| m.sizes().map(|(_, disk)| disk))
            .sum();
        ui.label(theme::hint(format!(
            "≈ {} sur le disque · rien n'est envoyé",
            human_size(total)
        )));
        egui::Grid::new("options_modeles_locaux")
            .num_columns(4)
            .spacing([16.0, 10.0])
            .striped(true)
            .show(ui, |ui| {
                for h in ["Modèle", "Sert à", "Taille", ""] {
                    ui.label(theme::hint(h));
                }
                ui.end_row();
                for model in LOCAL_MODELS {
                    ui.label(
                        RichText::new(title(model))
                            .font(theme::semibold(14.0))
                            .color(theme::TEXT),
                    );
                    let used = served(list, |e| e.parts.contains(&model.part()));
                    if used.is_empty() {
                        ui.label(theme::hint("aucun usage actif"));
                    } else {
                        ui.label(theme::sub(used.join(", ")));
                    }
                    ui.label(theme::sub(
                        model
                            .sizes()
                            .map_or("—".to_owned(), |(_, disk)| human_size(disk)),
                    ));
                    self.local_model_row(ui, model);
                    ui.end_row();
                }
            });
    }
}

fn usages_table(ui: &mut egui::Ui, list: &[Usage]) {
    egui::Grid::new("options_usages")
        .num_columns(4)
        .spacing([16.0, 8.0])
        .striped(true)
        .show(ui, |ui| {
            for h in ["Usage", "Choix", "Secours", "Données"] {
                ui.label(theme::hint(h));
            }
            ui.end_row();
            for u in list {
                let dim = |text: String| {
                    if u.active {
                        RichText::new(text).color(theme::TEXT)
                    } else {
                        RichText::new(text).color(theme::TEXT_FAINT)
                    }
                };
                let name = if u.active {
                    u.name.to_owned()
                } else {
                    format!("{} (désactivé)", u.name)
                };
                ui.label(dim(name).color(if u.active {
                    theme::TEXT_SUB
                } else {
                    theme::TEXT_FAINT
                }));
                ui.label(dim(u.choice.label.clone()));
                let backups: Vec<&str> = u.backups.iter().map(|b| b.label.as_str()).collect();
                ui.label(theme::sub(if backups.is_empty() {
                    "—".to_owned()
                } else {
                    backups.join(", puis ")
                }));
                let (text, color) = sink_text(&u.choice.sink);
                let color = if u.active { color } else { theme::TEXT_FAINT };
                ui.label(RichText::new(text).color(color));
                ui.end_row();
            }
        });
}
