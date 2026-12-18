//! Onglet « Options » : ce qui fait tourner voxbridge. Services en ligne
//! (clé Gemini), modèles sur cette machine (Télécharger, Supprimer) et, pour
//! chaque fonction, le moteur choisi, ses secours et où partent les données
//! (`voxbridge_core::usages`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use voxbridge_core::config::{
    Capability, HibikiWeights, InterfaceLanguage, LocalVoice, ServiceConfig, ServiceModel,
    TriageProtocol,
};
use voxbridge_core::usages::{self, Sink, Usage, sink_of};
use voxbridge_fetch::human_size;
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::local_models::LocalModel;
use super::text_models::fold;
use crate::assistant::triage::{self, DISCOVER_MAX, Discovery};
use crate::i18n::{self, tr};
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
    /// Liste des modèles de chaque carte, par identifiant.
    lists: HashMap<String, ModelList>,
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
    /// Type, adresse et clé de cette découverte : un changement l'annule.
    asked: (TriageProtocol, String, String),
    list: ModelList,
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
            asked: Default::default(),
            list: ModelList::default(),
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
            asked: Default::default(),
            list: ModelList::default(),
            original: Some((s.protocol, s.base_url.clone())),
        }
    }

    /// Type, adresse et clé saisis.
    fn access(&self) -> (TriageProtocol, String, String) {
        (
            self.protocol,
            self.base_url.trim().to_owned(),
            self.key.trim().to_owned(),
        )
    }

    /// Le service modifié répond toujours à la même adresse, dans le même
    /// format.
    fn unchanged(&self) -> bool {
        self.original
            .as_ref()
            .is_some_and(|(p, url)| *p == self.protocol && url.trim() == self.base_url.trim())
    }

    fn result(&self) -> Option<Result<Discovery, String>> {
        self.discovery.as_ref().and_then(|d| d.lock().ok()?.clone())
    }
}

/// Lance une découverte dans son fil ; `key` absente : celle du service `id`.
/// `known` : essais déjà faits, repris.
fn spawn_discovery(
    protocol: TriageProtocol,
    base_url: String,
    key: Option<String>,
    id: Option<String>,
    model: Option<String>,
    known: Vec<ServiceModel>,
    ctx: &egui::Context,
) -> DiscoverySlot {
    let slot = DiscoverySlot::default();
    let (out, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let same_key = key.is_none();
        let key = key.or_else(|| id.as_deref().and_then(secrets::service_key));
        let mut result = triage::discover(protocol, &base_url, key.as_deref(), model.as_deref());
        if let Ok(d) = &mut result {
            triage::keep_trials(&mut d.models, &known, same_key);
        }
        if let Ok(mut r) = out.lock() {
            *r = Some(result);
        }
        ctx.request_repaint();
    });
    slot
}

fn capability_label(m: &ServiceModel) -> (String, egui::Color32) {
    if m.refused {
        let text = match m.short_error() {
            "" => "refusé pour cette clé",
            why => why,
        };
        return (text.to_owned(), theme::ERROR);
    }
    match m.capability {
        Capability::Decision => ("décision".into(), theme::SUCCESS),
        Capability::Text => ("texte".into(), theme::SUCCESS),
        Capability::Unknown if !m.error.is_empty() => (
            format!("pas de réponse : {}", m.short_error()),
            theme::WARNING,
        ),
        Capability::Unknown => ("pas essayé".into(), theme::TEXT_FAINT),
    }
}

/// Hauteur d'une ligne de la liste des modèles.
const MODEL_ROW: f32 = 26.0;

/// Hauteur de la fenêtre d'ajout sans la liste des modèles.
const DIALOG_REST: f32 = 590.0;

/// Essai d'un modèle en cours : vide tant qu'il tourne.
type TrialSlot = Arc<Mutex<Option<ServiceModel>>>;

/// Liste des modèles d'un service : recherche, et essais demandés un par un.
#[derive(Default)]
struct ModelList {
    query: String,
    trials: HashMap<String, TrialSlot>,
}

impl ModelList {
    /// Note dans `models` les essais finis ; vrai s'il y en a eu.
    fn collect(&mut self, models: &mut [ServiceModel]) -> bool {
        let before = self.trials.len();
        self.trials.retain(|id, slot| {
            let Some(done) = slot.lock().ok().and_then(|s| s.clone()) else {
                return true;
            };
            if let Some(m) = models.iter_mut().find(|m| m.id == *id) {
                *m = done;
            }
            false
        });
        self.trials.len() < before
    }

