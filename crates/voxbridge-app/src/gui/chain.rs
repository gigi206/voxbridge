//! Ce que partagent les pages à chaîne de moteurs (les deux traductions, la
//! Conversation et son assistant, la Dictée, la Lecture) : en-tête, étapes
//! dessinées et leur liste de choix, ce qui manque, ce qui part en ligne ;
//! pour les traductions, le bouton Démarrer et les phrases en direct.
//!
//! Tout part de la chaîne du registre ([`catalog::chain_of`]) : un choix
//! passe par [`catalog::choose`] ou [`catalog::switch`], puis
//! [`catalog::set_chain`] la garde (dictée, lecture) ou l'écrit dans la
//! configuration (les autres activités). Ce que la configuration ne sait pas
//! dire n'est pas écrit : la page le dit.

mod live;
mod paint;
mod picker;
mod state;
mod status;

pub(super) use picker::{SearchedList, hibiki_languages, relay_choices, relay_search_hint};
pub(super) use status::{fetch_row, key_missing_badge};

use std::collections::HashMap;

use eframe::egui::{self, Align, Layout, RichText, Ui};
use voxbridge_core::catalog::{
    self, Activity, Availability, CardNeed, Chain, EngineId, GeminiFamily, Langs, Offer, Pick, Slot,
};
use voxbridge_core::config::{HibikiWeights, Side};
use voxbridge_core::offers::State;
use voxbridge_core::usages::LocalPart;
use voxbridge_core::validate::Issue;

use super::VoxApp;
use super::local_models::LocalModel;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::nvidia::{self, Libraries};
use crate::theme::{pal, regular, semibold};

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
    pub(super) chain: Chain,
    pub(super) langs: Langs,
    world: World,
    pub(super) steps: Vec<catalog::Step>,
    pub(super) states: Vec<Availability>,
    issues: Vec<Issue>,
    missing: Vec<LocalModel>,
    stuck: Vec<String>,
    /// Une étape attend sa clé (Gemini ou un service), ou son service est
    /// retiré : son choix, et le relais prêt qui prend sa place (aucun : elle
    /// bloque, et c'est elle qui est dite).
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
        self.availability(slot, pick).usable()
    }

    /// Ce que vaut `pick` à la place de `slot`, ici et maintenant.
    pub(super) fn availability(&self, slot: Slot, pick: &Pick) -> Availability {
        self.availability_in(slot, pick, &self.langs)
    }

    /// Ce que vaudrait `pick` à la place de `slot`, dans ces langues.
    fn availability_in(&self, slot: Slot, pick: &Pick, langs: &Langs) -> Availability {
        let step = catalog::Step::new(slot, pick.clone());
        self.world
            .with(|cx| catalog::check_chain(self.activity, &[step], langs, cx))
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
        let gpu_fits = |e: &EngineId| card_trouble(e, self.hibiki).is_none();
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

/// Pourquoi ce moteur ne peut pas tourner sur cette machine, faute de la
/// carte graphique (ou de la version) qu'il lui faut.
pub(super) fn card_trouble(engine: &EngineId, hibiki: HibikiWeights) -> Option<String> {
    match engine.card_need()? {
        CardNeed::Hibiki => crate::flows::hibiki_fits(hibiki).err(),
        CardNeed::Llama(mib) => crate::gpu::card_fits_for(mib).err(),
    }
}

/// Ce moteur n'attend plus que le prochain lancement, qui aura les
/// bibliothèques de NVIDIA.
fn next_launch(engine: &EngineId, hibiki: HibikiWeights) -> bool {
    nvidia::libraries() == Libraries::NextLaunch
        && card_trouble(engine, hibiki).as_deref() == nvidia::trouble()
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
        State::Incomplete => tr!("chain.incomplete").into(),
        State::ServiceGone => tr!("common.service_removed").into(),
        State::WrongKind => tr!("chain.not_made_for_this").into(),
        // Rien qui empêche de s'en servir.
        State::Ready | State::ListUnknown | State::Unchecked => String::new(),
    }
}

