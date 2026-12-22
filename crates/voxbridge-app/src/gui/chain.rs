//! Ce que partagent les pages refaites autour d'une chaîne de moteurs
//! (« Traduire une appli », « Traduire ma voix ») : en-tête et bouton
//! Démarrer, étapes dessinées et leur liste de choix, ce qui manque pour
//! démarrer, ce qui part en ligne, phrases en direct.
//!
//! Tout part de la chaîne du registre ([`catalog::chain_of`]) : un choix
//! passe par [`catalog::choose`] ou [`catalog::switch`], puis
//! [`catalog::set_chain`] la garde (dictée, lecture) ou l'écrit dans la
//! configuration (les autres activités). Ce que la configuration ne sait pas
//! dire n'est pas écrit : la page le dit.

use std::collections::HashMap;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Layout, Margin, Popup, PopupCloseBehavior, Rect,
    RectAlign, Response, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use voxbridge_core::catalog::{
    self, Activity, Availability, Chain, Change, EngineId, GeminiFamily, Langs, Offer, Pick, Slot,
    Unrepresentable,
};
use voxbridge_core::config::{
    EngineKind, HibikiWeights, Lang, OnScreen, ServiceConfig, Side, TranslatedView,
    virtual_mic_description,
};
use voxbridge_core::engine::EngineStatus;
use voxbridge_core::offers::State;
use voxbridge_core::usages::{LocalPart, Sink};
use voxbridge_core::validate::{Issue, Severity};
use voxbridge_pocket::Language;

use super::conversation_page::history_lines;
use super::local_models::{self, Fetch, LocalModel};
use super::subtitles::history_of;
use super::text_models::{fold, natural, step};
use super::{FlowUi, Page, VoxApp, languages};
use crate::flow_text;
use crate::flows::FlowStats;
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit::{self, Badge, Button, mix};
use crate::seance::lock_transcript;
use crate::theme::{pal, regular, semibold};

/// Images après l'ouverture d'une liste (ou après le dernier changement de
/// sa partie fixe) pendant lesquelles son choix est amené en vue.
const OPENING_FRAMES: u64 = 3;
/// Au-delà, la liste ouverte n'est plus ramenée sur son choix, même si sa
/// partie fixe change encore (on la fait défiler à la main).
const OPENING_MAX_FRAMES: u64 = 12;

/// Largeur des listes qui s'ouvrent sous une étape.
pub(super) const POPUP_WIDTH: f32 = 390.0;
/// Rangée d'une étape : marge du nom d'étape, et début minimal du texte.
const ROW_PAD: f32 = 14.0;
const ROW_TEXT_X: f32 = 130.0;
/// Ce qu'une liste qui s'ouvre laisse de la hauteur de la fenêtre : son
/// cadre et un peu d'air au bord.
const POPUP_MARGIN: f32 = 40.0;
/// Écart entre deux étapes de la chaîne.
const GAP: f32 = 22.0;
/// Largeur d'une étape en dessous de laquelle la chaîne passe en colonne.
const TILE_MIN: f32 = 150.0;

/// Ce qu'une page à chaîne garde d'une image à l'autre.
pub(super) struct ChainView {
    /// Ce que le dernier choix a changé en plus, ou pourquoi il n'a pas été
    /// pris (vrai : refusé).
    note: Option<(String, bool)>,
    /// Développement : liste ouverte au lancement (`VOXBRIDGE_OPEN=ecoute`,
    /// pour une capture).
    pub(super) open: Option<String>,
}

impl Default for ChainView {
    fn default() -> Self {
        Self {
            note: None,
            open: std::env::var("VOXBRIDGE_OPEN").ok(),
        }
    }
}

/// Une vue par page à chaîne.
#[derive(Default)]
pub(super) struct ChainViews {
    app: ChainView,
    voice: ChainView,
    conversation: ChainView,
    dictation: ChainView,
    reading: ChainView,
}

impl ChainViews {
    pub(super) fn get(&mut self, activity: Activity) -> &mut ChainView {
        match activity {
            Activity::MyVoice => &mut self.voice,
            Activity::AppAudio => &mut self.app,
            Activity::Conversation => &mut self.conversation,
            Activity::Dictation => &mut self.dictation,
            Activity::Reading => &mut self.reading,
        }
    }
}

/// La chaîne d'une page et tout ce qu'on en juge, relus à chaque image.
pub(super) struct ChainState {
    pub(super) activity: Activity,
    /// Le flux ou la session tourne (fils de la chaîne teintés).
    pub(super) running: bool,
    /// Conversation : la voie de l'appli est ouverte (traduction et
    /// interlocuteurs en dépendent).
    pub(super) app: bool,
    /// Réglages figés pendant la session (conversation) : les listes
    /// s'ouvrent, grisées, sauf celle de la sortie.
    pub(super) frozen: bool,
    pub(super) chain: Chain,
    pub(super) langs: Langs,
    world: World,
    pub(super) steps: Vec<catalog::Step>,
    pub(super) states: Vec<Availability>,
    issues: Vec<Issue>,
    missing: Vec<LocalModel>,
    stuck: Vec<String>,
    /// Une étape attend sa clé (Gemini ou un service) : son choix, et le
    /// relais prêt qui prend sa place (aucun : elle bloque, et c'est elle
    /// qui est dite).
    key_wait: Option<(Pick, Option<Pick>)>,
    /// Modèles conseillés, sans lesquels on démarre (relais, découpage).
    optional: Vec<LocalModel>,
    /// « Démarrer » grisé.
    pub(super) blocked: bool,
    /// Étapes reliées (une chaîne) ; sinon côte à côte (l'assistant).
    pub(super) linked: bool,
    /// Choix coché dans la liste d'une étape, à la place du sien : aucun
    /// (« comme un autre » coché par la page), ou celui qui sert vraiment.
    pub(super) shown_pick: Vec<(Slot, Option<Pick>)>,
}

impl ChainState {
    /// `pick` peut servir à `slot` tel quel (un secours, par exemple).
    pub(super) fn usable(&self, slot: Slot, pick: &Pick) -> bool {
        let step = catalog::Step::new(slot, pick.clone());
        self.world
            .with(|cx| catalog::check_chain(self.activity, &[step], &self.langs, cx))
            .first()
            .is_some_and(Availability::usable)
    }

    /// Ce que vaut `pick` à la place de `slot`, ici et maintenant.
    pub(super) fn availability(&self, slot: Slot, pick: &Pick) -> Availability {
        let step = catalog::Step::new(slot, pick.clone());
        self.world
            .with(|cx| catalog::check_chain(self.activity, &[step], &self.langs, cx))
            .pop()
            .unwrap_or(Availability::Unknown)
    }

    /// Les choix offerts à `slot`, jugés dans cette chaîne.
    pub(super) fn offers(&self, slot: Slot) -> Vec<Offer> {
        self.world
            .with(|cx| catalog::offers(self.activity, slot, &self.chain, &self.langs, self.app, cx))
    }

    /// Ce que la page sait de plus et qui empêche de démarrer (un appareil
    /// débranché) : dit sous la chaîne, « Démarrer » grisé.
    pub(super) fn block(&mut self, why: String) {
        self.stuck.push(why);
        self.blocked = true;
    }
}

impl TileKind {
    /// Nom donné à `VOXBRIDGE_OPEN`.
    fn dev_name(self) -> &'static str {
        match self {
            TileKind::Source => "appli",
            TileKind::Output => "sortie",
            TileKind::Engine(Slot::Interpret) => "interprete",
            TileKind::Engine(Slot::Listen) => "ecoute",
            TileKind::Engine(Slot::Voice) => "voix",
            TileKind::Engine(Slot::Translate | Slot::LiveTranslate) => "traduction",
            TileKind::Engine(Slot::Speakers) => "interlocuteurs",
            TileKind::Engine(Slot::Cards) => "fiches",
            TileKind::Engine(Slot::Ask) => "a-dire",
            TileKind::Engine(Slot::Recap) => "resume",
            TileKind::Engine(Slot::Triage) => "tri",
            TileKind::Engine(Slot::Correct) => "correction",
            TileKind::Backup(Slot::Voice) => "relais",
            TileKind::Backup(_) => "secours",
        }
    }
}

/// Une étape dessinée de la chaîne.
pub(super) struct Tile {
    pub(super) kind: TileKind,
    pub(super) icon: &'static str,
    pub(super) stage: String,
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) badge: Option<Badge>,
    /// Il manque quelque chose pour démarrer (bordure d'avertissement).
    pub(super) wanting: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum TileKind {
    Source,
    Engine(Slot),
    Output,
    /// Secours d'une étape, choisi à part (assistant).
    Backup(Slot),
}

/// Au-delà de ce nombre de choix, la liste a un champ de recherche.
pub(super) const SEARCH_FROM: usize = 8;

/// La liste `key` vient de s'ouvrir : vrai à ses deux premières images (la
/// première d'une fenêtre surgissante ne sert qu'à la mesurer, un
/// défilement demandé là se perd). Sa recherche repart de zéro, le choix en
/// place revient en vue.
pub(super) fn opened_now(ui: &Ui, key: &str) -> bool {
    let id = ui.id().with(("ouverte", key));
    let frame = ui.ctx().cumulative_frame_nr();
    let (first, last): (u64, u64) = ui.data(|d| d.get_temp(id)).unwrap_or((frame, frame));
    let first = if last + 1 < frame { frame } else { first };
    ui.data_mut(|d| d.insert_temp(id, (first, frame)));
    frame <= first + 1
}

/// Les mots cherchés dans `query`, sans accents ni majuscules.
pub(super) fn search_words(query: &str) -> Vec<String> {
    fold(query).split_whitespace().map(str::to_owned).collect()
}

/// `text` contient-il chacun des mots cherchés, dans n'importe quel ordre ?
pub(super) fn found(words: &[String], text: &str) -> bool {
    let text = fold(text);
    words.iter().all(|w| text.contains(w.as_str()))
}

/// Longue liste de choix d'un menu (voix, relais) : cherchée au-delà de
/// [`SEARCH_FROM`] lignes, bornée en hauteur ; le choix en place revient en
/// vue à l'ouverture.
pub(super) struct SearchedList<'a> {
    /// Nom de la liste : son état et sa recherche.
    pub(super) key: &'a str,
    pub(super) hint: &'a str,
    /// Dit quand rien ne correspond à la recherche.
    pub(super) none: &'a str,
    pub(super) height: f32,
}

impl SearchedList<'_> {
    /// `text` : ce que la recherche lit d'un élément ; `row` dessine sa
    /// ligne et dit si c'est le choix en place. Rend l'élément cliqué.
    pub(super) fn show<'t, T>(
        &self,
        ui: &mut Ui,
        items: &'t [T],
        text: impl Fn(&T) -> String,
        mut row: impl FnMut(&mut Ui, &T) -> (egui::Response, bool),
    ) -> Option<&'t T> {
        let fresh = opened_now(ui, self.key);
        let searched = items.len() > SEARCH_FROM;
        let words = if searched {
            self.search(ui, fresh)
        } else {
            Vec::new()
        };
        let mut clicked = None;
        // Cherchée, elle garde sa hauteur pendant la frappe : la fenêtre
        // surgissante qui rapetisse serait replacée ailleurs à chaque lettre.
        egui::ScrollArea::vertical()
            .id_salt(("liste_cherchee", self.key))
            .auto_shrink([true, !searched])
            .max_height(self.height)
            .show(ui, |ui| {
                let mut any = false;
                for item in items {
                    if !found(&words, &text(item)) {
                        continue;
                    }
                    any = true;
                    let (response, selected) = row(ui, item);
                    if selected && fresh {
                        response.scroll_to_me(Some(Align::Center));
                    }
                    if response.clicked() {
                        clicked = Some(item);
                    }
                }
                if !any {
                    kit::list_note(ui, self.none);
                }
            });
        clicked
    }

    /// Le champ de recherche ; les mots cherchés, sans accents ni
    /// majuscules.
    fn search(&self, ui: &mut Ui, fresh: bool) -> Vec<String> {
        let id = ui.id().with(("recherche", self.key));
        let mut query: String = if fresh {
            String::new()
        } else {
            ui.data(|d| d.get_temp(id)).unwrap_or_default()
        };
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut query)
                        .hint_text(self.hint)
                        .desired_width(f32::INFINITY),
                );
            });
        ui.add_space(4.0);
        let words = search_words(&query);
        ui.data_mut(|d| d.insert_temp(id, query));
        words
    }
}

/// Indication de la recherche d'une liste de relais.
pub(super) fn relay_search_hint() -> &'static str {
    tr!("chain.search_a_backup")
}

/// Clavier d'une longue liste, à cette image.
struct Nav {
    /// La liste vient de s'ouvrir : la surbrillance part du choix actuel.
    fresh: bool,
    /// Le texte cherché a changé : la surbrillance revient en tête.
    changed: bool,
    down: usize,
    up: usize,
    enter: bool,
}

/// Surbrillance d'une longue liste de `len` lignes après les touches de
/// `nav` : `kept` celle d'avant, `start` le choix actuel. Rend la ligne, et
/// si elle vient de bouger (à amener en vue).
fn cursor_after(
    kept: Option<usize>,
    start: Option<usize>,
    nav: &Nav,
    len: usize,
) -> (Option<usize>, bool) {
    let mut cursor = if nav.fresh { start } else { kept };
    if nav.changed {
        cursor = (len > 0).then_some(0);
    }
    let mut moved = false;
    if nav.down + nav.up > 0 && len > 0 {
        cursor = Some(match cursor {
            Some(c) => step(c, len, nav.down, nav.up),
            // Rien en surbrillance : ↓ allume la première ligne.
            None => step(0, len, nav.down.saturating_sub(1), nav.up),
        });
        moved = true;
    }
    (cursor.filter(|&c| c < len), moved)
}

