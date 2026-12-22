//! Services en ligne déclarés par l'utilisateur sur la page « Modèles et
//! services » : Google Gemini (sa clé suffit) et les services à une adresse
//! (compatibles OpenAI ou Anthropic, System One). Leur ligne, la fenêtre
//! d'ajout ou de modification (« Tester et lire ses modèles »), la liste de
//! leurs modèles avec ses essais, leur retrait.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Align, Layout, RichText};
use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};
use voxbridge_core::usages::{self, Sink, sink_of};
use voxbridge_gemini::models::{self as gemini_models, Family, ModelCache, ModelInfo};

use super::VoxApp;
use super::models_page::{block, line, unused, used_by, used_pages};
use super::profiles::Uses;
use super::text_models::fold;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::secrets::{self, KeySource};
use crate::services::discovery::{self, DISCOVER_MAX, Discovery};
use crate::theme::{self, pal, regular};

/// Découverte en cours (« Tester et découvrir ») : vide tant qu'elle tourne.
type DiscoverySlot = Arc<Mutex<Option<Result<Discovery, String>>>>;

/// Essai d'une clé Gemini : les modèles qu'elle ouvre, lus chez Google.
type GeminiSlot = Arc<Mutex<Option<Result<ModelCache, String>>>>;

/// Page de Google où se crée une clé Gemini (vérifiée le 2026-12-19 dans
/// la documentation de Google, lien « Get API key »).
const KEY_PAGE: &str = "https://aistudio.google.com/apikey";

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

/// Type choisi dans la fenêtre : Google Gemini (une clé, adresse connue)
/// ou un format d'API à une adresse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gemini,
    Api(TriageProtocol),
}

/// Les formats d'API, dans l'ordre de la fenêtre.
const APIS: [Kind; 3] = [
    Kind::Api(TriageProtocol::Chat),
    Kind::Api(TriageProtocol::Anthropic),
    Kind::Api(TriageProtocol::SystemOne),
];

/// Services en ligne de l'onglet : fenêtre d'ajout, retrait, découvertes.
#[derive(Default)]
pub(super) struct ServicesUi {
    dialog: Option<ServiceDialog>,
    /// Retrait demandé, en attente de confirmation.
    remove: Option<Declared>,
    /// Découvertes relancées depuis une carte, par identifiant.
    rediscover: HashMap<String, DiscoverySlot>,
    /// Liste des modèles de chaque carte, par identifiant.
    lists: HashMap<String, ModelList>,
    /// Fin de la clé de chaque service (trousseau lu une fois).
    tails: HashMap<String, Option<String>>,
    message: Option<String>,
    /// Le navigateur n'a pas pu ouvrir la page des clés Gemini.
    link_error: Option<String>,
}

/// « Ajouter un service » ou « Modifier … ».
struct ServiceDialog {
    /// Ce qui est modifié ; aucun : ajout.
    editing: Option<Declared>,
    /// Types proposés : Google Gemini à l'ajout seulement, s'il n'est pas
    /// déjà déclaré (une seule clé Gemini).
    kinds: Vec<Kind>,
    kind: Kind,
    name: String,
    base_url: String,
    /// Saisie ; vide en modification : la clé enregistrée reste.
    key: String,
    /// System One : le modèle (pas de liste à lire).
    model: String,
    discovery: Option<DiscoverySlot>,
    /// Essai de la clé Gemini tapée.
    gemini: Option<GeminiSlot>,
    /// Type, adresse et clé de cet essai : un changement l'annule.
    asked: (Kind, String, String),
    list: ModelList,
    /// Adresse et protocole au moment de l'ouverture (modification).
    original: Option<(TriageProtocol, String)>,
    /// Modification : une clé est enregistrée (champ vide = elle reste).
    has_key: bool,
    /// Modification : le service est déclaré sans clé.
    keyless: bool,
    /// Ouverte depuis « Sur cet ordinateur » : un serveur à une adresse de
    /// cette machine.
    here: bool,
}

impl ServiceDialog {
    fn new(editing: Option<Declared>, kinds: Vec<Kind>, kind: Kind) -> Self {
        Self {
            editing,
            kinds,
            kind,
            name: String::new(),
            base_url: String::new(),
            key: String::new(),
            model: String::new(),
            discovery: None,
            gemini: None,
            asked: (kind, String::new(), String::new()),
            list: ModelList::default(),
            original: None,
            has_key: false,
            keyless: false,
            here: false,
        }
    }

    /// Ajout : un service compatible OpenAI d'abord (aucun fournisseur
    /// d'office) ; Google Gemini parmi les types s'il n'est pas déclaré.
    fn add(gemini_declared: bool) -> Self {
        let mut kinds = APIS.to_vec();
        if !gemini_declared {
            kinds.insert(2, Kind::Gemini);
        }
        Self::new(None, kinds, Kind::Api(TriageProtocol::Chat))
    }

    /// Ajout d'un serveur sur cet ordinateur : compatible OpenAI d'abord,
    /// jamais Google Gemini.
    fn add_here() -> Self {
        Self {
            here: true,
            ..Self::new(None, APIS.to_vec(), Kind::Api(TriageProtocol::Chat))
        }
    }

    /// Ajout de Google Gemini seul (sa clé demandée ailleurs).
    fn add_gemini() -> Self {
        Self::new(None, vec![Kind::Gemini], Kind::Gemini)
    }

    /// Google Gemini déclaré : une autre clé.
    fn edit_gemini() -> Self {
        Self {
            has_key: true,
            ..Self::new(Some(Declared::Gemini), vec![Kind::Gemini], Kind::Gemini)
        }
    }

    /// Un service : son format peut changer, il ne devient pas Gemini.
    fn edit(s: &ServiceConfig, has_key: bool) -> Self {
        let kind = Kind::Api(s.protocol);
        Self {
            name: s.name.clone(),
            base_url: s.base_url.clone(),
            model: s.models.first().map(|m| m.id.clone()).unwrap_or_default(),
            original: Some((s.protocol, s.base_url.clone())),
            has_key,
            keyless: s.keyless,
            ..Self::new(Some(Declared::Service(s.id.clone())), APIS.to_vec(), kind)
        }
    }

    /// Type, adresse et clé saisis (Gemini : pas d'adresse).
    fn access(&self) -> (Kind, String, String) {
        let url = match self.kind {
            Kind::Gemini => String::new(),
            Kind::Api(_) => self.base_url.trim().to_owned(),
        };
        (self.kind, url, self.key.trim().to_owned())
    }

    /// Le service enregistré sera déclaré sans clé. Une clé collée : non.
    /// Un ajout sans clé : oui, son essai (obligatoire) a réussi sans. Une
    /// modification sans clé collée ne change rien : ni une clé introuvable
    /// au trousseau, ni un essai fait avec la clé enregistrée ne disent que
    /// le service s'en passe.
    fn keyless_after(&self) -> bool {
        match (&self.editing, self.key.trim().is_empty()) {
            (_, false) => false,
            (None, true) => true,
            (Some(_), true) => self.keyless,
        }
    }

