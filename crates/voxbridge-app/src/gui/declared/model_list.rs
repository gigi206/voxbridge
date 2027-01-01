//! La liste des modèles d'un service : la lire (« Tester et découvrir »), y
//! chercher, essayer un modèle, en retirer un.

use std::collections::HashMap;

use eframe::egui::{self, Align, Layout, RichText};
use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};

use super::Declared;
use crate::gui::VoxApp;
use crate::gui::job::Job;
use crate::gui::models_page::line;
use crate::gui::text_models::fold;
use crate::i18n::{stopped_unexpectedly, tr};
use crate::kit::{self, Button};
use crate::secrets;
use crate::services::discovery::{self, DISCOVER_MAX, Discovery};
use crate::theme::{self, pal, regular};

/// Découverte en cours (« Tester et découvrir ») : vide tant qu'elle tourne.
pub(super) type DiscoverySlot = Job<Result<Discovery, String>>;

/// La clé d'un essai.
pub(super) enum TrialKey {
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

/// Lance une découverte dans son fil. `known` : essais déjà faits, repris.
pub(super) fn spawn_discovery(
    protocol: TriageProtocol,
    base_url: String,
    key: TrialKey,
    model: Option<String>,
    known: Vec<ServiceModel>,
    ctx: &egui::Context,
) -> DiscoverySlot {
    Job::spawn(ctx, move || {
        let same_key = !matches!(key, TrialKey::Typed(_));
        let without_key = matches!(key, TrialKey::Without);
        let key = key.read()?;
        let mut result = discovery::discover(
            protocol,
            &base_url,
            key.as_deref(),
            model.as_deref(),
            &known,
        );
        if let Ok(d) = &mut result {
            d.keep_trials(&known, same_key);
            if without_key {
                d.without_key(protocol, &base_url);
            }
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
        Capability::Decision => (tr!("options.triage_only").into(), p.local),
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

/// Essai d'un modèle en cours : vide tant qu'il tourne.
type TrialSlot = Job<ServiceModel>;

/// Liste des modèles d'un service : recherche, et essais demandés un par un.
#[derive(Default)]
pub(super) struct ModelList {
    query: String,
    trials: HashMap<String, TrialSlot>,
}

impl ModelList {
    /// Note dans `models` les essais finis ; vrai s'il y en a eu.
    pub(super) fn collect(&mut self, models: &mut [ServiceModel]) -> bool {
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

    /// Les essais en cours, dans une liste à part.
    pub(super) fn still_trying(&mut self) -> Self {
        Self {
            trials: std::mem::take(&mut self.trials),
            ..Self::default()
        }
    }

    /// Attend aussi les essais en cours de `other`, sauf d'un modèle que
    /// celle-ci essaie déjà.
    pub(super) fn also_trying(&mut self, other: Self) {
        for (model, trial) in other.trials {
            self.trials.entry(model).or_insert(trial);
        }
    }

    /// Affiche `models` sur `height` au plus ; renvoie ce qui a été cliqué.
    /// `brief` : une longue liste ne montre que les modèles déjà essayés, tant
    /// qu'on ne cherche rien ; ceux-là peuvent en être retirés. `declarable` :
    /// l'utilisateur peut dire à quoi sert un modèle que le service ne décrit
    /// pas.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        salt: impl egui::AsIdSalt,
        models: &[ServiceModel],
        height: f32,
        brief: bool,
        declarable: bool,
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
                        // Ses boutons, et la fenêtre qu'ils ouvrent, le suivent
                        // quand la liste se retrie : un identifiant qui ne
                        // tient pas à son rang.
                        let own = egui::UiBuilder::new().id(ui.id().with(&m.id));
                        let row =
                            |ui: &mut egui::Ui| model_row(ui, m, trying, removable, declarable);
                        if let Some(action) = ui.scope_builder(own, row).inner {
                            wanted = Some(action);
                        }
                    }
                });
        });
        wanted
    }

