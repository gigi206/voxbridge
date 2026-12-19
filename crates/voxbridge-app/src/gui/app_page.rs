//! Page « Traduire une appli » : le son de l'appli choisie, traduit dans le
//! casque, et sa traduction à l'écran si on le veut.
//!
//! Tout part de la chaîne du registre ([`catalog::from_config`]) : un choix
//! passe par [`catalog::choose`] ou [`catalog::switch`], puis
//! [`catalog::apply`] l'écrit dans la configuration, qui reste la seule
//! source. Ce que la configuration ne sait pas dire n'est pas écrit : la page
//! le dit.

use std::collections::HashMap;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Layout, Margin, Popup, PopupCloseBehavior, Rect,
    RectAlign, Response, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use voxbridge_audio_pw::REDIRECT_SINK;
use voxbridge_core::catalog::{
    self, Activity, Availability, Chain, Change, EngineId, GeminiFamily, Langs, Offer, Pick, Place,
    Slot, Unrepresentable,
};
use voxbridge_core::config::{
    AppSelector, EngineKind, Lang, OWN_APP_NAME, OnScreen, OriginalMix, POCKET_LANGUAGES, Side,
};
use voxbridge_core::engine::EngineStatus;
use voxbridge_core::offers::State;
use voxbridge_core::usages::{LocalPart, Sink};
use voxbridge_core::validate::{Issue, Severity};
use voxbridge_pocket::Language;

use super::local_models::{self, Fetch, LocalModel};
use super::{Page, VoxApp, languages};
use crate::captions::Captions;
use crate::flows::FlowStats;
use crate::i18n::{self, number, tr};
use crate::kit::{self, Badge, Button, mix};
use crate::theme::{pal, regular, semibold};
use crate::{icons, overlay};

const ACTIVITY: Activity = Activity::AppAudio;
/// Largeur des listes qui s'ouvrent sous une étape.
const POPUP_WIDTH: f32 = 390.0;
/// Écart entre deux étapes de la chaîne.
const GAP: f32 = 22.0;
/// Largeur d'une étape en dessous de laquelle la chaîne passe en colonne.
const TILE_MIN: f32 = 150.0;
/// Répliques montrées dans « En direct ».
const SHOWN: usize = 60;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;

/// Ce que la page garde d'une image à l'autre.
pub(super) struct AppView {
    /// Ce que le dernier choix a changé en plus, ou pourquoi il n'a pas été
    /// pris (vrai : refusé).
    note: Option<(String, bool)>,
    /// Développement : liste ouverte au lancement (`VOXBRIDGE_OPEN=ecoute`,
    /// pour une capture).
    open: Option<String>,
}

impl Default for AppView {
    fn default() -> Self {
        Self {
            note: None,
            open: std::env::var("VOXBRIDGE_OPEN").ok(),
        }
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
            TileKind::Engine(_) => "traduction",
        }
    }
}

/// Façon de traduire : l'interprète fait tout d'un bloc, ou une étape à la
/// fois.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Interpreter,
    Steps,
}

/// Une étape dessinée de la chaîne.
struct Tile {
    kind: TileKind,
    icon: &'static str,
    stage: String,
    name: String,
    detail: String,
    badge: Option<Badge>,
    /// Il manque quelque chose pour démarrer (bordure d'avertissement).
    wanting: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TileKind {
    Source,
    Engine(Slot),
    Output,
}

/// Machine et comptes, de quoi juger chaque choix ([`catalog::Context`]).
struct World {
    key: bool,
    listing: Option<Vec<catalog::GeminiModel>>,
    services: Vec<voxbridge_core::config::ServiceConfig>,
    keys: HashMap<String, bool>,
    installed: HashMap<LocalPart, bool>,
    hibiki: voxbridge_core::config::HibikiWeights,
}

impl World {
    fn with<R>(&self, f: impl FnOnce(&catalog::Context) -> R) -> R {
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
fn stage_name(slot: Slot) -> String {
    match slot {
        Slot::Interpret => tr("Interprète", "Interpreter", "口译"),
        Slot::Listen => tr("Écoute", "Listening", "识别"),
        Slot::Translate | Slot::LiveTranslate => tr("Traduction", "Translation", "翻译"),
        Slot::Voice => tr("Voix", "Voice", "语音"),
        _ => tr("Étape", "Step", "步骤"),
    }
    .to_owned()
}

fn stage_icon(slot: Slot) -> &'static str {
    match slot {
        Slot::Interpret | Slot::Translate | Slot::LiveTranslate => icons::TRANSLATE,
        Slot::Listen => icons::EAR,
        Slot::Voice => icons::USER_SOUND,
        _ => icons::CUBE,
    }
}

/// Ce que fait une étape, en quelques mots (titre de sa liste).
fn stage_role(slot: Slot) -> &'static str {
    match slot {
        Slot::Interpret => tr(
            "Écoute, traduit et parle d'un bloc.",
            "Listens, translates and speaks in one go.",
            "一次完成识别、翻译和朗读。",
        ),
        Slot::Listen => tr(
            "La parole devient du texte.",
            "Speech becomes text.",
            "把语音转成文字。",
        ),
        Slot::Translate | Slot::LiveTranslate => tr(
            "Le texte est traduit.",
            "The text is translated.",
            "翻译文字。",
        ),
        Slot::Voice => tr(
            "La traduction est lue à voix haute.",
            "The translation is read aloud.",
            "朗读译文。",
        ),
        _ => "",
    }
}

/// En quelques mots, ce qui distingue un moteur ici.
fn engine_detail(engine: &EngineId) -> &'static str {
    match engine {
        EngineId::Gemini(GeminiFamily::Translate) => tr(
            "En direct, plus de 70 langues.",
            "Live, more than 70 languages.",
            "实时，支持 70 多种语言。",
        ),
        EngineId::Nemotron => tr(
            "En direct, reconnaît la langue.",
            "Live, recognises the language.",
            "实时，自动识别语言。",
        ),
        EngineId::Cohere => tr(
            "Plus juste, phrase par phrase.",
            "More accurate, sentence by sentence.",
            "更准确，逐句处理。",
        ),
        EngineId::HyMt3 => tr(
            "Sur la carte graphique.",
            "On the graphics card.",
            "在显卡上运行。",
        ),
        EngineId::Pocket => tr(
            "Voix naturelle, sept langues.",
            "Natural voice, seven languages.",
            "自然语音，支持七种语言。",
        ),
        EngineId::Siwis => tr("Voix française.", "French voice.", "法语语音。"),
        EngineId::Service(_) => tr("Votre service.", "Your service.", "您的服务。"),
        _ => "",
    }
}

/// Où part ce que le moteur reçoit.
fn place_badge(sink: &Sink) -> Badge {
    let p = pal();
    match sink {
        Sink::Local => Badge::new(icons::DESKTOP, tr("Local", "Local", "本地"), p.local),
        Sink::Google => Badge::new(icons::CLOUD, "Google", p.cloud),
        Sink::Remote(host) => Badge::new(icons::CLOUD, host.clone(), p.cloud),
        Sink::Nowhere => Badge::new(
            icons::WARNING,
            tr("à compléter", "incomplete", "待补全"),
            p.warn,
        ),
    }
}

/// Peut-on prendre ce choix (il pourra servir, au besoin après un
/// téléchargement ou une clé) ?
fn selectable(a: &Availability) -> bool {
    match a {
        Availability::Ready | Availability::Download(_) => true,
        Availability::Model(state) => *state == State::NoKey || !state.unavailable(),
        _ => false,
    }
}