    /// Le service modifié répond toujours à la même adresse, dans le même
    /// format.
    fn unchanged(&self) -> bool {
        self.original.as_ref().is_some_and(|(p, url)| {
            self.kind == Kind::Api(*p) && url.trim() == self.base_url.trim()
        })
    }

    /// Le service modifié (aucun : ajout, ou Google Gemini).
    fn service_id(&self) -> Option<String> {
        match &self.editing {
            Some(Declared::Service(id)) => Some(id.clone()),
            _ => None,
        }
    }

    fn result(&self) -> Option<Result<Discovery, String>> {
        self.discovery.as_ref().and_then(|d| d.lock().ok()?.clone())
    }

    fn gemini_result(&self) -> Option<Result<ModelCache, String>> {
        self.gemini.as_ref().and_then(|d| d.lock().ok()?.clone())
    }

    /// L'essai porte sur ce qui est saisi maintenant.
    fn fresh(&self) -> bool {
        self.asked == self.access()
    }

    /// Ce qu'il faut pour enregistrer. Google Gemini : une clé que Google
    /// vient d'accepter telle quelle. Un service : un nom, une adresse,
    /// puis un essai réussi (ou rien de changé dans l'adresse ni le
    /// format).
    fn can_save(&self) -> bool {
        match self.kind {
            Kind::Gemini => {
                !self.key.trim().is_empty()
                    && self.fresh()
                    && matches!(self.gemini_result(), Some(Ok(_)))
            }
            Kind::Api(_) => {
                let tested = self.fresh() && matches!(self.result(), Some(Ok(_)));
                !self.name.trim().is_empty()
                    && !self.base_url.trim().is_empty()
                    && (tested || self.unchanged())
            }
        }
    }

    fn title(&self) -> &'static str {
        match (&self.editing, self.kinds.as_slice()) {
            (Some(Declared::Gemini), _) => tr!(
                "Modifier Google Gemini",
                "Edit Google Gemini",
                "编辑 Google Gemini",
            ),
            (Some(Declared::Service(_)), _) => {
                tr!("Modifier le service", "Edit the service", "编辑服务")
            }
            (None, [Kind::Gemini]) => add_gemini_label(),
            (None, _) if self.here => add_server_label(),
            (None, _) => tr!("Ajouter un service", "Add a service", "添加服务"),
        }
    }
}

/// L'action qui ouvre la fenêtre d'un serveur sur cet ordinateur, en
/// bouton et en titre.
pub(super) fn add_server_label() -> &'static str {
    tr!("Ajouter un serveur", "Add a server", "添加服务器")
}

/// L'action qui ouvre la fenêtre de la clé Gemini, du même nom partout
/// (accueil, activités, Modèles et services) et en titre de cette fenêtre.
pub(super) fn add_gemini_label() -> &'static str {
    tr!(
        "Ajouter une clé Gemini",
        "Add a Gemini key",
        "添加 Gemini 密钥",
    )
}

/// Lit chez Google, dans son fil, les modèles que `key` ouvre.
fn spawn_gemini_check(key: String, ctx: &egui::Context) -> GeminiSlot {
    let slot = GeminiSlot::default();
    let (out, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let result = gemini_models::list_models(&key).map(|models| ModelCache {
            fetched_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            models,
        });
        if let Ok(mut s) = out.lock() {
            *s = Some(result);
        }
        super::wake(&ctx);
    });
    slot
}

/// « 3 pour la traduction en direct, 2 pour l'écoute, 5 voix, 20 pour le
/// texte » : ce que la clé ouvre dans voxbridge.
fn gemini_reach(models: &[ModelInfo]) -> String {
    let n = |family| gemini_models::of_family(models, family).len();
    let (live, listen, voices, text) = (
        n(Family::Translate),
        n(Family::Transcribe),
        n(Family::Speech),
        n(Family::Text),
    );
    tr!(
        format!(
            "{live} pour la traduction en direct, {listen} pour l'écoute, {voices} pour la voix, {text} pour le texte"
        ),
        format!(
            "{live} for live translation, {listen} for listening, {voices} for voice, {text} for text"
        ),
        format!("实时翻译 {live} 个、听写 {listen} 个、语音 {voices} 个、文本 {text} 个"),
    )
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
        super::wake(&ctx);
    });
    slot
}