    /// Affiche `models` sur `height` au plus ; renvoie ce qui a été cliqué.
    /// `brief` : une longue liste ne montre que les modèles déjà essayés, tant
    /// qu'on ne cherche rien ; ceux-là peuvent en être retirés.
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        salt: impl egui::AsIdSalt,
        models: &[ServiceModel],
        height: f32,
        brief: bool,
    ) -> Option<RowAction> {
        let long = models.len() > DISCOVER_MAX;
        let removable = long && brief;
        if long {
            ui.add(
                theme::field(&mut self.query)
                    .hint_text(format!("chercher parmi {} modèles", models.len()))
                    .desired_width(300.0),
            );
        } else {
            self.query.clear();
        }
        let shown = matching(models, &self.query, long && brief);
        if shown.is_empty() {
            ui.label(theme::hint(if self.query.trim().is_empty() {
                "Aucun modèle essayé : cherche celui que tu veux, puis « Essayer ».".to_owned()
            } else {
                format!("aucun modèle ne correspond à « {} »", self.query.trim())
            }));
            return None;
        }
        let mut wanted = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            egui::ScrollArea::vertical()
                .id_salt(salt)
                .max_height(height)
                // Dans la page qui défile, egui la bornerait à la place encore
                // visible (deux lignes en bas de fenêtre) : `height` au moins,
                // réduite au contenu.
                .min_scrolled_height(height)
                .auto_shrink([false, true])
                .show_rows(ui, MODEL_ROW, shown.len(), |ui, rows| {
                    for m in &shown[rows] {
                        let trying = self.trials.contains_key(&m.id);
                        if let Some(action) = model_row(ui, m, trying, removable) {
                            wanted = Some(action);
                        }
                    }
                });
        });
        wanted
    }

    /// Essaie `m` dans son fil ; `key` absente : celle du service `id`.
    fn start(
        &mut self,
        protocol: TriageProtocol,
        base_url: &str,
        key: Option<String>,
        id: Option<String>,
        m: ServiceModel,
        ctx: &egui::Context,
    ) {
        let slot = TrialSlot::default();
        self.trials.insert(m.id.clone(), slot.clone());
        let (base_url, ctx) = (base_url.trim().to_owned(), ctx.clone());
        std::thread::spawn(move || {
            let key = key.or_else(|| id.as_deref().and_then(secrets::service_key));
            let done = triage::try_model(protocol, &base_url, key.as_deref(), &m);
            if let Ok(mut s) = slot.lock() {
                *s = Some(done);
            }
            ctx.request_repaint();
        });
    }
}

/// Modèles dont le nom ou un alias contient chaque mot de `query`, les essayés
/// d'abord (utilisables, puis en échec) ; `tried_only` : sans recherche, eux
/// seuls.
fn matching<'a>(
    models: &'a [ServiceModel],
    query: &str,
    tried_only: bool,
) -> Vec<&'a ServiceModel> {
    let query = fold(query);
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut shown: Vec<&ServiceModel> = models
        .iter()
        .filter(|m| {
            if words.is_empty() {
                return !tried_only || m.tried();
            }
            let names = fold(&format!("{} {}", m.id, m.aliases.join(" ")));
            words.iter().all(|w| names.contains(w))
        })
        .collect();
    shown.sort_by_key(|m| (!m.tried(), !usable(m)));
    shown
}

/// Le modèle a répondu au dernier essai.
fn usable(m: &ServiceModel) -> bool {
    !m.refused && m.capability != Capability::Unknown
}

/// Clic sur une ligne de la liste des modèles.
enum RowAction {
    Try(ServiceModel),
    /// Oublier l'essai : le modèle quitte la liste courte et les choix des
    /// usages ; une recherche puis « Essayer » le remet.
    Forget(String),
}

/// Le modèle tel que listé par le service, sans essai.
fn forgotten(m: &ServiceModel) -> ServiceModel {
    ServiceModel {
        id: m.id.clone(),
        aliases: m.aliases.clone(),
        ..ServiceModel::default()
    }
}