/// Comment montrer une ligne de choix.
#[derive(Clone, Copy)]
pub(super) struct RowView {
    /// Même explication qu'à la ligne d'avant : tue.
    pub(super) repeated: bool,
    /// La liste s'ouvre : le choix actuel est amené en vue.
    pub(super) opened: bool,
    /// En surbrillance (flèches du clavier).
    pub(super) lit: bool,
    /// La surbrillance vient d'y arriver : amenée en vue.
    pub(super) scroll: bool,
    /// Entrée sur cette ligne : choisie.
    pub(super) enter: bool,
}

/// Ce que rend une liste de choix ([`VoxApp::offer_groups`]).
pub(super) struct Listed {
    /// Hauteur de ce qui défile.
    pub(super) scrolled: f32,
    /// Choix jamais essayés, tus de la liste.
    pub(super) untried: Vec<Offer>,
}

/// Ce qu'un téléchargement permet (boîte des modèles qui manquent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Need {
    /// Rien ne démarre sans.
    Required,
    /// Conseillé (relais, découpage des phrases).
    Optional,
    /// Le tri ne tourne pas sans (l'assistant, si : chaque réplique part).
    Triage,
    /// Le relais de la dictée, si l'écoute choisie ne répond pas.
    Relay,
    /// La voix téléchargée qui lit quand la voix choisie ne peut plus
    /// (lecture).
    VoiceRelay,
    /// La traduction de la dictée ne se fait pas sans.
    Translation,
}

/// Où la page ajoute à la liste d'une étape de moteur : sous son titre
/// (avant les choix) ou après.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Top,
    Bottom,
}

/// Machine et comptes, de quoi juger chaque choix ([`catalog::Context`]).
pub(super) struct World {
    key: bool,
    listing: Option<Vec<catalog::GeminiModel>>,
    services: Vec<voxbridge_core::config::ServiceConfig>,
    keys: HashMap<String, bool>,
    installed: HashMap<LocalPart, bool>,
    hibiki: voxbridge_core::config::HibikiWeights,
}

impl World {
    pub(super) fn with<R>(&self, f: impl FnOnce(&catalog::Context) -> R) -> R {
        let service_key = |id: &str| self.keys.get(id).copied().unwrap_or(false);
        let installed = |p: LocalPart| self.installed.get(&p).copied().unwrap_or(false);
        let gpu_fits = |e: &EngineId| match e {
            EngineId::HyMt3 => crate::assistant::local_server::card_fits_for(
                voxbridge_core::local_translation::VRAM_NEEDED_MIB,
            )
            .is_ok(),
            EngineId::D3Mini => crate::assistant::local_server::card_fits().is_ok(),
            _ => true,
        };
        f(&catalog::Context {
            gemini_key: self.key,
            gemini_models: self.listing.as_deref(),
            services: &self.services,
            service_key: &service_key,
            installed: &installed,
            gpu_fits: &gpu_fits,
            hibiki: self.hibiki,
        })
    }
}

/// Nom d'une étape.
pub(super) fn stage_name(slot: Slot) -> String {
    match slot {
        Slot::Interpret => tr!("chain.interpreter"),
        Slot::Listen => tr!("chain.listening"),
        Slot::Translate | Slot::LiveTranslate => tr!("common.translation"),
        Slot::Voice => tr!("chain.voice"),
        Slot::Speakers => tr!("common.speakers"),
        Slot::Cards => tr!("common.cards"),
        Slot::Ask => tr!("common.what_to_say"),
        Slot::Recap => tr!("common.summary"),
        Slot::Triage => tr!("chain.triage"),
        Slot::Correct => tr!("common.correction"),
    }
    .to_owned()
}

fn stage_icon(slot: Slot) -> &'static str {
    match slot {
        Slot::Interpret | Slot::Translate | Slot::LiveTranslate => icons::TRANSLATE,
        Slot::Listen => icons::EAR,
        Slot::Voice => icons::USER_SOUND,
        Slot::Speakers => icons::USERS,
        Slot::Cards => icons::CARDS,
        Slot::Ask => icons::LIGHTBULB,
        Slot::Recap => icons::NOTE,
        Slot::Triage => icons::FUNNEL,
        Slot::Correct => icons::PENCIL_SIMPLE,
    }
}

/// Ce que fait une étape, en quelques mots (titre de sa liste).
fn stage_role(activity: Activity, slot: Slot) -> &'static str {
    match slot {
        Slot::Interpret => tr!("chain.listens_translates_and_speaks_in_one"),
        Slot::Listen => tr!("chain.speech_becomes_text"),
        Slot::Translate | Slot::LiveTranslate => tr!("chain.the_text_is_translated"),
        Slot::Voice if activity == Activity::Reading => tr!("chain.who_reads_the_text_and_with"),
        Slot::Voice => tr!("chain.the_translation_is_read_aloud"),
        Slot::Speakers => tr!("chain.the_voices_in_the_app_are"),
        Slot::Cards => tr!("chain.a_card_when_a_line_calls"),
        Slot::Ask => tr!("chain.what_you_could_answer_on_request"),
        Slot::Recap => tr!("chain.sums_up_the_conversation_answers_your"),
        Slot::Triage => tr!("chain.only_sends_the_useful_lines"),
        Slot::Correct => tr!("chain.the_dictated_text_is_corrected"),
    }
}

/// En quelques mots, ce qui distingue un moteur ici.
pub(super) fn engine_detail(activity: Activity, engine: &EngineId) -> &'static str {
    match engine {
        EngineId::Gemini(GeminiFamily::Transcribe) => tr!("chain.the_most_accurate_in_tests"),
        EngineId::Gemini(GeminiFamily::Text) => tr!("chain.google_text_model"),
        EngineId::Gemini(GeminiFamily::Speech) if activity == Activity::Reading => {
            tr!("chain.very_natural_google_voices_a_limited")
        }
        EngineId::Gemini(GeminiFamily::Speech) => {
            tr!("chain.google_voice")
        }
        EngineId::Pocket if activity == Activity::Reading => {
            tr!("chain.natural_voice_seven_languages_no_limit")
        }
        EngineId::Siwis if activity == Activity::Reading => {
            tr!("chain.french_only_lighter_more_mechanical")
        }
        EngineId::Nemotron if activity == Activity::Dictation => {
            tr!("common.the_fastest_the_text_comes_almost")
        }
        EngineId::Cohere if activity == Activity::Dictation => {
            tr!("common.more_accurate_a_little_slower_more")
        }
        EngineId::Nemotron if activity == Activity::Conversation => {
            tr!("chain.fast_and_light_a_little_less")
        }
        EngineId::Cohere if activity == Activity::Conversation => {
            tr!("chain.more_accurate_than_nemotron_the_final")
        }
        EngineId::TitaNet => tr!("common.light_one_voice_per_sentence"),
        EngineId::Diarizer => tr!("chain.precise_voices_followed_continuously_short"),
        EngineId::D3Mini => tr!("chain.small_triage_model_on_this_computer"),
        // Sur cet ordinateur ou ailleurs : sa pastille le dit.
        EngineId::Server => tr!("chain.your_server_at_the_given_address"),
        EngineId::Gemini(GeminiFamily::Translate) => tr!("chain.live_more_than_70_languages"),
        EngineId::Hibiki => tr!("chain.can_keep_the_tone_of_your"),
        EngineId::Nemotron => tr!("chain.live_recognises_the_language"),
        EngineId::Cohere => tr!("chain.more_accurate_sentence_by_sentence"),
        EngineId::HyMt3 => tr!("chain.on_the_graphics_card"),
        EngineId::Pocket => tr!("chain.natural_voice_seven_languages"),
        EngineId::Siwis => tr!("chain.french_voice"),
        EngineId::Service(_) => tr!("chain.your_service"),
        _ => "",
    }
}

/// Où part ce que le moteur reçoit.
pub(super) fn place_badge(sink: &Sink) -> Badge {
    let p = pal();
    match sink {
        Sink::Local => Badge::new(icons::DESKTOP, tr!("chain.local"), p.local),
        Sink::Google => Badge::new(icons::CLOUD, "Google", p.cloud),
        Sink::Remote(host) => Badge::new(icons::CLOUD, host.clone(), p.cloud),
        Sink::Nowhere => Badge::new(icons::WARNING, tr!("chain.incomplete"), p.warn),
    }
}

/// Peut-on prendre ce choix (il pourra servir, au besoin après un
/// téléchargement ou une clé) ?
pub(super) fn selectable(a: &Availability) -> bool {
    match a {
        Availability::Ready | Availability::Download(_) => true,
        Availability::Model(state) => *state == State::NoKey || !state.unavailable(),
        _ => false,
    }
}

/// Où se garde la hauteur de ce qui ne défile pas dans la liste d'une étape.
fn fixed_part_id(activity: Activity, slot: Slot) -> egui::Id {
    egui::Id::new(("liste_fixe", activity, slot))
}

pub(super) fn state_text(state: &State) -> String {
    match state {
        State::NoKey => tr!("chain.key_missing").into(),
        State::NotListed => tr!("chain.no_longer_offered").into(),
        State::Refused => tr!("chain.refused_with_this_key").into(),
        State::Unreachable(_) => tr!("chain.unreachable").into(),
        State::Incomplete => tr!("chain.incomplete").into(),
        State::ServiceGone => tr!("common.service_removed").into(),
        State::WrongKind => tr!("chain.not_made_for_this").into(),
        _ => String::new(),
    }
}

impl VoxApp {
    pub(super) fn flow_ui(&self, side: Side) -> &FlowUi {
        match side {
            Side::Outgoing => &self.outgoing,
            Side::Incoming => &self.incoming,
        }
    }

    /// Chaîne, langues, états et blocages de `activity` d'après le seul
    /// registre (sans la validation d'un flux). `app` : voie de l'appli
    /// ouverte (conversation).
    pub(super) fn registry_state(
        &mut self,
        activity: Activity,
        app: bool,
        running: bool,
    ) -> ChainState {
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let world = self.world(activity, &langs);
        let steps = catalog::active(activity, &chain, &langs, app);
        let states = world.with(|cx| catalog::check_chain(activity, &steps, &langs, cx));
        // La correction et la traduction de la dictée n'empêchent rien : sans
        // elles, le texte est écrit tel que reconnu (la page le dit).
        let (gating, gating_states): (Vec<catalog::Step>, Vec<Availability>) = steps
            .iter()
            .cloned()
            .zip(states.iter().cloned())
            .filter(|(s, _)| !(activity == Activity::Dictation && activity.can_turn_off(s.slot)))
            .unzip();
        let missing = self.missing_models(activity, &gating, &gating_states);
        let stuck = self.stuck_steps(&gating, &gating_states, false);
        // Clé absente : bloque, sauf si un relais prêt prend la suite (les
        // sous-titres passent alors au moteur local).
        let keyless: Vec<&catalog::Step> = gating
            .iter()
            .zip(&gating_states)
            .filter(|(_, a)| matches!(a, Availability::Model(State::NoKey)))
            .map(|(s, _)| s)
            .collect();
        // Le premier relais prêt de l'étape.
        let rescuer = |step: &catalog::Step| {
            // Le relais de la traduction en direct (Hy-MT3) traduit après
            // l'écoute : vérifié à cette place-là.
            let slot = match step.slot {
                Slot::LiveTranslate => Slot::Translate,
                slot => slot,
            };
            world.with(|cx| {
                step.backups
                    .iter()
                    .find(|b| catalog::check(activity, slot, b, &langs, cx).usable())
                    .cloned()
            })
        };
        // Une étape sans relais d'abord : c'est elle qui bloque.
        let key_wait = keyless
            .iter()
            .map(|s| (s.pick.clone(), rescuer(s)))
            .min_by_key(|(_, by)| by.is_some());
        let no_key = key_wait.as_ref().is_some_and(|(_, by)| by.is_none());
        let optional = if activity == Activity::Conversation {
            self.optional_models(&missing)
        } else {
            Vec::new()
        };
        let blocked = !missing.is_empty()
            || !stuck.is_empty()
            || no_key
            || self.pw_lost.load(std::sync::atomic::Ordering::Relaxed);
        let mut cs = ChainState {
            activity,
            running,
            app,
            frozen: false,
            chain,
            langs,
            world,
            steps,
            states,
            issues: Vec::new(),
            missing,
            stuck,
            key_wait,
            optional,
            blocked,
            linked: true,
            shown_pick: Vec::new(),
        };
        // Une analyse écrit dans la séance : rien d'autre n'y démarre.
        let writes = matches!(
            activity,
            Activity::MyVoice | Activity::AppAudio | Activity::Conversation
        );
        if writes && self.analysis.running() {
            cs.block(tr!("chain.a_file_analysis_is_running_wait").to_owned());
        }
        cs
    }

