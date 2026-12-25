//! Services en ligne déclarés par l'utilisateur sur la page « Modèles et
//! services » : Google Gemini (sa clé suffit) et les services à une adresse
//! (compatibles OpenAI ou Anthropic, System One). Leur ligne, la fenêtre
//! d'ajout ou de modification (« Tester et lire ses modèles »), la liste de
//! leurs modèles avec ses essais, leur retrait.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Align, Layout, RichText};
use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};
use voxbridge_core::usages::{self, Sink, sink_of};
use voxbridge_gemini::models::{self as gemini_models, Family, ModelCache, ModelInfo};

use super::VoxApp;
use super::chain::key_missing_badge;
use super::job::Job;
use super::keys::Trouble;
use super::models_page::{block, line, unused, used_by, used_pages};
use super::profiles::Uses;
use super::text_models::fold;
use crate::i18n::{colon, stopped_unexpectedly, tr};
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::secrets::{self, KeyId, KeySource};
use crate::services::discovery::{self, DISCOVER_MAX, Discovery};
use crate::services::http::same_server;
use crate::theme::{self, pal, regular};

/// Découverte en cours (« Tester et découvrir ») : vide tant qu'elle tourne.
type DiscoverySlot = Job<Result<Discovery, String>>;

/// Essai d'une clé Gemini : les modèles qu'elle ouvre, lus chez Google.
type GeminiSlot = Job<Result<ModelCache, String>>;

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

/// Une relecture de `service` partie avant cet enregistrement ne le décrit
/// plus : autre adresse ou autre protocole.
fn rediscovery_stale(service: &ServiceConfig, protocol: TriageProtocol, base_url: &str) -> bool {
    service.protocol != protocol || service.base_url != base_url
}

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
}

/// La clé d'un essai.
enum TrialKey {
    /// Tapée dans la fenêtre.
    Typed(String),
    /// Celle du service enregistré.
    Of(ServiceConfig),
    /// Sans clé.
    Without,
}

impl TrialKey {
    /// Peut attendre le trousseau : hors du fil de la fenêtre.
    fn read(self) -> Result<Option<String>, String> {
        match self {
            Self::Typed(key) => Ok(Some(key)),
            Self::Of(service) => secrets::trial_key(&service),
            Self::Without => Ok(None),
        }
    }
}

/// La clé d'un service à l'enregistrement.
#[derive(Debug, PartialEq, Eq)]
enum KeyChange<'a> {
    /// Une clé collée : elle remplace.
    Save(&'a str),
    /// Autre serveur sans clé collée : l'ancienne s'efface.
    Forget,
    Keep,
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
    asked: (Kind, String, String, String),
    list: ModelList,
    /// L'enregistrement a échoué.
    failure: Option<String>,
    /// Service modifié : son format, son adresse et son modèle (System One).
    original: Option<(TriageProtocol, String, String)>,
    /// Modification : une clé est enregistrée (champ vide = elle reste).
    has_key: bool,
    /// Modification : le service est déclaré sans clé.
    keyless: bool,
    /// Ouverte depuis « Sur cet ordinateur » : un serveur à une adresse de
    /// cette machine.
    here: bool,
    /// Rang de cette ouverture : ses champs ont leur propre identifiant, egui
    /// ne leur rend pas l'historique d'annulation d'une autre fenêtre.
    opening: u64,
}