/// Un modèle : nom, alias, ce qu'il sait faire ou pourquoi il n'a pas répondu
/// (détail au survol), « Essayer » s'il n'a pas répondu et, `removable`,
/// « Retirer » s'il a été essayé.
fn model_row(
    ui: &mut egui::Ui,
    m: &ServiceModel,
    trying: bool,
    removable: bool,
) -> Option<RowAction> {
    let size = egui::vec2(ui.available_width(), MODEL_ROW);
    let right = egui::Layout::right_to_left(egui::Align::Center);
    ui.allocate_ui_with_layout(size, right, |ui| {
        ui.set_min_height(MODEL_ROW);
        let mut clicked = None;
        if trying {
            ui.spinner();
        } else {
            if removable
                && m.tried()
                && ui
                    .small_button("Retirer")
                    .on_hover_text(
                        "le retire de cette liste et des choix des usages ; \
                         une recherche puis « Essayer » le remet",
                    )
                    .clicked()
            {
                clicked = Some(RowAction::Forget(m.id.clone()));
            }
            if !usable(m)
                && ui
                    .small_button("Essayer")
                    .on_hover_text("un appel, avec une phrase d'essai")
                    .clicked()
            {
                clicked = Some(RowAction::Try(m.clone()));
            }
            let (text, color) = capability_label(m);
            let label = ui.label(RichText::new(text).size(12.5).color(color));
            if !m.error.is_empty() {
                label.on_hover_text(&m.error);
            }
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let name = RichText::new(&m.id).monospace().color(theme::TEXT);
            ui.add(egui::Label::new(name).truncate());
            let alias = match m.aliases.as_slice() {
                [] => return,
                [one] => format!("alias {one}"),
                [first, rest @ ..] => format!("alias {first} et {} autres", rest.len()),
            };
            ui.add(egui::Label::new(theme::hint(alias)).truncate())
                .on_hover_text(m.aliases.join("\n"));
        });
        clicked
    })
    .inner
}

fn protocol_label(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => "compatible OpenAI",
        TriageProtocol::Anthropic => "compatible Anthropic",
        TriageProtocol::SystemOne => "System One",
    }
}

fn protocol_name(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => "Compatible OpenAI",
        TriageProtocol::Anthropic => "Compatible Anthropic",
        TriageProtocol::SystemOne => "System One",
    }
}

/// Ce que le type choisi attend, sous la liste déroulante.
fn protocol_help(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => {
            "Le format le plus répandu : les demandes vont à <adresse>/chat/completions."
        }
        TriageProtocol::Anthropic => {
            "Les demandes vont à <adresse>/messages. Modèles de texte seulement."
        }
        TriageProtocol::SystemOne => {
            "Serveur d'un modèle de décision (tri) : <adresse>/systemone, sans liste de modèles."
        }
    }
}

/// Ce que la découverte n'a pas essayé.
fn discovery_notes(ui: &mut egui::Ui, d: &Discovery) {
    if d.untested > 0 {
        ui.label(theme::hint(format!(
            "{} modèles annoncés : chaque essai est un appel, aucun n'est fait d'office. Essaie \
             ceux que tu veux utiliser ; un modèle n'est vérifié avec ta clé qu'à son essai.",
            d.untested
        )));
    }
    if d.without_chat > 0 {
        ui.label(theme::hint(format!(
            "{} écartés : ils ne conversent pas en direct d'après le service (plongements, \
             images, voix, traitement différé…).",
            d.without_chat
        )));
    }
}

/// Modèles locaux, dans l'ordre de la page.
const LOCAL_MODELS: [LocalModel; 19] = [
    LocalModel::Asr(AsrModel::Cohere),
    LocalModel::Asr(AsrModel::CohereNano),
    LocalModel::Asr(AsrModel::Nemotron),
    LocalModel::Voice(LocalVoice::Pocket),
    LocalModel::PocketLanguage(Language::English),
    LocalModel::PocketLanguage(Language::German),
    LocalModel::PocketLanguage(Language::Spanish),
    LocalModel::PocketLanguage(Language::Italian),
    LocalModel::PocketLanguage(Language::Portuguese),
    LocalModel::PocketLanguage(Language::Dutch),
    LocalModel::Voice(LocalVoice::Siwis),
    LocalModel::Asr(AsrModel::Speakers),
    LocalModel::Asr(AsrModel::Diarizer),
    LocalModel::Asr(AsrModel::Silero),
    LocalModel::Hibiki(HibikiWeights::Q8),
    LocalModel::Hibiki(HibikiWeights::Q6k),
    LocalModel::HyMt3,
    LocalModel::D3Mini,
    LocalModel::LlamaCpp,
];