    /// L'assistant de la conversation : « à dire », fiches, tri (avec les
    /// fiches), résumé, côte à côte, sans liaisons.
    pub(super) fn assistant_state(&mut self, running: bool) -> ChainState {
        let activity = Activity::Conversation;
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let world = self.world(activity, &langs);
        let a = &self.cfg.assistant;
        let (auto, per_mode) = (a.auto, a.per_mode);
        let serving = catalog::assistant(&chain);
        let pick_of = |slot| {
            serving
                .iter()
                .find(|s: &&catalog::Step| s.slot == slot)
                .cloned()
        };
        let mut steps: Vec<catalog::Step> = [Slot::Ask, Slot::Cards, Slot::Triage, Slot::Recap]
            .into_iter()
            .filter(|&slot| slot != Slot::Triage || auto)
            .filter_map(pick_of)
            .collect();
        // Tri éteint : sa tuile le dit, il ne bloque rien.
        for step in &mut steps {
            if step.slot == Slot::Triage {
                step.on = a.triage.enabled;
            }
        }
        let mut shown_pick = Vec::new();
        if !per_mode {
            // Avec les fiches : « Comme les fiches » coché par la page ; sans
            // elles, le modèle qui répond vraiment.
            let serving = (!auto)
                .then(|| pick_of(Slot::Ask).map(|s| s.pick))
                .flatten();
            shown_pick.push((Slot::Ask, serving));
        }
        if chain.on(Slot::Recap).is_none() {
            shown_pick.push((Slot::Recap, None));
        }
        let states = world.with(|cx| catalog::check_chain(activity, &steps, &langs, cx));
        // Ce qui manque est dit par la page (`assistant_status`) : seul un
        // modèle de texte inutilisable empêche l'assistant de démarrer, et
        // jamais la conversation.
        ChainState {
            activity,
            running,
            app: self.cfg.subtitles.app.is_some(),
            frozen: false,
            chain,
            langs,
            world,
            steps,
            states,
            issues: Vec::new(),
            missing: Vec::new(),
            stuck: Vec::new(),
            key_wait: None,
            optional: Vec::new(),
            blocked: false,
            linked: false,
            shown_pick,
        }
    }

    /// La page d'un flux (ma voix, une appli) : le registre, plus la
    /// validation du flux.
    pub(super) fn chain_state(&mut self, activity: Activity, side: Side) -> ChainState {
        let running = self.flow_ui(side).running();
        let mut cs = self.registry_state(activity, false, running);
        cs.issues = self.issues(side);
        if cs.issues.iter().any(|i| i.severity() == Severity::Error) {
            // La validation dit déjà ce qui cloche avec les langues.
            cs.stuck = self.stuck_steps(&cs.steps, &cs.states, true);
            cs.blocked = true;
        }
        cs
    }

