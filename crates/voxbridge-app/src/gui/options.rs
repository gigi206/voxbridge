//! Services en ligne ajoutés par l'utilisateur (compatibles OpenAI ou
//! Anthropic, System One) sur la page « Modèles et services » : leur bloc,
//! la fenêtre d'ajout ou de modification (« Tester et lire ses modèles »), la
//! liste de leurs modèles avec ses essais, leur retrait.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Layout, RichText};
use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};
use voxbridge_core::usages::{Sink, Usage, sink_of};

use super::VoxApp;
use super::models_page::{block, line, unused, used_by};
use super::text_models::fold;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::secrets;
use crate::services::discovery::{self, DISCOVER_MAX, Discovery};
use crate::theme::{self, pal, regular};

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
    /// Modification : une clé est enregistrée (champ vide = elle reste).
    has_key: bool,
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
            has_key: false,
        }
    }

    fn edit(s: &ServiceConfig, has_key: bool) -> Self {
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
            has_key,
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
        let mut result = discovery::discover(protocol, &base_url, key.as_deref(), model.as_deref());
        if let Ok(d) = &mut result {
            discovery::keep_trials(&mut d.models, &known, same_key);
        }
        if let Ok(mut r) = out.lock() {
            *r = Some(result);
        }
        ctx.request_repaint();
    });
    slot
}

/// Ce que le modèle sait faire d'après son dernier essai, ou pourquoi il n'a
/// pas répondu ; sa couleur.
fn capability_label(m: &ServiceModel) -> (String, egui::Color32) {
    let p = pal();
    if m.refused {
        let text = match m.short_error() {
            "" => tr(
                "refusé pour cette clé",
                "refused for this key",
                "此密钥被拒绝",
            ),
            why => why,
        };
        return (text.to_owned(), p.warn);
    }
    match m.capability {
        Capability::Decision => (
            tr("tri et texte", "triage and text", "筛选与文本").into(),
            p.local,
        ),
        Capability::Text => (tr("texte", "text", "文本").into(), p.local),
        Capability::Transcription => (tr("écoute", "listening", "语音识别").into(), p.local),
        Capability::Speech => {
            let text = match m.voices.len() {
                0 => tr("voix", "voice", "语音").into(),
                n => tr(
                    format!("voix ({n} au choix)"),
                    format!("voice ({n} to choose from)"),
                    format!("语音（{n} 种可选）"),
                ),
            };
            (text, p.local)
        }
        Capability::Unknown if !m.error.is_empty() => (
            tr(
                format!("pas de réponse : {}", m.short_error()),
                format!("no answer: {}", m.short_error()),
                format!("无响应：{}", m.short_error()),
            ),
            p.warn,
        ),
        Capability::Unknown => (tr("pas essayé", "not tried", "未测试").into(), p.faint),
    }
}

/// Hauteur d'une ligne de la liste des modèles.
const MODEL_ROW: f32 = 30.0;