fn state_text(state: &State) -> String {
    match state {
        State::NoKey => tr("clé manquante", "key missing", "缺少密钥").into(),
        State::NotListed => tr("plus proposé", "no longer offered", "已不再提供").into(),
        State::Refused => tr(
            "refusé avec cette clé",
            "refused with this key",
            "此密钥被拒绝",
        )
        .into(),
        State::Unreachable(_) => tr("injoignable", "unreachable", "无法连接").into(),
        State::Incomplete => tr("à compléter", "incomplete", "待补全").into(),
        State::ServiceGone => tr("service retiré", "service removed", "服务已移除").into(),
        _ => String::new(),
    }
}

impl VoxApp {
    /// La page entière.
    pub(super) fn app_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // La liste des applis se relit d'elle-même : la page aussi.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let chain = catalog::from_config(&self.cfg, ACTIVITY);
        let langs = catalog::langs(&self.cfg, ACTIVITY);
        let world = self.world(&langs);
        let steps = catalog::active(ACTIVITY, &chain, &langs, false);
        let states = world.with(|cx| catalog::check_chain(ACTIVITY, &steps, &langs, cx));
        let issues = self.issues(Side::Incoming);
        let missing = self.missing_models(&steps, &states);
        let errors = issues.iter().any(|i| i.severity() == Severity::Error);
        let stuck = self.stuck_steps(&steps, &states, errors);
        let blocked = errors
            || !missing.is_empty()
            || !stuck.is_empty()
            || self.pw_lost.load(std::sync::atomic::Ordering::Relaxed);