    /// Les étapes de moteur, telles que la page les dessine.
    pub(super) fn engine_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = Vec::new();
        for (step, state) in cs.steps.iter().zip(&cs.states) {
            let pick = &step.pick;
            let detail = match (step.slot, &pick.engine) {
                (_, EngineId::Hibiki) => {
                    let (version, _) = hibiki_version(self.cfg.hibiki.weights);
                    tr!("chain.french_english_version")
                }
                (Slot::Translate | Slot::Interpret, _) => {
                    cs.langs.target.as_ref().map_or_else(String::new, |t| {
                        format!("{} {}", icons::ARROW_RIGHT, languages::lang_name(t))
                    })
                }
                (Slot::Voice, EngineId::Pocket) => {
                    local_models::pocket_voice_label(&if cs.activity == Activity::Reading {
                        self.reading_pocket_voice()
                    } else {
                        self.cfg.incoming.local_voice.clone()
                    })
                }
                _ => engine_detail(cs.activity, &pick.engine)
                    .trim_end_matches('.')
                    .to_owned(),
            };
            let (badge, wanting) = match state {
                Availability::Ready => (Some(place_badge(&pick.sink(&self.cfg.services))), false),
                Availability::Model(s) if !s.unavailable() => {
                    (Some(place_badge(&pick.sink(&self.cfg.services))), false)
                }
                other => (
                    self.availability_badge(other, step.slot, &cs.langs),
                    !matches!(other, Availability::Untried),
                ),
            };
            tiles.push(Tile {
                kind: TileKind::Engine(step.slot),
                icon: stage_icon(step.slot),
                stage: stage_name(step.slot),
                name: self.pick_name(pick),
                detail,
                badge,
                wanting,
            });
        }
        tiles
    }

    /// Étapes choisies qui ne peuvent pas tourner, et pourquoi (les
    /// téléchargements ont leur propre encadré ; une langue refusée est déjà
    /// dite par la validation quand elle a trouvé quelque chose).
    pub(super) fn stuck_steps(
        &self,
        steps: &[catalog::Step],
        states: &[Availability],
        validated: bool,
    ) -> Vec<String> {
        steps
            .iter()
            .zip(states)
            .filter_map(|(step, state)| {
                let (stage, name) = (stage_name(step.slot), self.pick_name(&step.pick));
                Some(match state {
                    Availability::Gpu => tr!("chain.needs_a_bigger_graphics_card_than"),
                    Availability::Language if !validated => {
                        tr!("chain.doesnt_support_these_languages_change_the")
                    }
                    Availability::Unknown => tr!("chain.engine_unknown_to_this_version_pick"),
                    Availability::Model(state) if state.unavailable() && *state != State::NoKey => {
                        let why = state_text(state);
                        tr!("chain.pick_another_one")
                    }
                    _ => return None,
                })
            })
            .collect()
    }

    fn world(&mut self, activity: Activity, langs: &Langs) -> World {
        let hibiki = self.cfg.hibiki.weights;
        let parts: Vec<LocalPart> = EngineId::BUILTINS
            .iter()
            .flat_map(|engine| engine.parts(activity, langs, hibiki))
            .map(|(part, _)| part)
            .collect();
        self.world_of(parts)
    }

    /// Machine et comptes, en cherchant ces modèles.
    pub(super) fn world_of(&mut self, parts: Vec<LocalPart>) -> World {
        let mut installed = HashMap::new();
        for part in parts {
            if installed.contains_key(&part) {
                continue;
            }
            let models = LocalModel::of_part(part);
            let here =
                !models.is_empty() && models.into_iter().all(|m| self.local_model_present(m));
            installed.insert(part, here);
        }
        World {
            key: self.key.is_some(),
            listing: self.models.catalog(),
            services: self.cfg.services.clone(),
            keys: self.service_keys(),
            installed,
            hibiki: self.cfg.hibiki.weights,
        }
    }

    /// « Tout sur cet ordinateur » pour `activity` (accueil du premier
    /// lancement) : [`catalog::keep_local`] avec ce que cette machine a.
    pub(super) fn keep_local(
        &mut self,
        activity: Activity,
    ) -> Result<catalog::Chain, catalog::NotLocal> {
        let chain = self.chain(activity);
        let langs = catalog::langs(&self.cfg, activity);
        let app = self.cfg.subtitles.app.is_some();
        let world = self.world(activity, &langs);
        world.with(|cx| catalog::keep_local(activity, &chain, &langs, app, cx))
    }

    /// Modèles qui manquent à `activity` telle qu'elle est réglée, comme sa
    /// page les compte.
    pub(super) fn models_missing(&mut self, activity: Activity) -> Vec<LocalModel> {
        let app = self.cfg.subtitles.app.is_some();
        self.registry_state(activity, app, false).missing
    }

    /// Modèles locaux qui manquent aux étapes choisies, sans doublon.
    pub(super) fn missing_models(
        &mut self,
        activity: Activity,
        steps: &[catalog::Step],
        states: &[Availability],
    ) -> Vec<LocalModel> {
        let mut out: Vec<LocalModel> = Vec::new();
        for state in states {
            if let Availability::Download(parts) = state {
                for &part in parts {
                    for model in LocalModel::of_part(part) {
                        if !out.contains(&model) && !self.local_model_present(model) {
                            out.push(model);
                        }
                    }
                }
            }
        }
        // Voix Pocket : la voix choisie, qui apporte sa langue (et manque
        // seule quand la langue est déjà là).
        let pocket = steps
            .iter()
            .any(|s| s.slot == Slot::Voice && s.pick.engine == EngineId::Pocket);
        let voice = match activity {
            Activity::AppAudio => LocalModel::pocket_voice(
                &self.cfg.incoming.flow.target_lang,
                &self.cfg.incoming.local_voice,
            ),
            Activity::Reading => {
                LocalModel::pocket_voice(&self.cfg.reader.language, &self.reading_pocket_voice())
            }
            _ => None,
        };
        if let (true, Some(voice)) = (pocket, voice) {
            out.retain(|m| m.pocket_language().is_none());
            if !self.local_model_present(voice) {
                out.push(voice);
            }
        }
        out
    }

    /// Conversation : modèles des sous-titres qui manquent sans bloquer
    /// (relais derrière Gemini, découpage de Silero, traduction du relais).
    fn optional_models(&mut self, missing: &[LocalModel]) -> Vec<LocalModel> {
        let mut out: Vec<LocalModel> = Vec::new();
        for part in voxbridge_core::usages::subtitles_parts(&self.cfg.subtitles) {
            for model in LocalModel::of_part(part) {
                if !out.contains(&model)
                    && !missing.contains(&model)
                    && !self.local_model_present(model)
                {
                    out.push(model);
                }
            }
        }
        out
    }

    /// Titre, ce que fait la page, et Démarrer / Arrêter.
    pub(super) fn page_header(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        side: Side,
        title: (&str, &str),
        blocked: bool,
    ) {
        self.page_title(ui, Activity::from(side), title, 170.0, |app, ui| {
            app.start_button(ui, ctx, side, blocked);
        });
    }

    /// Titre et profil de la page d'`activity`, ce qu'elle fait, et ses
    /// boutons à droite (`buttons` : place qu'ils prennent).
    pub(super) fn page_title(
        &mut self,
        ui: &mut Ui,
        activity: Activity,
        (title, sub): (&str, &str),
        buttons: f32,
        add: impl FnOnce(&mut VoxApp, &mut Ui),
    ) {
        let p = pal();
        ui.horizontal(|ui| {
            let room = (ui.available_width() - buttons).max(200.0);
            ui.vertical(|ui| {
                ui.set_max_width(room);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.label(RichText::new(title).font(semibold(25.0)).color(p.text));
                    self.profile_picker(ui, activity);
                });
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(RichText::new(sub).font(regular(14.5)).color(p.sub)).wrap(),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| add(self, ui));
        });
        self.profile_error(ui, activity);
    }

    fn start_button(&mut self, ui: &mut Ui, ctx: &egui::Context, side: Side, blocked: bool) {
        let flow = self.flow_ui(side);
        if flow.stopping {
            kit::button(ui, icons::STOP, tr!("common.stopping"), Button::Stop, false);
        } else if flow.running() {
            let stop = kit::button(ui, icons::STOP, tr!("common.stop"), Button::Stop, true);
            if stop.clicked() {
                self.flow_mut(side).restart_pending = false;
                self.stop(side);
            }
        } else {
            let start = kit::button(
                ui,
                icons::PLAY,
                tr!("common.start"),
                Button::Primary,
                !blocked,
            );
            let start = if blocked {
                start.on_disabled_hover_text(tr!("common.something_is_missing_see_below_the"))
            } else {
                start
            };
            if start.clicked() {
                // La séance continue : ses phrases restent.
                self.flow_mut(side).screen_error = None;
                self.start(side, ctx);
            }
        }
    }

    /// Chaîne d'une activité telle qu'elle tourne.
    pub(super) fn chain(&self, activity: Activity) -> Chain {
        catalog::chain_of(&self.cfg, &self.chains, activity)
    }

    /// Donne sa chaîne à une activité ([`catalog::set_chain`]) : rien ne
    /// change si la configuration ne sait pas la dire.
    pub(super) fn set_chain(
        &mut self,
        activity: Activity,
        chain: Chain,
    ) -> Result<(), Unrepresentable> {
        catalog::set_chain(&mut self.cfg, &mut self.chains, activity, chain)
    }

    /// Garde ou écrit la chaîne, et note ce qui a changé en plus (ou
    /// pourquoi rien n'a changé).
    pub(super) fn apply_chain(&mut self, activity: Activity, chain: &Chain, changes: &[Change]) {
        self.apply_chain_on(self.cfg.clone(), activity, chain, changes);
    }

    /// Comme [`Self::apply_chain`], sur une configuration déjà retouchée
    /// (les langues qu'un moteur impose) : rien n'est écrit si la chaîne est
    /// refusée.
    fn apply_chain_on(
        &mut self,
        mut next: voxbridge_core::config::AppConfig,
        activity: Activity,
        chain: &Chain,
        changes: &[Change],
    ) {
        let mut chains = self.chains.clone();
        match catalog::set_chain(&mut next, &mut chains, activity, chain.clone()) {
            Ok(()) => {
                self.cfg = next;
                self.chains = chains;
                let text: Vec<String> =
                    changes.iter().filter_map(|c| self.change_text(c)).collect();
                self.chain_views.get(activity).note =
                    (!text.is_empty()).then(|| (text.join(" "), false));
            }
            Err(why) => {
                let text = self.refusal_text(&why);
                self.chain_views.get(activity).note = Some((text, true));
            }
        }
    }

    fn change_text(&self, change: &Change) -> Option<String> {
        match change {
            // Le passage d'un mode à l'autre se voit à la chaîne.
            Change::Switched { .. } => None,
            Change::Replaced { slot, from, to } => {
                let (stage, from, to) =
                    (stage_name(*slot), self.pick_name(from), self.pick_name(to));
                Some(tr!("chain.replaced_by_to_stay_a_tested"))
            }
            Change::Added { slot, pick } => {
                let (stage, name) = (stage_name(*slot), self.pick_name(pick));
                Some(tr!("chain.added"))
            }
        }
    }

    fn refusal_text(&self, why: &Unrepresentable) -> String {
        match why {
            Unrepresentable::Engine(slot, engine) => {
                let (stage, name) = (
                    stage_name(*slot),
                    self.pick_name(&Pick::engine(engine.clone())),
                );
                tr!("chain.cant_be_used_here_yet_nothing")
            }
            Unrepresentable::Relays(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.no_fallback_for_here_yet_nothing")
            }
            Unrepresentable::Missing(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.the_step_is_missing_nothing_changed")
            }
            Unrepresentable::WithInterpreter(slot) => {
                let stage = stage_name(*slot);
                tr!("chain.isnt_used_with_the_interpreter_nothing")
            }
        }
    }

    /// Nom d'un choix : modèle Gemini (nom donné par Google), service et
    /// modèle, moteur.
    pub(super) fn pick_name(&self, pick: &Pick) -> String {
        match &pick.engine {
            EngineId::Gemini(_) => pick
                .model
                .as_deref()
                .map_or_else(|| "Gemini".to_owned(), |m| self.models.name(m)),
            EngineId::Service(id) => {
                let service = self.cfg.services.iter().find(|s| &s.id == id);
                match (service, &pick.model) {
                    (Some(s), Some(m)) => s.label(m),
                    (Some(s), None) => s.name.clone(),
                    (None, m) => m.clone().unwrap_or_else(|| id.clone()),
                }
            }
            EngineId::Nemotron => "Nemotron".into(),
            EngineId::Cohere => "Cohere Transcribe".into(),
            EngineId::HyMt3 => "Hy-MT3".into(),
            EngineId::Pocket => "Pocket".into(),
            EngineId::Siwis => "siwis".into(),
            EngineId::Hibiki => "Hibiki".into(),
            EngineId::TitaNet => "TitaNet".into(),
            EngineId::Diarizer => "Nemotron Diarization".into(),
            EngineId::D3Mini => "d3-mini".into(),
            EngineId::Server => tr!("chain.server").into(),
            EngineId::Unknown(name) => name.clone(),
        }
    }

    /// Ce qui manque à un choix, en une pastille.
    /// Pastille d'un choix pris hors des listes du registre (le relais de la
    /// dictée) : où vont ses données s'il peut servir, sinon ce qui manque.
    pub(super) fn pick_badge(&mut self, cs: &ChainState, slot: Slot, pick: &Pick) -> Option<Badge> {
        match cs.availability(slot, pick) {
            Availability::Ready => Some(place_badge(&pick.sink(&self.cfg.services))),
            Availability::Model(s) if !s.unavailable() => {
                Some(place_badge(&pick.sink(&self.cfg.services)))
            }
            other => self.availability_badge(&other, slot, &cs.langs),
        }
    }

    pub(super) fn availability_badge(
        &mut self,
        a: &Availability,
        slot: Slot,
        langs: &Langs,
    ) -> Option<Badge> {
        let p = pal();
        // Écoute qui ne reconnaît pas la langue d'elle-même : il suffit de
        // la dire (« De »).
        let needs_spoken = slot == Slot::Listen && langs.spoken.iter().any(Lang::is_auto);
        Some(match a {
            Availability::Language if needs_spoken => {
                Badge::new(icons::WARNING, tr!("chain.pick_the_language_heard"), p.warn)
            }
            Availability::Ready => return None,
            Availability::Download(parts) => {
                let size: u64 = parts
                    .iter()
                    .flat_map(|&part| LocalModel::of_part(part))
                    .filter(|&m| !self.local_model_present(m))
                    .filter_map(|m| m.sizes().map(|(download, _)| download))
                    .sum();
                let text = if size > 0 {
                    i18n::size(size)
                } else {
                    tr!("chain.to_download").into()
                };
                Badge::new(icons::DOWNLOAD_SIMPLE, text, p.warn)
            }
            Availability::Model(State::NoKey) => {
                Badge::new(icons::KEY, tr!("chain.key_missing"), p.warn)
            }
            Availability::Model(state) if state.unavailable() => {
                Badge::new(icons::WARNING, state_text(state), p.warn)
            }
            Availability::Model(_) => return None,
            Availability::Untried => {
                Badge::new(icons::WARNING, tr!("chain.not_tried_here_yet"), p.warn)
            }
            Availability::Language => {
                Badge::new(icons::WARNING, tr!("chain.language_not_supported"), p.warn)
            }
            Availability::Gpu => {
                Badge::new(icons::WARNING, tr!("chain.graphics_card_too_small"), p.warn)
            }
            Availability::Reserved => {
                Badge::new(icons::WARNING, tr!("chain.reserved_for_my_voice"), p.sub)
            }
            Availability::Unknown => {
                Badge::new(icons::WARNING, tr!("chain.unknown_engine"), p.live)
            }
        })
    }

    /// Les étapes, reliées, et la liste de chacune ; `list` dessine celles
    /// des extrémités, propres à la page.
    pub(super) fn draw_chain(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        tiles: &[Tile],
        list: fn(&mut VoxApp, &mut Ui, TileKind, Part),
    ) {
        let n = tiles.len();
        let width = ui.available_width();
        let inline = width - GAP * (n - 1) as f32 >= TILE_MIN * n as f32;
        let running = cs.running;
        let mut rects: Vec<Rect> = Vec::new();
        let mut clicked: Vec<(TileKind, Response)> = Vec::new();
        if inline {
            // Les extrémités (appli, sortie) un peu plus étroites que les moteurs.
            let weights: Vec<f32> = tiles
                .iter()
                .map(|t| match t.kind {
                    TileKind::Engine(_) if n == 3 => 2.2,
                    TileKind::Engine(_) => 1.0,
                    _ => 0.95,
                })
                .collect();
            let mins: Vec<f32> = tiles.iter().map(|t| tile_min_width(ui, t)).collect();
            let widths = shares(width - GAP * (n - 1) as f32, &weights, &mins);
            let height = tiles
                .iter()
                .zip(&widths)
                .map(|(t, &w)| tile_height(ui, t, w))
                .fold(108.0_f32, f32::max);
            let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let mut x = area.left();
            for (tile, &w) in tiles.iter().zip(&widths) {
                let rect = Rect::from_min_size(pos2(x, area.top()), vec2(w, height));
                x += rect.width() + GAP;
                let resp = ui
                    // L'activité distingue deux chaînes d'une même page
                    // (conversation et assistant).
                    .interact(
                        rect,
                        ui.id().with(("etape", cs.activity, tile.kind)),
                        Sense::click(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
                paint_tile(ui, rect, tile, resp.hovered(), open);
                rects.push(rect);
                clicked.push((tile.kind, resp));
            }
            for pair in rects.windows(2).filter(|_| cs.linked) {
                wire(
                    ui,
                    pair[0].right_center() + vec2(1.0, 0.0),
                    pair[1].left_center() - vec2(1.0, 0.0),
                    running,
                );
            }
        } else {
            let text_x = row_text_x(ui, tiles);
            for (i, tile) in tiles.iter().enumerate() {
                if i > 0 {
                    ui.add_space(8.0);
                }
                let (rect, resp) = ui.allocate_exact_size(vec2(width, 50.0), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
                paint_row(ui, rect, tile, text_x, resp.hovered(), open);
                if let Some(prev) = rects.last().filter(|_| cs.linked) {
                    let x = rect.left() + 26.0;
                    wire(
                        ui,
                        pos2(x, prev.bottom() + 1.0),
                        pos2(x, rect.top() - 1.0),
                        running,
                    );
                }
                rects.push(rect);
                clicked.push((tile.kind, resp));
            }
        }
        let middle = ui.max_rect().center().x;
        for (kind, resp) in clicked {
            // Sous l'étape, du côté où la liste a la place.
            let align = if resp.rect.center().x > middle {
                RectAlign::BOTTOM_END
            } else {
                RectAlign::BOTTOM_START
            };
            let view = self.chain_views.get(cs.activity);
            // Liste qui s'ouvre : son choix est amené en vue pendant ses
            // premières images (la première ne sert qu'à mesurer la fenêtre
            // surgissante, et la partie qui défile ne prend sa hauteur
            // qu'une fois le reste mesuré).
            let mut opened_now = resp.clicked();
            if view.open.as_deref() == Some(kind.dev_name()) {
                view.open = None;
                opened_now = true;
                Popup::open_id(ui.ctx(), Popup::default_response_id(&resp));
            }
            let open_id = egui::Id::new(("liste_ouverte", cs.activity, kind.dev_name()));
            let frame = ui.ctx().cumulative_frame_nr();
            if opened_now {
                ui.data_mut(|d| d.insert_temp(open_id, (frame, frame)));
            }
            // (ouverte à l'image, ramenée sur son choix jusqu'à)
            let opening: Option<(u64, u64)> = ui.data(|d| d.get_temp(open_id));
            let opened = opening.is_some_and(|(_, at)| frame <= at + OPENING_FRAMES);
            let popup = Popup::from_toggle_button_response(&resp)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .align(align)
                .gap(6.0)
                .frame(kit::popup_frame())
                .width(POPUP_WIDTH);
            let shown = popup.show(|ui| {
                ui.set_width(POPUP_WIDTH);
                ui.spacing_mut().item_spacing.y = 2.0;
                // Session en cours : seul l'affichage (la sortie) change.
                if cs.frozen && kind != TileKind::Output {
                    ui.disable();
                }
                // Les étapes de moteur : la liste du registre, puis ce que la
                // page y ajoute.
                if let TileKind::Engine(slot) = kind {
                    self.engine_list(ui, cs, slot, opened, |app, ui| {
                        list(app, ui, kind, Part::Top)
                    });
                    list(self, ui, kind, Part::Bottom);
                    return;
                }
                // Le reste ne se mesure pas d'avance (relais de la lecture :
                // voix en ligne puis locales, dites par la page) : jamais
                // plus haut que la fenêtre, quitte à défiler en entier.
                let max = ui.ctx().content_rect().height() - POPUP_MARGIN;
                egui::ScrollArea::vertical()
                    .id_salt(("liste_page", cs.activity, kind.dev_name()))
                    .auto_shrink([false, true])
                    // Demandée, pas seulement permise : à sa première image,
                    // une fenêtre surgissante n'offre que 400 points.
                    .min_scrolled_height(max)
                    .max_height(max)
                    .show(ui, |ui| {
                        if let TileKind::Backup(slot) = kind
                            && cs.activity != Activity::Reading
                        {
                            self.backup_list(ui, cs, slot, opened);
                        }
                        list(self, ui, kind, Part::Bottom);
                    });
            });
            // Ce qui ne défile pas (titre, recherche, réglages dessous) : la
            // partie qui défile laisse sa place à l'image suivante, pour que
            // la liste entière tienne dans la fenêtre.
            if let (Some(shown), TileKind::Engine(slot)) = (shown, kind) {
                let id = fixed_part_id(cs.activity, slot);
                let ctx = ui.ctx();
                let scrolled: f32 = ctx.data(|d| d.get_temp(id.with("défile"))).unwrap_or(0.0);
                let fixed = shown.response.rect.height() - scrolled;
                let before: f32 = ctx.data(|d| d.get_temp(id)).unwrap_or(0.0);
                if (fixed - before).abs() > 1.0 {
                    ctx.data_mut(|d| d.insert_temp(id, fixed));
                    ctx.request_repaint();
                    // Encore en train de s'ouvrir : la partie qui défile
                    // change de hauteur, son choix y est ramené.
                    if let Some((first, _)) = opening.filter(|_| opened)
                        && frame <= first + OPENING_MAX_FRAMES
                    {
                        ctx.data_mut(|d| d.insert_temp(open_id, (first, frame)));
                    }
                }
            }
        }
        if let Some((text, refused)) = &self.chain_views.get(cs.activity).note {
            ui.add_space(10.0);
            let color = if *refused { pal().warn } else { pal().sub };
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
        }
    }

    /// Secours d'une étape (l'assistant) : aucun, ou un autre des choix
    /// possibles ; il sert quand le choix ne répond pas.
    fn backup_list(&mut self, ui: &mut Ui, cs: &ChainState, slot: Slot, opened: bool) {
        kit::popup_title(
            ui,
            tr!("common.backup"),
            tr!("chain.answers_when_the_chosen_model_doesnt"),
        );
        self.backup_rows(ui, cs, slot, true, opened);
    }

    /// « Aucun », puis les autres choix possibles : le secours de l'étape.
    /// `alone` : seule liste de sa fenêtre (tuile « Secours ») ; elle prend
    /// le focus et se ferme sur un choix. Sinon (dans « Tri »), la fenêtre
    /// reste ouverte : le seuil du secours apparaît dessous.
    pub(super) fn backup_rows(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        alone: bool,
        opened: bool,
    ) {
        // Relue telle qu'écrite : rien de ce que la page montre à la place.
        let chain = self.chain(cs.activity);
        let Some(step) = chain.step(slot).cloned() else {
            return;
        };
        let mut offers: Vec<Offer> = cs
            .world
            .with(|cx| catalog::offers(cs.activity, slot, &chain, &cs.langs, cs.app, cx));
        offers.retain(|o| selectable(&o.availability) && !o.pick.same_choice(&step.pick));
        let nav = self.offer_search(ui, ("secours", cs.activity, slot), &mut offers, alone);
        let current = step.backups.first().cloned();
        let (lit, scroll) = match &nav {
            Some(nav) => {
                let order: Vec<&Offer> = offers.iter().collect();
                let key = ("secours", cs.activity, slot);
                Self::nav_cursor(ui, key, nav, &order, current.as_ref())
            }
            None => (None, false),
        };
        let enter = nav.as_ref().is_some_and(|n| n.enter);
        let mut chosen: Option<Option<Pick>> = None;
        let none = if slot == Slot::Triage {
            tr!("chain.if_the_model_doesnt_answer_the")
        } else {
            tr!("chain.a_failed_request_isnt_retried_elsewhere")
        };
        if kit::choice(
            ui,
            current.is_none(),
            tr!("common.none"),
            none,
            None,
            None,
            true,
        )
        .clicked()
        {
            chosen = Some(None);
        }
        let max = ui.ctx().content_rect().height() * 0.4;
        egui::ScrollArea::vertical()
            .id_salt(("secours", slot))
            .max_height(max)
            .show(ui, |ui| {
                for offer in &offers {
                    let selected = current.as_ref().is_some_and(|c| c.same_choice(&offer.pick));
                    let lit = lit.as_ref().is_some_and(|p| p.same_choice(&offer.pick));
                    let badge = place_badge(&offer.sink);
                    let name = self.pick_name(&offer.pick);
                    let resp =
                        kit::choice_lit(ui, selected, lit, &name, "", Some(&badge), None, true);
                    if (selected && opened) || (lit && scroll) {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    // Le secours déjà choisi garde ses réglages (son seuil).
                    if (resp.clicked() || (lit && enter)) && !selected {
                        chosen = Some(Some(offer.pick.clone()));
                    }
                    if selected && lit && enter && alone {
                        ui.close();
                    }
                }
            });
        if let Some(pick) = chosen {
            let mut next = chain.clone();
            if let Some(s) = next.steps.iter_mut().find(|s| s.slot == slot) {
                s.backups = pick.into_iter().collect();
            }
            self.apply_chain(cs.activity, &next, &[]);
            if alone {
                ui.close();
            }
        }
    }

    /// Fournisseur d'un choix, pour trier une longue liste.
    fn provider(&self, pick: &Pick) -> String {
        match &pick.engine {
            EngineId::Service(id) => self
                .cfg
                .services
                .iter()
                .find(|s| &s.id == id)
                .map_or_else(|| id.clone(), |s| s.name.clone()),
            EngineId::Gemini(_) => "Google".to_owned(),
            other => format!("{other:?}"),
        }
    }

    /// Ce que la recherche lit d'un choix : nom, identifiant, alias,
    /// fournisseur.
    pub(super) fn searched(&self, pick: &Pick) -> String {
        let model = pick.model.as_deref().unwrap_or_default();
        let aliases = match &pick.engine {
            EngineId::Service(id) => self
                .cfg
                .services
                .iter()
                .find(|s| &s.id == id)
                .and_then(|s| s.models.iter().find(|m| m.id == model))
                .map(|m| m.aliases.join(" "))
                .unwrap_or_default(),
            _ => String::new(),
        };
        format!(
            "{} {model} {aliases} {}",
            self.pick_name(pick),
            self.provider(pick)
        )
    }

    /// Longue liste (modèles de texte) : triée par fournisseur puis par nom
    /// (« 3b » avant « 14b »), un champ pour la réduire, vidé chaque fois que
    /// la liste revient à l'écran, et les flèches du clavier tant que ce champ
    /// a le focus. `take_focus` : seule liste de sa fenêtre, son champ prend
    /// le focus à l'ouverture. Rien pour une liste courte.
    fn offer_search(
        &self,
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        offers: &mut Vec<Offer>,
        take_focus: bool,
    ) -> Option<Nav> {
        if offers.len() <= SEARCH_FROM {
            return None;
        }
        offers.sort_by(|a, b| {
            fold(&self.provider(&a.pick))
                .cmp(&fold(&self.provider(&b.pick)))
                .then_with(|| {
                    natural(
                        &fold(&self.pick_name(&a.pick)),
                        &fold(&self.pick_name(&b.pick)),
                    )
                })
        });
        let id = ui.id().with(("recherche", key));
        let field_id = id.with("champ");
        // Pas montrée à l'image d'avant : la fenêtre vient de s'ouvrir.
        let frame = ui.ctx().cumulative_frame_nr();
        let seen: Option<u64> = ui.data_mut(|d| d.get_temp(id.with("vue")));
        let fresh = seen.is_none_or(|f| f + 1 < frame);
        ui.data_mut(|d| d.insert_temp(id.with("vue"), frame));
        let mut query: String = if fresh {
            String::new()
        } else {
            ui.data_mut(|d| d.get_temp(id)).unwrap_or_default()
        };
        // Les touches vont à la liste dont le champ a le focus, prises avant
        // lui : il garderait les flèches pour son curseur, et perdrait le
        // focus sur Entrée.
        let keys = ui.memory(|m| m.has_focus(field_id));
        let (down, up, enter) = if keys {
            ui.input_mut(|i| {
                (
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            })
        } else {
            (0, 0, false)
        };
        ui.add_space(4.0);
        let field = ui.add(
            egui::TextEdit::singleline(&mut query)
                .id(field_id)
                .hint_text(tr!("chain.search_a_model_a_service"))
                .desired_width(f32::INFINITY),
        );
        if fresh && take_focus {
            field.request_focus();
        }
        ui.add_space(4.0);
        let words = search_words(&query);
        if !words.is_empty() {
            offers.retain(|o| found(&words, &self.searched(&o.pick)));
            if offers.is_empty() {
                kit::hint(ui, &tr!("chain.no_choice_matches", query.trim()));
            }
        }
        let changed = field.changed();
        ui.data_mut(|d| d.insert_temp(id, query));
        Some(Nav {
            fresh,
            changed,
            down,
            up,
            enter,
        })
    }

    /// Ligne en surbrillance d'une longue liste (flèches du clavier), parmi
    /// `order` (les choix possibles, dans l'ordre affiché) ; `scroll` : elle
    /// vient de bouger, à amener en vue.
    fn nav_cursor(
        ui: &mut Ui,
        key: impl std::hash::Hash + std::fmt::Debug,
        nav: &Nav,
        order: &[&Offer],
        current: Option<&Pick>,
    ) -> (Option<Pick>, bool) {
        let id = ui.id().with(("curseur", key));
        let kept: Option<usize> = ui.data_mut(|d| d.get_temp(id)).flatten();
        let start = order
            .iter()
            .position(|o| current.is_some_and(|c| c.same_choice(&o.pick)));
        let (cursor, scroll) = cursor_after(kept, start, nav, order.len());
        ui.data_mut(|d| d.insert_temp(id, cursor));
        (cursor.map(|c| order[c].pick.clone()), scroll)
    }

    /// `top` : ce que la page met sous le titre, avant les choix ;
    /// `opened` : la liste vient de s'ouvrir.
    fn engine_list(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        opened: bool,
        top: impl FnOnce(&mut VoxApp, &mut Ui),
    ) {
        kit::popup_title(ui, &stage_name(slot), stage_role(cs.activity, slot));
        top(self, ui);
        let offers: Vec<Offer> = cs
            .world
            .with(|cx| catalog::offers(cs.activity, slot, &cs.chain, &cs.langs, cs.app, cx));
        let current = match cs.shown_pick.iter().find(|(s, _)| *s == slot) {
            Some((_, pick)) => pick.clone(),
            None => cs.chain.step(slot).map(|s| s.pick.clone()),
        };
        // Une longue liste se réduit par la recherche : moins haute, la
        // fenêtre garde la place des réglages de la page. Jamais plus haute
        // que ce que laisse le reste de la fenêtre surgissante.
        let height = ui.ctx().content_rect().height();
        let id = fixed_part_id(cs.activity, slot);
        let fixed: f32 = ui.ctx().data(|d| d.get_temp(id)).unwrap_or(0.0);
        let listed = self.offer_groups(
            ui,
            egui::Id::new(("liste_etape", cs.activity, slot)),
            offers,
            current.as_ref(),
            opened,
            |long| {
                let share = if long { 0.4 } else { 0.6 };
                (height * share).min(height - 24.0 - fixed).max(120.0)
            },
            |engine| engine_detail(cs.activity, engine),
            |app, ui, offer, row| app.offer_row(ui, cs, slot, offer, current.as_ref(), row),
            |app, ui| {
                let engine = current.as_ref().map(|c| &c.engine);
                if cs.activity == Activity::AppAudio
                    && slot == Slot::Voice
                    && engine == Some(&EngineId::Pocket)
                {
                    app.pocket_voices(ui);
                }
                if engine == Some(&EngineId::Hibiki) {
                    app.hibiki_versions(ui);
                }
            },
        );
        ui.ctx()
            .data_mut(|d| d.insert_temp(id.with("défile"), listed.scrolled));
        self.untried_line(ui, &listed.untried);
    }

    /// Choix de moteurs : cherchables, « Sur cet ordinateur » puis « En
    /// ligne », les flèches du clavier comprises ; `row` dessine chaque
    /// choix, `tail` ajoute en fin de liste, `max_height` borne ce qui
    /// défile (selon que la liste est longue). Les choix jamais essayés sont
    /// rendus, pour être dits en une ligne ([`Self::untried_line`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn offer_groups(
        &mut self,
        ui: &mut Ui,
        id: egui::Id,
        mut offers: Vec<Offer>,
        current: Option<&Pick>,
        opened: bool,
        max_height: impl FnOnce(bool) -> f32,
        detail_of: impl Fn(&EngineId) -> &'static str,
        mut row: impl FnMut(&mut VoxApp, &mut Ui, &Offer, RowView),
        tail: impl FnOnce(&mut VoxApp, &mut Ui),
    ) -> Listed {
        let long = offers.len() > SEARCH_FROM;
        let nav = self.offer_search(ui, id, &mut offers, opened);
        // Jamais essayés ici : une ligne en bas, pas une rangée chacun (ils
        // ne peuvent pas servir avant un essai).
        let (untried, shown): (Vec<Offer>, Vec<Offer>) = offers
            .into_iter()
            .filter(|o| o.availability != Availability::Reserved)
            .partition(|o| {
                // Les services de l'utilisateur restent en vue, grisés.
                o.availability == Availability::Untried
                    && !matches!(o.pick.engine, EngineId::Service(_))
                    && !current.is_some_and(|c| c.same_choice(&o.pick))
            });
        let (local, online): (Vec<&Offer>, Vec<&Offer>) = shown
            .iter()
            // Rangé d'après où partent les données (un serveur à soi peut
            // tourner sur cet ordinateur), comme sa pastille.
            .partition(|o| o.sink == Sink::Local);
        let (lit, scroll) = match &nav {
            Some(nav) => {
                let order: Vec<&Offer> = local
                    .iter()
                    .chain(&online)
                    .copied()
                    .filter(|o| selectable(&o.availability))
                    .collect();
                Self::nav_cursor(ui, id, nav, &order, current)
            }
            None => (None, false),
        };
        let enter = nav.as_ref().is_some_and(|n| n.enter);
        let shown = egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(max_height(long))
            .show(ui, |ui| {
                for (title, group) in [
                    (tr!("common.on_this_computer"), local),
                    (tr!("common.online"), online),
                ] {
                    if group.is_empty() {
                        continue;
                    }
                    kit::list_label(ui, title);
                    // L'explication commune à plusieurs lignes (vingt modèles
                    // de Google) se dit une fois, au-dessus d'elles : sous la
                    // première, elle semblerait ne valoir que pour elle.
                    let details: Vec<&str> =
                        group.iter().map(|o| detail_of(&o.pick.engine)).collect();
                    for (i, offer) in group.iter().enumerate() {
                        let detail = details[i];
                        let first = i == 0 || details[i - 1] != detail;
                        let shared =
                            first && !detail.is_empty() && details.get(i + 1) == Some(&detail);
                        if shared {
                            kit::list_note(ui, detail);
                        }
                        let lit = lit.as_ref().is_some_and(|p| p.same_choice(&offer.pick));
                        let view = RowView {
                            repeated: !first || shared,
                            opened,
                            lit,
                            scroll: lit && scroll,
                            enter: lit && enter,
                        };
                        row(self, ui, offer, view);
                    }
                }
                tail(self, ui);
            });
        Listed {
            scrolled: shown.inner_rect.height(),
            untried,
        }
    }

    /// Les choix jamais essayés, en une ligne ; leurs noms au survol.
    pub(super) fn untried_line(&self, ui: &mut Ui, untried: &[Offer]) {
        if untried.is_empty() {
            return;
        }
        let names: Vec<String> = untried.iter().map(|o| self.pick_name(&o.pick)).collect();
        let n = names.len();
        ui.add_space(6.0);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                let text = if n == 1 {
                    tr!("chain.one_other_choice_not_tried_in").to_owned()
                } else {
                    tr!("chain.other_choices_not_tried_in_this")
                };
                ui.add(
                    egui::Label::new(RichText::new(text).font(regular(12.5)).color(pal().faint))
                        .wrap()
                        .sense(Sense::hover()),
                )
                .on_hover_text(names.join("\n"));
            });
    }

    fn offer_row(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        slot: Slot,
        offer: &Offer,
        current: Option<&Pick>,
        row: RowView,
    ) {
        // Hibiki ne traduit que du français vers l'anglais : le choisir
        // règle les langues, et la ligne le dit.
        let hibiki_langs = cs.activity == Activity::MyVoice
            && offer.pick.engine == EngineId::Hibiki
            && offer.availability == Availability::Language;
        let availability = if hibiki_langs {
            &Availability::Ready
        } else {
            &offer.availability
        };
        let mut changes: Vec<String> = offer
            .changes
            .iter()
            .filter_map(|c| self.change_text(c))
            .collect();
        if hibiki_langs {
            changes.push(tr!("chain.switches_the_translation_to_french_english").to_owned());
        }
        let note = (!changes.is_empty()).then(|| changes.join(" "));
        let detail = if row.repeated {
            ""
        } else {
            engine_detail(cs.activity, &offer.pick.engine)
        };
        let taken = self.offer_choice(
            ui,
            offer,
            availability,
            current,
            &row,
            detail,
            note.as_deref(),
            slot,
            &cs.langs,
        );
        if taken {
            let mut base = self.cfg.clone();
            if hibiki_langs {
                hibiki_languages(&mut base.outgoing.flow);
            }
            let (next, changes) = catalog::choose(cs.activity, &cs.chain, slot, offer.pick.clone());
            self.apply_chain_on(base, cs.activity, &next, &changes);
            ui.close();
        }
    }

    /// Une ligne de choix jugée `availability` : où vont les données s'il
    /// peut servir, sinon ce qui manque ; `current` coché. Vrai quand on le
    /// prend (clic, ou Entrée).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn offer_choice(
        &mut self,
        ui: &mut Ui,
        offer: &Offer,
        availability: &Availability,
        current: Option<&Pick>,
        row: &RowView,
        detail: &str,
        note: Option<&str>,
        slot: Slot,
        langs: &Langs,
    ) -> bool {
        let selected = current.is_some_and(|c| c.same_choice(&offer.pick));
        let enabled = selectable(availability);
        let badge = match availability {
            Availability::Ready => Some(place_badge(&offer.sink)),
            Availability::Model(s) if !s.unavailable() => Some(place_badge(&offer.sink)),
            other => self.availability_badge(other, slot, langs),
        };
        let name = self.pick_name(&offer.pick);
        let resp = kit::choice_lit(
            ui,
            selected,
            row.lit,
            &name,
            detail,
            badge.as_ref(),
            note,
            enabled,
        );
        if (selected && row.opened) || row.scroll {
            resp.scroll_to_me(Some(egui::Align::Center));
        }
        if selected && row.enter {
            ui.close();
        }
        (resp.clicked() || (row.enter && enabled)) && !selected
    }

    /// Hibiki : la version des poids (présente, ou sa taille à télécharger).
    fn hibiki_versions(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr!("chain.version"));
        for w in HibikiWeights::ALL {
            let (name, detail) = hibiki_version(w);
            let model = LocalModel::Hibiki(w);
            let badge = if self.local_model_present(model) {
                Badge::new(icons::DESKTOP, tr!("chain.present"), pal().local)
            } else {
                let size = model.sizes().map(|(d, _)| i18n::size(d));
                Badge::new(
                    icons::DOWNLOAD_SIMPLE,
                    size.unwrap_or_else(|| tr!("chain.to_download").into()),
                    pal().warn,
                )
            };
            let selected = self.cfg.hibiki.weights == w;
            if kit::choice(ui, selected, &name, detail, Some(&badge), None, true).clicked() {
                self.cfg.hibiki.weights = w;
            }
        }
    }

    /// Voix Pocket : laquelle, celles de la langue de la traduction d'abord.
    fn pocket_voices(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr!("common.voice"));
        let language = Language::from_code(self.cfg.incoming.flow.target_lang.as_str());
        for voice in local_models::voices_for(language) {
            let selected = self.cfg.incoming.local_voice == voice;
            let label = local_models::pocket_voice_label(voice);
            if kit::choice(ui, selected, &label, "", None, None, true).clicked() {
                self.cfg.incoming.local_voice = voice.to_owned();
            }
        }
    }

    /// Ce qui manque pour démarrer, sinon ce qui part en ligne.
    pub(super) fn chain_status(&mut self, ui: &mut Ui, ctx: &egui::Context, cs: &ChainState) {
        let (issues, missing, stuck) = (&cs.issues, &cs.missing, &cs.stuck);
        let p = pal();
        for text in stuck {
            kit::callout(ui, p.warn, text);
            ui.add_space(6.0);
        }
        let errors: Vec<&Issue> = issues
            .iter()
            .filter(|i| i.severity() == Severity::Error)
            .collect();
        // « Modèle absent » : déjà dit par l'encadré des téléchargements, ou
        // conséquence d'un autre problème (une langue sans voix).
        let alone = errors.len() == 1 && missing.is_empty() && stuck.is_empty();
        let absent = |i: &Issue| {
            matches!(
                i,
                Issue::LocalMissing(_) | Issue::HibikiWeightsMissing { .. }
            )
        };
        let errors: Vec<&Issue> = errors
            .into_iter()
            .filter(|i| alone && missing.is_empty() || !absent(i))
            .collect();
        if !missing.is_empty() {
            self.download_box(ui, ctx, missing, Need::Required);
            ui.add_space(8.0);
        }
        let key_said = errors
            .iter()
            .any(|i| matches!(i, Issue::GeminiKeyMissing { .. }));
        for issue in &errors {
            kit::callout(ui, p.warn, &issue_text(issue));
            if matches!(issue, Issue::GeminiKeyMissing { .. }) {
                ui.add_space(6.0);
                self.add_key_button(ui, None);
            }
            ui.add_space(6.0);
        }
        // Sans validation de flux (conversation) : la clé que le registre
        // attend.
        if let Some((pick, None)) = &cs.key_wait
            && !key_said
        {
            let missing = self.no_key_for(pick);
            kit::callout(ui, p.warn, &tr!("chain.add_it_in_models_and_services"));
            ui.add_space(6.0);
            self.add_key_button(ui, Some(pick));
            ui.add_space(6.0);
        }
        if !cs.optional.is_empty() && !cs.frozen && errors.is_empty() && stuck.is_empty() {
            self.download_box(ui, ctx, &cs.optional, Need::Optional);
            ui.add_space(8.0);
        }
        let blocked_by_key = matches!(cs.key_wait, Some((_, None)));
        if !errors.is_empty() || !missing.is_empty() || !stuck.is_empty() || blocked_by_key {
            return;
        }
        if let Some((pick, Some(by))) = &cs.key_wait {
            let missing = self.no_key_for(pick);
            let reads = cs.activity == Activity::Reading;
            let text = if by.sink(&self.cfg.services) == Sink::Local {
                if reads {
                    tr!("chain.the_voice_on_this_computer_reads")
                } else {
                    tr!("chain.the_backup_on_this_computer_writes")
                }
            } else {
                let by = self.pick_name(by);
                if reads {
                    tr!("chain.reads_instead")
                } else {
                    tr!("chain.writes_instead")
                }
            };
            kit::callout(ui, p.sub, &text);
            ui.add_space(6.0);
            self.add_key_button(ui, Some(pick));
            ui.add_space(6.0);
        }
        // Conversation et dictée : relais et clés comptés ([`usages`]).
        let usages = match cs.activity {
            Activity::Conversation => Some(super::CONVERSATION_USAGES),
            Activity::Dictation => Some(super::DICTATION_USAGES),
            Activity::Reading => Some(&[voxbridge_core::usages::READING][..]),
            _ => None,
        };
        let (icon, color, text) = match usages {
            Some(names) => {
                let (sent, text) = self.online_text(names);
                if sent {
                    (icons::CLOUD, p.cloud, text)
                } else {
                    (icons::SHIELD_CHECK, p.local, text)
                }
            }
            None => privacy(cs.activity, &cs.steps, &self.cfg.services),
        };
        kit::status_line(ui, icon, color, &text);
    }

    /// « Pas de clé Gemini », « Pas de clé pour openrouter » : à qui manque
    /// la clé de `pick`.
    pub(super) fn no_key_for(&self, pick: &Pick) -> String {
        match self.service_of(pick) {
            Some(s) => tr!("chain.no_key_for", s.name),
            None => tr!("chain.no_gemini_key").to_owned(),
        }
    }

    /// Service déclaré qui sert `pick`.
    fn service_of(&self, pick: &Pick) -> Option<&ServiceConfig> {
        match &pick.engine {
            EngineId::Service(id) => self.cfg.services.iter().find(|s| &s.id == id),
            _ => None,
        }
    }

    /// Mène à la clé qui manque à `pick` : la fenêtre de son service, pour
    /// la coller ; sinon celle de Google Gemini (s'il n'est pas déclaré),
    /// sinon la page « Modèles et services ».
    pub(super) fn add_key_button(&mut self, ui: &mut Ui, pick: Option<&Pick>) {
        let service = pick.and_then(|p| self.service_of(p)).cloned();
        let label = match &service {
            Some(s) => tr!("chain.add_the_key", s.name),
            None if self.key.is_none() => super::options::add_gemini_label().to_owned(),
            None => tr!("chain.add_a_key").to_owned(),
        };
        let open = kit::button(ui, icons::KEY, &label, Button::Quiet, true);
        if open.clicked() {
            self.page = Page::Models;
            match &service {
                Some(s) => self.open_service_key(s),
                None if self.key.is_none() => self.open_add_gemini(),
                None => {}
            }
        }
    }

    /// Modèles à télécharger avant de démarrer : la liste, l'état de
    /// chacun, et un seul bouton pour tout.
    /// `required` faux : modèles conseillés (relais, découpage), sans
    /// lesquels on démarre quand même.
    pub(super) fn download_box(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        missing: &[LocalModel],
        need: Need,
    ) {
        let p = pal();
        let tone = if matches!(need, Need::Optional | Need::Relay | Need::VoiceRelay) {
            p.sub
        } else {
            p.warn
        };
        let states: Vec<(LocalModel, Fetch)> =
            missing.iter().map(|&m| (m, self.fetch_state(m))).collect();
        let running = states
            .iter()
            .any(|(_, f)| matches!(f, Fetch::Running { .. }));
        let startable: Vec<LocalModel> = states
            .iter()
            .filter(|(_, f)| {
                matches!(
                    f,
                    Fetch::Absent {
                        blocked: None,
                        busy: false,
                        size: Some(_),
                        ..
                    }
                )
            })
            .map(|(m, _)| *m)
            .collect();
        let total: u64 = states
            .iter()
            .filter_map(|(_, f)| match f {
                Fetch::Absent {
                    size: Some(s),
                    blocked: None,
                    ..
                } => Some(*s),
                _ => None,
            })
            .sum();
        egui::Frame::new()
            .fill(mix(p.canvas, tone, 0.07))
            .stroke(Stroke::new(1.0, mix(p.canvas, tone, 0.4)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::DOWNLOAD_SIMPLE)
                            .font(regular(17.0))
                            .color(tone),
                    );
                    ui.vertical(|ui| {
                        // La place du bouton, à droite : le texte se replie avant.
                        ui.set_max_width((ui.available_width() - 250.0).max(180.0));
                        let reasons: String;
                        let (title, sub) = if need == Need::Required {
                            (
                                if self.page == Page::Reading {
                                    tr!("chain.to_download_before_reading")
                                } else {
                                    tr!("chain.to_download_before_starting")
                                },
                                tr!("chain.only_once_then_everything_stays_on"),
                            )
                        } else if need == Need::Translation {
                            (
                                tr!("chain.to_download_to_translate"),
                                tr!("chain.without_this_download_the_text_is"),
                            )
                        } else if need == Need::Relay {
                            (
                                tr!("chain.recommended_for_the_backup"),
                                tr!("chain.without_it_nothing_is_written_when"),
                            )
                        } else if need == Need::VoiceRelay {
                            (
                                tr!("chain.recommended_for_the_backup_2"),
                                tr!("chain.without_it_reading_stops_when_the"),
                            )
                        } else if need == Need::Triage {
                            (
                                tr!("chain.to_download_for_the_triage"),
                                tr!("chain.the_chosen_triage_needs_it_only"),
                            )
                        } else {
                            reasons = optional_reasons(missing);
                            (tr!("chain.recommended_not_required"), reasons.as_str())
                        };
                        ui.label(RichText::new(title).font(semibold(14.5)).color(p.text));
                        ui.add(
                            egui::Label::new(RichText::new(sub).font(regular(12.8)).color(p.sub))
                                .wrap(),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if running {
                            let cancel =
                                kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true);
                            if cancel.clicked() {
                                for (m, f) in &states {
                                    if matches!(f, Fetch::Running { .. }) {
                                        self.cancel_local_download(*m);
                                    }
                                }
                            }
                        } else {
                            let label = if total > 0 {
                                format!("{} · {}", tr!("common.download_all"), i18n::size(total))
                            } else {
                                tr!("common.download_all").to_owned()
                            };
                            let go = kit::button(
                                ui,
                                icons::DOWNLOAD_SIMPLE,
                                &label,
                                Button::Primary,
                                !startable.is_empty(),
                            );
                            if go.clicked() {
                                for &m in &startable {
                                    // Deux voix d'une même langue Pocket : une à la fois.
                                    if !matches!(
                                        self.fetch_state(m),
                                        Fetch::Absent { busy: true, .. }
                                    ) {
                                        self.start_local_download(m, ctx);
                                    }
                                }
                            }
                        }
                    });
                });
                ui.add_space(10.0);
                for (i, (model, fetch)) in states.iter().enumerate() {
                    if i > 0 {
                        kit::divider(ui);
                    }
                    ui.add_space(6.0);
                    fetch_row(ui, *model, fetch, 29.0);
                    ui.add_space(6.0);
                }
            });
    }

    /// « Sous-titres à l'écran » d'un sens, réglable en marche ; éteint
    /// quand son moteur ne donne pas de texte.
    pub(super) fn screen_row(&mut self, ui: &mut Ui, side: Side) {
        let labels = [
            (OnScreen::Off, tr!("chain.off")),
            (OnScreen::Translation, tr!("chain.translation")),
            (OnScreen::WithOriginal, tr!("chain.with_original")),
        ];
        let text = self.cfg.flow(side).engine.caps().text;
        let sub = match (text, self.cfg.on_screen(side), side) {
            (false, ..) => tr!("chain.hibiki_translates_speech_without_going_through"),
            (true, OnScreen::Off, _) => tr!("chain.at_the_bottom_of_the_screen"),
            (true, OnScreen::Translation, _) => tr!("chain.the_translation_at_the_bottom_of"),
            (true, OnScreen::WithOriginal, Side::Incoming) => {
                tr!("chain.the_text_heard_small_above_its")
            }
            (true, OnScreen::WithOriginal, Side::Outgoing) => {
                tr!("chain.what_you_say_small_above_its")
            }
        };
        let width = kit::segmented_width(ui, &labels.map(|(_, l)| l));
        // Sans texte, rien ne s'affiche : « Non », le choix gardé pour un
        // autre moteur.
        let kept = self.cfg.on_screen(side);
        let mut chosen = if text { kept } else { OnScreen::Off };
        kit::row(
            ui,
            icons::SUBTITLES,
            tr!("chain.on_screen_subtitles"),
            sub,
            width,
            |ui| {
                ui.add_enabled_ui(text, |ui| kit::segmented(ui, &mut chosen, &labels));
            },
        );
        if text && chosen != kept {
            *self.cfg.on_screen_mut(side) = chosen;
            self.flow_mut(side).screen_error = None;
        }
    }

    /// Les sous-titres d'un sens ne peuvent pas s'afficher : pourquoi.
    pub(super) fn screen_failure(&self, ui: &mut Ui, side: Side) {
        if let Some(e) = &self.flow_ui(side).screen_error {
            ui.add_space(8.0);
            kit::callout(ui, pal().warn, &tr!("chain.subtitles_cant_be_shown"));
        }
    }

    /// Phrases entendues et traduites, avec l'heure ; `empty` : ce que dit
    /// la liste vide. Sans `empty` (un moteur qui ne donne pas de texte),
    /// seulement l'état en marche et les erreurs.
    pub(super) fn live_section(&mut self, ui: &mut Ui, side: Side, empty: Option<&str>) {
        let p = pal();
        let flow = self.flow_ui(side);
        let running = flow.running();
        if empty.is_none() && !running && flow.error.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            if running {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, p.live);
            }
            let title = if empty.is_some() {
                tr!("common.translated_sentences")
            } else {
                tr!("common.live")
            };
            ui.label(RichText::new(title).font(semibold(16.0)).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if empty.is_some() {
                    self.seance_button(ui);
                }
                let cost = self.gemini_cost(side);
                let state = self.live_state(side);
                if let Some(cost) = &cost {
                    ui.label(RichText::new(cost).font(regular(12.8)).color(p.faint))
                        .on_hover_text(tr!("chain.estimate_from_what_google_counted_since"));
                }
                if let Some(text) = state {
                    if cost.is_some() {
                        ui.label(RichText::new("·").font(regular(12.8)).color(p.faint));
                    }
                    ui.label(RichText::new(text).font(regular(12.8)).color(p.faint));
                }
            });
        });
        ui.add_space(8.0);
        // Ce que le moteur signale en marche (phrase sautée, reconnexion…).
        let flow = self.flow_ui(side);
        if let Some(notice) = flow.notice.as_ref().filter(|_| running) {
            kit::hint(ui, notice);
            ui.add_space(6.0);
        }
        // Une voix, un texte : la Conversation écrit ce qu'elle entend aussi.
        if running && flow.covered.get() {
            kit::hint(ui, tr!("chain.the_conversation_is_listening_to_this"));
            ui.add_space(6.0);
        }
        if let Some(e) = &flow.error {
            kit::callout(ui, p.live, e);
            ui.add_space(8.0);
        }
        let Some(empty) = empty else {
            // Sans texte : de quoi voir qu'il entend et qu'il parle.
            if running {
                level_meters(ui, flow.levels);
            }
            return;
        };
        // La piste du flux dans la séance : l'entendu, puis sa traduction.
        let h = {
            let t = self.seance.transcript();
            let t = lock_transcript(&t);
            history_of(&t, &[flow_text::track(side)], None, TranslatedView::Both, p)
        };
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if h.lines.is_empty() && h.partials.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(empty).font(regular(13.5)).color(p.faint))
                            .wrap(),
                    );
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("appli_en_direct")
                    .max_height(320.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        history_lines(ui, &h, TranslatedView::Both, false);
                    });
            });
    }

    /// Coût estimé de la séance avec l'interprète en ligne.
    fn gemini_cost(&self, side: Side) -> Option<String> {
        let flow = self.flow_ui(side);
        let gemini = self.cfg.flow(side).engine == EngineKind::Gemini;
        (gemini && flow.tokens.0 > 0).then(|| {
            let cost = flow.tokens.0 as f64 * super::PRICE_INPUT / 1e6
                + flow.tokens.1 as f64 * super::PRICE_OUTPUT / 1e6;
            tr!("chain.about", number(cost, 3))
        })
    }

    /// Où en est la traduction, en une ligne (à droite de « En direct »).
    fn live_state(&self, side: Side) -> Option<String> {
        let flow = self.flow_ui(side);
        if flow.restart_pending || flow.changed_since.is_some() {
            return Some(tr!("chain.restarting_with_the_change").into());
        }
        if !flow.running() {
            return None;
        }
        if matches!(flow.status, Some(EngineStatus::Connecting) | None) {
            let local = self.cfg.flow(side).engine != EngineKind::Gemini;
            return Some(if local {
                tr!("chain.loading_the_models").into()
            } else {
                tr!("common.connecting").into()
            });
        }
        if let Some(FlowStats::Incoming(stats)) = &flow.stats
            && stats.app_streams.load(std::sync::atomic::Ordering::Relaxed) == 0
        {
            let app = self
                .cfg
                .incoming
                .app
                .as_ref()
                .map(|voxbridge_core::config::AppSelector::Name(n)| n.clone())
                .unwrap_or_default();
            return Some(tr!("chain.waiting_for_sound_from"));
        }
        let delay = flow.offsets.as_ref().and_then(|o| o.percentile(0.5))?;
        let secs = number(delay.as_secs_f64(), 1);
        Some(tr!("chain.translation_about_s_after_speech"))
    }
}