impl VoxApp {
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
        if flow.stopping() {
            kit::button(ui, icons::STOP, tr!("common.stopping"), Button::Stop, false);
        } else if flow.running() {
            let stop = kit::button(ui, icons::STOP, tr!("common.stop"), Button::Stop, true);
            if stop.clicked() {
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
}

/// Nom court et détail d'une version des poids d'Hibiki.
fn hibiki_version(w: HibikiWeights) -> (String, &'static str) {
    match w {
        HibikiWeights::Q8 => ("q8".into(), tr!("chain.the_default_version")),
        HibikiWeights::Q6k => ("q6k".into(), tr!("chain.lighter")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_choices_that_can_run_are_selectable() {
        assert!(selectable(&Availability::Ready));
        assert!(selectable(&Availability::Download(vec![LocalPart::HyMt3])));
        assert!(selectable(&Availability::Model(State::NoKey)));
        assert!(!selectable(&Availability::Untried));
        assert!(!selectable(&Availability::Language));
        assert!(!selectable(&Availability::Model(State::ServiceGone)));
    }

    /// Un service retiré dont le relais est prêt : « Activer » et « Lire »
    /// restent offerts, comme sans clé. Sans relais, ou avec Gemini seul en
    /// relais de la dictée (il n'écoute qu'en direct), il faut choisir.
    #[test]
    #[ignore = "réglages vides, hors de la session"]
    fn a_removed_service_does_not_block_a_ready_relay() {
        use voxbridge_core::catalog::GeminiFamily;
        use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};
        let ctx = egui::Context::default();
        let mut app = crate::gui::drawing::isolated_app(&ctx);
        // Avec sa clé, Gemini pourrait servir ailleurs.
        app.keys = crate::gui::keys::KeyStore::new(
            |_, _| Ok(Some(("k".into(), crate::secrets::KeySource::Keyring))),
            || {},
        );
        assert!(app.keys.get(&crate::secrets::KeyId::Gemini).is_some());
        let model = |id: &str, capability| ServiceModel {
            id: id.into(),
            capability,
            voices: vec!["alloy".into()],
            ..ServiceModel::default()
        };
        app.cfg.services = vec![ServiceConfig {
            id: "resté".into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:9/v1".into(),
            models: vec![
                model("écoute", Capability::Transcription),
                model("voix", Capability::Speech),
            ],
            keyless: true,
        }];
        let of = |service: &str, model: &str| {
            Pick::new(EngineId::Service(service.into()), Some(model.into()))
        };
        let gemini = Pick::gemini(GeminiFamily::Transcribe, "gemini-9-flash");
        for (activity, slot, model, relay, blocked) in [
            (
                Activity::Dictation,
                Slot::Listen,
                "écoute",
                Some(of("resté", "écoute")),
                false,
            ),
            (
                Activity::Dictation,
                Slot::Listen,
                "écoute",
                Some(gemini),
                true,
            ),
            (Activity::Dictation, Slot::Listen, "écoute", None, true),
            (
                Activity::Reading,
                Slot::Voice,
                "voix",
                Some(of("resté", "voix")),
                false,
            ),
            (Activity::Reading, Slot::Voice, "voix", None, true),
        ] {
            let mut chain = app.chain(activity);
            let step = chain.steps.iter_mut().find(|s| s.slot == slot).unwrap();
            step.pick = of("retiré", model);
            step.backups = relay.clone().into_iter().collect();
            app.set_chain(activity, chain).unwrap();
            let cs = app.registry_state(activity, false, false);
            assert_eq!(cs.blocked, blocked, "{activity:?}, relais {relay:?}");
            assert_eq!(
                cs.stuck.is_empty(),
                !blocked,
                "{activity:?}, relais {relay:?}"
            );
        }
    }

    /// Déjà dans la langue demandée : le traducteur, absent d'ici, n'est ni
    /// réclamé ni montré comme manquant. Avec Gemini sans clé, « Démarrer »
    /// reste offert, et la liste de ce qui part en ligne n'en dit rien.
    #[test]
    #[ignore = "réglages vides, hors de la session, modèles Nemotron et Silero"]
    fn a_translator_with_nothing_to_do_is_not_asked_for() {
        use voxbridge_core::catalog::Availability;
        use voxbridge_core::config::{Lang, SubtitleEngine};
        use voxbridge_core::usages::{self, Usage};
        use voxbridge_sherpa::asr::AsrModel;
        let mut app = crate::gui::drawing::isolated_app(&egui::Context::default());
        app.keys = crate::gui::keys::KeyStore::new(|_, _| Ok(None), || {});
        app.keys.ensure(&[crate::secrets::KeyId::Gemini]);
        // Le relais de Gemini.
        for model in [AsrModel::Silero, AsrModel::Nemotron] {
            model.local_dir().expect("modèle absent");
        }
        let s = &mut app.cfg.subtitles;
        s.engine = SubtitleEngine::Nemotron;
        s.fallback = true;
        s.app = Some("Firefox".into());
        s.translate = true;
        s.translate_language = Lang::new("fr");
        for (heard, asked) in [("fr-FR", false), ("en-US", true)] {
            app.cfg.subtitles.app_language = Lang::new(heard);
            let cs = app.registry_state(Activity::Conversation, true, false);
            let at = cs.steps.iter().position(|s| s.slot == Slot::Translate);
            assert_eq!(cs.states[at.unwrap()] != Availability::Ready, asked);
            let tiles = app.engine_tiles(&cs);
            let translation = TileKind::Engine(Slot::Translate);
            let tile = tiles.iter().find(|t| t.kind == translation).unwrap();
            assert_eq!(tile.wanting, asked, "{heard}");

            app.cfg.subtitles.engine = SubtitleEngine::Gemini;
            let listed = app.active_usages();
            let translated = |(_, u): &(_, Usage)| u.name == usages::SUBTITLES_TRANSLATED;
            assert_eq!(listed.iter().any(translated), asked, "{heard}");
            let cs = app.registry_state(Activity::Conversation, true, false);
            assert_eq!(cs.blocked, asked, "{heard}");
            app.cfg.subtitles.engine = SubtitleEngine::Nemotron;
        }
        // Avec sa clé, Gemini reçoit le son, même sans rien à traduire.
        app.cfg.subtitles.engine = SubtitleEngine::Gemini;
        app.cfg.subtitles.app_language = Lang::new("fr-FR");
        let key = || Ok(Some(("k".into(), crate::secrets::KeySource::Keyring)));
        app.keys = crate::gui::keys::KeyStore::new(move |_, _| key(), || {});
        app.keys.ensure(&[crate::secrets::KeyId::Gemini]);
        let listed = app.active_usages();
        assert!(
            listed
                .iter()
                .any(|(_, u)| u.name == usages::SUBTITLES_TRANSLATED)
        );
    }
}