/// Hauteur de la fenêtre d'ajout hors de sa partie qui défile (titre,
/// encadré, boutons, marges).
const DIALOG_FRAME: f32 = 240.0;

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
        let p = pal();
        let long = models.len() > DISCOVER_MAX;
        let removable = long && brief;
        if long {
            let n = models.len();
            ui.add(
                theme::field(&mut self.query)
                    .hint_text(tr(
                        format!("Chercher parmi {n} modèles"),
                        format!("Search among {n} models"),
                        format!("在 {n} 个模型中搜索"),
                    ))
                    .desired_width(ui.available_width().min(360.0)),
            );
        } else {
            self.query.clear();
        }
        let shown = matching(models, &self.query, long && brief);
        if shown.is_empty() {
            let query = self.query.trim().to_owned();
            let text = if query.is_empty() {
                tr(
                    "Aucun modèle essayé : cherchez celui que vous voulez, puis « Essayer ».",
                    "No model tried yet: search for the one you want, then “Try”.",
                    "尚未测试任何模型：请搜索所需模型，然后点击“测试”。",
                )
                .to_owned()
            } else {
                tr(
                    format!("Aucun modèle ne correspond à « {query} »."),
                    format!("No model matches “{query}”."),
                    format!("没有与“{query}”匹配的模型。"),
                )
            };
            ui.label(RichText::new(text).font(regular(12.8)).color(p.sub));
            return None;
        }
        let mut wanted = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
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
            let done = discovery::try_model(protocol, &base_url, key.as_deref(), &m);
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
    let p = pal();
    let size = egui::vec2(ui.available_width(), MODEL_ROW);
    let right = Layout::right_to_left(Align::Center);
    ui.allocate_ui_with_layout(size, right, |ui| {
        ui.set_min_height(MODEL_ROW);
        ui.spacing_mut().item_spacing.x = 8.0;
        let mut clicked = None;
        if trying {
            ui.spinner();
            ui.label(
                RichText::new(tr("essai…", "trying…", "测试中…"))
                    .font(regular(12.5))
                    .color(p.sub),
            );
        } else {
            if removable
                && m.tried()
                && kit::button(ui, "", tr("Retirer", "Remove", "移除"), Button::Small, true)
                    .on_hover_text(tr(
                        "Le retire de cette liste et des choix des activités ; une recherche puis « Essayer » le remet.",
                        "Removes it from this list and from the activities' choices; a search then “Try” brings it back.",
                        "从此列表和各功能的选项中移除；搜索后点击“测试”即可恢复。",
                    ))
                    .clicked()
            {
                clicked = Some(RowAction::Forget(m.id.clone()));
            }
            if !usable(m)
                && kit::button(ui, "", tr("Essayer", "Try", "测试"), Button::Small, true)
                    .on_hover_text(tr(
                        "Relit la liste du service, qui dit les modèles d'écoute et de voix ; \
                         sinon un appel avec une phrase d'essai.",
                        "Reads the service's list again, which tells listening and voice models \
                         apart; otherwise one call with a test sentence.",
                        "重新读取服务的模型列表（其中标明语音识别和语音模型）；否则调用一次服务，\
                         发送一句测试语句。",
                    ))
                    .clicked()
            {
                clicked = Some(RowAction::Try(m.clone()));
            }
            let (text, color) = capability_label(m);
            let label = ui.label(RichText::new(text).font(regular(12.5)).color(color));
            if !m.error.is_empty() {
                label.on_hover_text(&m.error);
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let name = RichText::new(&m.id).font(regular(13.5)).color(p.text);
            ui.add(egui::Label::new(name).truncate());
            let alias = match m.aliases.as_slice() {
                [] => return,
                [one] => tr(
                    format!("alias {one}"),
                    format!("alias {one}"),
                    format!("别名 {one}"),
                ),
                [first, rest @ ..] => {
                    let n = rest.len();
                    tr(
                        format!("alias {first} et {n} autres"),
                        format!("alias {first} and {n} more"),
                        format!("别名 {first} 等 {n} 个"),
                    )
                }
            };
            ui.add(egui::Label::new(RichText::new(alias).font(regular(12.0)).color(p.faint)).truncate())
                .on_hover_text(m.aliases.join("\n"));
        });
        clicked
    })
    .inner
}

/// « Compatible OpenAI », « Compatible Anthropic », « System One ».
fn protocol_name(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => tr("Compatible OpenAI", "OpenAI-compatible", "兼容 OpenAI"),
        TriageProtocol::Anthropic => tr(
            "Compatible Anthropic",
            "Anthropic-compatible",
            "兼容 Anthropic",
        ),
        TriageProtocol::SystemOne => "System One",
    }
}

/// Ce que le type choisi attend, sous le choix du type.
fn protocol_help(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => tr(
            "Le format le plus répandu : les demandes vont à <adresse>/chat/completions.",
            "The most common format: requests go to <address>/chat/completions.",
            "最常见的格式：请求发送至 <地址>/chat/completions。",
        ),
        TriageProtocol::Anthropic => tr(
            "Les demandes vont à <adresse>/messages. Modèles de texte seulement.",
            "Requests go to <address>/messages. Text models only.",
            "请求发送至 <地址>/messages。仅限文本模型。",
        ),
        TriageProtocol::SystemOne => tr(
            "Serveur d'un modèle de décision (tri) : <adresse>/systemone, sans liste de modèles.",
            "Server of a decision (triage) model: <address>/systemone, without a model list.",
            "决策（筛选）模型服务器：<地址>/systemone，无模型列表。",
        ),
    }
}