/// Ce qui part en ligne, d'après les étapes qui servent.
fn privacy(
    activity: Activity,
    steps: &[catalog::Step],
    services: &[voxbridge_core::config::ServiceConfig],
) -> (&'static str, Color32, String) {
    let p = pal();
    let online = |slots: &[Slot]| -> Option<String> {
        steps
            .iter()
            .filter(|s| slots.contains(&s.slot))
            .find_map(|s| match s.pick.sink(services) {
                Sink::Local | Sink::Nowhere => None,
                Sink::Google => Some("Google".to_owned()),
                Sink::Remote(host) => Some(host),
            })
    };
    if let Some(to) = online(&[Slot::Interpret, Slot::Listen]) {
        let text = if activity == Activity::MyVoice {
            tr!("chain.your_voice_is_sent_to_while")
        } else {
            tr!("chain.the_apps_sound_is_sent_to")
        };
        return (icons::CLOUD, p.cloud, text);
    }
    if let Some(to) = online(&[Slot::Translate, Slot::Voice]) {
        return (
            icons::CLOUD,
            p.cloud,
            tr!("chain.the_text_heard_is_sent_to"),
        );
    }
    (
        icons::SHIELD_CHECK,
        p.local,
        tr!("chain.everything_runs_on_this_computer_nothing").to_owned(),
    )
}