impl ServiceDialog {
    fn new(editing: Option<Declared>, kinds: Vec<Kind>, kind: Kind) -> Self {
        static OPENINGS: AtomicU64 = AtomicU64::new(0);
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
            asked: (kind, String::new(), String::new(), String::new()),
            list: ModelList::default(),
            failure: None,
            original: None,
            has_key: false,
            keyless: false,
            here: false,
            opening: OPENINGS.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Le type vient d'être changé (il était `before`) : de Google Gemini à un
    /// service, ou l'inverse, la clé collée ne suit pas (elle n'est pas pour
    /// ce destinataire).
    fn kind_changed_from(&mut self, before: Kind) {
        if (before == Kind::Gemini) != (self.kind == Kind::Gemini) {
            self.key.clear();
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
        let model = s.models.first().map(|m| m.id.clone()).unwrap_or_default();
        Self {
            name: s.name.clone(),
            base_url: s.base_url.clone(),
            original: Some((s.protocol, s.base_url.clone(), model.clone())),
            model,
            has_key,
            keyless: s.keyless,
            ..Self::new(Some(Declared::Service(s.id.clone())), APIS.to_vec(), kind)
        }
    }

    /// Type, adresse, clé et modèle saisis (Gemini : pas d'adresse ; modèle :
    /// System One seul).
    fn access(&self) -> (Kind, String, String, String) {
        let url = match self.kind {
            Kind::Gemini => String::new(),
            Kind::Api(_) => self.base_url.trim().to_owned(),
        };
        let key = self.key.trim().to_owned();
        (self.kind, url, key, self.typed_model().to_owned())
    }

    /// Le modèle que l'utilisateur donne lui-même : un serveur System One n'a
    /// pas de liste.
    fn typed_model(&self) -> &str {
        match self.kind {
            Kind::Api(TriageProtocol::SystemOne) => self.model.trim(),
            _ => "",
        }
    }

    /// Le service enregistré sera déclaré sans clé. Une clé collée : non.
    /// Sans clé collée, un ajout ou un changement de serveur : oui, son essai
    /// (obligatoire) a réussi sans. Une autre modification ne change rien : ni
    /// une clé introuvable au trousseau, ni un essai fait avec la clé
    /// enregistrée ne disent que le service s'en passe.
    fn keyless_after(&self) -> bool {
        match (&self.editing, self.key.trim().is_empty()) {
            (_, false) => false,
            (None, true) => true,
            (Some(_), true) => self.keyless || self.moved(),
        }
    }

    /// Le service modifié répond toujours à la même adresse, dans le même
    /// format, avec le même modèle donné.
    fn unchanged(&self) -> bool {
        self.original.as_ref().is_some_and(|(p, url, model)| {
            self.kind == Kind::Api(*p)
                && url.trim() == self.base_url.trim()
                && (*p != TriageProtocol::SystemOne || model.trim() == self.typed_model())
        })
    }

    /// Modification : l'adresse saisie mène à un autre serveur.
    fn moved(&self) -> bool {
        self.original
            .as_ref()
            .is_some_and(|(_, url, _)| !same_server(url, &self.base_url))
    }

    /// Le service dont la clé enregistrée peut partir à l'adresse saisie :
    /// celui qu'on modifie, tant qu'il reste sur son serveur.
    fn stored_key_id(&self) -> Option<String> {
        self.service_id().filter(|_| !self.moved())
    }

    /// La clé d'un essai de ce qui est saisi, au format `protocol`.
    fn trial_key(&self, services: &[ServiceConfig], protocol: TriageProtocol) -> TrialKey {
        let typed = self.key.trim();
        if !typed.is_empty() {
            return TrialKey::Typed(typed.to_owned());
        }
        self.stored_key_id()
            .and_then(|id| services.iter().find(|s| s.id == id))
            .map_or(TrialKey::Without, |s| {
                TrialKey::Of(ServiceConfig {
                    protocol,
                    ..s.clone()
                })
            })
    }

    /// Ce que l'enregistrement fait de la clé du trousseau.
    fn key_change(&self) -> KeyChange<'_> {
        match self.key.trim() {
            "" if self.moved() => KeyChange::Forget,
            "" => KeyChange::Keep,
            key => KeyChange::Save(key),
        }
    }

    /// Le service modifié (aucun : ajout, ou Google Gemini).
    fn service_id(&self) -> Option<String> {
        match &self.editing {
            Some(Declared::Service(id)) => Some(id.clone()),
            _ => None,
        }
    }

    fn result(&self) -> Option<Result<Discovery, String>> {
        self.discovery.as_ref().and_then(Job::result)
    }

    fn gemini_result(&self) -> Option<Result<ModelCache, String>> {
        self.gemini.as_ref().and_then(Job::result)
    }

    /// L'essai porte sur ce qui est saisi maintenant.
    fn fresh(&self) -> bool {
        self.asked == self.access()
    }

    /// L'essai réussi qui porte sur ce qui est saisi : les modèles lus à une
    /// autre adresse ne sont pas ceux de ce service.
    fn found(&self) -> Option<Discovery> {
        self.result()?.ok().filter(|_| self.fresh())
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
                let tested = self.found().is_some();
                !self.name.trim().is_empty()
                    && !self.base_url.trim().is_empty()
                    && (tested || self.unchanged())
            }
        }
    }

    fn title(&self) -> &'static str {
        match (&self.editing, self.kinds.as_slice()) {
            (Some(Declared::Gemini), _) => tr!("options.edit_google_gemini"),
            (Some(Declared::Service(_)), _) => {
                tr!("options.edit_the_service")
            }
            (None, [Kind::Gemini]) => add_gemini_label(),
            (None, _) if self.here => add_server_label(),
            (None, _) => tr!("common.add_a_service"),
        }
    }
}