/// Ce que le modèle sait faire d'après son dernier essai, ou pourquoi il n'a
/// pas répondu ; sa couleur.
fn capability_label(m: &ServiceModel) -> (String, egui::Color32) {
    let p = pal();
    if m.refused {
        let text = match m.short_error() {
            "" => tr!(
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
            tr!("tri et texte", "triage and text", "筛选与文本").into(),
            p.local,
        ),
        Capability::Text => (tr!("texte", "text", "文本").into(), p.local),
        Capability::Transcription => (tr!("écoute", "listening", "语音识别").into(), p.local),
        Capability::Speech => {
            let text = match m.voices.len() {
                0 => tr!("voix", "voice", "语音").into(),
                n => tr!(
                    format!("voix ({n} au choix)"),
                    format!("voice ({n} to choose from)"),
                    format!("语音（{n} 种可选）"),
                ),
            };
            (text, p.local)
        }
        Capability::Unknown if !m.error.is_empty() => (
            tr!(
                format!("pas de réponse : {}", m.short_error()),
                format!("no answer: {}", m.short_error()),
                format!("无响应：{}", m.short_error()),
            ),
            p.warn,
        ),
        Capability::Unknown => (tr!("pas essayé", "not tried", "未测试").into(), p.faint),
    }
}

/// Hauteur d'une ligne de la liste des modèles.
const MODEL_ROW: f32 = 30.0;

/// Hauteur de la fenêtre d'ajout hors de sa partie qui défile (titre,
/// encadré, boutons, marges).
const DIALOG_FRAME: f32 = 240.0;

/// Largeur de la fenêtre d'un service : les quatre types tiennent sur une
/// ligne.
const DIALOG_WIDTH: f32 = 560.0;

/// Étiquette au-dessus d'un champ de la fenêtre.
fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(regular(13.0)).color(pal().sub));
}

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
                    .hint_text(tr!(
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
                tr!(
                    "Aucun modèle essayé : cherchez celui que vous voulez, puis « Essayer ».",
                    "No model tried yet: search for the one you want, then “Try”.",
                    "尚未测试任何模型：请搜索所需模型，然后点击“测试”。",
                )
                .to_owned()
            } else {
                tr!(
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
            super::wake(&ctx);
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
                RichText::new(tr!("essai…", "trying…", "测试中…"))
                    .font(regular(12.5))
                    .color(p.sub),
            );
        } else {
            if removable
                && m.tried()
                && kit::button(ui, "", tr!("Retirer", "Remove", "移除"), Button::Small, true)
                    .on_hover_text(tr!(
                        "Le retire de cette liste et des choix des activités ; une recherche puis « Essayer » le remet.",
                        "Removes it from this list and from the activities' choices; a search then “Try” brings it back.",
                        "从此列表和各功能的选项中移除；搜索后点击“测试”即可恢复。",
                    ))
                    .clicked()
            {
                clicked = Some(RowAction::Forget(m.id.clone()));
            }
            if !usable(m)
                && kit::button(ui, "", tr!("Essayer", "Try", "测试"), Button::Small, true)
                    .on_hover_text(tr!(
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
            let shown = voxbridge_core::config::shown_model(&m.id);
            let name = RichText::new(shown).font(regular(13.5)).color(p.text);
            let name = ui.add(egui::Label::new(name).truncate());
            if shown != m.id {
                name.on_hover_text(&m.id);
            }
            let alias = match m.aliases.as_slice() {
                [] => return,
                [one] => tr!(
                    format!("alias {one}"),
                    format!("alias {one}"),
                    format!("别名 {one}"),
                ),
                [first, rest @ ..] => {
                    let n = rest.len();
                    tr!(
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
        TriageProtocol::Chat => tr!("Compatible OpenAI", "OpenAI-compatible", "兼容 OpenAI"),
        TriageProtocol::Anthropic => tr!(
            "Compatible Anthropic",
            "Anthropic-compatible",
            "兼容 Anthropic",
        ),
        TriageProtocol::SystemOne => "System One",
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Gemini => "Google Gemini",
        Kind::Api(p) => protocol_name(p),
    }
}

/// Ce que le type choisi attend, sous le choix du type.
fn kind_help(kind: Kind) -> &'static str {
    match kind {
        Kind::Gemini => tr!(
            "Les moteurs de Google : traduction en direct, écoute, voix et texte. Une clé suffit, l'adresse est connue.",
            "Google's engines: live translation, listening, voice and text. A key is enough, the address is known.",
            "Google 的引擎：实时翻译、听写、语音和文本。只需密钥，地址已知。",
        ),
        Kind::Api(TriageProtocol::Chat) => tr!(
            "Le format le plus répandu : le texte va à <adresse>/chat/completions, l'écoute à <adresse>/audio/transcriptions, la voix à <adresse>/audio/speech.",
            "The most common format: text goes to <address>/chat/completions, listening to <address>/audio/transcriptions, voice to <address>/audio/speech.",
            "最常见的格式：文本发送至 <地址>/chat/completions，听写发送至 <地址>/audio/transcriptions，语音发送至 <地址>/audio/speech。",
        ),
        Kind::Api(TriageProtocol::Anthropic) => tr!(
            "Les demandes vont à <adresse>/messages. Modèles de texte seulement.",
            "Requests go to <address>/messages. Text models only.",
            "请求发送至 <地址>/messages。仅限文本模型。",
        ),
        Kind::Api(TriageProtocol::SystemOne) => tr!(
            "Serveur d'un modèle de décision (tri) : <adresse>/systemone, sans liste de modèles.",
            "Server of a decision (triage) model: <address>/systemone, without a model list.",
            "决策（筛选）模型服务器：<地址>/systemone，无模型列表。",
        ),
    }
}

/// Ce que le service recevra, selon son type.
fn kind_receives(kind: Kind) -> &'static str {
    match kind {
        Kind::Gemini => tr!(
            "Ce que Google recevra, pour les activités qui choisissent ses modèles : le son à traduire ou à écrire, le texte à lire, et celui de la conversation pour l'assistant.",
            "What Google will receive, for the activities that choose its models: the sound to translate or write down, the text to read, and the conversation text for the assistant.",
            "对于选用其模型的功能，Google 将收到：要翻译或转写的声音、要朗读的文字，以及助手所用的对话文字。",
        ),
        Kind::Api(TriageProtocol::SystemOne) => tr!(
            "Ce que ce service recevra : le texte de chaque réplique jugée (tri).",
            "What this service will receive: the text of each line judged (triage).",
            "此服务将收到：每条被判断语句的文字（筛选）。",
        ),
        Kind::Api(TriageProtocol::Anthropic) => tr!(
            "Ce que ce service recevra, si vous choisissez un de ses modèles : le texte de la conversation à chaque demande (fiches, réponse « à dire », résumé, question).",
            "What this service will receive, if you choose one of its models: the conversation text with each request (cards, “to say” answer, summary, question).",
            "如果选用它的模型，此服务将在每次请求时收到对话文字（卡片、建议说法、摘要、提问）。",
        ),
        Kind::Api(TriageProtocol::Chat) => tr!(
            "Ce que ce service recevra, selon les modèles que vous choisissez : le son de la dictée (écoute), le texte à lire (voix), le texte de chaque réplique jugée (tri) et celui de la conversation pour l'assistant (fiches, réponse « à dire », résumé, question).",
            "What this service will receive, depending on the models you choose: the dictation sound (listening), the text to read (voice), the text of each line judged (triage) and the conversation text for the assistant (cards, “to say” answer, summary, question).",
            "根据您选用的模型，此服务将收到：听写的声音（听写）、要朗读的文字（语音）、每条被判断语句的文字（筛选），以及助手所用的对话文字（卡片、建议说法、摘要、提问）。",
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
            &tr!(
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
            &tr!(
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

/// Ce qu'une ligne de « En ligne » dit, calculé sans dessiner.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RowView {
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

/// « Clé dans le trousseau du système ; elle se termine par « abcd ». »
fn keyring_line(tail: &str) -> String {
    tr!(
        format!("Clé dans le trousseau du système ; elle se termine par « {tail} »."),
        format!("Key in the system keyring; it ends with “{tail}”."),
        format!("密钥位于系统密钥环中，以“{tail}”结尾。"),
    )
}

impl RowView {
    /// Google Gemini, déclaré par sa clé (trousseau ou variable
    /// d'environnement) ; sans clé, pas de ligne.
    fn gemini(key: Option<KeySource>, tail: &str, env: bool) -> Option<Self> {
        let (line, note, locked) = match key? {
            KeySource::Keyring => (
                keyring_line(tail),
                env.then(|| {
                    tr!(
                        "La variable GEMINI_API_KEY prendrait le relais si vous retiriez cette clé.",
                        "The GEMINI_API_KEY variable would take over if you removed this key.",
                        "如果移除此密钥，将改用 GEMINI_API_KEY 变量。",
                    )
                }),
                None,
            ),
            KeySource::Environment => (
                tr!(
                    format!(
                        "Clé lue dans la variable GEMINI_API_KEY ; elle se termine par « {tail} »."
                    ),
                    format!("Key read from the GEMINI_API_KEY variable; it ends with “{tail}”."),
                    format!("密钥读取自 GEMINI_API_KEY 变量，以“{tail}”结尾。"),
                ),
                Some(tr!(
                    "Une clé enregistrée ici (« Modifier ») passe avant elle.",
                    "A key saved here (“Edit”) comes first.",
                    "在此保存的密钥（“编辑”）优先使用。",
                )),
                Some(tr!(
                    "Cette clé vient de la variable GEMINI_API_KEY : elle se retire là où la variable est définie.",
                    "This key comes from the GEMINI_API_KEY variable: remove it where the variable is set.",
                    "此密钥来自 GEMINI_API_KEY 变量：需在定义该变量的地方移除。",
                )),
            ),
        };
        Some(Self {
            declared: Declared::Gemini,
            icon: icons::CLOUD,
            name: "Google Gemini".into(),
            sub: tr!(
                "Traduction en direct, écoute, voix et texte de Google.",
                "Google's live translation, listening, voices and text.",
                "Google 的实时翻译、语音识别、语音和文本。",
            )
            .into(),
            key: line,
            note,
            locked,
        })
    }

    /// Un service à son adresse (son hôte ; sur cet ordinateur, son port
    /// aussi) ; `tail` : la fin de sa clé, s'il en a une.
    fn service(s: &ServiceConfig, tail: Option<&str>) -> Self {
        let (icon, address) = match sink_of(&s.base_url) {
            Sink::Remote(host) => (icons::GLOBE_SIMPLE, host),
            _ => (icons::DESKTOP, usages::authority(&s.base_url).to_owned()),
        };
        let key = match tail {
            Some(tail) => keyring_line(tail),
            None if !s.needs_key() => tr!("Sans clé.", "No key.", "无密钥。").into(),
            None => tr!(
                "Clé introuvable dans le trousseau : « Modifier » pour la coller.",
                "Key not found in the keyring: “Edit” to paste it.",
                "密钥环中找不到密钥：点击“编辑”粘贴。",
            )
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

/// Pastille d'un service : ses modèles utilisables, ou ce qui manque.
fn service_badge(service: &ServiceConfig) -> Badge {
    let p = pal();
    let usable = service.models.iter().filter(|m| usable(m)).count();
    let plural = |n: usize| if n > 1 { "s" } else { "" };
    match (service.models.is_empty(), usable) {
        (true, ..) => Badge::new(
            icons::CLOCK,
            tr!("Pas encore essayé", "Not tried yet", "尚未测试"),
            p.faint,
        ),
        (false, 0) if !service.models.iter().any(ServiceModel::tried) => Badge::new(
            icons::WARNING,
            tr!("Modèles à essayer", "Models to try", "模型待测试"),
            p.warn,
        ),
        (false, 0) => Badge::new(
            icons::WARNING,
            tr!("Aucun modèle utilisable", "No usable model", "没有可用模型"),
            p.warn,
        ),
        (false, n) => Badge::new(
            icons::CHECK_CIRCLE,
            tr!(
                format!("{n} modèle{} utilisable{}", plural(n), plural(n)),
                format!("{n} usable model{}", plural(n)),
                format!("{n} 个可用模型"),
            ),
            p.local,
        ),
    }
}

/// Pastille de Google Gemini : d'où vient sa clé.
fn gemini_badge(key: Option<KeySource>) -> Badge {
    let text = match key {
        Some(KeySource::Environment) => tr!(
            "Clé de l'environnement",
            "Key from the environment",
            "来自环境变量的密钥",
        ),
        _ => tr!("Clé enregistrée", "Key saved", "已保存密钥"),
    };
    Badge::new(icons::KEY, text, pal().local)
}

impl VoxApp {
    /// Ouvre la fenêtre « Ajouter un service » (Google Gemini parmi les
    /// types s'il n'est pas déclaré).
    pub(super) fn open_add_service(&mut self) {
        self.services_ui.dialog = Some(ServiceDialog::add(self.key.is_some()));
    }

    /// Ouvre la fenêtre du service `s`, pour y coller sa clé.
    pub(super) fn open_service_key(&mut self, s: &ServiceConfig) {
        self.services_ui.dialog = Some(ServiceDialog::edit(s, false));
    }

    /// Ouvre la fenêtre « Ajouter un serveur » (sur cet ordinateur).
    pub(super) fn open_add_server(&mut self) {
        self.services_ui.dialog = Some(ServiceDialog::add_here());
    }

    /// Ouvre la fenêtre « Ajouter Google Gemini » : sa clé seule.
    pub(super) fn open_add_gemini(&mut self) {
        self.services_ui.dialog = Some(ServiceDialog::add_gemini());
    }

    /// Dernier message des services (trousseau, découverte en échec).
    pub(super) fn services_message(&self) -> Option<String> {
        self.services_ui.message.clone()
    }

    /// Fin de la clé d'un service (trousseau lu une fois).
    fn service_tail(&mut self, id: &str) -> Option<String> {
        self.services_ui
            .tails
            .entry(id.to_owned())
            .or_insert_with(|| secrets::service_key(id).map(|k| secrets::key_tail(&k)))
            .clone()
    }

    /// Les lignes de « En ligne » : Google Gemini s'il est déclaré, puis
    /// les services hors de cet ordinateur.
    pub(super) fn online_rows(&mut self) -> Vec<RowView> {
        let tail = self.key_tail.clone().unwrap_or_default();
        let gemini = RowView::gemini(self.key, &tail, self.key_env);
        let rows = self.service_rows(false);
        gemini.into_iter().chain(rows).collect()
    }

    /// Les serveurs sur cet ordinateur (adresse de boucle locale).
    pub(super) fn here_rows(&mut self) -> Vec<RowView> {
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
                RowView::service(s, tail.as_deref())
            })
            .collect()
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

    /// Une ligne de Google Gemini ou d'un service (en ligne ou sur cet
    /// ordinateur) : la clé, ce qui s'en sert, puis Relire ses modèles,
    /// Modifier, Retirer.
    pub(super) fn online_row(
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
            Some(s) => service_badge(s),
            None => gemini_badge(self.key),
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
                    let label = tr!(
                        format!("Modèles ({n})"),
                        format!("Models ({n})"),
                        format!("模型（{n}）"),
                    );
                    if kit::button(ui, caret, &label, Button::Quiet, true).clicked() {
                        open = !open;
                    }
                }
                let reread = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr!("Relire ses modèles", "Read its models again", "重新读取模型"),
                    Button::Quiet,
                    !running,
                )
                .on_hover_text(match &service {
                    None => tr!(
                        "Relit chez Google les modèles que la clé peut utiliser.",
                        "Reads again from Google the models the key can use.",
                        "重新从 Google 读取此密钥可用的模型。",
                    ),
                    Some(_) => tr!(
                        "Demande au service la liste de ses modèles ; s'il y en a peu, essaie chacun avec une phrase d'essai.",
                        "Asks the service for its model list; if there are few, tries each one with a test sentence.",
                        "向服务获取模型列表；若数量不多，会用一句测试语句逐个测试。",
                    ),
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
                    tr!("Modifier", "Edit", "编辑"),
                    Button::Quiet,
                    true,
                )
                .clicked()
                {
                    self.services_ui.dialog = Some(match &service {
                        None => ServiceDialog::edit_gemini(),
                        Some(s) => ServiceDialog::edit(s, self.service_tail(&s.id).is_some()),
                    });
                }
                let remove = kit::button(
                    ui,
                    icons::TRASH,
                    tr!("Retirer", "Remove", "移除"),
                    Button::Quiet,
                    row.locked.is_none(),
                )
                .on_hover_text(match &service {
                    None => tr!(
                        "Retire Google Gemini : sa clé est effacée du trousseau du système (après confirmation).",
                        "Removes Google Gemini: its key is erased from the system keyring (after confirmation).",
                        "移除 Google Gemini：其密钥将从系统密钥环中删除（需确认）。",
                    ),
                    Some(_) => tr!(
                        "Retire le service et sa clé (après confirmation).",
                        "Removes the service and its key (after confirmation).",
                        "移除该服务及其密钥（需确认）。",
                    ),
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

    /// « Relire ses modèles » d'un service : une découverte, sa clé à lui.
    fn rediscover(&mut self, service: &ServiceConfig, ctx: &egui::Context) {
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

    /// Les modèles d'un service, ouverts sous sa ligne : les essayer, en
    /// retirer un.
    fn service_models(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, service: &ServiceConfig) {
        let models_list = self
            .services_ui
            .lists
            .entry(service.id.clone())
            .or_default();
        let salt = ("service_modeles", &service.id);
        match models_list.show(ui, salt, &service.models, 240.0, true) {
            Some(RowAction::Try(m)) => {
                let id = Some(service.id.clone());
                models_list.start(service.protocol, &service.base_url, None, id, m, ctx);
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

    /// Fenêtre « Ajouter un service » / « Modifier … » : le type, puis ce
    /// qu'il demande (Google Gemini : sa clé ; un service : nom, adresse,
    /// clé), l'essai, ce que le service recevra.
    pub(super) fn service_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.services_ui.dialog.take() else {
            return;
        };
        let p = pal();
        let editing = d.editing.is_some();
        // Lu par les boutons, calculé après les champs de la même image.
        let can_save = std::cell::Cell::new(false);
        let gemini = std::cell::Cell::new(false);
        let ((save, cancel), closed) = kit::modal(
            ctx,
            "service-dialogue",
            DIALOG_WIDTH,
            d.title(),
            |ui| {
                // Petite fenêtre : le contenu défile, les boutons restent visibles.
                let room = ui.ctx().content_rect().height() - DIALOG_FRAME;
                egui::ScrollArea::vertical()
                    .max_height(room)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        if d.kinds.len() > 1 {
                            field_label(ui, tr!("Type", "Type", "类型"));
                            let kinds: Vec<(Kind, &str)> =
                                d.kinds.iter().map(|k| (*k, kind_name(*k))).collect();
                            kit::segmented(ui, &mut d.kind, &kinds);
                        }
                        line(ui, kind_help(d.kind), p.faint);
                        ui.add_space(6.0);
                        // Autre type, autre adresse ou autre clé : l'essai
                        // fait ne vaut plus.
                        if (d.discovery.is_some() || d.gemini.is_some()) && !d.fresh() {
                            d.discovery = None;
                            d.gemini = None;
                            d.list = ModelList::default();
                        }
                        match d.kind {
                            Kind::Gemini => self.gemini_fields(ui, &mut d),
                            Kind::Api(_) => self.api_fields(ui, &mut d),
                        }
                    });
                ui.add_space(6.0);
                if let Some(m) = &self.services_ui.message {
                    kit::callout(ui, p.warn, m);
                    ui.add_space(4.0);
                }
                // À une adresse de cet ordinateur : voxbridge n'envoie rien en
                // ligne (ce que fait ce programme ensuite lui appartient).
                if d.kind != Kind::Gemini && sink_of(&d.base_url) == Sink::Local {
                    kit::status_line(
                        ui,
                        icons::SHIELD_CHECK,
                        p.local,
                        tr!(
                            "Adresse de cet ordinateur : voxbridge n'envoie rien en ligne pour ce serveur.",
                            "An address on this computer: voxbridge sends nothing online for this server.",
                            "本机地址：voxbridge 不会为此服务器向网上发送任何内容。",
                        ),
                    );
                } else {
                    kit::callout(ui, p.sub, kind_receives(d.kind));
                }
                can_save.set(d.can_save());
                gemini.set(d.kind == Kind::Gemini);
            },
            |ui| {
                let label = if editing {
                    tr!("Enregistrer", "Save", "保存")
                } else {
                    tr!("Ajouter", "Add", "添加")
                };
                let save = kit::button(ui, "", label, Button::Confirm, can_save.get())
                    .on_disabled_hover_text(if gemini.get() {
                        tr!(
                            "Collez la clé, puis « Tester et lire ses modèles ».",
                            "Paste the key, then “Test and read its models”.",
                            "粘贴密钥，然后点击“测试并读取模型”。",
                        )
                    } else {
                        tr!(
                            "Un nom, une adresse, puis « Tester et lire ses modèles ».",
                            "A name, an address, then “Test and read its models”.",
                            "填写名称和地址，然后点击“测试并读取模型”。",
                        )
                    })
                    .clicked();
                let cancel = kit::button(
                    ui,
                    "",
                    tr!("Annuler", "Cancel", "取消"),
                    Button::Quiet,
                    true,
                )
                .clicked();
                (save, cancel)
            },
        );
        if save {
            let saved = match d.kind {
                Kind::Gemini => self.save_gemini(&d),
                Kind::Api(protocol) => self.save_service(&d, protocol),
            };
            match saved {
                Ok(()) => self.services_ui.message = None,
                Err(e) => {
                    self.services_ui.message = Some(tr!(
                        format!("Trousseau du système : {e}"),
                        format!("System keyring: {e}"),
                        format!("系统密钥环：{e}"),
                    ));
                    self.services_ui.dialog = Some(d);
                }
            }
        } else if !(cancel || closed) {
            self.services_ui.dialog = Some(d);
        } else {
            self.services_ui.message = None;
        }
    }

    /// Google Gemini : la clé, où en créer une, l'essai (les modèles
    /// qu'elle ouvre, lus chez Google).
    fn gemini_fields(&mut self, ui: &mut egui::Ui, d: &mut ServiceDialog) {
        let p = pal();
        let width = ui.available_width();
        field_label(ui, tr!("Clé", "Key", "密钥"));
        ui.add(
            theme::field(&mut d.key)
                .password(true)
                .hint_text(if d.has_key {
                    tr!(
                        "Collez la nouvelle clé",
                        "Paste the new key",
                        "粘贴新的密钥",
                    )
                } else {
                    tr!(
                        "Collez la clé Gemini",
                        "Paste the Gemini key",
                        "粘贴 Gemini 密钥",
                    )
                })
                .desired_width(width),
        );
        // Une clé à remplacer existe déjà : le lien ne sert qu'à l'ajout.
        if !d.has_key {
            self.key_page_link(ui);
        }
        line(
            ui,
            tr!(
                "La clé reste dans le trousseau du système, jamais dans un fichier. Le test lit chez Google les modèles qu'elle ouvre.",
                "The key stays in the system keyring, never in a file. The test reads from Google the models it opens.",
                "密钥保存在系统密钥环中，绝不写入文件。测试会从 Google 读取此密钥可用的模型。",
            ),
            p.faint,
        );
        let result = d.gemini_result();
        let testing = d.gemini.is_some() && result.is_none();
        let typed = !d.key.trim().is_empty();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let test = kit::button(
                ui,
                "",
                tr!(
                    "Tester et lire ses modèles",
                    "Test and read its models",
                    "测试并读取模型",
                ),
                Button::Quiet,
                typed && !testing,
            )
            .on_disabled_hover_text(tr!(
                "Collez d'abord la clé.",
                "Paste the key first.",
                "请先粘贴密钥。",
            ));
            if test.clicked() {
                d.asked = d.access();
                d.gemini = Some(spawn_gemini_check(d.key.trim().to_owned(), ui.ctx()));
            }
            if testing {
                ui.spinner();
            }
        });
        match &result {
            Some(Ok(found)) => {
                let n = found.models.len();
                let reach = gemini_reach(&found.models);
                ui.horizontal_top(|ui| {
                    ui.label(
                        RichText::new(icons::CHECK_CIRCLE)
                            .font(regular(15.0))
                            .color(p.local),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr!(
                                format!("Google accepte cette clé : {n} modèles, dont {reach}."),
                                format!("Google accepts this key: {n} models, including {reach}."),
                                format!("Google 接受此密钥：共 {n} 个模型，其中{reach}。"),
                            ))
                            .font(regular(13.0))
                            .color(p.text),
                        )
                        .wrap(),
                    );
                });
            }
            Some(Err(e)) => kit::callout(
                ui,
                p.warn,
                &tr!(
                    format!("Échec de l'essai : {e}"),
                    format!("The test failed: {e}"),
                    format!("测试失败：{e}"),
                ),
            ),
            None => {}
        }
    }

    /// « Pas encore de clé ? En créer une sur Google AI Studio ».
    fn key_page_link(&mut self, ui: &mut egui::Ui) {
        let p = pal();
        let link = ui
            .add(
                egui::Label::new(
                    RichText::new(format!(
                        "{}  {}",
                        tr!(
                            "Pas encore de clé ? En créer une sur Google AI Studio",
                            "No key yet? Create one on Google AI Studio",
                            "还没有密钥？在 Google AI Studio 创建一个",
                        ),
                        icons::ARROW_SQUARE_OUT
                    ))
                    .font(regular(13.0))
                    .color(p.cloud),
                )
                .sense(egui::Sense::click()),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(KEY_PAGE);
        if link.clicked() {
            self.services_ui.link_error = crate::open_outside(KEY_PAGE).err();
        }
        if let Some(e) = &self.services_ui.link_error {
            ui.add(egui::Label::new(RichText::new(e).font(regular(12.5)).color(p.warn)).wrap());
        }
    }

    /// Google Gemini : la clé essayée rejoint le trousseau, les modèles lus
    /// à l'essai servent tout de suite.
    fn save_gemini(&mut self, d: &ServiceDialog) -> Result<(), String> {
        secrets::save_gemini_api_key(d.key.trim())?;
        self.refresh_key();
        if let Some(Ok(cache)) = d.gemini_result() {
            self.models.fill(cache);
        }
        self.assistant.keys_changed();
        Ok(())
    }

    /// Un service : nom, adresse, clé (System One : le modèle), l'essai et
    /// les modèles trouvés.
    fn api_fields(&mut self, ui: &mut egui::Ui, d: &mut ServiceDialog) {
        let Kind::Api(protocol) = d.kind else {
            return;
        };
        let p = pal();
        let width = ui.available_width();
        field_label(ui, tr!("Nom", "Name", "名称"));
        ui.add(
            theme::field(&mut d.name)
                .hint_text(tr!("Nom affiché", "Display name", "显示名称"))
                .desired_width(width),
        );
        field_label(ui, tr!("Adresse", "Address", "地址"));
        ui.add(
            theme::field(&mut d.base_url)
                .hint_text(if d.here {
                    "http://127.0.0.1:…/v1"
                } else {
                    "https://…/v1"
                })
                .desired_width(width),
        );
        field_label(ui, tr!("Clé", "Key", "密钥"));
        ui.add(
            theme::field(&mut d.key)
                .password(true)
                .hint_text(if d.has_key {
                    tr!(
                        "Vide : la clé enregistrée reste",
                        "Empty: the saved key stays",
                        "留空：保留已保存的密钥",
                    )
                } else {
                    tr!(
                        "Collez la clé (si le service en demande une)",
                        "Paste the key (if the service needs one)",
                        "粘贴密钥（如服务需要）",
                    )
                })
                .desired_width(width),
        );
        if protocol == TriageProtocol::SystemOne {
            field_label(ui, tr!("Modèle", "Model", "模型"));
            ui.add(
                theme::field(&mut d.model)
                    .hint_text(tr!("Nom du modèle", "Model name", "模型名称"))
                    .desired_width(width),
            );
        }
        line(
            ui,
            tr!(
                "La clé reste dans le trousseau du système, jamais dans un fichier. Le test demande au service sa liste de modèles ; s'il en a peu, chacun reçoit une phrase d'essai.",
                "The key stays in the system keyring, never in a file. The test asks the service for its model list; if there are few, each one gets a test sentence.",
                "密钥保存在系统密钥环中，绝不写入文件。测试会向服务获取模型列表；若数量不多，每个模型会收到一句测试语句。",
            ),
            p.faint,
        );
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
                tr!(
                    "Tester et lire ses modèles",
                    "Test and read its models",
                    "测试并读取模型",
                ),
                Button::Quiet,
                ready && !testing,
            )
            .on_disabled_hover_text(tr!(
                "Donnez d'abord son adresse.",
                "Give its address first.",
                "请先填写地址。",
            ));
            if test.clicked() {
                let key = Some(d.key.trim().to_owned()).filter(|k| !k.is_empty());
                let model =
                    (protocol == TriageProtocol::SystemOne).then(|| d.model.trim().to_owned());
                // Même adresse et même format : les essais faits restent.
                let known = d
                    .service_id()
                    .filter(|_| d.unchanged())
                    .and_then(|id| self.cfg.services.iter().find(|s| s.id == id))
                    .map(|s| s.models.clone())
                    .unwrap_or_default();
                d.asked = d.access();
                d.list = ModelList::default();
                d.discovery = Some(spawn_discovery(
                    protocol,
                    d.base_url.trim().to_owned(),
                    key,
                    d.service_id(),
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
                if let Some(RowAction::Try(m)) = d.list.show(ui, salt, &found.models, height, false)
                {
                    let (_, url, key) = d.access();
                    let key = Some(key).filter(|k| !k.is_empty());
                    d.list
                        .start(protocol, &url, key, d.service_id(), m, ui.ctx());
                }
                discovery_notes(ui, found);
            }
            Some(Err(e)) => kit::callout(ui, p.warn, e),
            None => {}
        }
    }

    /// Un service : sa clé rejoint le trousseau (vide : celle enregistrée
    /// reste ; sans clé : [`ServiceDialog::keyless_after`]), le service et
    /// ses modèles rejoignent la configuration.
    fn save_service(&mut self, d: &ServiceDialog, protocol: TriageProtocol) -> Result<(), String> {
        let id = match &d.editing {
            Some(Declared::Service(id)) => id.clone(),
            _ => self.new_service_id(),
        };
        let key = d.key.trim();
        if !key.is_empty() {
            secrets::save_service_key(&id, key)?;
        }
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
            protocol,
            base_url: d.base_url.trim().to_owned(),
            models,
            keyless: d.keyless_after(),
        };
        match self.cfg.services.iter_mut().find(|s| s.id == id) {
            Some(s) => *s = service,
            None => self.cfg.services.push(service),
        }
        self.services_ui.tails.remove(&id);
        self.services_ui.lists.remove(&id);
        self.service_key_changed();
        Ok(())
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
        let id = match self.services_ui.remove.clone() {
            None => return,
            Some(Declared::Gemini) => return self.gemini_remove_modal(ctx),
            Some(Declared::Service(id)) => id,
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
        let declared = Declared::Service(id.clone());
        let also = self
            .uses()
            .also(|o| used_pages(&o.list, |e| declared_serves(&declared, e)).is_some());
        let warn = kit::modal_warning;
        let answer = kit::confirm(
            ctx,
            "retirer-service",
            &tr!(
                format!("Retirer « {name} » ?"),
                format!("Remove “{name}”?"),
                format!("移除“{name}”？"),
            ),
            tr!("Retirer", "Remove", "移除"),
            |ui| {
                kit::modal_text(
                    ui,
                    tr!(
                        "Le service disparaît de la liste et sa clé est effacée du trousseau du système.",
                        "The service disappears from the list and its key is erased from the system keyring.",
                        "该服务将从列表中移除，其密钥也将从系统密钥环中移除。",
                    ),
                    false,
                );
                if used {
                    warn(
                        ui,
                        tr!(
                            "Le tri s'en sert : votre choix restera, et ce service ne répondra plus jusqu'à ce que vous en choisissiez un autre.",
                            "Triage uses it: your choice will stay, and this service will no longer answer until you choose another one.",
                            "筛选正在使用它：您的选择会保留，但在您另选服务之前它不会再响应。",
                        ),
                    );
                }
                if text_used {
                    warn(
                        ui,
                        tr!(
                            "L'assistant s'en sert pour le texte : votre choix restera ; son secours prendra le relais s'il y en a un, sinon l'assistant ne démarrera pas tant que vous n'aurez pas choisi un autre modèle.",
                            "The assistant uses it for text: your choice will stay; its backup will take over if there is one, otherwise the assistant won't start until you choose another model.",
                            "助手正在用它生成文本：您的选择会保留；如有备用将由备用接替，否则在您另选模型之前助手无法启动。",
                        ),
                    );
                }
                if backup_only {
                    warn(
                        ui,
                        tr!(
                            "Il sert de secours à l'assistant : il n'y aura plus de secours tant que vous n'en aurez pas choisi un autre.",
                            "It is the assistant's backup: there will be no backup until you choose another one.",
                            "它是助手的备用：在您另选之前将没有备用。",
                        ),
                    );
                }
                if recap_used {
                    warn(
                        ui,
                        tr!(
                            "Le résumé et les questions s'en servent : votre choix restera ; leur secours prendra le relais s'il y en a un.",
                            "The summary and questions use it: your choice will stay; their backup will take over if there is one.",
                            "摘要与提问正在使用它：您的选择会保留；如有备用将由备用接替。",
                        ),
                    );
                }
                if let Some(also) = &also {
                    warn(ui, also);
                }
            },
        );
        if answer == Some(true) {
            match secrets::delete_service_key(&id) {
                Ok(()) => {
                    self.cfg.services.retain(|s| s.id != id);
                    self.services_ui.tails.remove(&id);
                    self.services_ui.rediscover.remove(&id);
                    self.service_key_changed();
                }
                Err(e) => {
                    self.services_ui.message = Some(tr!(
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

    /// « Retirer Google Gemini ? » : sa clé quitte le trousseau ; les
    /// activités qui le choisissent gardent leur choix et attendent une clé
    /// (ou passent à leurs relais).
    fn gemini_remove_modal(&mut self, ctx: &egui::Context) {
        let tail = self.key_tail.clone().unwrap_or_default();
        let env = self.key_env;
        let uses = self.uses();
        let pages = used_pages(&uses.list, |e| e.sink == Sink::Google);
        let also = uses.also(|o| used_pages(&o.list, |e| e.sink == Sink::Google).is_some());
        let answer = kit::confirm(
            ctx,
            "retirer-gemini",
            tr!(
                "Retirer Google Gemini ?",
                "Remove Google Gemini?",
                "移除 Google Gemini？",
            ),
            tr!("Retirer", "Remove", "移除"),
            |ui| {
                kit::modal_text(
                    ui,
                    &tr!(
                        format!(
                            "Sa clé, qui se termine par « {tail} », est effacée du trousseau du système."
                        ),
                        format!(
                            "Its key, ending with “{tail}”, is erased from the system keyring."
                        ),
                        format!("其以“{tail}”结尾的密钥将从系统密钥环中删除。"),
                    ),
                    false,
                );
                if env {
                    kit::modal_text(
                        ui,
                        tr!(
                            "La variable GEMINI_API_KEY prendra le relais.",
                            "The GEMINI_API_KEY variable will take over.",
                            "之后将改用 GEMINI_API_KEY 变量。",
                        ),
                        true,
                    );
                } else {
                    if let Some(pages) = &pages {
                        kit::modal_warning(
                            ui,
                            &tr!(
                                format!(
                                    "S'en servent : {pages}. Ces choix resteront ; leurs relais prendront la suite s'ils en ont, sinon il faudra une autre clé."
                                ),
                                format!(
                                    "Used by: {pages}. These choices will stay; their backups will take over if they have any, otherwise another key will be needed."
                                ),
                                format!(
                                    "正在使用它：{pages}。这些选择会保留；如有备用将由备用接替，否则需要另一个密钥。"
                                ),
                            ),
                        );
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
                    self.refresh_key();
                    self.assistant.keys_changed();
                    self.services_ui.message = None;
                }
                Err(e) => {
                    self.services_ui.message = Some(tr!(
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

    use TriageProtocol::{Anthropic, Chat, SystemOne};

    fn hosted() -> ServiceConfig {
        ServiceConfig {
            id: "s1".into(),
            name: "Hébergeur".into(),
            protocol: Anthropic,
            base_url: "https://h.example/v1".into(),
            models: Vec::new(),
            keyless: false,
        }
    }

    fn slot<T>(result: Option<Result<T, String>>) -> Arc<Mutex<Option<Result<T, String>>>> {
        Arc::new(Mutex::new(result))
    }

    /// Google Gemini se propose à l'ajout s'il n'est pas déclaré, jamais
    /// pour un service modifié ; Gemini modifié n'a que sa clé. Le type
    /// choisi d'office reste un format d'API (aucun fournisseur d'office).
    #[test]
    fn gemini_is_offered_only_where_it_can_be_added() {
        let add = ServiceDialog::add(false);
        assert_eq!(
            add.kinds,
            [
                Kind::Api(Chat),
                Kind::Api(Anthropic),
                Kind::Gemini,
                Kind::Api(SystemOne)
            ]
        );
        assert_eq!(add.kind, Kind::Api(Chat));
        assert_eq!(ServiceDialog::add(true).kinds, APIS);
        let edit = ServiceDialog::edit(&hosted(), true);
        assert_eq!(
            (edit.kinds.as_slice(), edit.kind),
            (&APIS[..], Kind::Api(Anthropic))
        );
        assert_eq!(edit.service_id().as_deref(), Some("s1"));
        for d in [ServiceDialog::add_gemini(), ServiceDialog::edit_gemini()] {
            assert_eq!(
                (d.kinds.as_slice(), d.kind),
                (&[Kind::Gemini][..], Kind::Gemini)
            );
            assert_eq!(d.service_id(), None);
        }
    }

    /// Google Gemini s'enregistre avec la clé que Google vient d'accepter,
    /// telle quelle ; un service, avec un nom, une adresse et un essai
    /// réussi de ce qui est saisi (ou rien de changé dans son adresse ni
    /// son format).
    #[test]
    fn saving_needs_what_the_kind_asks_for() {
        let mut d = ServiceDialog::add_gemini();
        assert!(!d.can_save(), "sans clé");
        d.key = "  clé-a ".into();
        assert!(!d.can_save(), "clé pas essayée");
        d.asked = d.access();
        d.gemini = Some(slot(None));
        assert!(!d.can_save(), "essai en cours");
        let found = ModelCache {
            fetched_at: 0,
            models: Vec::new(),
        };
        d.gemini = Some(slot(Some(Ok(found))));
        assert!(d.can_save(), "ni nom ni adresse pour Gemini");
        d.key = "clé-b".into();
        assert!(!d.can_save(), "une autre clé que celle essayée");
        d.asked = d.access();
        d.gemini = Some(slot(Some(Err("HTTP 400".into()))));
        assert!(!d.can_save(), "clé refusée");

        let mut d = ServiceDialog::add(false);
        d.name = "Hébergeur".into();
        d.base_url = "https://h.example/v1".into();
        assert!(!d.can_save(), "pas essayé");
        d.asked = d.access();
        let found = Discovery {
            models: Vec::new(),
            errors: Vec::new(),
            untested: 0,
            without_chat: 0,
        };
        d.discovery = Some(slot(Some(Ok(found))));
        assert!(d.can_save());
        d.base_url = "https://autre.example/v1".into();
        assert!(!d.can_save(), "essai fait sur une autre adresse");

        let mut d = ServiceDialog::edit(&hosted(), true);
        assert!(d.can_save(), "rien de changé : pas d'essai à refaire");
        d.kind = Kind::Api(Chat);
        assert!(!d.can_save(), "autre format : un essai");
    }

    /// Seul un ajout essayé sans clé déclare un service sans clé : « Ajouter
    /// la clé de … » puis « Enregistrer » sans rien coller (ou un trousseau
    /// illisible) le laisse tel quel.
    #[test]
    fn only_an_add_tried_without_key_is_keyless() {
        let mut d = ServiceDialog::add_here();
        assert!(d.keyless_after(), "ajouté et essayé sans clé");
        d.key = "sk-1".into();
        assert!(!d.keyless_after(), "ajouté avec sa clé");
        for has_key in [false, true] {
            let d = ServiceDialog::edit(&hosted(), has_key);
            assert!(
                !d.keyless_after(),
                "clé enregistrée ou introuvable : il en demande une"
            );
        }
        let here = ServiceConfig {
            keyless: true,
            ..hosted()
        };
        let mut d = ServiceDialog::edit(&here, false);
        assert!(d.keyless_after(), "toujours sans clé");
        d.key = " sk-2 ".into();
        assert!(!d.keyless_after(), "une clé collée : il en a une");
    }

    /// Une ligne par service déclaré : Google Gemini seulement avec une
    /// clé ; celle de la variable d'environnement ne se retire pas d'ici.
    #[test]
    fn each_declared_service_has_its_row() {
        assert_eq!(RowView::gemini(None, "", true), None);
        let stored = RowView::gemini(Some(KeySource::Keyring), "abcd", false).unwrap();
        assert_eq!(stored.declared, Declared::Gemini);
        assert!(stored.key.contains("« abcd »"), "{}", stored.key);
        assert_eq!((stored.note, stored.locked), (None, None));
        let both = RowView::gemini(Some(KeySource::Keyring), "abcd", true).unwrap();
        assert!(both.note.is_some_and(|n| n.contains("GEMINI_API_KEY")));
        assert_eq!(both.locked, None);
        let env = RowView::gemini(Some(KeySource::Environment), "wxyz", true).unwrap();
        assert!(env.key.contains("GEMINI_API_KEY") && env.key.contains("« wxyz »"));
        assert!(
            env.locked.is_some(),
            "retirée là où la variable est définie"
        );

        let row = RowView::service(&hosted(), None);
        assert_eq!(row.declared, Declared::Service("s1".into()));
        assert_eq!(row.sub, "Compatible Anthropic · h.example");
        assert_eq!(row.icon, icons::GLOBE_SIMPLE);
        assert!(row.key.starts_with("Clé introuvable"), "{}", row.key);
        assert_eq!(row.locked, None);
        // Un serveur sur cet ordinateur, déclaré sans clé : son port dit
        // lequel.
        let here = ServiceConfig {
            base_url: "http://127.0.0.1:8931/v1".into(),
            protocol: Chat,
            keyless: true,
            ..hosted()
        };
        let row = RowView::service(&here, None);
        assert_eq!(row.sub, "Compatible OpenAI · 127.0.0.1:8931");
        assert_eq!(row.icon, icons::DESKTOP);
        assert_eq!(row.key, "Sans clé.");
        assert!(
            RowView::service(&hosted(), Some("efgh"))
                .key
                .contains("« efgh »")
        );
    }

    /// L'essai d'une clé Gemini dit ce qu'elle ouvre dans voxbridge.
    #[test]
    fn a_gemini_key_says_what_it_opens() {
        let m = |id: &str, method: &str| ModelInfo {
            id: id.into(),
            display_name: String::new(),
            methods: vec![method.into()],
        };
        let models = [
            m("gemini-9-live-translate", "bidiGenerateContent"),
            m("gemini-9-transcribe-live", "bidiGenerateContent"),
            m("gemini-9-flash-tts", "generateContent"),
            m("gemini-9-pro-tts", "generateContent"),
            m("gemini-9-flash", "generateContent"),
            m("imagen-9", "predict"),
        ];
        assert_eq!(
            gemini_reach(&models),
            "1 pour la traduction en direct, 1 pour l'écoute, 2 pour la voix, 1 pour le texte"
        );
    }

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