/// Ce qui empêche de démarrer, dit à l'utilisateur.
fn issue_text(issue: &Issue) -> String {
    match issue {
        Issue::NoAppSelected => tr!("chain.pick_the_app_to_translate_click").into(),
        Issue::CapturingOwnProcess => tr!("chain.voxbridge_cant_translate_its_own_sound").into(),
        Issue::GeminiKeyMissing { .. } => tr!("chain.the_online_interpreter_needs_a_gemini").into(),
        Issue::LocalTargetUnsupported(lang) => {
            let name = languages::lang_name(lang);
            tr!("chain.the_local_voice_doesnt_speak_pick")
        }
        Issue::LocalVoiceFrenchOnly(lang) => {
            let name = languages::lang_name(lang);
            tr!("chain.the_siwis_voice_only_reads_french")
        }
        Issue::LocalListenNeedsLanguage(engine) => {
            tr!("chain.doesnt_recognise_the_language_by_itself")
        }
        Issue::LocalListenLanguage(engine, lang) => {
            let name = languages::lang_name(lang);
            tr!("chain.doesnt_recognise")
        }
        Issue::UnsupportedPair { from, target, .. } => {
            let target = languages::lang_name(target);
            tr!("chain.translation_from_into_isnt_supported")
        }
        Issue::InvalidLang { code, .. } => tr!("chain.unknown_language"),
        Issue::DuckingLevelOutOfRange(_) => tr!("chain.original_level_out_of_range").into(),
        Issue::LocalMissing(what) => what.clone(),
        Issue::HibikiWeightsMissing { .. } => tr!("chain.hibikis_weights_need_downloading").into(),
        Issue::HibikiCfgOutOfRange(_) => tr!("chain.voice_likeness_out_of_range_1").into(),
        Issue::OutgoingMicIsVirtual => {
            let mic = virtual_mic_description();
            tr!("chain.the_chosen_microphone_is_itself_pick")
        }
        Issue::LocalOnOutgoing => tr!("chain.step_by_step_translation_isnt_available").into(),
        Issue::HibikiOnIncoming => tr!("chain.hibiki_only_translates_your_voice").into(),
        // Écartés avant d'arriver ici ([`VoxApp::issues`]).
        Issue::NoFlowEnabled | Issue::BothFlowsOnGemini => issue.to_string(),
    }
}