    /// Essaie `m` dans son fil.
    pub(super) fn start(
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
pub(super) fn kept_models(models: &[ServiceModel], new_key: bool) -> Vec<ServiceModel> {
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
pub(super) fn usable(m: &ServiceModel) -> bool {
    !m.refused && m.capability != Capability::Unknown
}

/// Clic sur une ligne de la liste des modèles.
pub(super) enum RowAction {
    Try(ServiceModel),
    /// Oublier l'essai : le modèle quitte la liste courte et les choix des
    /// usages ; une recherche puis « Essayer » le remet.
    Forget(String),
    /// Ce modèle sert à cela, l'utilisateur le dit.
    Declare(String, Capability),
}

/// Le modèle tel que listé par le service, sans essai.
fn forgotten(m: &ServiceModel) -> ServiceModel {
    ServiceModel {
        id: m.id.clone(),
        aliases: m.aliases.clone(),
        ..ServiceModel::default()
    }
}

/// Le même, qui sert à cela d'après l'utilisateur.
fn declared(m: &ServiceModel, capability: Capability) -> ServiceModel {
    ServiceModel {
        capability,
        declared: true,
        ..forgotten(m)
    }
}

/// Un modèle : nom, alias, ce qu'il sait faire ou pourquoi il n'a pas répondu
/// (détail au survol), « Essayer » s'il n'a pas répondu (et, `declarable`,
/// « Sert à… ») et, `removable`, « Retirer » s'il a été essayé.
fn model_row(
    ui: &mut egui::Ui,
    m: &ServiceModel,
    trying: bool,
    removable: bool,
    declarable: bool,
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
            let forgets = if m.declared {
                tr!("options.forgets_what_it_is_for")
            } else {
                tr!("options.removes_it_from_this_list_and")
            };
            if (declarable && m.declared || removable && m.tried())
                && kit::button(ui, "", tr!("common.remove"), Button::Small, true)
                    .on_hover_text(forgets)
                    .clicked()
            {
                clicked = Some(RowAction::Forget(m.id.clone()));
            }
            if declarable && !usable(m) {
                let button = kit::button(ui, "", tr!("options.used_for"), Button::Small, true);
                let chosen = kit::popup(&button, egui::RectAlign::BOTTOM_END, 300.0, used_for);
                if let Some(capability) = chosen.and_then(|shown| shown.inner) {
                    clicked = Some(RowAction::Declare(m.id.clone(), capability));
                }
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

/// « À quoi sert ce modèle ? » : ce que le service ne dit pas.
fn used_for(ui: &mut egui::Ui) -> Option<Capability> {
    kit::popup_title(
        ui,
        tr!("options.what_is_this_model_for"),
        tr!("options.the_service_does_not_say_it"),
    );
    ui.add_space(6.0);
    let mut chosen = None;
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        for (capability, name) in [
            (Capability::Transcription, tr!("chain.listening")),
            (Capability::Speech, tr!("chain.voice")),
        ] {
            if kit::button(ui, "", name, Button::Quiet, true).clicked() {
                chosen = Some(capability);
                ui.close();
            }
        }
    });
    ui.add_space(6.0);
    chosen
}

/// Ce que la découverte n'a pas essayé.
pub(super) fn discovery_notes(ui: &mut egui::Ui, d: &Discovery) {
    let p = pal();
    if let Some(why) = &d.audio_unread {
        line(ui, &tr!("services_discovery.audio_lists_unread"), p.warn);
    }
    if d.needs_key() {
        kit::callout(ui, p.warn, tr!("options.this_service_needs_a_key"));
    } else if d.untested > 0 {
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

impl VoxApp {
    /// Les modèles d'un service, ouverts sous sa ligne : les essayer, en
    /// retirer un.
    pub(super) fn service_models(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        service: &ServiceConfig,
    ) {
        let models_list = self
            .services_ui
            .lists
            .entry(service.id.clone())
            .or_default();
        let salt = ("service_modeles", &service.id);
        // L'écoute et la voix passent par le format « compatible OpenAI ».
        let declarable = service.protocol == TriageProtocol::Chat;
        match models_list.show(ui, salt, &service.models, 240.0, true, declarable) {
            Some(RowAction::Try(m)) => {
                let key = TrialKey::Of(service.clone());
                models_list.start(service.protocol, &service.base_url, key, m, ctx);
            }
            Some(RowAction::Forget(model)) => {
                self.change_model(&service.id, &model, forgotten);
            }
            Some(RowAction::Declare(model, capability)) => {
                self.change_model(&service.id, &model, |m| declared(m, capability));
            }
            None => {}
        }
    }

    /// Remplace un modèle d'un service.
    fn change_model(
        &mut self,
        service: &str,
        model: &str,
        change: impl Fn(&ServiceModel) -> ServiceModel,
    ) {
        let changed = Declared::Service(service.to_owned());
        let service = self.cfg.services.iter_mut().find(|s| s.id == service);
        if let Some(m) = service.and_then(|s| s.models.iter_mut().find(|m| m.id == model)) {
            *m = change(m);
        }
        self.assistant.service_changed(&changed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// « Enregistrer » pendant un essai ne perd pas sa réponse.
    #[test]
    fn a_trial_outlives_the_window_it_was_asked_in() {
        let untried = ServiceModel {
            id: "m".into(),
            ..ServiceModel::default()
        };
        let answer = ServiceModel {
            capability: Capability::Text,
            ..untried.clone()
        };
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let trial = Job::spawn_or(
            &egui::Context::default(),
            ServiceModel::default,
            move || {
                let _ = wait.recv();
                answer
            },
        );
        // Demandé sur la ligne du service, puis « Enregistrer » dans la fenêtre.
        let mut row = ModelList::default();
        row.trials.insert("m".into(), trial);
        let mut kept = ModelList::default();
        kept.also_trying(row);
        // Ou demandé dans la fenêtre.
        let mut dialog = kept;
        let mut kept = dialog.still_trying();
        drop(dialog);
        let mut saved = [untried];
        assert!(!kept.collect(&mut saved));
        drop(go);
        while !kept.collect(&mut saved) {
            std::thread::yield_now();
        }
        assert_eq!(saved[0].capability, Capability::Text);
    }

    /// « Sert à… » ouvert sur un modèle reste le sien quand un autre répond
    /// et passe devant.
    #[test]
    fn what_a_model_is_for_goes_to_the_model_it_was_asked_for() {
        /// Où est écrit `text`, de haut en bas.
        fn find(output: &egui::FullOutput, text: &str) -> Vec<egui::Pos2> {
            let written = |shape: &egui::Shape| match shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            };
            let mut at: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|s| written(&s.shape))
                .collect();
            at.sort_by(|a, b| a.y.total_cmp(&b.y));
            at
        }
        let untried = ["x", "b", "a"].map(|id| ServiceModel {
            id: id.into(),
            ..ServiceModel::default()
        });
        let mut answered = untried.clone();
        answered[2].capability = Capability::Text;
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut list = ModelList::default();
        let mut frame = |models: &[ServiceModel], events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut wanted = None;
            let mut output = ctx.run_ui(input, |ui| {
                wanted = wanted
                    .take()
                    .or(list.show(ui, "liste", models, 300.0, false, true));
            });
            output.textures_delta.clear();
            (output, wanted)
        };
        let mut click = |models: &[ServiceModel], text: &str, nth: usize| {
            frame(models, vec![]);
            let (output, _) = frame(models, vec![]);
            let pos = find(&output, text)[nth];
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(models, vec![egui::Event::PointerMoved(pos)]);
            frame(models, vec![button(true)]);
            frame(models, vec![button(false)]).1
        };
        assert!(click(&untried, tr!("options.used_for"), 1).is_none());
        match click(&answered, tr!("chain.voice"), 0) {
            Some(RowAction::Declare(id, Capability::Speech)) => assert_eq!(id, "b"),
            _ => panic!("rien de choisi"),
        }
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

    /// Un modèle de décision ne sert qu'au tri : aucun choix de texte ne le
    /// propose.
    #[test]
    fn a_decision_model_is_not_said_to_write_text() {
        let label = |capability| {
            let m = ServiceModel {
                capability,
                ..ServiceModel::default()
            };
            capability_label(&m).0
        };
        let (triage, text) = (label(Capability::Decision), label(Capability::Text));
        assert!(!triage.is_empty() && !triage.contains(&text));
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
            declared: true,
        };
        let f = forgotten(&m);
        assert!(!f.tried() && !f.declared);
        assert_eq!(
            (f.id.as_str(), f.aliases.as_slice()),
            ("acme/grand", &["grand".to_owned()][..])
        );
        // Dit d'écoute par l'utilisateur, il sert, l'échec oublié.
        let said = declared(&m, Capability::Transcription);
        assert!(usable(&said) && said.declared && said.error.is_empty());
        assert_eq!(said.aliases, f.aliases);
    }
}
