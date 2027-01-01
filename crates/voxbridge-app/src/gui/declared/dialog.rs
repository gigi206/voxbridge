//! La fenêtre « Ajouter un service » ou « Modifier … » : le type, ce qu'il
//! demande, l'essai de sa clé, l'enregistrement.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, RichText};
use voxbridge_core::config::{ServiceConfig, ServiceModel, TriageProtocol};
use voxbridge_core::usages::{Sink, sends_in_clear, sink_of};
use voxbridge_gemini::models::{self as gemini_models, Family, ModelCache, ModelInfo};

use super::Declared;
use super::model_list::{
    DiscoverySlot, ModelList, RowAction, TrialKey, discovery_notes, kept_models, spawn_discovery,
};
use crate::gui::VoxApp;
use crate::gui::job::Job;
use crate::gui::models_page::line;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::secrets::{self, KeyId};
use crate::services::discovery::Discovery;
use crate::services::http::same_server;
use crate::theme::{self, pal, regular};

/// Essai d'une clé Gemini : les modèles qu'elle ouvre, lus chez Google.
type GeminiSlot = Job<Result<ModelCache, String>>;

/// Page de Google où se crée une clé Gemini (vérifiée le 2026-12-19 dans
/// la documentation de Google, lien « Get API key »).
const KEY_PAGE: &str = "https://aistudio.google.com/apikey";

/// Hauteur de la fenêtre d'ajout hors de sa partie qui défile (titre,
/// encadré, boutons, marges).
const DIALOG_FRAME: f32 = 240.0;

/// Largeur de la fenêtre d'un service : les quatre types tiennent sur une
/// ligne.
const DIALOG_WIDTH: f32 = 560.0;

/// Type choisi dans la fenêtre : Google Gemini (une clé, adresse connue)
/// ou un format d'API à une adresse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Gemini,
    Api(TriageProtocol),
}

/// Les formats d'API, dans l'ordre de la fenêtre.
const APIS: [Kind; 3] = [
    Kind::Api(TriageProtocol::Chat),
    Kind::Api(TriageProtocol::Anthropic),
    Kind::Api(TriageProtocol::SystemOne),
];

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
pub(super) struct ServiceDialog {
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
    pub(super) fn add(gemini_declared: bool) -> Self {
        let mut kinds = APIS.to_vec();
        if !gemini_declared {
            kinds.insert(2, Kind::Gemini);
        }
        Self::new(None, kinds, Kind::Api(TriageProtocol::Chat))
    }

    /// Ajout d'un serveur sur cet ordinateur : compatible OpenAI d'abord,
    /// jamais Google Gemini.
    pub(super) fn add_here() -> Self {
        Self {
            here: true,
            ..Self::new(None, APIS.to_vec(), Kind::Api(TriageProtocol::Chat))
        }
    }

    /// Ajout de Google Gemini seul (sa clé demandée ailleurs).
    pub(super) fn add_gemini() -> Self {
        Self::new(None, vec![Kind::Gemini], Kind::Gemini)
    }

    /// Google Gemini déclaré : une autre clé.
    pub(super) fn edit_gemini() -> Self {
        Self {
            has_key: true,
            ..Self::new(Some(Declared::Gemini), vec![Kind::Gemini], Kind::Gemini)
        }
    }