/// Hauteur d'une étape en ligne : celle de son nom replié et de son détail.
fn tile_height(ui: &Ui, tile: &Tile, width: f32) -> f32 {
    let p = pal();
    let inner = width - 28.0;
    let painter = ui.painter();
    let name = painter
        .layout(tile.name.clone(), semibold(15.5), p.text, inner)
        .size()
        .y;
    let detail = painter
        .layout(tile.detail.clone(), regular(13.0), p.sub, inner)
        .size()
        .y;
    let badge = if tile.badge.is_some() { 32.0 } else { 0.0 };
    13.0 + 24.0 + name + 2.0 + detail + badge + 13.0
}

fn tile_style(tile: &Tile, hovered: bool, open: bool) -> (Color32, Stroke) {
    let p = pal();
    let fill = match tile.kind {
        TileKind::Engine(_) => p.surface,
        _ => mix(p.canvas, p.surface, 0.5),
    };
    let stroke = if open {
        Stroke::new(1.5, mix(p.canvas, p.text, 0.7))
    } else if tile.wanting {
        Stroke::new(1.5, mix(p.canvas, p.warn, 0.8))
    } else if hovered {
        Stroke::new(1.0, p.border_strong)
    } else {
        Stroke::new(1.0, p.border)
    };
    (fill, stroke)
}

fn paint_tile(ui: &Ui, rect: Rect, tile: &Tile, hovered: bool, open: bool) {
    let p = pal();
    let painter = ui.painter();
    let (fill, stroke) = tile_style(tile, hovered, open);
    painter.rect(
        rect,
        CornerRadius::same(12),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(14.0, 13.0));
    let head = painter.layout_no_wrap(
        format!("{}  {}", tile.icon, tile.stage),
        semibold(12.5),
        p.sub,
    );
    painter.galley(inner.left_top(), head, p.sub);
    painter.text(
        inner.right_top() + vec2(0.0, 1.0),
        Align2::RIGHT_TOP,
        icons::CARET_DOWN,
        regular(13.0),
        if hovered || open { p.text } else { p.faint },
    );
    let name = painter.layout(tile.name.clone(), semibold(15.5), p.text, inner.width());
    let name_h = name.size().y;
    painter.galley(inner.left_top() + vec2(0.0, 24.0), name, p.text);
    let detail = painter.layout(tile.detail.clone(), regular(13.0), p.sub, inner.width());
    painter.galley(inner.left_top() + vec2(0.0, 26.0 + name_h), detail, p.sub);
    if let Some(badge) = &tile.badge {
        badge.paint_within(ui, inner.left_bottom() - vec2(0.0, 22.0), inner.width());
    }
}

/// Largeur sous laquelle une case couperait un mot de son nom, ou écrirait
/// son étape sur la flèche.
fn tile_min_width(ui: &Ui, tile: &Tile) -> f32 {
    let width = |text: String, size| {
        let galley = ui.painter().layout_no_wrap(text, semibold(size), pal().sub);
        galley.size().x
    };
    let head = width(format!("{}  {}", tile.icon, tile.stage), 12.5) + 20.0;
    tile.name
        .split_whitespace()
        .map(|word| width(word.to_owned(), 15.5))
        .fold(head, f32::max)
        .ceil()
        + 28.0
}