/// Nom court, pour le tableau.
fn title(model: LocalModel) -> String {
    match model {
        LocalModel::Hibiki(w) => w.label().to_owned(),
        LocalModel::Voice(LocalVoice::Pocket) => "Voix Pocket · français".into(),
        LocalModel::Voice(v) => format!("Voix {}", v.label()),
        LocalModel::PocketLanguage(l) => format!("Voix Pocket · {}", l.label()),
        LocalModel::PocketVoice(l, v) => format!(
            "Voix Pocket {} · {}",
            voxbridge_pocket::voice_label(v),
            l.label()
        ),
        LocalModel::Asr(AsrModel::Nemotron) => "Nemotron 3.5".into(),
        LocalModel::Asr(AsrModel::Cohere) => "Cohere Transcribe 2.0".into(),
        LocalModel::Asr(AsrModel::CohereNano) => "Cohere Transcribe 2.0 Nano (direct)".into(),
        LocalModel::Asr(AsrModel::Silero) => "Silero (détection de la parole)".into(),
        LocalModel::Asr(AsrModel::Speakers) => "TitaNet small (empreinte de voix)".into(),
        LocalModel::Asr(AsrModel::Diarizer) => "Nemotron 3 Diarization (suivi des voix)".into(),
        LocalModel::D3Mini => "d3-mini (tri de l'assistant)".into(),
        LocalModel::HyMt3 => "Hy-MT3 1.8B (traduction des sous-titres)".into(),
        LocalModel::LlamaCpp => "llama.cpp (serveur de d3-mini et Hy-MT3)".into(),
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
        theme::section(ui, tr("Interface", "Interface", "界面"));
        self.interface_language(ui);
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

    /// Langue de l'interface : celle du système, ou forcée.
    fn interface_language(&mut self, ui: &mut egui::Ui) {
        let system = i18n::resolve(InterfaceLanguage::Auto, |n| std::env::var(n).ok());
        let label = |choice: InterfaceLanguage| match choice {
            InterfaceLanguage::Auto => {
                let name = system.native_name();
                tr(
                    format!("Celle du système ({name})"),
                    format!("System language ({name})"),
                    format!("跟随系统（{name}）"),
                )
            }
            InterfaceLanguage::Fr => i18n::Ui::Fr.native_name().to_owned(),
            InterfaceLanguage::En => i18n::Ui::En.native_name().to_owned(),
            InterfaceLanguage::Zh => i18n::Ui::Zh.native_name().to_owned(),
        };
        let current = self.cfg.interface.language;
        let mut chosen = current;
        ui.horizontal(|ui| {
            ui.label(theme::sub(tr("Langue", "Language", "语言")));
            let combo = egui::ComboBox::from_id_salt("langue_interface")
                .selected_text(label(current))
                .show_ui(ui, |ui| {
                    for choice in InterfaceLanguage::ALL {
                        ui.selectable_value(&mut chosen, choice, label(choice));
                    }
                });
            // Le nom du chinois s'écrit en chinois : la police avant la liste.
            if combo.response.hovered() || combo.inner.is_some() {
                theme::need_cjk(ui.ctx());
            }
        });
        if chosen != current {
            self.cfg.interface.language = chosen;
            if i18n::apply(chosen) == i18n::Ui::Zh {
                theme::need_cjk(ui.ctx());
            }
        }
        ui.label(theme::hint(tr(
            "Les pages refaites suivent cette langue ; les autres restent en français pour l'instant.",
            "Redesigned pages follow this language; the others stay in French for now.",
            "已重新设计的页面使用此语言；其他页面暂时仍为法语。",
        )));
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
                Ok(mut d) => {
                    if let Some(s) = self.cfg.services.iter_mut().find(|s| s.id == id) {
                        // Essais finis pendant la découverte.
                        triage::keep_trials(&mut d.models, &s.models, true);
                        s.models = d.models;
                    }
                    self.assistant.keys_changed();
                }
                Err(e) => self.services_ui.message = Some(e),
            }
        }
        for s in &mut self.cfg.services {
            if let Some(list) = self.services_ui.lists.get_mut(&s.id)
                && list.collect(&mut s.models)
            {
                self.assistant.keys_changed();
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
            .on_hover_text("compatible OpenAI, compatible Anthropic ou System One")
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
                (false, 0, 0) if !service.models.iter().any(ServiceModel::tried) => {
                    theme::pill(ui, theme::WARNING, "modèles à essayer")
                }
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
            let list = self
                .services_ui
                .lists
                .entry(service.id.clone())
                .or_default();
            let salt = ("service_modeles", &service.id);
            match list.show(ui, salt, &service.models, 220.0, true) {
                Some(RowAction::Try(m)) => {
                    let id = Some(service.id.clone());
                    list.start(service.protocol, &service.base_url, None, id, m, ctx);
                }
                Some(RowAction::Forget(model)) => {
                    if let Some(m) = self
                        .cfg
                        .services
                        .iter_mut()
                        .find(|s| s.id == service.id)
                        .and_then(|s| s.models.iter_mut().find(|m| m.id == model))
                    {
                        *m = forgotten(m);
                    }
                    self.assistant.keys_changed();
                }
                None => {}
            }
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
                .on_hover_text(
                    "liste ses modèles ; s'il y en a peu, essaie chacun avec une phrase d'essai",
                )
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
                    Vec::new(),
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
            // Petite fenêtre : le contenu défile, les boutons restent visibles.
            let room = ui.ctx().content_rect().height() - 220.0;
            egui::ScrollArea::vertical()
                .max_height(room)
                .show(ui, |ui| {
                    egui::Grid::new("service_dialogue_champs")
                        .num_columns(2)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label(theme::sub("Type"));
                            egui::ComboBox::from_id_salt("service_dialogue_type")
                                .width(300.0)
                                .selected_text(protocol_name(d.protocol))
                                .show_ui(ui, |ui| {
                                    for p in [
                                        TriageProtocol::Chat,
                                        TriageProtocol::Anthropic,
                                        TriageProtocol::SystemOne,
                                    ] {
                                        ui.selectable_value(&mut d.protocol, p, protocol_name(p));
                                    }
                                });
                            ui.end_row();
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
                    ui.label(theme::hint(protocol_help(d.protocol)));
                    ui.label(theme::hint(
                "La clé reste dans le trousseau système, jamais dans un fichier. « Tester » \
                 envoie seulement une phrase d'essai.",
            ));
                    if d.discovery.is_some() && d.asked != d.access() {
                        d.discovery = None;
                        d.list = ModelList::default();
                    }
                    if let Some(slot) = &d.discovery
                        && let Ok(mut found) = slot.lock()
                        && let Some(Ok(found)) = found.as_mut()
                    {
                        d.list.collect(&mut found.models);
                    }
                    let result = d.result();
                    let testing = d.discovery.is_some() && result.is_none();
                    ui.horizontal(|ui| {
                        let ready = !d.base_url.trim().is_empty();
                        if ui
                            .add_enabled(
                                ready && !testing,
                                egui::Button::new("Tester et découvrir"),
                            )
                            .clicked()
                        {
                            let key = Some(d.key.trim().to_owned()).filter(|k| !k.is_empty());
                            let model = (d.protocol == TriageProtocol::SystemOne)
                                .then(|| d.model.trim().to_owned());
                            // Même adresse et même format : les essais faits restent.
                            let known = d
                                .editing
                                .as_ref()
                                .filter(|_| d.unchanged())
                                .and_then(|id| self.cfg.services.iter().find(|s| s.id == *id))
                                .map(|s| s.models.clone())
                                .unwrap_or_default();
                            d.asked = d.access();
                            d.list = ModelList::default();
                            d.discovery = Some(spawn_discovery(
                                d.protocol,
                                d.base_url.trim().to_owned(),
                                key,
                                d.editing.clone(),
                                model,
                                known,
                                ui.ctx(),
                            ));
                        }
                        if testing {
                            ui.spinner();
                        }
                    });
                    match &result {
                        Some(Ok(found)) => {
                            // Le reste de la fenêtre doit tenir à l'écran, boutons compris.
                            let height =
                                (ui.ctx().content_rect().height() - DIALOG_REST).clamp(80.0, 300.0);
                            let salt = "service_dialogue_modeles";
                            if let Some(RowAction::Try(m)) =
                                d.list.show(ui, salt, &found.models, height, false)
                            {
                                let (protocol, url, key) = d.access();
                                let key = Some(key).filter(|k| !k.is_empty());
                                d.list
                                    .start(protocol, &url, key, d.editing.clone(), m, ui.ctx());
                            }
                            discovery_notes(ui, found);
                        }
                        Some(Err(e)) => theme::callout(ui, theme::ERROR, e),
                        None => {}
                    }
                });
            theme::callout(
                ui,
                theme::WARNING,
                match d.protocol {
                    TriageProtocol::SystemOne => {
                        "Ce que ce service recevra : le texte de chaque réplique jugée (tri)."
                    }
                    TriageProtocol::Anthropic => {
                        "Ce que ce service recevra, si tu choisis un de ses modèles : le texte de \
                         la conversation de chaque demande (fiches, réponse « à dire », résumé, \
                         question)."
                    }
                    TriageProtocol::Chat => {
                        "Ce que ce service recevra : le texte de chaque réplique jugée (tri), et \
                         s'il sert l'assistant, le texte de la conversation de chaque demande \
                         (fiches, réponse « à dire », résumé, question)."
                    }
                },
            );
            let unchanged = d.unchanged();
            let tested = matches!(d.result(), Some(Ok(_)));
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
                    self.services_ui.lists.remove(&id);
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
        let text_used = is(a.service.as_ref()) || (a.per_mode && is(a.ask_service.as_ref()));
        // Seulement le secours : c'est lui qui disparaît.
        let backup_only = !text_used && is(a.backup_service.as_ref());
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
            if backup_only {
                ui.label(
                    theme::hint(
                        "Il sert de secours à l'assistant : il n'y aura plus de secours jusqu'à \
                         ce que tu en choisisses un autre.",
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
        // Les deux variantes de Hibiki partagent des fichiers : comptés une fois.
        let mut hibiki_seen = false;
        let present: Vec<LocalModel> = LOCAL_MODELS
            .into_iter()
            .filter(|&m| self.local_models.present(m))
            .collect();
        let total: u64 = present
            .into_iter()
            .filter_map(|m| match m {
                LocalModel::Hibiki(w) if hibiki_seen => Some(crate::weights_dl::removable_size(w)),
                LocalModel::Hibiki(_) => {
                    hibiki_seen = true;
                    m.sizes().map(|(_, disk)| disk)
                }
                // Toutes les voix téléchargées de la langue.
                LocalModel::PocketLanguage(_) => Some(self.local_models.removable(m)),
                _ => m.sizes().map(|(_, disk)| disk),
            })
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
                    let used = served(list, |e| model.parts().iter().any(|p| e.parts.contains(p)));
                    if used.is_empty() {
                        ui.label(theme::hint("aucun usage actif"));
                    } else {
                        ui.label(theme::sub(used.join(", ")));
                    }
                    let size = match model {
                        LocalModel::PocketLanguage(_) if self.local_models.present(model) => {
                            Some(self.local_models.removable(model))
                        }
                        _ => model.sizes().map(|(_, disk)| disk),
                    };
                    ui.label(theme::sub(size.map_or("—".to_owned(), human_size)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_is_searched_and_shows_tried_models_first() {
        let model = |id: &str| ServiceModel {
            id: id.into(),
            ..ServiceModel::default()
        };
        let models = [
            model("acme/petit"),
            ServiceModel {
                error: "HTTP 500".into(),
                ..model("acme/grand")
            },
            ServiceModel {
                capability: Capability::Text,
                ..model("autre/moyen")
            },
        ];
        let ids = |query: &str, tried_only: bool| -> Vec<&str> {
            matching(&models, query, tried_only)
                .iter()
                .map(|m| m.id.as_str())
                .collect()
        };
        assert_eq!(ids("", false), ["autre/moyen", "acme/grand", "acme/petit"]);
        assert_eq!(ids("", true), ["autre/moyen", "acme/grand"]);
        // Une recherche porte sur tous, essayés ou non.
        assert_eq!(ids("PETIT acme", true), ["acme/petit"]);
        assert!(ids("absent", false).is_empty());
    }

    #[test]
    fn a_removed_model_is_no_longer_tried_but_keeps_its_aliases() {
        let m = ServiceModel {
            id: "acme/grand".into(),
            capability: Capability::Text,
            aliases: vec!["grand".into()],
            refused: true,
            error: "HTTP 429 : quota".into(),
        };
        let f = forgotten(&m);
        assert!(!f.tried());
        assert_eq!(
            (f.id.as_str(), f.aliases.as_slice()),
            ("acme/grand", &["grand".to_owned()][..])
        );
    }
}