/// Ce que le service recevra, selon son type.
fn protocol_receives(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::SystemOne => tr(
            "Ce que ce service recevra : le texte de chaque réplique jugée (tri).",
            "What this service will receive: the text of each line judged (triage).",
            "此服务将收到：每条被判断语句的文字（筛选）。",
        ),
        TriageProtocol::Anthropic => tr(
            "Ce que ce service recevra, si vous choisissez un de ses modèles : le texte de la conversation à chaque demande (fiches, réponse « à dire », résumé, question).",
            "What this service will receive, if you choose one of its models: the conversation text with each request (cards, “to say” answer, summary, question).",
            "如果选用它的模型，此服务将在每次请求时收到对话文字（卡片、建议说法、摘要、提问）。",
        ),
        TriageProtocol::Chat => tr(
            "Ce que ce service recevra : le texte de chaque réplique jugée (tri) et, s'il sert l'assistant, le texte de la conversation à chaque demande (fiches, réponse « à dire », résumé, question).",
            "What this service will receive: the text of each line judged (triage) and, if it serves the assistant, the conversation text with each request (cards, “to say” answer, summary, question).",
            "此服务将收到：每条被判断语句的文字（筛选）；若用于助手，还会在每次请求时收到对话文字（卡片、建议说法、摘要、提问）。",
        ),
    }
}

/// Ce que la découverte n'a pas essayé.
fn discovery_notes(ui: &mut egui::Ui, d: &Discovery) {
    let p = pal();
    if d.untested > 0 {
        let n = d.untested;
        line(
            ui,
            &tr(
                format!(
                    "{n} modèles annoncés : chaque essai est un appel, aucun n'est fait d'office. Essayez ceux que vous voulez utiliser ; un modèle n'est vérifié avec votre clé qu'à son essai."
                ),
                format!(
                    "{n} models announced: each try is one call, none is made on its own. Try the ones you want to use; a model is checked with your key only when tried."
                ),
                format!(
                    "服务列出了 {n} 个模型：每次测试都是一次调用，不会自动进行。请测试您想用的模型；模型只有在测试时才会用您的密钥验证。"
                ),
            ),
            p.sub,
        );
    }
    if d.without_chat > 0 {
        let n = d.without_chat;
        line(
            ui,
            &tr(
                format!(
                    "{n} écartés : d'après le service, ils ne conversent pas en direct (plongements, images, voix, traitement différé…)."
                ),
                format!(
                    "{n} left out: according to the service, they don't chat live (embeddings, images, voice, batch processing…)."
                ),
                format!(
                    "已排除 {n} 个：据服务说明，它们不支持实时对话（嵌入、图像、语音、批处理等）。"
                ),
            ),
            p.faint,
        );
    }
}

impl VoxApp {
    /// Ouvre la fenêtre « Ajouter un service ».
    pub(super) fn open_add_service(&mut self) {
        self.services_ui.dialog = Some(ServiceDialog::add());
    }

    /// Dernier message des services (trousseau, découverte en échec).
    pub(super) fn services_message(&self) -> Option<String> {
        self.services_ui.message.clone()
    }

    /// Découvertes et essais finis : leurs modèles rejoignent les services.
    pub(super) fn collect_service_results(&mut self) {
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
                        discovery::keep_trials(&mut d.models, &s.models, true);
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
    }