    /// Un service : son format peut changer, il ne devient pas Gemini.
    pub(super) fn edit(s: &ServiceConfig, has_key: bool) -> Self {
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

    /// Les modèles du service une fois enregistré ; `now` : ceux qu'il a.
    fn models_after(&self, now: &[ServiceModel]) -> Vec<ServiceModel> {
        let new_key = matches!(self.key_change(), KeyChange::Save(_));
        let Some(mut found) = self.found() else {
            return kept_models(now, new_key);
        };
        if self.unchanged() {
            // Essais finis sur la ligne du service depuis « Tester ».
            found.keep_trials(now, !new_key);
        }
        found.models
    }

    /// Ce qu'il faut pour enregistrer. Google Gemini : une clé que Google
    /// vient d'accepter telle quelle. Un service : un nom, une adresse,
    /// puis un essai réussi (ou rien de changé dans l'adresse ni le
    /// format), avec une clé s'il en demande une.
    fn can_save(&self) -> bool {
        match self.kind {
            Kind::Gemini => {
                !self.key.trim().is_empty()
                    && self.fresh()
                    && matches!(self.gemini_result(), Some(Ok(_)))
            }
            Kind::Api(_) => {
                let tested = self.found().is_some_and(|found| !found.needs_key());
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

/// Une relecture de `service` partie avant cet enregistrement ne le décrit
/// plus : autre adresse ou autre protocole.
fn rediscovery_stale(service: &ServiceConfig, protocol: TriageProtocol, base_url: &str) -> bool {
    service.protocol != protocol || service.base_url != base_url
}

/// L'action qui ouvre la fenêtre d'un serveur sur cet ordinateur, en
/// bouton et en titre.
pub(in crate::gui) fn add_server_label() -> &'static str {
    tr!("options.add_a_server")
}

/// L'action qui ouvre la fenêtre de la clé Gemini, du même nom partout
/// (accueil, activités, Modèles et services) et en titre de cette fenêtre.
pub(in crate::gui) fn add_gemini_label() -> &'static str {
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

/// Étiquette au-dessus d'un champ de la fenêtre.
fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).font(regular(13.0)).color(pal().sub));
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

/// « Compatible OpenAI », « Compatible Anthropic », « System One ».
pub(super) fn protocol_name(p: TriageProtocol) -> &'static str {
    match p {
        TriageProtocol::Chat => tr!("options.openai_compatible"),
        TriageProtocol::Anthropic => tr!("options.anthropic_compatible"),
        TriageProtocol::SystemOne => "System One",
    }
}

pub(super) fn kind_name(kind: Kind) -> &'static str {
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

impl VoxApp {
    /// Fenêtre « Ajouter un service » / « Modifier … » : le type, puis ce
    /// qu'il demande (Google Gemini : sa clé ; un service : nom, adresse,
    /// clé), l'essai, ce que le service recevra.
    pub(in crate::gui) fn service_dialog(&mut self, ctx: &egui::Context) {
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
                    if d.kind != Kind::Gemini && sends_in_clear(&d.base_url) {
                        ui.add_space(8.0);
                        kit::callout(ui, p.warn, tr!("options.http_can_be_read_on_the_way"));
                    }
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
                Kind::Api(protocol) => self.save_service(&mut d, protocol),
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
        self.assistant.service_changed(&Declared::Gemini);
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
                let clicked = d.list.show(ui, salt, &found.models, height, false, false);
                if let Some(RowAction::Try(m)) = clicked {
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
    fn save_service(
        &mut self,
        d: &mut ServiceDialog,
        protocol: TriageProtocol,
    ) -> Result<(), String> {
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
        let now = self.cfg.services.iter().find(|s| s.id == id);
        let models = d.models_after(now.map_or(&[], |s| &s.models));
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
        // Un essai encore en cours rendra sa réponse au service enregistré :
        // ceux de la fenêtre, et ceux de sa ligne si rien n'a changé pour eux.
        if d.found().is_some() {
            let mut trials = d.list.still_trying();
            let row = self.services_ui.lists.remove(&id);
            if let Some(row) = row.filter(|_| d.unchanged() && d.key_change() == KeyChange::Keep) {
                trials.also_trying(row);
            }
            self.services_ui.lists.insert(id.clone(), trials);
        } else if stale {
            self.services_ui.lists.remove(&id);
        }
        if stale {
            self.services_ui.rediscover.remove(&id);
        }
        let of = Declared::Service(id);
        self.services_ui.tell(of.clone(), None);
        self.service_key_changed(&of);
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
}

#[cfg(test)]
mod tests {
    use TriageProtocol::{Anthropic, Chat, SystemOne};
    use voxbridge_core::config::Capability;

    use super::super::tests::hosted;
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

    /// Un modèle essayé sur la ligne du service pendant que la fenêtre relit
    /// sa liste garde sa réponse à « Enregistrer », même avec une autre clé ;
    /// pas à une autre adresse.
    #[test]
    fn a_trial_answered_meanwhile_is_saved() {
        let model = |capability| ServiceModel {
            id: "m".into(),
            capability,
            ..ServiceModel::default()
        };
        let now = [model(Capability::Text)];
        let saved = |key: &str, url: &str| {
            let mut d = ServiceDialog::edit(&hosted(), true);
            d.key = key.into();
            d.base_url = url.into();
            d.asked = d.access();
            d.discovery = Some(Job::done(Some(Ok(Discovery {
                models: vec![model(Capability::Unknown)],
                ..Discovery::default()
            }))));
            d.models_after(&now)[0].capability
        };
        let here = hosted().base_url;
        assert_eq!(saved("", &here), Capability::Text);
        assert_eq!(saved("autre", &here), Capability::Text);
        let elsewhere = saved("autre", "https://autre.example/v1");
        assert_eq!(elsewhere, Capability::Unknown);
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
        d.discovery = Some(Job::done(Some(Ok(Discovery::default()))));
        assert!(d.can_save() && d.found().is_some());
        let refused = ServiceModel {
            refused: true,
            ..ServiceModel::default()
        };
        d.discovery = Some(Job::done(Some(Ok(Discovery {
            models: vec![refused],
            without_key: true,
            ..Discovery::default()
        }))));
        assert!(!d.can_save(), "liste publique, modèles refusés sans clé");
        d.discovery = Some(Job::done(Some(Ok(Discovery::default()))));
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
        d.discovery = Some(Job::done(Some(Ok(Discovery::default()))));
        assert!(d.can_save() && d.found().is_some());
        d.model = "c".into();
        assert!(d.found().is_none(), "l'essai d'un autre modèle");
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
}