        self.app_header(ui, ctx, blocked);
        ui.add_space(22.0);
        let locked = self.incoming.stopping || self.incoming.restart_pending;
        ui.add_enabled_ui(!locked, |ui| {
            self.app_mode_and_languages(ui, &chain);
            ui.add_space(14.0);
            self.app_chain(ui, &chain, &steps, &states, &langs, &world);
        });
        ui.add_space(12.0);
        self.app_status(ui, ctx, &steps, &issues, &missing, &stuck);
        // Les phrases avant les réglages : c'est ce qu'on regarde en marche.
        ui.add_space(26.0);
        self.app_live(ui);
        ui.add_space(26.0);
        self.app_options(ui);
    }

    /// Étapes choisies qui ne peuvent pas tourner, et pourquoi (les
    /// téléchargements ont leur propre encadré ; une langue refusée est déjà
    /// dite par la validation quand elle a trouvé quelque chose).
    fn stuck_steps(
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
                    Availability::Gpu => tr(
                        format!("{stage} : {name} demande une carte graphique plus grande que celle-ci ; choisissez un autre moteur."),
                        format!("{stage}: {name} needs a bigger graphics card than this one; pick another engine."),
                        format!("{stage}：{name} 需要更大的显卡，请选择其他引擎。"),
                    ),
                    Availability::Language if !validated => tr(
                        format!("{stage} : {name} ne prend pas en charge ces langues ; changez la langue ou le moteur."),
                        format!("{stage}: {name} doesn't support these languages; change the language or the engine."),
                        format!("{stage}：{name} 不支持这些语言，请更换语言或引擎。"),
                    ),
                    Availability::Unknown => tr(
                        format!("{stage} : moteur inconnu de cette version ; choisissez-en un autre."),
                        format!("{stage}: engine unknown to this version; pick another one."),
                        format!("{stage}：此版本不认识该引擎，请另选一个。"),
                    ),
                    Availability::Model(state)
                        if state.unavailable() && *state != State::NoKey =>
                    {
                        let why = state_text(state);
                        tr(
                            format!("{stage} : {name} ({why}) ; choisissez-en un autre."),
                            format!("{stage}: {name} ({why}); pick another one."),
                            format!("{stage}：{name}（{why}），请另选一个。"),
                        )
                    }
                    _ => return None,
                })
            })
            .collect()
    }

    fn world(&mut self, langs: &Langs) -> World {
        let hibiki = self.cfg.hibiki.weights;
        let mut installed = HashMap::new();
        for engine in EngineId::BUILTINS {
            for (part, _) in engine.parts(ACTIVITY, langs, hibiki) {
                if installed.contains_key(&part) {
                    continue;
                }
                let models = LocalModel::of_part(part);
                let here =
                    !models.is_empty() && models.into_iter().all(|m| self.local_model_present(m));
                installed.insert(part, here);
            }
        }
        World {
            key: self.key.is_some(),
            listing: self.models.catalog(),
            services: self.cfg.services.clone(),
            keys: self.service_keys(),
            installed,
            hibiki,
        }
    }

    /// Modèles locaux qui manquent aux étapes choisies, sans doublon.
    fn missing_models(
        &mut self,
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
        let voice = LocalModel::pocket_voice(
            &self.cfg.incoming.flow.target_lang,
            &self.cfg.incoming.local_voice,
        );
        if let (true, Some(voice)) = (pocket, voice) {
            out.retain(|m| m.pocket_language().is_none());
            if !self.local_model_present(voice) {
                out.push(voice);
            }
        }
        out
    }

    // ---- En-tête ----

    fn app_header(&mut self, ui: &mut Ui, ctx: &egui::Context, blocked: bool) {
        let p = pal();
        ui.horizontal(|ui| {
            let room = (ui.available_width() - 170.0).max(200.0);
            ui.vertical(|ui| {
                ui.set_max_width(room);
                ui.label(
                    RichText::new(tr("Traduire une appli", "Translate an app", "翻译应用声音"))
                        .font(semibold(25.0))
                        .color(p.text),
                );
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(tr(
                            "Le son de l'appli choisie, traduit dans votre casque.",
                            "The sound of the app you pick, translated in your headphones.",
                            "将所选应用的声音翻译后播放到耳机。",
                        ))
                        .font(regular(14.5))
                        .color(p.sub),
                    )
                    .wrap(),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.app_start_button(ui, ctx, blocked);
            });
        });
    }

    fn app_start_button(&mut self, ui: &mut Ui, ctx: &egui::Context, blocked: bool) {
        let flow = &self.incoming;
        if flow.stopping {
            kit::button(
                ui,
                icons::STOP,
                tr("Arrêt…", "Stopping…", "正在停止…"),
                Button::Stop,
                false,
            );
        } else if flow.running() {
            let stop = kit::button(
                ui,
                icons::STOP,
                tr("Arrêter", "Stop", "停止"),
                Button::Stop,
                true,
            );
            if stop.clicked() {
                self.incoming.restart_pending = false;
                self.stop(Side::Incoming);
            }
        } else {
            let start = kit::button(
                ui,
                icons::PLAY,
                tr("Démarrer", "Start", "开始"),
                Button::Primary,
                !blocked,
            );
            let start = if blocked {
                start.on_hover_text(tr(
                    "Il manque quelque chose : voir sous la chaîne.",
                    "Something is missing: see below the chain.",
                    "还缺少一些设置：请看流程下方。",
                ))
            } else {
                start
            };
            if start.clicked() {
                // Nouvelle séance : la liste repart de zéro.
                self.incoming.captions = Captions::default();
                self.incoming.screen_error = None;
                self.start(Side::Incoming, ctx);
            }
        }
    }

    // ---- Façon de traduire et langues ----

    fn app_mode_and_languages(&mut self, ui: &mut Ui, chain: &Chain) {
        let interpreter = chain.on(Slot::Interpret).is_some();
        let mut mode = if interpreter {
            Mode::Interpreter
        } else {
            Mode::Steps
        };
        let labels = [
            (
                Mode::Interpreter,
                tr("Interprète en ligne", "Online interpreter", "在线口译"),
            ),
            (
                Mode::Steps,
                tr("Étape par étape", "Step by step", "分步处理"),
            ),
        ];
        let width = ui.available_width();
        let mode_w = kit::segmented_width(ui, &labels.map(|(_, l)| l));
        let langs_w = self.languages_width(ui, mode);
        let one_row = mode_w + 24.0 + langs_w <= width;
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let resp = ui.scope(|ui| kit::segmented(ui, &mut mode, &labels)).inner;
            changed = resp;
            if one_row {
                ui.add_space(width - mode_w - langs_w - 8.0);
                self.app_languages(ui, mode);
            }
        });
        if !one_row {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                self.app_languages(ui, mode);
            });
        }
        if changed {
            let (next, changes) =
                catalog::switch(ACTIVITY, chain, Slot::Interpret, mode == Mode::Interpreter);
            self.apply_app_chain(&next, &changes);
        }
    }

    /// Place prise par « De … → Vers … ».
    fn languages_width(&self, ui: &Ui, mode: Mode) -> f32 {
        let text = |t: &str| {
            ui.painter()
                .layout_no_wrap(t.to_owned(), regular(13.5), Color32::PLACEHOLDER)
                .size()
                .x
        };
        let from = if mode == Mode::Interpreter {
            text(tr(
                "la langue entendue",
                "the language heard",
                "所听到的语言",
            ))
        } else {
            LANG_W
        };
        text(tr("De", "From", "从"))
            + from
            + text(icons::ARROW_RIGHT)
            + text(tr("Vers", "Into", "译成"))
            + LANG_W
            + 4.0 * 8.0
    }

    fn app_languages(&mut self, ui: &mut Ui, mode: Mode) {
        let p = pal();
        let combo = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            ui.allocate_ui(vec2(LANG_W, 30.0), |ui| add(ui));
        };
        ui.label(
            RichText::new(tr("De", "From", "从"))
                .font(regular(13.5))
                .color(p.sub),
        );
        if mode == Mode::Interpreter {
            ui.label(
                RichText::new(tr(
                    "la langue entendue",
                    "the language heard",
                    "所听到的语言",
                ))
                .font(regular(13.5))
                .color(p.text),
            )
            .on_hover_text(tr(
                "L'interprète reconnaît la langue de lui-même.",
                "The interpreter recognises the language by itself.",
                "口译会自动识别语言。",
            ));
        } else {
            let asr = self.cfg.incoming.local_asr;
            let mut heard = self
                .cfg
                .incoming
                .flow
                .source_lang
                .clone()
                .unwrap_or_else(|| Lang::new(Lang::AUTO));
            combo(ui, &mut |ui| {
                languages::speech_lang_combo(ui, "appli_de", &mut heard, &[asr]);
            });
            self.cfg.incoming.flow.source_lang = (!heard.is_auto()).then_some(heard);
        }
        ui.label(
            RichText::new(icons::ARROW_RIGHT)
                .font(regular(13.5))
                .color(p.faint),
        );
        ui.label(
            RichText::new(tr("Vers", "Into", "译成"))
                .font(regular(13.5))
                .color(p.sub),
        );
        let before = self.cfg.incoming.flow.target_lang.clone();
        let open = self.app_view.open.as_deref() == Some("vers");
        if open {
            self.app_view.open = None;
        }
        let open_list = |ui: &Ui| {
            if open {
                // Comme egui : l'identifiant du bouton, puis « popup ».
                let id = ui
                    .make_persistent_id(egui::IdSalt::new("appli_vers"))
                    .with("popup");
                Popup::open_id(ui.ctx(), id);
            }
        };
        let target = &mut self.cfg.incoming.flow.target_lang;
        if mode == Mode::Interpreter {
            combo(ui, &mut |ui| {
                open_list(ui);
                languages::lang_combo(ui, "appli_vers", target)
            });
        } else {
            let codes: &[&str] = match self.cfg.incoming.local_reader {
                voxbridge_core::config::LocalVoice::Siwis => &["fr"],
                _ => &POCKET_LANGUAGES,
            };
            combo(ui, &mut |ui| {
                open_list(ui);
                languages::lang_combo_among(ui, "appli_vers", target, codes);
            });
        }
        // Langue changée : la voix Pocket de cette langue par défaut.
        let after = &self.cfg.incoming.flow.target_lang;
        if *after != before
            && let Some(language) = Language::from_code(after.as_str())
        {
            self.cfg.incoming.local_voice = voxbridge_pocket::native_voice(language).to_owned();
        }
    }

    /// Écrit la chaîne si la configuration sait la dire, et note ce qui a
    /// changé en plus (ou pourquoi rien n'a changé).
    fn apply_app_chain(&mut self, chain: &Chain, changes: &[Change]) {
        let mut next = self.cfg.clone();
        match catalog::apply(&mut next, ACTIVITY, chain) {
            Ok(()) => {
                self.cfg = next;
                let text: Vec<String> =
                    changes.iter().filter_map(|c| self.change_text(c)).collect();
                self.app_view.note = (!text.is_empty()).then(|| (text.join(" "), false));
            }
            Err(why) => self.app_view.note = Some((self.refusal_text(&why), true)),
        }
    }

    fn change_text(&self, change: &Change) -> Option<String> {
        match change {
            // Le passage d'un mode à l'autre se voit à la chaîne.
            Change::Switched { .. } => None,
            Change::Replaced { slot, from, to } => {
                let (stage, from, to) =
                    (stage_name(*slot), self.pick_name(from), self.pick_name(to));
                Some(tr(
                    format!(
                        "{stage} : {from} remplacé par {to}, pour rester une association essayée."
                    ),
                    format!("{stage}: {from} replaced by {to}, to stay a tested combination."),
                    format!("{stage}：{from} 已换成 {to}，以保持经过测试的组合。"),
                ))
            }
            Change::Added { slot, pick } => {
                let (stage, name) = (stage_name(*slot), self.pick_name(pick));
                Some(tr(
                    format!("{stage} ajoutée : {name}."),
                    format!("{stage} added: {name}."),
                    format!("已添加{stage}：{name}。"),
                ))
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
                tr(
                    format!("{name} ne peut pas encore servir ici ({stage}) : rien n'a changé."),
                    format!("{name} can't be used here yet ({stage}): nothing changed."),
                    format!("{name} 暂时不能用于此处（{stage}）：未做任何更改。"),
                )
            }
            Unrepresentable::Relays(slot) => {
                let stage = stage_name(*slot);
                tr(
                    format!("Pas encore de relais pour {stage} ici : rien n'a changé."),
                    format!("No fallback for {stage} here yet: nothing changed."),
                    format!("此处的{stage}暂不支持备用：未做任何更改。"),
                )
            }
            Unrepresentable::Missing(slot) => {
                let stage = stage_name(*slot);
                tr(
                    format!("Il manque l'étape {stage} : rien n'a changé."),
                    format!("The {stage} step is missing: nothing changed."),
                    format!("缺少{stage}步骤：未做任何更改。"),
                )
            }
            Unrepresentable::WithInterpreter(slot) => {
                let stage = stage_name(*slot);
                tr(
                    format!("{stage} ne sert pas avec l'interprète : rien n'a changé."),
                    format!("{stage} isn't used with the interpreter: nothing changed."),
                    format!("使用口译时不需要{stage}：未做任何更改。"),
                )
            }
            Unrepresentable::SharedTranscribeModel => tr(
                "Ce choix toucherait aussi une autre activité : rien n'a changé.",
                "This choice would also affect another activity: nothing changed.",
                "此选择会影响其他功能：未做任何更改。",
            )
            .to_owned(),
        }
    }

    /// Nom d'un choix : modèle Gemini (nom donné par Google), service et
    /// modèle, moteur.
    fn pick_name(&self, pick: &Pick) -> String {
        match &pick.engine {
            EngineId::Gemini(_) => pick
                .model
                .as_deref()
                .map_or_else(|| "Gemini".to_owned(), |m| self.models.name(m)),
            EngineId::Service(id) => {
                let service = self
                    .cfg
                    .services
                    .iter()
                    .find(|s| &s.id == id)
                    .map_or(id.as_str(), |s| s.name.as_str());
                match &pick.model {
                    Some(m) => format!("{service} · {m}"),
                    None => service.to_owned(),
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
            EngineId::Server => tr("Serveur", "Server", "服务器").into(),
            EngineId::Unknown(name) => name.clone(),
        }
    }

    // ---- La chaîne ----

    fn chosen_app(&self) -> Option<String> {
        self.cfg
            .incoming
            .app
            .as_ref()
            .map(|AppSelector::Name(name)| name.clone())
    }

    fn apps_playing(&self) -> Vec<String> {
        let mut apps: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.is_foreign_app_stream())
            .map(|n| n.app.clone())
            .collect();
        apps.sort();
        apps.dedup();
        apps
    }

    fn outputs(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .filter(|n| n.class == "Audio/Sink" && n.name != REDIRECT_SINK && n.app != OWN_APP_NAME)
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect()
    }

    fn tiles(
        &mut self,
        steps: &[catalog::Step],
        states: &[Availability],
        langs: &Langs,
    ) -> Vec<Tile> {
        let p = pal();
        let apps = self.apps_playing();
        let app = self.chosen_app();
        let source = Tile {
            kind: TileKind::Source,
            icon: icons::APP_WINDOW,
            stage: tr("Appli", "App", "应用").into(),
            name: app
                .clone()
                .unwrap_or_else(|| tr("À choisir", "Pick one", "请选择").into()),
            detail: match &app {
                None => tr(
                    "Celle dont le son est à traduire.",
                    "The one whose sound to translate.",
                    "要翻译其声音的应用。",
                )
                .into(),
                Some(a) if apps.contains(a) => {
                    tr("Joue du son.", "Playing sound.", "正在播放声音。").into()
                }
                Some(_) => tr(
                    "Silencieuse pour l'instant.",
                    "Silent for now.",
                    "暂时没有声音。",
                )
                .into(),
            },
            badge: None,
            wanting: app.is_none(),
        };
        let mut tiles = vec![source];
        for (step, state) in steps.iter().zip(states) {
            let pick = &step.pick;
            let detail = match step.slot {
                Slot::Translate | Slot::Interpret => {
                    langs.target.as_ref().map_or_else(String::new, |t| {
                        format!("{} {}", icons::ARROW_RIGHT, languages::lang_name(t))
                    })
                }
                Slot::Voice if pick.engine == EngineId::Pocket => {
                    local_models::pocket_voice_label(&self.cfg.incoming.local_voice)
                }
                _ => engine_detail(&pick.engine).trim_end_matches('.').to_owned(),
            };
            let (badge, wanting) = match state {
                Availability::Ready => (Some(place_badge(&pick.sink(&self.cfg.services))), false),
                Availability::Model(s) if !s.unavailable() => {
                    (Some(place_badge(&pick.sink(&self.cfg.services))), false)
                }
                other => (
                    self.availability_badge(other, step.slot, langs),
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
        let outputs = self.outputs();
        let (name, detail, wanting) = match &self.cfg.incoming.output {
            None => (
                tr("Sortie par défaut", "Default output", "默认输出").to_owned(),
                tr("Casque conseillé.", "Headphones advised.", "建议使用耳机。").to_owned(),
                false,
            ),
            Some(o) => match outputs.iter().find(|(n, _)| n == o) {
                Some((_, description)) => (
                    description.clone(),
                    tr("Casque conseillé.", "Headphones advised.", "建议使用耳机。").to_owned(),
                    false,
                ),
                None => (
                    tr("Appareil absent", "Device missing", "设备未连接").to_owned(),
                    tr(
                        "Rebranchez-le, ou choisissez une autre sortie.",
                        "Plug it back in, or pick another output.",
                        "请重新连接，或选择其他输出。",
                    )
                    .to_owned(),
                    true,
                ),
            },
        };
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::HEADPHONES,
            stage: tr("Sortie", "Output", "输出").into(),
            name,
            detail,
            badge: None,
            wanting,
        });
        let _ = p;
        tiles
    }

    /// Ce qui manque à un choix, en une pastille.
    fn availability_badge(&mut self, a: &Availability, slot: Slot, langs: &Langs) -> Option<Badge> {
        let p = pal();
        // Écoute qui ne reconnaît pas la langue d'elle-même : il suffit de
        // la dire (« De »).
        let needs_spoken = slot == Slot::Listen && langs.spoken.iter().any(Lang::is_auto);
        Some(match a {
            Availability::Language if needs_spoken => Badge::new(
                icons::WARNING,
                tr(
                    "langue entendue à choisir",
                    "pick the language heard",
                    "需选择所听语言",
                ),
                p.warn,
            ),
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
                    tr("à télécharger", "to download", "需下载").into()
                };
                Badge::new(icons::DOWNLOAD_SIMPLE, text, p.warn)
            }
            Availability::Model(State::NoKey) => Badge::new(
                icons::KEY,
                tr("clé manquante", "key missing", "缺少密钥"),
                p.warn,
            ),
            Availability::Model(state) if state.unavailable() => {
                Badge::new(icons::WARNING, state_text(state), p.warn)
            }
            Availability::Model(_) => return None,
            Availability::Untried => Badge::new(
                icons::WARNING,
                tr(
                    "pas encore essayé ici",
                    "not tried here yet",
                    "尚未在此测试",
                ),
                p.warn,
            ),
            Availability::Language => Badge::new(
                icons::WARNING,
                tr(
                    "langue non prise en charge",
                    "language not supported",
                    "不支持该语言",
                ),
                p.warn,
            ),
            Availability::Gpu => Badge::new(
                icons::WARNING,
                tr(
                    "carte graphique trop petite",
                    "graphics card too small",
                    "显卡内存不足",
                ),
                p.warn,
            ),
            Availability::Reserved => Badge::new(
                icons::WARNING,
                tr(
                    "réservé à Ma voix",
                    "reserved for My voice",
                    "仅用于“我的语音”",
                ),
                p.sub,
            ),
            Availability::Unknown => Badge::new(
                icons::WARNING,
                tr("moteur inconnu", "unknown engine", "未知引擎"),
                p.live,
            ),
        })
    }

    fn app_chain(
        &mut self,
        ui: &mut Ui,
        chain: &Chain,
        steps: &[catalog::Step],
        states: &[Availability],
        langs: &Langs,
        world: &World,
    ) {
        let tiles = self.tiles(steps, states, langs);
        let n = tiles.len();
        let width = ui.available_width();
        let inline = width - GAP * (n - 1) as f32 >= TILE_MIN * n as f32;
        let running = self.incoming.running();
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
            let unit = (width - GAP * (n - 1) as f32) / weights.iter().sum::<f32>();
            let height = tiles
                .iter()
                .zip(&weights)
                .map(|(t, w)| tile_height(ui, t, unit * w))
                .fold(108.0_f32, f32::max);
            let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let mut x = area.left();
            for (tile, w) in tiles.iter().zip(&weights) {
                let rect = Rect::from_min_size(pos2(x, area.top()), vec2(unit * w, height));
                x += rect.width() + GAP;
                let resp = ui
                    .interact(rect, ui.id().with(("etape", tile.kind)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
                paint_tile(ui, rect, tile, resp.hovered(), open);
                rects.push(rect);
                clicked.push((tile.kind, resp));
            }
            for pair in rects.windows(2) {
                wire(
                    ui,
                    pair[0].right_center() + vec2(1.0, 0.0),
                    pair[1].left_center() - vec2(1.0, 0.0),
                    running,
                );
            }
        } else {
            for (i, tile) in tiles.iter().enumerate() {
                if i > 0 {
                    ui.add_space(8.0);
                }
                let (rect, resp) = ui.allocate_exact_size(vec2(width, 50.0), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
                paint_row(ui, rect, tile, resp.hovered(), open);
                if let Some(prev) = rects.last() {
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
            if self.app_view.open.as_deref() == Some(kind.dev_name()) {
                self.app_view.open = None;
                Popup::open_id(ui.ctx(), Popup::default_response_id(&resp));
            }
            let popup = Popup::from_toggle_button_response(&resp)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .align(align)
                .gap(6.0)
                .frame(kit::popup_frame())
                .width(POPUP_WIDTH);
            popup.show(|ui| {
                ui.set_width(POPUP_WIDTH);
                ui.spacing_mut().item_spacing.y = 2.0;
                match kind {
                    TileKind::Source => self.source_list(ui),
                    TileKind::Output => self.output_list(ui),
                    TileKind::Engine(slot) => self.engine_list(ui, chain, slot, langs, world),
                }
            });
        }
        if let Some((text, refused)) = &self.app_view.note {
            ui.add_space(10.0);
            let color = if *refused { pal().warn } else { pal().sub };
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
        }
    }

    fn source_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Appli à traduire", "App to translate", "要翻译的应用"),
            tr(
                "Celles qui jouent du son en ce moment.",
                "Those playing sound right now.",
                "正在播放声音的应用。",
            ),
        );
        ui.add_space(4.0);
        let apps = self.apps_playing();
        let current = self.chosen_app();
        if let Some(c) = current.as_ref().filter(|c| !apps.contains(c)) {
            kit::choice(
                ui,
                true,
                c,
                tr(
                    "Silencieuse pour l'instant.",
                    "Silent for now.",
                    "暂时没有声音。",
                ),
                None,
                None,
                true,
            );
        }
        if apps.is_empty() {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    kit::hint(
                        ui,
                        tr(
                            "Aucune appli ne joue de son : lancez une vidéo ou un appel, elle apparaîtra ici.",
                            "No app is playing sound: start a video or a call and it will show up here.",
                            "没有应用在播放声音：播放视频或开始通话后，它会出现在这里。",
                        ),
                    );
                });
        }
        for app in apps {
            let selected = current.as_deref() == Some(app.as_str());
            if kit::choice(ui, selected, &app, "", None, None, true).clicked() {
                self.cfg.incoming.app = Some(AppSelector::Name(app));
                ui.close();
            }
        }
    }

    fn output_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Sortie de la traduction", "Translation output", "译文输出"),
            tr(
                "Un casque : la traduction ne doit pas repartir dans un micro.",
                "Headphones: the translation must not go back into a microphone.",
                "请用耳机：译文不能再传回麦克风。",
            ),
        );
        ui.add_space(4.0);
        let current = self.cfg.incoming.output.clone();
        let outputs = self.outputs();
        if let Some(absent) = current
            .as_ref()
            .filter(|c| !outputs.iter().any(|(n, _)| n == *c))
        {
            kit::choice(
                ui,
                true,
                tr("Appareil absent", "Device missing", "设备未连接"),
                absent,
                None,
                None,
                true,
            );
        }
        if kit::choice(
            ui,
            current.is_none(),
            tr("Sortie par défaut", "Default output", "默认输出"),
            tr("Celle du système.", "The system's.", "系统默认的输出。"),
            None,
            None,
            true,
        )
        .clicked()
        {
            self.cfg.incoming.output = None;
            ui.close();
        }
        for (name, description) in outputs {
            let selected = current.as_deref() == Some(name.as_str());
            if kit::choice(ui, selected, &description, "", None, None, true).clicked() {
                self.cfg.incoming.output = Some(name);
                ui.close();
            }
        }
    }

    fn engine_list(
        &mut self,
        ui: &mut Ui,
        chain: &Chain,
        slot: Slot,
        langs: &Langs,
        world: &World,
    ) {
        kit::popup_title(ui, &stage_name(slot), stage_role(slot));
        let offers: Vec<Offer> =
            world.with(|cx| catalog::offers(ACTIVITY, slot, chain, langs, false, cx));
        let current = chain.step(slot).map(|s| s.pick.clone());
        // Jamais essayés ici : une ligne en bas, pas une rangée chacun (ils
        // ne peuvent pas servir avant un essai).
        let (untried, shown): (Vec<&Offer>, Vec<&Offer>) = offers
            .iter()
            .filter(|o| o.availability != Availability::Reserved)
            .partition(|o| {
                // Les services de l'utilisateur restent en vue, grisés.
                o.availability == Availability::Untried
                    && !matches!(o.pick.engine, EngineId::Service(_))
                    && !current.as_ref().is_some_and(|c| c.same_choice(&o.pick))
            });
        let (local, online): (Vec<&Offer>, Vec<&Offer>) = shown
            .into_iter()
            .partition(|o| o.pick.engine.place() == Place::Local);
        let max = ui.ctx().content_rect().height() * 0.6;
        egui::ScrollArea::vertical()
            .id_salt(("appli_liste", slot))
            .max_height(max)
            .show(ui, |ui| {
                for (title, group) in [
                    (tr("Sur cet ordinateur", "On this computer", "本机"), local),
                    (tr("En ligne", "Online", "在线"), online),
                ] {
                    if group.is_empty() {
                        continue;
                    }
                    kit::list_label(ui, title);
                    for offer in group {
                        self.offer_row(ui, chain, slot, langs, offer, current.as_ref());
                    }
                }
                if slot == Slot::Voice
                    && current
                        .as_ref()
                        .is_some_and(|c| c.engine == EngineId::Pocket)
                {
                    self.pocket_voices(ui);
                }
            });
        if !untried.is_empty() {
            let names: Vec<String> = untried.iter().map(|o| self.pick_name(&o.pick)).collect();
            let n = names.len();
            ui.add_space(6.0);
            egui::Frame::new()
                .inner_margin(Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    let text = tr(
                        format!("{n} autre(s) choix pas encore essayé(s) dans cette chaîne : leur délai n'a pas été mesuré."),
                        format!("{n} other choice(s) not tried in this chain yet: their delay hasn't been measured."),
                        format!("另有 {n} 个选项尚未在此流程中测试：延迟尚未测量。"),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(text).font(regular(12.5)).color(pal().faint))
                            .wrap()
                            .sense(Sense::hover()),
                    )
                    .on_hover_text(names.join("\n"));
                });
        }
    }

    fn offer_row(
        &mut self,
        ui: &mut Ui,
        chain: &Chain,
        slot: Slot,
        langs: &Langs,
        offer: &Offer,
        current: Option<&Pick>,
    ) {
        let selected = current.is_some_and(|c| c.same_choice(&offer.pick));
        let enabled = selectable(&offer.availability);
        let badge = match &offer.availability {
            Availability::Ready => Some(place_badge(&offer.sink)),
            Availability::Model(s) if !s.unavailable() => Some(place_badge(&offer.sink)),
            other => self.availability_badge(other, slot, langs),
        };
        let changes: Vec<String> = offer
            .changes
            .iter()
            .filter_map(|c| self.change_text(c))
            .collect();
        let note = (!changes.is_empty()).then(|| changes.join(" "));
        let name = self.pick_name(&offer.pick);
        let resp = kit::choice(
            ui,
            selected,
            &name,
            engine_detail(&offer.pick.engine),
            badge.as_ref(),
            note.as_deref(),
            enabled,
        );
        if resp.clicked() && !selected {
            let (next, changes) = catalog::choose(ACTIVITY, chain, slot, offer.pick.clone());
            self.apply_app_chain(&next, &changes);
            ui.close();
        }
    }

    /// Voix Pocket : laquelle, celles de la langue de la traduction d'abord.
    fn pocket_voices(&mut self, ui: &mut Ui) {
        kit::list_label(ui, tr("Voix", "Voice", "声音"));
        let language = Language::from_code(self.cfg.incoming.flow.target_lang.as_str());
        for voice in local_models::voices_for(language) {
            let selected = self.cfg.incoming.local_voice == voice;
            let label = local_models::pocket_voice_label(voice);
            if kit::choice(ui, selected, &label, "", None, None, true).clicked() {
                self.cfg.incoming.local_voice = voice.to_owned();
            }
        }
    }

    // ---- Ce qui manque, ou ce qui part en ligne ----

    fn app_status(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        steps: &[catalog::Step],
        issues: &[Issue],
        missing: &[LocalModel],
        stuck: &[String],
    ) {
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
        let errors: Vec<&Issue> = errors
            .into_iter()
            .filter(|i| alone || !matches!(i, Issue::LocalMissing(_)))
            .collect();
        if !missing.is_empty() {
            self.download_box(ui, ctx, missing);
            ui.add_space(8.0);
        }
        for issue in &errors {
            kit::callout(ui, p.warn, &issue_text(issue));
            if matches!(issue, Issue::GeminiKeyMissing { .. }) {
                ui.add_space(6.0);
                let open = kit::button(
                    ui,
                    icons::KEY,
                    tr("Ajouter une clé", "Add a key", "添加密钥"),
                    Button::Quiet,
                    true,
                );
                if open.clicked() {
                    self.page = Page::Models;
                }
            }
            ui.add_space(6.0);
        }
        if !errors.is_empty() || !missing.is_empty() || !stuck.is_empty() {
            return;
        }
        let (icon, color, text) = privacy(steps, &self.cfg.services);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(icon).font(regular(16.0)).color(color));
            ui.label(RichText::new(text).font(regular(13.5)).color(p.sub));
        });
    }

    /// Modèles à télécharger avant de démarrer : la liste, l'état de
    /// chacun, et un seul bouton pour tout.
    fn download_box(&mut self, ui: &mut Ui, ctx: &egui::Context, missing: &[LocalModel]) {
        let p = pal();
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
            .fill(mix(p.canvas, p.warn, 0.07))
            .stroke(Stroke::new(1.0, mix(p.canvas, p.warn, 0.4)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::DOWNLOAD_SIMPLE)
                            .font(regular(17.0))
                            .color(p.warn),
                    );
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(tr(
                                "À télécharger avant de démarrer",
                                "To download before starting",
                                "开始前需下载",
                            ))
                            .font(semibold(14.5))
                            .color(p.text),
                        );
                        ui.label(
                            RichText::new(tr(
                                "Une seule fois : ensuite tout reste sur cet ordinateur.",
                                "Only once: then everything stays on this computer.",
                                "只需一次：之后全部保留在本机。",
                            ))
                            .font(regular(12.8))
                            .color(p.sub),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if running {
                            let cancel = kit::button(
                                ui,
                                "",
                                tr("Annuler", "Cancel", "取消"),
                                Button::Quiet,
                                true,
                            );
                            if cancel.clicked() {
                                for (m, f) in &states {
                                    if matches!(f, Fetch::Running { .. }) {
                                        self.cancel_local_download(*m);
                                    }
                                }
                            }
                        } else {
                            let label = if total > 0 {
                                format!(
                                    "{} · {}",
                                    tr("Tout télécharger", "Download all", "全部下载"),
                                    i18n::size(total)
                                )
                            } else {
                                tr("Tout télécharger", "Download all", "全部下载").to_owned()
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
                    ui.horizontal(|ui| {
                        ui.add_space(29.0);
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
                                    Some(_) => tr("connexion…", "connecting…", "正在连接…").into(),
                                    None => tr("extraction…", "extracting…", "正在解压…").into(),
                                };
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.set_max_width(300.0);
                                    kit::progress(ui, *fraction, &text);
                                });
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
                            ui.add_space(29.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(e).font(regular(12.5)).color(p.live),
                                )
                                .wrap(),
                            );
                        });
                    }
                    ui.add_space(6.0);
                }
            });
    }

    // ---- Réglages ----

    fn app_options(&mut self, ui: &mut Ui) {
        kit::group(ui, |ui| {
            self.original_row(ui);
            kit::divider(ui);
            self.screen_row(ui);
        });
        if let Some(e) = &self.incoming.screen_error {
            ui.add_space(8.0);
            kit::callout(
                ui,
                pal().warn,
                &tr(
                    format!("Les sous-titres ne peuvent pas s'afficher : {e}"),
                    format!("Subtitles can't be shown: {e}"),
                    format!("无法显示字幕：{e}"),
                ),
            );
        }
    }

    fn original_row(&mut self, ui: &mut Ui) {
        #[derive(Clone, Copy, PartialEq)]
        enum Mix {
            Lowered,
            Unchanged,
            Muted,
        }
        let mix_now = match self.cfg.incoming.original_mix {
            OriginalMix::Ducked { .. } => Mix::Lowered,
            OriginalMix::Unchanged => Mix::Unchanged,
            OriginalMix::Muted => Mix::Muted,
        };
        let labels = [
            (Mix::Lowered, tr("Baissé", "Lowered", "降低")),
            (Mix::Unchanged, tr("Inchangé", "Unchanged", "不变")),
            (Mix::Muted, tr("Coupé", "Muted", "静音")),
        ];
        let sub = match mix_now {
            Mix::Lowered => tr(
                "Baissé pendant que la traduction parle.",
                "Lowered while the translation speaks.",
                "译文播放时降低音量。",
            ),
            Mix::Unchanged => tr(
                "Laissé tel quel, sous la traduction.",
                "Left as it is, under the translation.",
                "保持原样，与译文同时播放。",
            ),
            Mix::Muted => tr(
                "Seule la traduction s'entend.",
                "Only the translation is heard.",
                "只播放译文。",
            ),
        };
        let width = kit::segmented_width(ui, &labels.map(|(_, l)| l));
        let mut chosen = mix_now;
        kit::row(
            ui,
            icons::SPEAKER_SIMPLE_HIGH,
            tr("Son original", "Original sound", "原声"),
            sub,
            width,
            |ui| {
                kit::segmented(ui, &mut chosen, &labels);
            },
        );
        if chosen != mix_now {
            let level = match self.cfg.incoming.original_mix {
                OriginalMix::Ducked { level } => level,
                _ => 0.2,
            };
            self.cfg.incoming.original_mix = match chosen {
                Mix::Lowered => OriginalMix::Ducked { level },
                Mix::Unchanged => OriginalMix::Unchanged,
                Mix::Muted => OriginalMix::Muted,
            };
        }
        if let OriginalMix::Ducked { level } = &mut self.cfg.incoming.original_mix {
            let p = pal();
            egui::Frame::new()
                .inner_margin(Margin {
                    left: 51,
                    right: 18,
                    top: 0,
                    bottom: 14,
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tr(
                                "Pendant la traduction",
                                "During the translation",
                                "译文播放时",
                            ))
                            .font(regular(13.0))
                            .color(p.sub),
                        );
                        let mut percent = *level * 100.0;
                        ui.spacing_mut().slider_width = 180.0;
                        ui.add(
                            egui::Slider::new(&mut percent, 0.0..=100.0)
                                .suffix(" %")
                                .custom_formatter(|v, _| number(v, 0))
                                .custom_parser(i18n::parse_number),
                        );
                        *level = percent / 100.0;
                    });
                });
        }
    }

    fn screen_row(&mut self, ui: &mut Ui) {
        let labels = [
            (OnScreen::Off, tr("Non", "Off", "关闭")),
            (
                OnScreen::Translation,
                tr("Traduction", "Translation", "译文"),
            ),
            (
                OnScreen::WithOriginal,
                tr("Avec l'original", "With original", "原文和译文"),
            ),
        ];
        let paused = overlay::conversation_shown() && self.cfg.incoming.on_screen != OnScreen::Off;
        let sub = if paused {
            tr(
                "En pause : les sous-titres d'une conversation occupent la place.",
                "Paused: a conversation's subtitles are using the spot.",
                "已暂停：对话字幕正在显示。",
            )
        } else {
            match self.cfg.incoming.on_screen {
                OnScreen::Off => tr(
                    "En bas de l'écran, par-dessus les fenêtres.",
                    "At the bottom of the screen, above other windows.",
                    "显示在屏幕底部、所有窗口之上。",
                ),
                OnScreen::Translation => tr(
                    "La traduction en bas de l'écran, par-dessus les fenêtres.",
                    "The translation at the bottom of the screen, above other windows.",
                    "在屏幕底部、所有窗口之上显示译文。",
                ),
                OnScreen::WithOriginal => tr(
                    "Le texte entendu, en petit, au-dessus de sa traduction.",
                    "The text heard, small, above its translation.",
                    "在译文上方以小字显示原文。",
                ),
            }
        };
        let width = kit::segmented_width(ui, &labels.map(|(_, l)| l));
        let mut chosen = self.cfg.incoming.on_screen;
        kit::row(
            ui,
            icons::SUBTITLES,
            tr("Sous-titres à l'écran", "On-screen subtitles", "屏幕字幕"),
            sub,
            width,
            |ui| {
                kit::segmented(ui, &mut chosen, &labels);
            },
        );
        if chosen != self.cfg.incoming.on_screen {
            self.cfg.incoming.on_screen = chosen;
            self.incoming.screen_error = None;
        }
    }

    // ---- En direct ----

    fn app_live(&mut self, ui: &mut Ui) {
        let p = pal();
        let flow = &self.incoming;
        let running = flow.running();
        ui.horizontal(|ui| {
            if running {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, p.live);
            }
            let title = tr("Phrases traduites", "Translated sentences", "已翻译的句子");
            ui.label(RichText::new(title).font(semibold(16.0)).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(cost) = self.gemini_cost() {
                    ui.label(RichText::new(cost).font(regular(12.8)).color(p.faint))
                        .on_hover_text(tr(
                            "Estimation d'après ce que Google a compté depuis le démarrage.",
                            "Estimate from what Google counted since the start.",
                            "根据 Google 自开始以来的计数估算。",
                        ));
                    ui.label(RichText::new("·").font(regular(12.8)).color(p.faint));
                }
                if let Some(text) = self.live_state() {
                    ui.label(RichText::new(text).font(regular(12.8)).color(p.faint));
                }
            });
        });
        ui.add_space(8.0);
        // Ce que le moteur signale en marche (phrase sautée, reconnexion…).
        if let Some(notice) = self.incoming.notice.as_ref().filter(|_| running) {
            kit::hint(ui, notice);
            ui.add_space(6.0);
        }
        if let Some(e) = &self.incoming.error {
            kit::callout(ui, p.live, e);
            ui.add_space(8.0);
        }
        let clock = self.opened.1;
        let captions = &self.incoming.captions;
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if captions.entries().is_empty() {
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr(
                                "Les phrases entendues et leur traduction s'afficheront ici.",
                                "Sentences heard and their translation will show up here.",
                                "听到的句子及其译文会显示在这里。",
                            ))
                            .font(regular(13.5))
                            .color(p.faint),
                        )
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
                        let skip = captions.entries().len().saturating_sub(SHOWN);
                        for (i, e) in captions.entries().iter().skip(skip).enumerate() {
                            if i > 0 {
                                ui.add_space(10.0);
                            }
                            let at = chrono::TimeDelta::from_std(
                                std::time::Duration::from_secs_f64(e.at.max(0.0)),
                            )
                            .map(|d| (clock + d).format("%H:%M:%S").to_string())
                            .unwrap_or_default();
                            ui.horizontal_top(|ui| {
                                ui.add_sized(
                                    vec2(62.0, 18.0),
                                    egui::Label::new(
                                        RichText::new(at).font(regular(12.0)).color(p.faint),
                                    ),
                                );
                                ui.vertical(|ui| {
                                    if !e.heard.is_empty() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&e.heard)
                                                    .font(regular(13.0))
                                                    .color(p.sub),
                                            )
                                            .wrap(),
                                        );
                                    }
                                    if !e.translated.is_empty() {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&e.translated)
                                                    .font(regular(15.5))
                                                    .color(p.text),
                                            )
                                            .wrap(),
                                        );
                                    }
                                });
                            });
                        }
                    });
            });
    }

    /// Coût estimé de la séance avec l'interprète en ligne.
    fn gemini_cost(&self) -> Option<String> {
        let flow = &self.incoming;
        let gemini = self.cfg.incoming.flow.engine == EngineKind::Gemini;
        (gemini && flow.tokens.0 > 0).then(|| {
            let cost = flow.tokens.0 as f64 * super::PRICE_INPUT / 1e6
                + flow.tokens.1 as f64 * super::PRICE_OUTPUT / 1e6;
            tr(
                format!("environ {} $", number(cost, 3)),
                format!("about ${}", number(cost, 3)),
                format!("约 {} 美元", number(cost, 3)),
            )
        })
    }

    /// Où en est la traduction, en une ligne (à droite de « En direct »).
    fn live_state(&self) -> Option<String> {
        let flow = &self.incoming;
        if flow.restart_pending || flow.changed_since.is_some() {
            return Some(
                tr(
                    "Redémarrage avec le changement…",
                    "Restarting with the change…",
                    "正在按更改重新启动…",
                )
                .into(),
            );
        }
        if !flow.running() {
            return None;
        }
        if matches!(flow.status, Some(EngineStatus::Connecting) | None) {
            let local = self.cfg.incoming.flow.engine == EngineKind::Local;
            return Some(if local {
                tr(
                    "Chargement des modèles…",
                    "Loading the models…",
                    "正在加载模型…",
                )
                .into()
            } else {
                tr("Connexion…", "Connecting…", "正在连接…").into()
            });
        }
        if let Some(FlowStats::Incoming(stats)) = &flow.stats
            && stats.app_streams.load(std::sync::atomic::Ordering::Relaxed) == 0
        {
            let app = self.chosen_app().unwrap_or_default();
            return Some(tr(
                format!("En attente du son de {app}"),
                format!("Waiting for sound from {app}"),
                format!("正在等待 {app} 的声音"),
            ));
        }
        let delay = flow.offsets.as_ref().and_then(|o| o.percentile(0.5))?;
        let secs = number(delay.as_secs_f64(), 1);
        Some(tr(
            format!("Traduction environ {secs} s après la parole"),
            format!("Translation about {secs} s after speech"),
            format!("译文比原声晚约 {secs} 秒"),
        ))
    }
}