/// `total` partagé au prorata de `weights`, aucune part sous son minimum
/// (`mins`) : ce qu'une case prend en plus, les autres le cèdent.
fn shares(total: f32, weights: &[f32], mins: &[f32]) -> Vec<f32> {
    let mut at_min = vec![false; weights.len()];
    loop {
        let (mut free, mut weight) = (total, 0.0);
        for (i, &fixed) in at_min.iter().enumerate() {
            if fixed {
                free -= mins[i];
            } else {
                weight += weights[i];
            }
        }
        let share = |i: usize| free * weights[i] / weight;
        let short: Vec<usize> = (0..weights.len())
            .filter(|&i| !at_min[i] && share(i) < mins[i])
            .collect();
        if short.is_empty() {
            return (0..weights.len())
                .map(|i| if at_min[i] { mins[i] } else { share(i) })
                .collect();
        }
        for i in short {
            at_min[i] = true;
        }
    }
}

/// Début du texte d'une rangée : après le plus long nom d'étape, pour que
/// les chaînes d'une page restent alignées. Sa longueur dépend de la langue.
fn row_text_x(ui: &Ui, tiles: &[Tile]) -> f32 {
    let width = |head: String| {
        let galley = ui.painter().layout_no_wrap(head, semibold(12.5), pal().sub);
        galley.size().x
    };
    let stages = Slot::ALL.map(|s| (stage_icon(s), stage_name(s)));
    let own = tiles.iter().map(|t| (t.icon, t.stage.clone()));
    stages
        .into_iter()
        .chain(own)
        .map(|(icon, stage)| width(format!("{icon}  {stage}")))
        .fold(ROW_TEXT_X, |x, head| x.max(ROW_PAD + head + 12.0))
}

/// Fenêtre étroite : une étape par rangée.
fn paint_row(ui: &Ui, rect: Rect, tile: &Tile, text_x: f32, hovered: bool, open: bool) {
    let p = pal();
    let (fill, stroke) = tile_style(tile, hovered, open);
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(10),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    painter.text(
        rect.left_center() + vec2(ROW_PAD, 0.0),
        Align2::LEFT_CENTER,
        format!("{}  {}", tile.icon, tile.stage),
        semibold(12.5),
        p.sub,
    );
    let text_x = rect.left() + text_x;
    let badge_w = tile.badge.as_ref().map_or(0.0, |b| b.width(ui) + 12.0);
    let text_w = (rect.right() - 36.0 - badge_w - text_x).max(60.0);
    let name = painter.layout(tile.name.clone(), semibold(14.5), p.text, text_w);
    let detail = painter.layout(tile.detail.clone(), regular(12.5), p.sub, text_w);
    let top = rect.center().y - (name.size().y + detail.size().y) / 2.0;
    let name_h = name.size().y;
    painter.galley(pos2(text_x, top), name, p.text);
    painter.galley(pos2(text_x, top + name_h), detail, p.sub);
    painter.text(
        rect.right_center() - vec2(14.0, 0.0),
        Align2::RIGHT_CENTER,
        icons::CARET_DOWN,
        regular(13.0),
        if hovered || open { p.text } else { p.faint },
    );
    if let Some(badge) = &tile.badge {
        badge.paint(
            ui,
            pos2(
                rect.right() - 36.0 - badge.width(ui),
                rect.center().y - 11.0,
            ),
        );
    }
}

/// Liaison entre deux étapes : un fil et un point ; couleur « en cours »
/// quand la traduction tourne.
fn wire(ui: &Ui, a: egui::Pos2, b: egui::Pos2, running: bool) {
    let p = pal();
    let color = if running {
        mix(p.canvas, p.live, 0.6)
    } else {
        p.border_strong
    };
    ui.painter().line_segment([a, b], Stroke::new(1.5, color));
    ui.painter().circle_filled(a.lerp(b, 0.5), 3.0, color);
}

/// Deux jauges : ce que le micro entend, ce que le moteur dit.
fn level_meters(ui: &mut Ui, levels: Option<(f32, f32)>) {
    let p = pal();
    let (input, output) = levels.unwrap_or((f32::NEG_INFINITY, f32::NEG_INFINITY));
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            for (label, db, color) in [
                (tr!("chain.your_voice"), input, p.sub),
                (tr!("chain.translated_voice"), output, p.primary),
            ] {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        vec2(130.0, 18.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(130.0);
                            ui.label(RichText::new(label).font(regular(13.5)).color(p.sub));
                        },
                    );
                    let width = ui.available_width().min(360.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(rect, CornerRadius::same(3), p.well);
                    // De −60 dBFS (rien) à 0 dBFS (plein).
                    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
                    if fraction > 0.0 {
                        let mut fill = rect;
                        fill.set_width(rect.width() * fraction);
                        painter.rect_filled(fill, CornerRadius::same(3), color);
                    }
                });
            }
        });
}

/// Les seules langues d'Hibiki : du français vers l'anglais. Vrai si
/// quelque chose a changé.
pub(super) fn hibiki_languages(flow: &mut voxbridge_core::config::FlowConfig) -> bool {
    let (fr, en) = (Lang::new("fr"), Lang::new("en"));
    let changed = flow.source_lang.as_ref() != Some(&fr) || flow.target_lang != en;
    flow.source_lang = Some(fr);
    flow.target_lang = en;
    changed
}

/// Nom court et détail d'une version des poids d'Hibiki.
fn hibiki_version(w: HibikiWeights) -> (String, &'static str) {
    match w {
        HibikiWeights::Q8 => ("q8".into(), tr!("chain.the_default_version")),
        HibikiWeights::Q6k => ("q6k".into(), tr!("chain.lighter")),
    }
}

/// Un modèle à télécharger : son nom (décalé de `indent`), puis sa taille,
/// sa progression ou une coche ; l'erreur du dernier essai dessous.
pub(super) fn fetch_row(ui: &mut Ui, model: LocalModel, fetch: &Fetch, indent: f32) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.add_space(indent);
        ui.label(
            RichText::new(model.title())
                .font(regular(13.5))
                .color(p.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match fetch {
            Fetch::Present => {
                ui.label(RichText::new(icons::CHECK).color(p.local));
            }
            Fetch::Running { fraction, done } => {
                let text = match done {
                    Some((d, t)) if *t > 0 => {
                        format!("{} / {}", i18n::size(*d), i18n::size(*t))
                    }
                    Some(_) => tr!("chain.connecting").into(),
                    None => tr!("chain.extracting").into(),
                };
                // Le texte à droite, la barre dans la place qui reste (une
                // carte étroite de l'accueil).
                ui.label(RichText::new(text).font(regular(12.5)).color(p.sub));
                let width = (ui.available_width() - 12.0).clamp(40.0, 160.0);
                kit::progress_bar(ui, *fraction, width);
            }
            Fetch::Absent { size, blocked, .. } => {
                let (text, color) = match (blocked, size) {
                    (Some(why), _) => (why.clone(), p.warn),
                    (None, Some(s)) => (i18n::size(*s), p.sub),
                    (None, None) => (String::new(), p.sub),
                };
                ui.label(RichText::new(text).font(regular(12.8)).color(color));
            }
        });
    });
    if let Fetch::Absent { error: Some(e), .. } = fetch {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.add(egui::Label::new(RichText::new(e).font(regular(12.5)).color(p.live)).wrap());
        });
    }
}

/// Ce qui se sert des modèles conseillés de la Conversation.
fn optional_reasons(models: &[LocalModel]) -> String {
    let prints = LocalModel::of_part(LocalPart::Speakers);
    let mut why: Vec<&str> = Vec::new();
    if models.iter().any(|m| !prints.contains(m)) {
        why.push(tr!("chain.used_by_the_backup_on_this"));
    }
    if models.iter().any(|m| prints.contains(m)) {
        why.push(tr!("chain.precise_speaker_tracking_uses_it_to"));
    }
    why.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_gets_its_minimum_at_the_expense_of_the_others() {
        let widths = |mins: &[f32]| shares(400.0, &[1.0, 2.0, 1.0], mins);
        assert_eq!(widths(&[10.0, 10.0, 10.0]), [100.0, 200.0, 100.0]);
        assert_eq!(widths(&[130.0, 10.0, 10.0]), [130.0, 180.0, 90.0]);
        // Une case rabotée passe à son tour à son minimum.
        assert_eq!(widths(&[130.0, 10.0, 95.0]), [130.0, 175.0, 95.0]);
        // Plus de minimums que de place : chacun garde le sien.
        assert_eq!(widths(&[200.0, 200.0, 200.0]), [200.0, 200.0, 200.0]);
    }

    /// Flèches d'une longue liste : à l'ouverture, la surbrillance part du
    /// choix actuel ; une recherche la ramène en tête ; elle s'arrête aux
    /// deux bouts ; sans rien d'allumé, ↓ allume la première ligne.

    #[test]
    fn each_recommended_model_says_what_uses_it() {
        let silero = LocalModel::of_part(LocalPart::Silero);
        let prints = LocalModel::of_part(LocalPart::Speakers);
        let (cut, voices) = (optional_reasons(&silero), optional_reasons(&prints));
        assert!(!cut.is_empty() && !voices.is_empty() && cut != voices);
        let both = [silero, prints].concat();
        assert_eq!(optional_reasons(&both), format!("{cut} {voices}"));
    }
    #[test]
    fn a_search_wants_every_word_in_any_order_without_accents() {
        let words = search_words("  Fran ESTEL ");
        assert_eq!(words, ["fran", "estel"]);
        assert!(found(&words, "Estelle · français"));
        assert!(!found(&words, "Estelle · anglais"));
        assert!(found(&search_words("é"), "voix grave, éteinte"));
        assert!(found(
            &search_words("kokoro openrouter"),
            "hexgrad/kokoro-82m · openrouter openrouter.ai"
        ));
        assert!(!found(
            &search_words("kokoro google"),
            "hexgrad/kokoro-82m · openrouter"
        ));
        // Rien de cherché : tout reste.
        assert!(found(&search_words(" "), "n'importe quoi"));
    }

    #[test]
    fn the_lit_row_follows_the_keys() {
        let nav = |fresh, changed, down, up| Nav {
            fresh,
            changed,
            down,
            up,
            enter: false,
        };
        // Ouverture sur le 3e choix, rien d'appuyé : il est allumé, sans défiler.
        assert_eq!(
            cursor_after(Some(7), Some(2), &nav(true, false, 0, 0), 10),
            (Some(2), false)
        );
        // Ensuite la ligne gardée compte, plus le choix actuel.
        assert_eq!(
            cursor_after(Some(5), Some(2), &nav(false, false, 1, 0), 10),
            (Some(6), true)
        );
        assert_eq!(
            cursor_after(Some(9), None, &nav(false, false, 3, 0), 10),
            (Some(9), true)
        );
        assert_eq!(
            cursor_after(Some(1), None, &nav(false, false, 0, 4), 10),
            (Some(0), true)
        );
        // Recherche tapée : en tête ; liste vide : rien.
        assert_eq!(
            cursor_after(Some(5), None, &nav(false, true, 0, 0), 4),
            (Some(0), false)
        );
        assert_eq!(
            cursor_after(Some(5), None, &nav(false, true, 1, 0), 0),
            (None, false)
        );
        // Aucun choix actuel dans la liste : ↓ allume la première, ↓↓ la deuxième.
        assert_eq!(
            cursor_after(None, None, &nav(true, false, 1, 0), 10),
            (Some(0), true)
        );
        assert_eq!(
            cursor_after(None, None, &nav(false, false, 2, 0), 10),
            (Some(1), true)
        );
        // Liste réduite sous la ligne gardée : plus rien d'allumé.
        assert_eq!(
            cursor_after(Some(8), None, &nav(false, false, 0, 0), 3),
            (None, false)
        );
    }

    /// Chaque problème a un texte dans les trois langues, sans le préfixe
    /// technique de l'ancien message (« flux entrant : »).
    #[test]
    fn every_issue_reads_without_the_old_prefix() {
        let lang = Lang::new("ja");
        let issues = [
            Issue::NoAppSelected,
            Issue::CapturingOwnProcess,
            Issue::GeminiKeyMissing {
                side: Side::Incoming,
            },
            Issue::LocalTargetUnsupported(lang.clone()),
            Issue::LocalVoiceFrenchOnly(lang.clone()),
            Issue::LocalListenNeedsLanguage("Cohere"),
            Issue::LocalListenLanguage("Cohere", lang.clone()),
            Issue::InvalidLang {
                side: Side::Incoming,
                code: "xx".into(),
            },
            Issue::HibikiWeightsMissing {
                side: Side::Outgoing,
            },
            Issue::HibikiCfgOutOfRange(12.0),
            Issue::OutgoingMicIsVirtual,
            Issue::LocalOnOutgoing,
            Issue::HibikiOnIncoming,
        ];
        for issue in issues {
            let text = issue_text(&issue);
            assert!(!text.contains("flux "), "{text}");
            assert!(!text.is_empty());
        }
    }

    #[test]
    fn only_choices_that_can_run_are_selectable() {
        assert!(selectable(&Availability::Ready));
        assert!(selectable(&Availability::Download(vec![LocalPart::HyMt3])));
        assert!(selectable(&Availability::Model(State::NoKey)));
        assert!(!selectable(&Availability::Untried));
        assert!(!selectable(&Availability::Language));
        assert!(!selectable(&Availability::Model(State::ServiceGone)));
    }
}