    /// Un service ajouté : son type et son adresse, son état, sa clé, ce qui
    /// s'en sert ; ses modèles (dépliés à la demande) ; le relire, le
    /// modifier, le retirer.
    pub(super) fn service_block(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        service: &ServiceConfig,
        list: &[Usage],
    ) {
        let p = pal();
        let usable = service.models.iter().filter(|m| usable(m)).count();
        let plural = |n: usize| if n > 1 { "s" } else { "" };
        let badge = match (service.models.is_empty(), usable) {
            (true, ..) => Badge::new(
                icons::CLOCK,
                tr("Pas encore essayé", "Not tried yet", "尚未测试"),
                p.faint,
            ),
            (false, 0) if !service.models.iter().any(ServiceModel::tried) => Badge::new(
                icons::WARNING,
                tr("Modèles à essayer", "Models to try", "模型待测试"),
                p.warn,
            ),
            (false, 0) => Badge::new(
                icons::WARNING,
                tr("Aucun modèle utilisable", "No usable model", "没有可用模型"),
                p.warn,
            ),
            (false, n) => Badge::new(
                icons::CHECK_CIRCLE,
                tr(
                    format!("{n} modèle{} utilisable{}", plural(n), plural(n)),
                    format!("{n} usable model{}", plural(n)),
                    format!("{n} 个可用模型"),
                ),
                p.local,
            ),
        };
        let host = match sink_of(&service.base_url) {
            Sink::Remote(host) => host,
            _ => service.base_url.clone(),
        };
        let sub = format!("{} · {host}", protocol_name(service.protocol));
        let tail = self
            .services_ui
            .tails
            .entry(service.id.clone())
            .or_insert_with(|| secrets::service_key(&service.id).map(|k| secrets::key_tail(&k)))
            .clone();
        let open_id = egui::Id::new(("service_ouvert", &service.id));
        let mut open: bool = ui.data(|d| d.get_temp(open_id)).unwrap_or(false);
        let running = self.services_ui.rediscover.contains_key(&service.id);
        block(
            ui,
            icons::GLOBE_SIMPLE,
            &service.name,
            &sub,
            Some(&badge),
            |ui| {
                ui.add_space(4.0);
                line(
                    ui,
                    &match &tail {
                        Some(t) => tr(
                            format!(
                                "Clé dans le trousseau du système ; elle se termine par « {t} »."
                            ),
                            format!("Key in the system keyring; it ends with “{t}”."),
                            format!("密钥位于系统密钥环中，以“{t}”结尾。"),
                        ),
                        None => tr("Sans clé.", "No key.", "无密钥。").to_owned(),
                    },
                    p.sub,
                );
                let used = used_by(list, |e| e.service.as_deref() == Some(service.id.as_str()));
                line(ui, used.as_deref().unwrap_or(unused()), p.sub);
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if !service.models.is_empty() {
                    let n = service.models.len();
                    let caret = if open { icons::CARET_DOWN } else { icons::CARET_RIGHT };
                    let label = tr(
                        format!("Modèles ({n})"),
                        format!("Models ({n})"),
                        format!("模型（{n}）"),
                    );
                    if kit::button(ui, caret, &label, Button::Quiet, true).clicked() {
                        open = !open;
                    }
                }
                let rediscover = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr("Relire ses modèles", "Read its models again", "重新读取模型"),
                    Button::Quiet,
                    !running,
                )
                .on_hover_text(tr(
                    "Demande au service la liste de ses modèles ; s'il y en a peu, essaie chacun avec une phrase d'essai.",
                    "Asks the service for its model list; if there are few, tries each one with a test sentence.",
                    "向服务获取模型列表；若数量不多，会用一句测试语句逐个测试。",
                ));
                if rediscover.clicked() {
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
                if kit::button(
                    ui,
                    icons::PENCIL_SIMPLE,
                    tr("Modifier", "Edit", "编辑"),
                    Button::Quiet,
                    true,
                )
                .clicked()
                {
                    self.services_ui.dialog = Some(ServiceDialog::edit(service, tail.is_some()));
                }
                if kit::button(
                    ui,
                    icons::TRASH,
                    tr("Retirer", "Remove", "移除"),
                    Button::Quiet,
                    true,
                )
                .on_hover_text(tr(
                    "Retire le service et sa clé (après confirmation).",
                    "Removes the service and its key (after confirmation).",
                    "移除该服务及其密钥（需确认）。",
                ))
                .clicked()
                {
                    self.services_ui.remove = Some(service.id.clone());
                }
            });
                if open && !service.models.is_empty() {
                    ui.add_space(8.0);
                    let models_list = self
                        .services_ui
                        .lists
                        .entry(service.id.clone())
                        .or_default();
                    let salt = ("service_modeles", &service.id);
                    match models_list.show(ui, salt, &service.models, 240.0, true) {
                        Some(RowAction::Try(m)) => {
                            let id = Some(service.id.clone());
                            models_list.start(
                                service.protocol,
                                &service.base_url,
                                None,
                                id,
                                m,
                                ctx,
                            );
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
            },
        );
        ui.data_mut(|d| d.insert_temp(open_id, open));
    }

    /// Fenêtre « Ajouter un service » / « Modifier le service ».
    pub(super) fn service_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.services_ui.dialog.take() else {
            return;
        };
        let p = pal();
        let editing = d.editing.is_some();
        let title = if editing {
            tr("Modifier le service", "Edit the service", "编辑服务")
        } else {
            tr("Ajouter un service", "Add a service", "添加服务")
        };
        let label = |ui: &mut egui::Ui, text: &str| {
            ui.label(RichText::new(text).font(regular(13.0)).color(p.sub));
        };
        // Lu par les boutons, calculé après les champs de la même image.
        let can_save = std::cell::Cell::new(false);
        let ((save, cancel), closed) = kit::modal(
            ctx,
            "service-dialogue",
            480.0,
            title,
            |ui| {
                // Petite fenêtre : le contenu défile, les boutons restent visibles.
                let room = ui.ctx().content_rect().height() - DIALOG_FRAME;
                egui::ScrollArea::vertical()
                    .max_height(room)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        label(ui, tr("Type", "Type", "类型"));
                        kit::segmented(
                            ui,
                            &mut d.protocol,
                            &[
                                (TriageProtocol::Chat, protocol_name(TriageProtocol::Chat)),
                                (
                                    TriageProtocol::Anthropic,
                                    protocol_name(TriageProtocol::Anthropic),
                                ),
                                (
                                    TriageProtocol::SystemOne,
                                    protocol_name(TriageProtocol::SystemOne),
                                ),
                            ],
                        );
                        line(ui, protocol_help(d.protocol), p.faint);
                        ui.add_space(6.0);
                        let width = ui.available_width();
                        label(ui, tr("Nom", "Name", "名称"));
                        ui.add(
                            theme::field(&mut d.name)
                                .hint_text(tr("Nom affiché", "Display name", "显示名称"))
                                .desired_width(width),
                        );
                        label(ui, tr("Adresse", "Address", "地址"));
                        ui.add(
                            theme::field(&mut d.base_url)
                                .hint_text("https://…/v1")
                                .desired_width(width),
                        );
                        label(ui, tr("Clé", "Key", "密钥"));
                        ui.add(
                            theme::field(&mut d.key)
                                .password(true)
                                .hint_text(if d.has_key {
                                    tr(
                                        "Vide : la clé enregistrée reste",
                                        "Empty: the saved key stays",
                                        "留空：保留已保存的密钥",
                                    )
                                } else {
                                    tr(
                                        "Collez la clé (si le service en demande une)",
                                        "Paste the key (if the service needs one)",
                                        "粘贴密钥（如服务需要）",
                                    )
                                })
                                .desired_width(width),
                        );
                        if d.protocol == TriageProtocol::SystemOne {
                            label(ui, tr("Modèle", "Model", "模型"));
                            ui.add(
                                theme::field(&mut d.model)
                                    .hint_text(tr("Nom du modèle", "Model name", "模型名称"))
                                    .desired_width(width),
                            );
                        }
                        line(
                            ui,
                            tr(
                                "La clé reste dans le trousseau du système, jamais dans un fichier. Le test demande au service sa liste de modèles ; s'il en a peu, chacun reçoit une phrase d'essai.",
                                "The key stays in the system keyring, never in a file. The test asks the service for its model list; if there are few, each one gets a test sentence.",
                                "密钥保存在系统密钥环中，绝不写入文件。测试会向服务获取模型列表；若数量不多，每个模型会收到一句测试语句。",
                            ),
                            p.faint,
                        );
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
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let ready = !d.base_url.trim().is_empty();
                            let test = kit::button(
                                ui,
                                "",
                                tr("Tester et lire ses modèles", "Test and read its models", "测试并读取模型"),
                                Button::Quiet,
                                ready && !testing,
                            )
                            .on_disabled_hover_text(tr(
                                "Donnez d'abord son adresse.",
                                "Give its address first.",
                                "请先填写地址。",
                            ));
                            if test.clicked() {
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
                                // Les champs défilent avec la liste : elle prend
                                // une bonne part de la place, sans la remplir
                                // (la molette hors d'elle fait défiler le reste).
                                let room = ui.ctx().content_rect().height() - DIALOG_FRAME;
                                let height = (room * 0.6).clamp(90.0, 300.0);
                                let salt = "service_dialogue_modeles";
                                if let Some(RowAction::Try(m)) =
                                    d.list.show(ui, salt, &found.models, height, false)
                                {
                                    let (protocol, url, key) = d.access();
                                    let key = Some(key).filter(|k| !k.is_empty());
                                    d.list.start(protocol, &url, key, d.editing.clone(), m, ui.ctx());
                                }
                                discovery_notes(ui, found);
                            }
                            Some(Err(e)) => kit::callout(ui, p.warn, e),
                            None => {}
                        }
                    });
                ui.add_space(6.0);
                kit::callout(ui, p.sub, protocol_receives(d.protocol));
                let tested = matches!(d.result(), Some(Ok(_)));
                can_save.set(
                    !d.name.trim().is_empty()
                        && !d.base_url.trim().is_empty()
                        && (tested || d.unchanged()),
                );
            },
            |ui| {
                let label = if editing {
                    tr("Enregistrer", "Save", "保存")
                } else {
                    tr("Ajouter", "Add", "添加")
                };
                let save = kit::button(ui, "", label, Button::Confirm, can_save.get())
                    .on_disabled_hover_text(tr(
                        "Un nom, une adresse, puis « Tester et lire ses modèles ».",
                        "A name, an address, then “Test and read its models”.",
                        "填写名称和地址，然后点击“测试并读取模型”。",
                    ))
                    .clicked();
                let cancel =
                    kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                        .clicked();
                (save, cancel)
            },
        );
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
                    self.services_ui.message = Some(tr(
                        format!("Trousseau du système : {e}"),
                        format!("System keyring: {e}"),
                        format!("系统密钥环：{e}"),
                    ));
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
        } else if !(cancel || closed) {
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
    pub(super) fn service_remove_modal(&mut self, ctx: &egui::Context) {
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
        let p = pal();
        let a = &self.cfg.assistant;
        let is = |s: Option<&String>| s.map(String::as_str) == Some(id.as_str());
        let used = is(a.triage.service.as_ref())
            || is(a.triage.backup.as_ref().and_then(|b| b.service.as_ref()));
        let text_used = is(a.service.as_ref()) || (a.per_mode && is(a.ask_service.as_ref()));
        // Seulement le secours : c'est lui qui disparaît.
        let backup_only = !text_used && is(a.backup_service.as_ref());
        let recap_used = is(a.recap_service.as_ref());
        let warn = |ui: &mut egui::Ui, text: &str| {
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new(icons::WARNING)
                        .font(regular(14.0))
                        .color(p.warn),
                );
                kit::modal_text(ui, text, true);
            });
        };
        let answer = kit::confirm(
            ctx,
            "retirer-service",
            &tr(
                format!("Retirer « {name} » ?"),
                format!("Remove “{name}”?"),
                format!("移除“{name}”？"),
            ),
            tr("Retirer", "Remove", "移除"),
            |ui| {
                kit::modal_text(
                    ui,
                    tr(
                        "Le service disparaît de la liste et sa clé est effacée du trousseau du système.",
                        "The service disappears from the list and its key is erased from the system keyring.",
                        "该服务将从列表中移除，其密钥也将从系统密钥环中移除。",
                    ),
                    false,
                );
                if used {
                    warn(
                        ui,
                        tr(
                            "Le tri s'en sert : votre choix restera, et ce service ne répondra plus jusqu'à ce que vous en choisissiez un autre.",
                            "Triage uses it: your choice will stay, and this service will no longer answer until you choose another one.",
                            "筛选正在使用它：您的选择会保留，但在您另选服务之前它不会再响应。",
                        ),
                    );
                }
                if text_used {
                    warn(
                        ui,
                        tr(
                            "L'assistant s'en sert pour le texte : votre choix restera ; son secours prendra le relais s'il y en a un, sinon l'assistant ne démarrera pas tant que vous n'aurez pas choisi un autre modèle.",
                            "The assistant uses it for text: your choice will stay; its backup will take over if there is one, otherwise the assistant won't start until you choose another model.",
                            "助手正在用它生成文本：您的选择会保留；如有备用将由备用接替，否则在您另选模型之前助手无法启动。",
                        ),
                    );
                }
                if backup_only {
                    warn(
                        ui,
                        tr(
                            "Il sert de secours à l'assistant : il n'y aura plus de secours tant que vous n'en aurez pas choisi un autre.",
                            "It is the assistant's backup: there will be no backup until you choose another one.",
                            "它是助手的备用：在您另选之前将没有备用。",
                        ),
                    );
                }
                if recap_used {
                    warn(
                        ui,
                        tr(
                            "Le résumé et les questions s'en servent : votre choix restera ; leur secours prendra le relais s'il y en a un.",
                            "The summary and questions use it: your choice will stay; their backup will take over if there is one.",
                            "摘要与提问正在使用它：您的选择会保留；如有备用将由备用接替。",
                        ),
                    );
                }
            },
        );
        if answer == Some(true) {
            match secrets::delete_service_key(&id) {
                Ok(()) => {
                    self.cfg.services.retain(|s| s.id != id);
                    self.services_ui.tails.remove(&id);
                    self.services_ui.rediscover.remove(&id);
                    self.assistant.keys_changed();
                }
                Err(e) => {
                    self.services_ui.message = Some(tr(
                        format!("Trousseau du système : {e}"),
                        format!("System keyring: {e}"),
                        format!("系统密钥环：{e}"),
                    ))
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
            voices: vec!["une".into()],
        };
        let f = forgotten(&m);
        assert!(!f.tried());
        assert_eq!(
            (f.id.as_str(), f.aliases.as_slice()),
            ("acme/grand", &["grand".to_owned()][..])
        );
    }
}