/// Ce qui part en ligne, d'après les étapes qui servent.
fn privacy(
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
        return (
            icons::CLOUD,
            p.cloud,
            tr(
                format!("Le son de l'appli est envoyé à {to} pendant la traduction."),
                format!("The app's sound is sent to {to} while translating."),
                format!("翻译期间，应用声音会发送到 {to}。"),
            ),
        );
    }
    if let Some(to) = online(&[Slot::Translate, Slot::Voice]) {
        return (
            icons::CLOUD,
            p.cloud,
            tr(
                format!("Le texte entendu est envoyé à {to} ; le son reste ici."),
                format!("The text heard is sent to {to}; the sound stays here."),
                format!("识别出的文字会发送到 {to}；声音保留在本机。"),
            ),
        );
    }
    (
        icons::SHIELD_CHECK,
        p.local,
        tr(
            "Tout se passe sur cet ordinateur : rien n'est envoyé.",
            "Everything runs on this computer: nothing is sent.",
            "全部在本机处理，不会发送任何内容。",
        )
        .to_owned(),
    )
}

/// Ce qui empêche de démarrer, dit à l'utilisateur.
fn issue_text(issue: &Issue) -> String {
    match issue {
        Issue::NoAppSelected => tr(
            "Choisissez l'appli à traduire : cliquez sur « Appli ».",
            "Pick the app to translate: click “App”.",
            "请选择要翻译的应用：点击“应用”。",
        )
        .into(),
        Issue::CapturingOwnProcess => tr(
            "voxbridge ne peut pas traduire son propre son.",
            "voxbridge can't translate its own sound.",
            "voxbridge 不能翻译自己的声音。",
        )
        .into(),
        Issue::GeminiKeyMissing { .. } => tr(
            "L'interprète en ligne demande une clé Gemini.",
            "The online interpreter needs a Gemini key.",
            "在线口译需要 Gemini 密钥。",
        )
        .into(),
        Issue::LocalTargetUnsupported(lang) => {
            let name = languages::lang_name(lang);
            tr(
                format!(
                    "La voix locale ne parle pas {name} : choisissez l'anglais, le français, l'allemand, l'espagnol, l'italien, le portugais ou le néerlandais."
                ),
                format!(
                    "The local voice doesn't speak {name}: pick English, French, German, Spanish, Italian, Portuguese or Dutch."
                ),
                format!(
                    "本地语音不支持{name}：请选择英语、法语、德语、西班牙语、意大利语、葡萄牙语或荷兰语。"
                ),
            )
        }
        Issue::LocalVoiceFrenchOnly(lang) => {
            let name = languages::lang_name(lang);
            tr(
                format!("La voix siwis ne lit que le français : choisissez Pocket pour {name}."),
                format!("The siwis voice only reads French: pick Pocket for {name}."),
                format!("siwis 语音只能朗读法语：{name}请选择 Pocket。"),
            )
        }
        Issue::LocalListenNeedsLanguage(engine) => tr(
            format!(
                "{engine} ne reconnaît pas la langue de lui-même : choisissez la langue entendue (« De »)."
            ),
            format!(
                "{engine} doesn't recognise the language by itself: pick the language heard (“From”)."
            ),
            format!("{engine} 无法自动识别语言：请选择所听到的语言（“从”）。"),
        ),
        Issue::LocalListenLanguage(engine, lang) => {
            let name = languages::lang_name(lang);
            tr(
                format!("{engine} ne reconnaît pas {name}."),
                format!("{engine} doesn't recognise {name}."),
                format!("{engine} 无法识别{name}。"),
            )
        }
        Issue::UnsupportedPair { from, target, .. } => {
            let target = languages::lang_name(target);
            tr(
                format!("Traduction de « {from} » vers {target} non prise en charge."),
                format!("Translation from “{from}” into {target} isn't supported."),
                format!("不支持从“{from}”译成{target}。"),
            )
        }
        Issue::InvalidLang { code, .. } => tr(
            format!("Langue inconnue : « {code} »."),
            format!("Unknown language: “{code}”."),
            format!("未知语言：“{code}”。"),
        ),
        Issue::DuckingLevelOutOfRange(_) => tr(
            "Niveau de l'original hors limites.",
            "Original level out of range.",
            "原声音量超出范围。",
        )
        .into(),
        Issue::LocalMissing(what) => what.clone(),
        // Propres à « Ma voix » : sans objet ici.
        Issue::NoFlowEnabled
        | Issue::HibikiOnIncoming
        | Issue::HibikiWeightsMissing { .. }
        | Issue::HibikiCfgOutOfRange(_)
        | Issue::OutgoingMicIsVirtual
        | Issue::BothFlowsOnGemini
        | Issue::LocalOnOutgoing => issue.to_string(),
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

/// Fenêtre étroite : une étape par rangée.
fn paint_row(ui: &Ui, rect: Rect, tile: &Tile, hovered: bool, open: bool) {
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
        rect.left_center() + vec2(14.0, 0.0),
        Align2::LEFT_CENTER,
        format!("{}  {}", tile.icon, tile.stage),
        semibold(12.5),
        p.sub,
    );
    let text_x = rect.left() + 130.0;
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

#[cfg(test)]
mod tests {
    use super::*;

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
        ];
        for issue in issues {
            let text = issue_text(&issue);
            assert!(!text.contains("flux entrant"), "{text}");
            assert!(!text.is_empty());
        }
    }

    /// Un choix fait dans une liste s'écrit dans la configuration et se
    /// relit tel quel (Cohere à l'écoute, siwis à la voix).
    #[test]
    fn a_choice_is_written_and_read_back() {
        use voxbridge_core::config::{AppConfig, LocalAsr, LocalVoice};
        let mut cfg = AppConfig::default();
        let (steps, _) = catalog::switch(
            ACTIVITY,
            &catalog::from_config(&cfg, ACTIVITY),
            Slot::Interpret,
            false,
        );
        catalog::apply(&mut cfg, ACTIVITY, &steps).unwrap();
        assert_eq!(cfg.incoming.flow.engine, EngineKind::Local);
        for (slot, engine) in [
            (Slot::Listen, EngineId::Cohere),
            (Slot::Voice, EngineId::Siwis),
        ] {
            let chain = catalog::from_config(&cfg, ACTIVITY);
            let (next, _) = catalog::choose(ACTIVITY, &chain, slot, Pick::engine(engine.clone()));
            catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
            let read = catalog::from_config(&cfg, ACTIVITY);
            assert_eq!(read.on(slot).map(|s| &s.pick.engine), Some(&engine));
        }
        assert_eq!(cfg.incoming.local_asr, LocalAsr::Cohere);
        assert_eq!(cfg.incoming.local_reader, LocalVoice::Siwis);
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