/// L'action qui ouvre la fenêtre d'un serveur sur cet ordinateur, en
/// bouton et en titre.
pub(super) fn add_server_label() -> &'static str {
    tr!("options.add_a_server")
}

/// L'action qui ouvre la fenêtre de la clé Gemini, du même nom partout
/// (accueil, activités, Modèles et services) et en titre de cette fenêtre.
pub(super) fn add_gemini_label() -> &'static str {
    tr!("options.add_a_gemini_key")
}

/// La clé, masquée.
fn key_field(ui: &mut egui::Ui, key: &mut String, hint: &str) -> egui::Response {
    let width = ui.available_width();
    field_label(ui, tr!("options.key"));
    let field = ui.add(
        theme::field(key)
            .password(true)
            .hint_text(hint)
            .desired_width(width),
    );
    // Aucun historique d'annulation : egui le garde après la fermeture de la
    // fenêtre, et Ctrl+Z ferait revenir la clé.
    if let Some(mut state) = TextEditState::load(ui.ctx(), field.id) {
        state.clear_undoer();
        state.store(ui.ctx(), field.id);
    }
    field
}

/// Lit chez Google, dans son fil, les modèles que `key` ouvre.
fn spawn_gemini_check(key: String, ctx: &egui::Context) -> GeminiSlot {
    Job::spawn(ctx, move || ModelCache::read(&key))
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
    tr!("options.for_live_translation_for_listening_for")
}

/// Lance une découverte dans son fil. `known` : essais déjà faits, repris.
fn spawn_discovery(
    protocol: TriageProtocol,
    base_url: String,
    key: TrialKey,
    model: Option<String>,
    known: Vec<ServiceModel>,
    ctx: &egui::Context,
) -> DiscoverySlot {
    Job::spawn(ctx, move || {
        let same_key = !matches!(key, TrialKey::Typed(_));
        let key = key.read()?;
        let mut result = discovery::discover(protocol, &base_url, key.as_deref(), model.as_deref());
        if let Ok(d) = &mut result {
            d.keep_trials(&known, same_key);
            if d.audio_unread.is_some() {
                discovery::keep_audio(&mut d.models, &known);
            }
        }
        result
    })
}

/// Ce que le modèle sait faire d'après son dernier essai, ou pourquoi il n'a
/// pas répondu ; sa couleur.
fn capability_label(m: &ServiceModel) -> (String, egui::Color32) {
    let p = pal();
    if m.refused {
        let text = match m.short_error() {
            "" => tr!("options.refused_for_this_key"),
            why => why,
        };
        return (text.to_owned(), p.warn);
    }
    match m.capability {
        Capability::Decision => (tr!("options.triage_and_text").into(), p.local),
        Capability::Text => (tr!("options.text").into(), p.local),
        Capability::Transcription => (tr!("options.listening").into(), p.local),
        Capability::Speech => {
            let text = match m.voices.len() {
                0 => tr!("options.voice").into(),
                n => tr!("options.voice_to_choose_from"),
            };
            (text, p.local)
        }
        Capability::Unknown if !m.error.is_empty() => {
            (tr!("options.no_answer", m.short_error()), p.warn)
        }
        Capability::Unknown => (tr!("options.not_tried").into(), p.faint),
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
type TrialSlot = Job<ServiceModel>;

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
            let Some(done) = slot.result() else {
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
                    .hint_text(tr!("options.search_among_models"))
                    .desired_width(ui.available_width().min(360.0)),
            );
        } else {
            self.query.clear();
        }
        let shown = matching(models, &self.query, long && brief);
        if shown.is_empty() {
            let query = self.query.trim().to_owned();
            let text = if query.is_empty() {
                tr!("options.no_model_tried_yet_search_for").to_owned()
            } else {
                tr!("options.no_model_matches")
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

    /// Essaie `m` dans son fil.
    fn start(
        &mut self,
        protocol: TriageProtocol,
        base_url: &str,
        key: TrialKey,
        m: ServiceModel,
        ctx: &egui::Context,
    ) {
        let base_url = base_url.trim().to_owned();
        let id_of = m.id.clone();
        let failed = ServiceModel {
            error: stopped_unexpectedly().to_owned(),
            ..m.clone()
        };
        let trial = Job::spawn_or(
            ctx,
            move || failed,
            move || match key.read() {
                Ok(key) => discovery::try_model(protocol, &base_url, key.as_deref(), &m),
                Err(error) => ServiceModel { error, ..m },
            },
        );
        self.trials.insert(id_of, trial);
    }
}

/// Les modèles d'un service enregistré sans nouvel essai. Un refus valait
/// pour l'ancienne clé : une nouvelle l'efface.
fn kept_models(models: &[ServiceModel], new_key: bool) -> Vec<ServiceModel> {
    let mut models = models.to_vec();
    if new_key {
        for m in models.iter_mut().filter(|m| m.refused) {
            m.refused = false;
            m.error.clear();
        }
    }
    models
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
                RichText::new(tr!("options.trying"))
                    .font(regular(12.5))
                    .color(p.sub),
            );
        } else {
            if removable
                && m.tried()
                && kit::button(ui, "", tr!("common.remove"), Button::Small, true)
                    .on_hover_text(tr!("options.removes_it_from_this_list_and"))
                    .clicked()
            {
                clicked = Some(RowAction::Forget(m.id.clone()));
            }
            if !usable(m)
                && kit::button(ui, "", tr!("options.try"), Button::Small, true)
                    .on_hover_text(tr!("options.reads_the_services_list_again_which"))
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
                [one] => tr!("options.alias"),
                [first, rest @ ..] => {
                    let n = rest.len();
                    tr!("options.alias_and_more")
                }
            };
            ui.add(
                egui::Label::new(RichText::new(alias).font(regular(12.0)).color(p.faint))
                    .truncate(),
            )
            .on_hover_text(m.aliases.join("\n"));
        });
        clicked
    })
    .inner
}

/// « Compatible OpenAI », « Compatible Anthropic », « System One ».
fn protocol_name(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => tr!("options.openai_compatible"),
        TriageProtocol::Anthropic => tr!("options.anthropic_compatible"),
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
        Kind::Gemini => tr!("options.googles_engines_live_translation_listening_voice"),
        Kind::Api(TriageProtocol::Chat) => tr!("options.the_most_common_format_text_goes"),
        Kind::Api(TriageProtocol::Anthropic) => tr!("options.requests_go_to_address_messages_text"),
        Kind::Api(TriageProtocol::SystemOne) => tr!("options.server_of_a_decision_triage_model"),
    }
}

/// Ce que le service recevra, selon son type.
fn kind_receives(kind: Kind) -> &'static str {
    match kind {
        Kind::Gemini => tr!("options.what_google_will_receive_for_the"),
        Kind::Api(TriageProtocol::SystemOne) => tr!("options.what_this_service_will_receive_the"),
        Kind::Api(TriageProtocol::Anthropic) => tr!("options.what_this_service_will_receive_if"),
        Kind::Api(TriageProtocol::Chat) => tr!("options.what_this_service_will_receive_depending"),
    }
}

/// Ce que la découverte n'a pas essayé.
fn discovery_notes(ui: &mut egui::Ui, d: &Discovery) {
    let p = pal();
    if let Some(why) = &d.audio_unread {
        line(ui, &tr!("services_discovery.audio_lists_unread"), p.warn);
    }
    if d.untested > 0 {
        let n = d.untested;
        line(ui, &tr!("options.models_announced_each_try_is_one"), p.sub);
    }
    if d.without_chat > 0 {
        let n = d.without_chat;
        line(
            ui,
            &tr!("options.left_out_according_to_the_service"),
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
    tr!("options.key_in_the_system_keyring_it")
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
    /// aussi) ; `tail` : la fin de sa clé, s'il en a une.
    fn service(s: &ServiceConfig, tail: Option<&str>) -> Self {
        let (icon, address) = match sink_of(&s.base_url) {
            Sink::Remote(host) => (icons::GLOBE_SIMPLE, host),
            _ => (icons::DESKTOP, usages::authority(&s.base_url).to_owned()),
        };
        let key = match tail {
            Some(tail) => keyring_line(tail),
            None if !s.needs_key() => tr!("options.no_key").into(),
            None => tr!("options.key_not_found_in_the_keyring").into(),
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

    /// Ce qui a échoué, service par service (trousseau, relecture).
    pub(super) fn services_messages(&self) -> Vec<String> {
        let name = |of: &Declared| match of {
            Declared::Gemini => Some(kind_name(Kind::Gemini)),
            Declared::Service(id) => {
                let service = self.cfg.services.iter().find(|s| s.id == *id);
                service.map(|s| s.name.as_str())
            }
        };
        self.services_ui
            .messages
            .iter()
            .filter_map(|(of, m)| Some(format!("{}{}{m}", name(of)?, colon())))
            .collect()
    }

    /// Fin de la clé d'un service.
    fn service_tail(&mut self, id: &str) -> Option<String> {
        self.keys
            .get(&KeyId::Service(id.to_owned()))
            .map(|(key, _)| secrets::key_tail(key))
    }

    /// Les lignes de « En ligne » : Google Gemini s'il est déclaré, puis
    /// les services hors de cet ordinateur.
    pub(super) fn online_rows(&mut self) -> Vec<RowView> {
        let tail = self.gemini_tail().unwrap_or_default();
        let gemini = RowView::gemini(self.gemini_source(), &tail, self.key_env);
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
            .filter_map(|(id, slot)| Some((id.clone(), slot.result()?)))
            .collect();
        for (id, result) in done {
            self.services_ui.rediscover.remove(&id);
            let message = match result {
                Ok(mut d) => {
                    let mut unread = None;
                    if let Some(s) = self.cfg.services.iter_mut().find(|s| s.id == id) {
                        // Essais finis pendant la découverte.
                        d.keep_trials(&s.models, true);
                        if let Some(why) = &d.audio_unread {
                            discovery::keep_audio(&mut d.models, &s.models);
                            unread = Some(tr!("services_discovery.audio_lists_unread"));
                        }
                        s.models = d.models;
                    }
                    self.assistant.keys_changed();
                    unread
                }
                Err(e) => Some(e),
            };
            self.services_ui.tell(Declared::Service(id), message);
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
                        Some(s) => ServiceDialog::edit(s, self.service_tail(&s.id).is_some()),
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

    /// « Relire ses modèles » d'un service : une découverte, sa clé à lui.
    fn rediscover(&mut self, service: &ServiceConfig, ctx: &egui::Context) {
        let model = (service.protocol == TriageProtocol::SystemOne)
            .then(|| service.models.first().map(|m| m.id.clone()))
            .flatten();
        let slot = spawn_discovery(
            service.protocol,
            service.base_url.clone(),
            TrialKey::Of(service.clone()),
            model,
            Vec::new(),
            ctx,
        );
        self.services_ui
            .tell(Declared::Service(service.id.clone()), None);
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
                let key = TrialKey::Of(service.clone());
                models_list.start(service.protocol, &service.base_url, key, m, ctx);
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
                            field_label(ui, tr!("options.type"));
                            let kinds: Vec<(Kind, &str)> =
                                d.kinds.iter().map(|k| (*k, kind_name(*k))).collect();
                            let before = d.kind;
                            kit::segmented(ui, &mut d.kind, &kinds);
                            d.kind_changed_from(before);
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
                        ui.push_id(d.opening, |ui| match d.kind {
                            Kind::Gemini => self.gemini_fields(ui, &mut d),
                            Kind::Api(_) => self.api_fields(ui, &mut d),
                        });
                    });
                ui.add_space(6.0);
                if let Some(why) = &d.failure {
                    kit::callout(ui, p.warn, why);
                    ui.add_space(4.0);
                }
                // À une adresse de cet ordinateur : voxbridge n'envoie rien en
                // ligne (ce que fait ce programme ensuite lui appartient).
                if d.kind != Kind::Gemini && sink_of(&d.base_url) == Sink::Local {
                    kit::status_line(
                        ui,
                        icons::SHIELD_CHECK,
                        p.local,
                        tr!("options.an_address_on_this_computer_voxbridge"),
                    );
                } else {
                    kit::callout(ui, p.sub, kind_receives(d.kind));
                }
                can_save.set(d.can_save());
                gemini.set(d.kind == Kind::Gemini);
            },
            |ui| {
                let label = if editing {
                    tr!("common.save")
                } else {
                    tr!("common.add")
                };
                let save = kit::button(ui, "", label, Button::Confirm, can_save.get())
                    .on_disabled_hover_text(if gemini.get() {
                        tr!("options.paste_the_key_then_test_and")
                    } else {
                        tr!("options.a_name_an_address_then_test")
                    })
                    .clicked();
                let cancel =
                    kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
                (save, cancel)
            },
        );
        if save {
            let saved = match d.kind {
                Kind::Gemini => self.save_gemini(&d),
                Kind::Api(protocol) => self.save_service(&d, protocol),
            };
            match saved {
                Ok(()) => {}
                Err(e) => {
                    d.failure = Some(tr!("options.system_keyring"));
                    self.services_ui.dialog = Some(d);
                }
            }
        } else if !(cancel || closed) {
            self.services_ui.dialog = Some(d);
        }
    }

    /// Google Gemini : la clé, où en créer une, l'essai (les modèles
    /// qu'elle ouvre, lus chez Google).
    fn gemini_fields(&mut self, ui: &mut egui::Ui, d: &mut ServiceDialog) {
        let p = pal();
        key_field(
            ui,
            &mut d.key,
            if d.has_key {
                tr!("options.paste_the_new_key")
            } else {
                tr!("options.paste_the_gemini_key")
            },
        );
        // Une clé à remplacer existe déjà : le lien ne sert qu'à l'ajout.
        if !d.has_key {
            self.key_page_link(ui);
        }
        line(ui, tr!("options.the_key_stays_in_the_system"), p.faint);
        let result = d.gemini_result();
        let testing = d.gemini.is_some() && result.is_none();
        let typed = !d.key.trim().is_empty();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let test = kit::button(
                ui,
                "",
                tr!("options.test_and_read_its_models"),
                Button::Quiet,
                typed && !testing,
            )
            .on_disabled_hover_text(tr!("options.paste_the_key_first"));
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
                            RichText::new(tr!("options.google_accepts_this_key_models_including"))
                                .font(regular(13.0))
                                .color(p.text),
                        )
                        .wrap(),
                    );
                });
            }
            Some(Err(e)) => kit::callout(ui, p.warn, &tr!("options.the_test_failed")),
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
                        tr!("options.no_key_yet_create_one_on"),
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
        crate::reader::forget_gemini_quotas();
        self.keys.saved(KeyId::Gemini, &d.key);
        self.note_gemini_key();
        if let Some(Ok(cache)) = d.gemini_result() {
            self.models.fill(cache);
        }
        self.services_ui.tell(Declared::Gemini, None);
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
        field_label(ui, tr!("common.name"));
        ui.add(
            theme::field(&mut d.name)
                .hint_text(tr!("options.display_name"))
                .desired_width(width),
        );
        field_label(ui, tr!("common.address"));
        ui.add(
            theme::field(&mut d.base_url)
                .hint_text(if d.here {
                    "http://127.0.0.1:…/v1"
                } else {
                    "https://…/v1"
                })
                .desired_width(width),
        );
        let kept = d.has_key && !d.moved();
        key_field(
            ui,
            &mut d.key,
            if kept {
                tr!("options.empty_the_saved_key_stays")
            } else {
                tr!("options.paste_the_key_if_the_service")
            },
        );
        if d.has_key && d.key_change() == KeyChange::Forget {
            line(ui, tr!("options.another_server_the_saved_key"), p.warn);
        }
        if protocol == TriageProtocol::SystemOne {
            field_label(ui, tr!("options.model"));
            ui.add(
                theme::field(&mut d.model)
                    .hint_text(tr!("options.model_name"))
                    .desired_width(width),
            );
        }
        line(ui, tr!("options.the_key_stays_in_the_system_2"), p.faint);
        if let Some(job) = &d.discovery {
            job.with_result(|found| {
                if let Ok(found) = found {
                    d.list.collect(&mut found.models);
                }
            });
        }
        let result = d.result();
        let testing = d.discovery.is_some() && result.is_none();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let ready = !d.base_url.trim().is_empty();
            let test = kit::button(
                ui,
                "",
                tr!("options.test_and_read_its_models"),
                Button::Quiet,
                ready && !testing,
            )
            .on_disabled_hover_text(tr!("options.give_its_address_first"));
            if test.clicked() {
                let key = d.trial_key(&self.cfg.services, protocol);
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
                    let key = d.trial_key(&self.cfg.services, protocol);
                    d.list.start(protocol, &d.base_url, key, m, ui.ctx());
                }
                discovery_notes(ui, found);
            }
            Some(Err(e)) => kit::callout(ui, p.warn, e),
            None => {}
        }
    }

    /// Un service : sa clé suit [`ServiceDialog::key_change`] (et, pour le
    /// service, [`ServiceDialog::keyless_after`]), le service et ses modèles
    /// rejoignent la configuration.
    fn save_service(&mut self, d: &ServiceDialog, protocol: TriageProtocol) -> Result<(), String> {
        let id = match &d.editing {
            Some(Declared::Service(id)) => id.clone(),
            _ => self.new_service_id(),
        };
        let stale = d.found().is_some()
            || d.key_change() != KeyChange::Keep
            || self
                .cfg
                .services
                .iter()
                .any(|s| s.id == id && rediscovery_stale(s, protocol, d.base_url.trim()));
        match d.key_change() {
            KeyChange::Save(key) => {
                secrets::save_service_key(&id, key)?;
                self.keys.saved(KeyId::Service(id.clone()), key);
            }
            // Effacée avant tout changement : sinon elle partirait au nouveau
            // serveur. Un service sans clé n'en a pas à effacer : un trousseau
            // absent ne doit pas l'empêcher de changer d'adresse.
            KeyChange::Forget => {
                if let Err(e) = secrets::delete_service_key(&id)
                    && !d.keyless
                {
                    return Err(e);
                }
                self.keys.forget(&KeyId::Service(id.clone()));
            }
            KeyChange::Keep => {}
        }
        let models = match d.found() {
            Some(found) => found.models,
            None => self
                .cfg
                .services
                .iter()
                .find(|s| s.id == id)
                .map(|s| kept_models(&s.models, matches!(d.key_change(), KeyChange::Save(_))))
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
        self.services_ui.lists.remove(&id);
        if stale {
            self.services_ui.rediscover.remove(&id);
        }
        self.services_ui.tell(Declared::Service(id), None);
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

    /// « Retirer le service ? » : sa clé, s'il en a une, quitte le
    /// trousseau ; le tri et l'assistant qui s'en servent gardent leur choix
    /// et disent pourquoi il ne peut plus servir.
    pub(super) fn service_remove_modal(&mut self, ctx: &egui::Context) {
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
        let recap_used = is(a.recap_service.as_ref());
        let declared = Declared::Service(id.clone());
        let uses = self.uses();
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
                    self.services_ui.tell(declared, None);
                    self.cfg.services.retain(|s| s.id != id);
                    self.keys.forget(&KeyId::Service(id.clone()));
                    self.services_ui.rediscover.remove(&id);
                    self.service_key_changed();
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
                    self.assistant.keys_changed();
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
    use super::*;

    #[test]
    fn a_pasted_key_does_not_follow_to_another_recipient() {
        let mut d = ServiceDialog::add(false);
        let change = |d: &mut ServiceDialog, kind| {
            let before = d.kind;
            d.kind = kind;
            d.kind_changed_from(before);
        };
        d.key = "cle".into();
        // Autre format d'API, même fournisseur possible : la clé reste.
        change(&mut d, Kind::Api(TriageProtocol::Anthropic));
        assert_eq!(d.key, "cle");
        change(&mut d, Kind::Gemini);
        assert_eq!(d.key, "");
        d.key = "google".into();
        change(&mut d, Kind::Api(TriageProtocol::Chat));
        assert_eq!(d.key, "");
        // Chaque ouverture a ses propres champs.
        assert_ne!(d.opening, ServiceDialog::add(false).opening);
    }

    /// Ctrl+Z dans le champ clé vidé ne fait rien revenir.
    #[test]
    fn the_key_field_keeps_no_undo_history() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        // Deux secondes par image : egui juge la saisie posée.
        let mut frame = |key: &mut String, events: Vec<egui::Event>| {
            time += 2.0;
            let input = egui::RawInput {
                events,
                time: Some(time),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| key_field(ui, key, "").request_focus());
            output.textures_delta.clear();
        };
        let mut key = String::new();
        frame(&mut key, Vec::new());
        frame(&mut key, vec![egui::Event::Text("sk-secret".into())]);
        frame(&mut key, Vec::new());
        assert_eq!(key, "sk-secret");
        key.clear();
        frame(&mut key, Vec::new());
        let undo = egui::Event::Key {
            key: egui::Key::Z,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        };
        frame(&mut key, vec![undo]);
        assert_eq!(key, "");
    }

    /// Renommer un service garde sa relecture en cours ; changer son adresse
    /// ou son protocole l'abandonne.
    #[test]
    fn a_rediscovery_outlives_a_rename_only() {
        let service = ServiceConfig {
            id: "s1".into(),
            name: "Essai".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:9/v1".into(),
            ..ServiceConfig::default()
        };
        let stale = |protocol, url| rediscovery_stale(&service, protocol, url);
        assert!(!stale(TriageProtocol::Chat, "http://127.0.0.1:9/v1"));
        assert!(stale(TriageProtocol::Chat, "http://127.0.0.1:8/v1"));
        assert!(stale(TriageProtocol::Anthropic, "http://127.0.0.1:9/v1"));
    }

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
        d.gemini = Some(Job::done(None));
        assert!(!d.can_save(), "essai en cours");
        let found = ModelCache {
            fetched_at: 0,
            models: Vec::new(),
        };
        d.gemini = Some(Job::done(Some(Ok(found))));
        assert!(d.can_save(), "ni nom ni adresse pour Gemini");
        d.key = "clé-b".into();
        assert!(!d.can_save(), "une autre clé que celle essayée");
        d.asked = d.access();
        d.gemini = Some(Job::done(Some(Err("HTTP 400".into()))));
        assert!(!d.can_save(), "clé refusée");

        let mut d = ServiceDialog::add(false);
        d.name = "Hébergeur".into();
        d.base_url = "https://h.example/v1".into();
        assert!(!d.can_save(), "pas essayé");
        d.asked = d.access();
        let found = Discovery {
            models: Vec::new(),
            errors: Vec::new(),
            passing: Vec::new(),
            untested: 0,
            without_chat: 0,
            audio_unread: None,
        };
        d.discovery = Some(Job::done(Some(Ok(found))));
        assert!(d.can_save() && d.found().is_some());
        d.base_url = "https://autre.example/v1".into();
        assert!(!d.can_save(), "essai fait sur une autre adresse");
        assert!(d.found().is_none(), "ses modèles ne sont pas repris");

        let mut d = ServiceDialog::edit(&hosted(), true);
        assert!(d.can_save(), "rien de changé : pas d'essai à refaire");
        d.kind = Kind::Api(Chat);
        assert!(!d.can_save(), "autre format : un essai");

        // System One : le modèle est saisi, un autre demande un essai.
        let mut system_one = hosted();
        system_one.protocol = TriageProtocol::SystemOne;
        system_one.models = vec![ServiceModel {
            id: "a".into(),
            ..ServiceModel::default()
        }];
        let mut d = ServiceDialog::edit(&system_one, true);
        assert!(d.can_save());
        d.model = "b".into();
        assert!(!d.can_save(), "autre modèle : un essai");
        d.asked = d.access();
        d.discovery = Some(Job::done(Some(Ok(Discovery {
            models: Vec::new(),
            errors: Vec::new(),
            passing: Vec::new(),
            untested: 0,
            without_chat: 0,
            audio_unread: None,
        }))));
        assert!(d.can_save() && d.found().is_some());
        d.model = "c".into();
        assert!(d.found().is_none(), "l'essai d'un autre modèle");
    }

    /// Une clé remplacée sans essai ne laisse pas ses refus ; ce que le modèle
    /// sait faire reste.
    #[test]
    fn a_new_key_forgets_the_refusals_of_the_old_one() {
        let refused = ServiceModel {
            id: "a".into(),
            capability: Capability::Text,
            refused: true,
            error: "402".into(),
            ..ServiceModel::default()
        };
        let models = [refused];
        let again = &kept_models(&models, true)[0];
        assert!(!again.refused && again.error.is_empty());
        assert_eq!(again.capability, Capability::Text);
        assert_eq!(kept_models(&models, false), models);
    }

    /// Un essai emploie la clé tapée, sinon celle du service tant qu'il reste
    /// sur son serveur.
    #[test]
    fn a_trial_uses_the_typed_key_or_the_one_of_its_server() {
        let services = [hosted()];
        let key = |d: &ServiceDialog| d.trial_key(&services, TriageProtocol::Chat);
        let mut d = ServiceDialog::edit(&services[0], true);
        assert!(matches!(key(&d), TrialKey::Of(s) if s.id == "s1"));
        d.base_url = "https://autre.example/v1".into();
        assert!(matches!(key(&d), TrialKey::Without));
        d.key = " sk-9 ".into();
        assert!(matches!(key(&d), TrialKey::Typed(k) if k == "sk-9"));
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
    }

    /// La clé enregistrée suit son serveur, jamais l'adresse tapée.
    #[test]
    fn the_saved_key_never_follows_a_new_address() {
        let mut d = ServiceDialog::edit(&hosted(), true);
        for same in ["https://h.example/v1", "https://H.example:443/v2"] {
            d.base_url = same.into();
            assert_eq!(d.stored_key_id().as_deref(), Some("s1"), "{same}");
            assert_eq!(d.key_change(), KeyChange::Keep, "{same}");
            assert!(!d.keyless_after(), "{same}");
        }
        for other in ["https://autre.example/v1", "http://h.example/v1", "h.ex"] {
            d.base_url = other.into();
            assert_eq!(d.stored_key_id(), None, "{other}");
            assert_eq!(d.key_change(), KeyChange::Forget, "{other}");
            assert!(d.keyless_after(), "{other} : essayé sans clé");
        }
        d.key = " sk-9 ".into();
        assert_eq!(d.key_change(), KeyChange::Save("sk-9"));
        assert!(!d.keyless_after());
        // Un ajout n'a rien à oublier.
        let mut d = ServiceDialog::add_here();
        d.base_url = "http://127.0.0.1:8080/v1".into();
        assert_eq!(d.key_change(), KeyChange::Keep);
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
                .contains("«\u{a0}efgh\u{a0}»")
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
