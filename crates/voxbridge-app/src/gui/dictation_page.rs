//! Page « Dictée » : maintenir le raccourci, parler, relâcher ; le texte
//! s'écrit là où se trouve le curseur. La chaîne (micro, écoute, correction,
//! fenêtre active), ce que GNOME demande une fois, et un essai sans frappe.
//! Le service lui-même : [`super::dictation`].

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Sense, Ui, vec2};
use voxbridge_core::catalog::{
    self, Activity, Availability, DICTATION_TARGET, EngineId, Pick, Slot,
};
use voxbridge_core::config::LocalAsr;
use voxbridge_core::offers::State;

use super::VoxApp;
use super::chain::{ChainState, Need, Part, SearchedList, Tile, TileKind, relay_search_hint};
use super::dictation::Phase;
use super::languages;
use super::local_models::LocalModel;
use crate::dictation::{
    CorrectionResult, DictationSettings, Listener, Outcome, Skip, TranslationResult, launcher,
    portal,
};
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Dictation;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;
/// Touches proposées à GNOME (tests : telles qu'il les rend).
#[cfg(test)]
const DEFAULT_KEYS: &str = "Ctrl+Alt+Espace";

/// Touches proposées à GNOME tant qu'il n'a rien répondu, dans la langue de
/// l'interface.
pub(super) fn default_keys() -> &'static str {
    tr!("Ctrl+Alt+Espace", "Ctrl+Alt+Space", "Ctrl+Alt+空格")
}
/// Bornes de l'attente de la correction (s).
const CORRECTION_TIMEOUT: std::ops::RangeInclusive<f32> = 1.0..=15.0;

/// Ce dont dépend un raccourci global sous GNOME, lu à cette image.
#[derive(Debug, Clone, Default)]
pub(super) struct SetupInputs {
    pub(super) installed: bool,
    pub(super) up_to_date: bool,
    pub(super) from_menu: bool,
    /// Le raccourci est demandé (dictée activée, assistant démarré).
    pub(super) wanted: bool,
    /// Réponse de GNOME : les touches données, s'il en a donné.
    pub(super) answered: Option<Option<String>>,
    /// Raccourcis refusés en bloc, et pourquoi.
    pub(super) refused: Option<String>,
    /// Autorisation de frappe accordée (`None` : sans objet).
    pub(super) typing: Option<bool>,
}

/// Une ligne de la mise en route d'un raccourci.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SetupItem {
    InstallLauncher,
    UpdateLauncher,
    ReopenFromMenu,
    /// Raccourci prêt, avec ses touches.
    Keys(String),
    /// Pas encore déclaré : il le sera quand il servira.
    KeysLater,
    /// Déclaré, GNOME n'a pas encore répondu.
    KeysWaiting,
    KeysRefused(Option<String>),
    Typing(bool),
}

/// Où en est une ligne de la mise en route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Done,
    /// À faire par vous.
    Todo,
    /// Rien à faire pour l'instant (le raccourci viendra à l'activation).
    Later,
}

impl SetupItem {
    pub(super) fn status(&self) -> Status {
        match self {
            SetupItem::Keys(_) | SetupItem::Typing(true) => Status::Done,
            SetupItem::KeysLater | SetupItem::KeysWaiting => Status::Later,
            _ => Status::Todo,
        }
    }
}

/// Ce qu'il reste à faire (ou ce qui est prêt), dans l'ordre où le faire.
pub(super) fn setup_items(i: &SetupInputs) -> Vec<SetupItem> {
    let mut items = Vec::new();
    if !i.installed {
        items.push(SetupItem::InstallLauncher);
    } else {
        if !i.up_to_date {
            items.push(SetupItem::UpdateLauncher);
        }
        items.push(if !i.from_menu {
            SetupItem::ReopenFromMenu
        } else if !i.wanted {
            SetupItem::KeysLater
        } else if let Some(why) = &i.refused {
            SetupItem::KeysRefused(Some(why.clone()))
        } else {
            match &i.answered {
                None => SetupItem::KeysWaiting,
                Some(Some(keys)) => SetupItem::Keys(keys.clone()),
                Some(None) => SetupItem::KeysRefused(None),
            }
        });
    }
    if let Some(granted) = i.typing {
        items.push(SetupItem::Typing(granted));
    }
    items
}

impl VoxApp {
    /// La dictée telle que sa chaîne la fait tourner.
    fn dictation_settings(&self) -> DictationSettings {
        DictationSettings::new(&self.cfg, &self.chain(ACTIVITY))
    }

    /// La page entière.
    pub(super) fn dictation_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Micros, lanceur et autorisation se relisent d'eux-mêmes.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let enabled = self.cfg.dictation.enabled;
        // Liaisons « en marche » seulement pendant une dictée : le micro ne
        // s'ouvre qu'à l'appui.
        let mut cs = self.registry_state(ACTIVITY, false, enabled && self.dictation.dictating());
        if self.mic_unplugged(self.cfg.dictation.mic.as_ref()) {
            cs.block(
                tr!(
                    "Le micro choisi n'est pas branché : rebranchez-le, ou choisissez-en un autre dans « Micro ».",
                    "The chosen microphone isn't plugged in: plug it back in, or pick another one in “Microphone”.",
                    "所选麦克风未连接：请重新连接，或在“麦克风”中选择其他设备。",
                )
                .to_owned(),
            );
        }
        let keys = self.dictation_keys();
        let title = (
            ACTIVITY.title(),
            tr!(
                format!(
                    "Maintenez {keys}, parlez, relâchez : le texte s'écrit là où se trouve le curseur."
                ),
                format!("Hold {keys}, speak, let go: the text is written where the cursor is."),
                format!("按住 {keys}，说话，松开：文字会写在光标所在处。"),
            ),
        );
        let blocked = cs.blocked;
        self.page_title(ui, ACTIVITY, (title.0, &title.1), 280.0, |app, ui| {
            app.dictation_switch(ui, blocked);
        });
        ui.add_space(22.0);
        // Une dictée en cours garde ses réglages jusqu'au bout.
        let dictating = self.dictation.dictating();
        ui.add_enabled_ui(!dictating, |ui| {
            self.dictation_language(ui);
            ui.add_space(14.0);
            let tiles = self.dictation_tiles(&cs);
            self.draw_chain(ui, &cs, &tiles, VoxApp::dictation_list);
        });
        ui.add_space(12.0);
        self.dictation_status(ui, ctx, &cs);
        self.setup_section(ui);
        self.trial_section(ui);
    }

    /// Touches du raccourci de la dictée : celles que GNOME a données, sinon
    /// celles qu'on lui propose.
    fn dictation_keys(&self) -> String {
        if dev_setup() {
            return default_keys().to_owned();
        }
        self.shortcut_state()
            .triggers
            .and_then(|t| t.dictation)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| default_keys().to_owned())
    }

    // ---- En-tête ----

    /// Activer / Désactiver, et où en est le service.
    fn dictation_switch(&mut self, ui: &mut Ui, blocked: bool) {
        let p = pal();
        if !self.cfg.dictation.enabled {
            let on = kit::button(
                ui,
                icons::POWER,
                tr!("Activer", "Turn on", "开启"),
                Button::Primary,
                !blocked,
            )
            .on_disabled_hover_text(tr!(
                "Ce qui manque est dit sous la chaîne.",
                "What's missing is shown under the chain.",
                "缺少的内容显示在流程下方。",
            ));
            if on.clicked() {
                self.cfg.dictation.enabled = true;
            }
            return;
        }
        let off = kit::button(
            ui,
            icons::POWER,
            tr!("Désactiver", "Turn off", "关闭"),
            Button::Stop,
            true,
        );
        if off.clicked() {
            self.cfg.dictation.enabled = false;
        }
        ui.add_space(10.0);
        let (color, text) = match self.dictation.phase {
            Phase::Loading => (p.warn, tr!("Chargement…", "Loading…", "正在加载…")),
            Phase::Ready => (p.local, tr!("Prête", "Ready", "就绪")),
            Phase::Listening => (p.live, tr!("Écoute", "Listening", "正在听")),
            Phase::Transcribing => (
                p.primary,
                tr!("Transcription…", "Transcribing…", "正在转写…"),
            ),
            Phase::Correcting => (p.primary, tr!("Correction…", "Correcting…", "正在纠正…")),
            Phase::Translating => (p.primary, tr!("Traduction…", "Translating…", "正在翻译…")),
            Phase::Unavailable => (p.warn, tr!("Indisponible", "Unavailable", "不可用")),
        };
        ui.label(RichText::new(text).font(semibold(14.0)).color(color));
        let (r, _) = ui.allocate_exact_size(vec2(10.0, 20.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, color);
    }

    // ---- Langue ----

    fn dictation_language(&mut self, ui: &mut Ui) {
        let p = pal();
        let s = self.dictation_settings();
        let local = s.listen.as_ref().and_then(Listener::local);
        let d = &mut self.cfg.dictation;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(tr!("Je parle", "I speak", "我说"))
                    .font(regular(13.5))
                    .color(p.sub),
            );
            ui.allocate_ui(vec2(LANG_W, 30.0), |ui| {
                languages::speech_lang_combo(
                    ui,
                    "dictee_langue",
                    &mut d.language,
                    local.as_slice(),
                );
            });
        });
        // Le relais ne sert que derrière un moteur en ligne : il doit
        // connaître la langue.
        if let Some(relay) = local_relay(&s)
            && relay.language(&d.language).is_none()
        {
            ui.add_space(6.0);
            let name = relay.name();
            kit::hint(
                ui,
                &if d.language.is_auto() {
                    tr!(
                        format!(
                            "{name} ne reconnaît pas la langue de lui-même : choisissez-la pour qu'il prenne le relais."
                        ),
                        format!(
                            "{name} doesn't recognise the language by itself: pick it so it can take over."
                        ),
                        format!("{name} 无法自动识别语言：请选择语言，以便它接替。"),
                    )
                } else {
                    tr!(
                        format!(
                            "{name} ne connaît pas cette langue : il ne prendra pas le relais."
                        ),
                        format!("{name} doesn't know this language: it won't take over."),
                        format!("{name} 不支持该语言：它不会接替。"),
                    )
                },
            );
        }
    }

    // ---- La chaîne ----

    fn dictation_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = vec![self.mic_tile(self.cfg.dictation.mic.as_ref())];
        let mut engines = self.engine_tiles(cs);
        let s = self.dictation_settings();
        for tile in &mut engines {
            if tile.kind == TileKind::Engine(Slot::Listen)
                && let Some(relay) = s.relays.first()
            {
                let name = relay.name();
                tile.detail = if relay.local().is_some() {
                    tr!(
                        format!("Relais : {name}, sur cet ordinateur."),
                        format!("Backup: {name}, on this computer."),
                        format!("备用：本机的 {name}。"),
                    )
                } else {
                    tr!(
                        format!("Relais : {name}."),
                        format!("Backup: {name}."),
                        format!("备用：{name}。"),
                    )
                };
            }
        }
        // Une étape facultative éteinte reste à sa place, pour la rallumer.
        for &slot in ACTIVITY.slots() {
            let kind = TileKind::Engine(slot);
            match engines.iter().position(|t| t.kind == kind) {
                Some(i) => tiles.push(engines.remove(i)),
                None if ACTIVITY.can_turn_off(slot) => tiles.push(off_tile(slot)),
                None => {}
            }
        }
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::CURSOR_TEXT,
            stage: tr!("Écrit dans", "Written into", "写入").into(),
            name: tr!("La fenêtre active", "The active window", "当前窗口").into(),
            detail: tr!(
                "Là où se trouve le curseur.",
                "Where the cursor is.",
                "光标所在处。",
            )
            .into(),
            badge: None,
            wanting: false,
        });
        tiles
    }

    /// Listes des extrémités, et ce qui s'ajoute à celles des moteurs.
    fn dictation_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        match (kind, part) {
            (TileKind::Engine(Slot::Correct), Part::Top) => self.step_switch(
                ui,
                Slot::Correct,
                tr!(
                    "Orthographe, accords et ponctuation revus avant d'être écrits. Relisez : un mot mal reconnu peut devenir un autre mot plausible.",
                    "Spelling, agreement and punctuation checked before writing. Read it over: a misheard word can become another plausible one.",
                    "写出前检查拼写、语法和标点。请复读：听错的词可能被改成另一个看似合理的词。",
                ),
            ),
            (TileKind::Engine(Slot::Translate), Part::Top) => {
                self.step_switch(
                    ui,
                    Slot::Translate,
                    tr!(
                        "Le texte est traduit en anglais sur cet ordinateur avant d'être écrit. La traduction suit les mots de près : un mot mal reconnu peut changer le sens, relisez avant d'envoyer.",
                        "The text is translated into English on this computer before being written. The translation stays close to the words: a misheard word can change the meaning, read it over before sending.",
                        "写出前在本机将文字译成英语。译文贴近原文：识别错误的词可能改变意思，发送前请复读。",
                    ),
                );
                if self.cfg.dictation.language.primary() == DICTATION_TARGET {
                    kit::list_note(
                        ui,
                        tr!(
                            "Vous dictez déjà en anglais : rien à traduire.",
                            "You already dictate in English: nothing to translate.",
                            "你已在用英语听写：无需翻译。",
                        ),
                    );
                }
            }
            (_, Part::Top) => {}
            (TileKind::Source, _) => self.mic_list(
                ui,
                tr!(
                    "Ouvert seulement pendant l'appui.",
                    "Only open while you hold the keys.",
                    "只在按住按键时打开。",
                ),
                |cfg| &mut cfg.dictation.mic,
            ),
            (TileKind::Engine(Slot::Listen), _) => self.listen_options(ui),
            (TileKind::Engine(Slot::Correct), _) => self.correction_wait(ui),
            (TileKind::Output, _) => self.output_help(ui),
            _ => {}
        }
    }

    /// Sous la liste de l'écoute : la forme du texte (Gemini) et le relais
    /// (écoute en ligne), ou comment bien commencer (Nemotron).
    fn listen_options(&mut self, ui: &mut Ui) {
        let listen = self.dictation_settings().listen;
        match &listen {
            Some(Listener::Gemini(_)) => {
                ui.add_space(6.0);
                kit::list_label(ui, tr!("Texte écrit", "Written text", "写出的文字"));
                let smart = &mut self.cfg.dictation.smart;
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(10, 2))
                    .show(ui, |ui| {
                        kit::segmented(
                            ui,
                            smart,
                            &[
                                (false, tr!("Mot à mot", "Word for word", "逐字")),
                                (true, tr!("Mis en forme", "Tidied up", "整理后")),
                            ],
                        );
                    });
                kit::list_note(
                    ui,
                    if *smart {
                        tr!(
                            "Hésitations retirées, ponctuation et nombres soignés.",
                            "Hesitations removed, punctuation and numbers tidied.",
                            "去掉犹豫词，整理标点和数字。",
                        )
                    } else {
                        tr!(
                            "Ce qui est dit, tel quel.",
                            "What is said, as is.",
                            "按原话写出。",
                        )
                    },
                );
                self.relay_rows(ui, "Gemini", true);
            }
            Some(Listener::Service(s)) => self.relay_rows(ui, &s.name, false),
            Some(Listener::Local(LocalAsr::Nemotron)) => {
                ui.add_space(6.0);
                kit::list_note(
                    ui,
                    tr!(
                        "Commencez à parler un instant après l'appui : le premier mot peut se perdre.",
                        "Start speaking a moment after pressing: the first word can get lost.",
                        "按下后稍等片刻再开始说话：第一个词可能会丢失。",
                    ),
                );
            }
            _ => {}
        }
    }

    /// Relais de l'écoute en ligne `name` : aucun, un moteur de cet
    /// ordinateur, ou le modèle d'écoute d'un service (l'énoncé entier).
    /// Derrière Gemini (`gemini`), il écoute aussi à sa place sans clé.
    fn relay_rows(&mut self, ui: &mut Ui, name: &str, gemini: bool) {
        ui.add_space(6.0);
        kit::list_label(
            ui,
            &tr!(
                format!("Relais si {name} ne répond pas"),
                format!("Backup if {name} doesn't answer"),
                format!("{name} 无响应时的备用"),
            ),
        );
        let cs = self.registry_state(ACTIVITY, false, false);
        let chain = self.chain(ACTIVITY);
        let step = chain.step(Slot::Listen);
        let current = step.and_then(|s| s.backups.first()).cloned();
        let listening = step.map(|s| s.pick.clone());
        let mut chosen: Option<Option<Pick>> = None;
        if kit::choice(
            ui,
            current.is_none(),
            tr!("Aucun", "None", "无"),
            tr!(
                "Rien n'est écrit ; un message le dit.",
                "Nothing is written; a message says so.",
                "不写出任何内容，并显示提示。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            chosen = Some(None);
        }
        // Les moteurs de cet ordinateur, puis les modèles d'écoute des
        // services (Gemini n'écoute qu'en direct : pas en relais), chacun
        // avec « utilisable ». Le relais en place reste montré, grisé, s'il
        // ne l'est plus (clé retirée, service retiré).
        let mut relays: Vec<(Pick, bool)> = [LocalAsr::Nemotron, LocalAsr::Cohere]
            .map(|r| (Pick::engine(r.into()), true))
            .into();
        relays.extend(
            cs.offers(Slot::Listen)
                .into_iter()
                .filter(|o| matches!(o.pick.engine, EngineId::Service(_)))
                .map(|o| (o.pick, super::chain::selectable(&o.availability))),
        );
        if let Some(c) = &current
            && !relays.iter().any(|(r, _)| r.same_choice(c))
        {
            relays.push((c.clone(), false));
        }
        let is_current = |relay: &Pick| current.as_ref().is_some_and(|c| c.same_choice(relay));
        relays.retain(|(relay, usable)| {
            (*usable || is_current(relay))
                && !listening.as_ref().is_some_and(|l| l.same_choice(relay))
        });
        // Un service peut écouter avec des dizaines de modèles.
        let list = SearchedList {
            key: "relais_dictee",
            hint: relay_search_hint(),
            none: tr!(
                "Aucun relais ne correspond.",
                "No backup matches.",
                "没有匹配的备用。",
            ),
            height: 180.0,
        };
        let relays: Vec<(Pick, bool, String, String)> = relays
            .into_iter()
            .map(|(relay, usable)| {
                let name = self.pick_name(&relay);
                let searched = self.searched(&relay);
                (relay, usable, name, searched)
            })
            .collect();
        let clicked = list.show(
            ui,
            &relays,
            |(.., searched)| searched.clone(),
            |ui, (relay, usable, name, _)| {
                let selected = is_current(relay);
                let badge = self.pick_badge(&cs, Slot::Listen, relay);
                let detail = match relay.engine.local_asr() {
                    Some(LocalAsr::Nemotron) => tr!("Le plus rapide.", "The fastest.", "最快。"),
                    Some(LocalAsr::Cohere) => tr!(
                        "Plus juste, plus de mémoire.",
                        "More accurate, more memory.",
                        "更准确，占用更多内存。",
                    ),
                    None => tr!(
                        "L'énoncé entier, envoyé au relâchement.",
                        "The whole utterance, sent on release.",
                        "松开后发送整段话。",
                    ),
                };
                let row = kit::choice(ui, selected, name, detail, badge.as_ref(), None, *usable);
                (row, selected)
            },
        );
        if let Some((relay, ..)) = clicked {
            chosen = Some(Some(relay.clone()));
        }
        if let Some(relay) = chosen {
            let mut chain = chain.clone();
            if let Some(step) = chain.steps.iter_mut().find(|s| s.slot == Slot::Listen) {
                step.backups = relay.into_iter().collect();
            }
            self.apply_chain(ACTIVITY, &chain, &[]);
        }
        kit::list_note(
            ui,
            if gemini {
                tr!(
                    "Reprend l'énoncé au premier échec ; sans clé Gemini, écoute dès le départ.",
                    "Takes over the utterance at the first failure; without a Gemini key, listens from the start.",
                    "首次出错时接手这段话；没有 Gemini 密钥时从一开始就由它听写。",
                )
            } else {
                tr!(
                    "Reprend l'énoncé au premier échec.",
                    "Takes over the utterance at the first failure.",
                    "首次出错时接手这段话。",
                )
            },
        );
    }

    /// En tête de la liste d'une étape facultative : l'allumer ou l'éteindre.
    fn step_switch(&mut self, ui: &mut Ui, slot: Slot, what: &str) {
        let chain = self.chain(ACTIVITY);
        let on = chain.on(slot).is_some();
        if kit::check(ui, on, tr!("Allumée", "On", "开启"), what, true).clicked() {
            let (next, changes) = catalog::switch(ACTIVITY, &chain, slot, !on);
            self.apply_chain(ACTIVITY, &next, &changes);
        }
        ui.add_space(4.0);
    }

    /// Sous la liste de la correction : combien l'attendre.
    fn correction_wait(&mut self, ui: &mut Ui) {
        if self.dictation_settings().correction.is_none() {
            return;
        }
        let p = pal();
        ui.add_space(8.0);
        let d = &mut self.cfg.dictation;
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("Attente maximale", "Longest wait", "最长等待"))
                            .font(regular(13.5))
                            .color(p.text),
                    );
                    let mut seconds = d.correction_timeout_ms as f32 / 1000.0;
                    ui.spacing_mut().slider_width = 150.0;
                    let slider = egui::Slider::new(&mut seconds, CORRECTION_TIMEOUT)
                        .step_by(0.5)
                        .custom_formatter(|v, _| format!("{} s", number(v, 1)))
                        .custom_parser(i18n::parse_number);
                    if ui.add(slider).changed() {
                        d.correction_timeout_ms = (seconds * 1000.0).round() as u32;
                    }
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(tr!(
                            "Au-delà, le texte est écrit tel que reconnu.",
                            "Past that, the text is written as recognised.",
                            "超过此时间，文字按识别结果写出。",
                        ))
                        .font(regular(12.8))
                        .color(p.sub),
                    )
                    .wrap(),
                );
            });
    }

    /// La fenêtre active : comment le texte y arrive.
    fn output_help(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr!("La fenêtre active", "The active window", "当前窗口"),
            tr!(
                "Le texte s'écrit là où se trouve le curseur, comme au clavier.",
                "The text is written where the cursor is, as if typed.",
                "文字像键盘输入一样写在光标所在处。",
            ),
        );
        let p = pal();
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for text in [
                    tr!(
                        "Cliquez d'abord là où le texte doit aller, puis maintenez le raccourci.",
                        "First click where the text should go, then hold the shortcut.",
                        "先点击文字要写入的位置，再按住快捷键。",
                    ),
                    tr!(
                        "Les caractères que la disposition du clavier n'a pas ne sont pas écrits ; la page les signale.",
                        "Characters the keyboard layout lacks aren't written; the page points them out.",
                        "键盘布局中没有的字符不会写出，页面会提示。",
                    ),
                ] {
                    ui.add(
                        egui::Label::new(RichText::new(text).font(regular(13.5)).color(p.text))
                            .wrap(),
                    );
                }
            });
    }

    /// Sous la chaîne : téléchargements, clé, correction, ce qui part en
    /// ligne ; puis les messages du service.
    fn dictation_status(&mut self, ui: &mut Ui, ctx: &egui::Context, cs: &ChainState) {
        let p = pal();
        // Ce qui partira une fois la dictée activée, pas seulement maintenant.
        let enabled = self.cfg.dictation.enabled;
        self.cfg.dictation.enabled = true;
        self.chain_status(ui, ctx, cs);
        self.cfg.dictation.enabled = enabled;
        // Correction allumée mais impossible : le texte part tel quel.
        if let Some((why, no_key)) = self.correction_problem(cs) {
            ui.add_space(6.0);
            kit::callout(ui, p.warn, &why);
            if let Some(pick) = no_key {
                ui.add_space(6.0);
                self.add_key_button(ui, Some(&pick));
            }
        }
        // Traduction allumée mais impossible : le texte part sans elle.
        self.translation_status(ui, ctx, cs);
        let relay = self.relay_missing();
        if !relay.is_empty() {
            ui.add_space(8.0);
            self.download_box(ui, ctx, &relay, Need::Relay);
        }
        let d = &self.dictation;
        if let Some(e) = &d.error {
            ui.add_space(8.0);
            kit::callout(ui, p.warn, e);
        }
        if let Some(n) = &d.notice {
            ui.add_space(8.0);
            kit::callout(ui, p.sub, n);
        }
    }

    /// Pourquoi la correction allumée ne servira pas, s'il y a lieu, et son
    /// choix quand c'est faute de clé.
    fn correction_problem(&mut self, cs: &ChainState) -> Option<(String, Option<Pick>)> {
        let step = cs.chain.on(Slot::Correct)?;
        let state = cs.availability(Slot::Correct, &step.pick);
        if state.usable() {
            return None;
        }
        let no_key = matches!(state, Availability::Model(State::NoKey)).then(|| step.pick.clone());
        let reason = match &state {
            Availability::Model(s) => super::chain::state_text(s),
            Availability::Language => tr!(
                "pas dans cette langue",
                "not in this language",
                "不支持此语言",
            )
            .into(),
            _ => String::new(),
        };
        let reason = if reason.is_empty() {
            tr!("indisponible", "unavailable", "不可用").into()
        } else {
            reason
        };
        let name = self.pick_name(&step.pick);
        let text = tr!(
            format!(
                "{name} ne peut pas corriger ({reason}) : le texte sera écrit tel que reconnu."
            ),
            format!("{name} can't correct ({reason}): the text will be written as recognised."),
            format!("{name} 无法纠正（{reason}）：文字将按识别结果写出。"),
        );
        Some((text, no_key))
    }

    /// Ce qui manque à la traduction allumée : un téléchargement, ou
    /// pourquoi elle ne se fera pas.
    fn translation_status(&mut self, ui: &mut Ui, ctx: &egui::Context, cs: &ChainState) {
        let Some(step) = cs.chain.on(Slot::Translate) else {
            return;
        };
        let state = cs.availability(Slot::Translate, &step.pick);
        if state.usable() {
            return;
        }
        if matches!(state, Availability::Download(_)) {
            let missing = self.missing_models(ACTIVITY, std::slice::from_ref(step), &[state]);
            if !missing.is_empty() {
                ui.add_space(8.0);
                self.download_box(ui, ctx, &missing, Need::Translation);
            }
            return;
        }
        let name = self.pick_name(&step.pick);
        ui.add_space(6.0);
        kit::callout(
            ui,
            pal().warn,
            &tr!(
                format!("{name} ne peut pas traduire ici : le texte sera écrit sans traduction."),
                format!("{name} can't translate here: the text will be written untranslated."),
                format!("{name} 无法在此翻译：文字将不经翻译写出。"),
            ),
        );
    }

    /// Modèles du relais choisi qui manquent (écoute en ligne).
    fn relay_missing(&mut self) -> Vec<LocalModel> {
        let Some(relay) = local_relay(&self.dictation_settings()) else {
            return Vec::new();
        };
        let langs = voxbridge_core::catalog::langs(&self.cfg, ACTIVITY);
        let hibiki = self.cfg.hibiki.weights;
        let mut out = Vec::new();
        for (part, _) in EngineId::from(relay).parts(ACTIVITY, &langs, hibiki) {
            for model in LocalModel::of_part(part) {
                if !out.contains(&model) && !self.local_model_present(model) {
                    out.push(model);
                }
            }
        }
        out
    }

    // ---- Mise en route ----

    fn setup_inputs(&self) -> SetupInputs {
        if dev_setup() {
            return SetupInputs {
                installed: true,
                up_to_date: true,
                from_menu: true,
                wanted: self.cfg.dictation.enabled,
                answered: Some(Some(default_keys().to_owned())),
                refused: None,
                typing: Some(true),
            };
        }
        let state = self.shortcut_state();
        SetupInputs {
            installed: launcher::installed(),
            up_to_date: launcher::up_to_date(),
            from_menu: launcher::in_app_scope(),
            wanted: self.cfg.dictation.enabled,
            answered: state
                .triggers
                .map(|t| t.dictation.filter(|k| !k.is_empty())),
            refused: state.error,
            typing: Some(portal::authorized()),
        }
    }

    /// Ce que GNOME demande une fois : le lanceur, le raccourci, la frappe.
    fn setup_section(&mut self, ui: &mut Ui) {
        let items = setup_items(&self.setup_inputs());
        let todo = items.iter().filter(|i| i.status() == Status::Todo).count();
        ui.add_space(26.0);
        let sub = if todo == 0 {
            tr!("Tout est prêt.", "Everything is ready.", "一切就绪。").to_owned()
        } else {
            tr!(
                "Ce que GNOME demande une fois, avant la première dictée.",
                "What GNOME asks for once, before the first dictation.",
                "首次听写前，GNOME 需要的一次性设置。",
            )
            .to_owned()
        };
        section(
            ui,
            tr!("Raccourci et frappe", "Shortcut and typing", "快捷键与输入"),
            &sub,
        );
        ui.add_space(12.0);
        kit::group(ui, |ui| {
            for (n, item) in items.iter().enumerate() {
                if n > 0 {
                    kit::divider(ui);
                }
                self.setup_row(ui, item);
            }
        });
        match &self.dictation.launcher_message {
            Some(Ok(m)) => {
                ui.add_space(8.0);
                kit::hint(ui, m);
            }
            Some(Err(e)) => {
                ui.add_space(8.0);
                kit::callout(ui, pal().warn, e);
            }
            None => {}
        }
        if let Some(Err(e)) = &self.dictation.authorization {
            ui.add_space(8.0);
            kit::callout(ui, pal().warn, e);
        }
        if let Some(e) = &self.assistant.settings_error {
            ui.add_space(8.0);
            kit::hint(ui, e);
        }
    }

    fn setup_row(&mut self, ui: &mut Ui, item: &SetupItem) {
        let (title, sub) = setup_text(item);
        let enabled = self.dictation.running();
        let authorizing = self.dictation.authorizing;
        status_row(ui, item.status(), &title, &sub, 220.0, |ui| match item {
            SetupItem::InstallLauncher | SetupItem::UpdateLauncher => {
                let install = *item == SetupItem::InstallLauncher;
                let label = if install {
                    tr!("Installer le lanceur", "Install the launcher", "安装启动器")
                } else {
                    tr!(
                        "Mettre à jour le lanceur",
                        "Update the launcher",
                        "更新启动器",
                    )
                };
                if kit::button(ui, icons::DOWNLOAD_SIMPLE, label, Button::Quiet, true).clicked() {
                    self.dictation.launcher_message = Some(launcher::install().map(|_| {
                        tr!(
                            "Lanceur prêt : fermez voxbridge et rouvrez-le depuis le menu des applications.",
                            "Launcher ready: close voxbridge and reopen it from the applications menu.",
                            "启动器已就绪：请关闭 voxbridge，然后从应用菜单重新打开。",
                        )
                        .to_owned()
                    }));
                }
            }
            SetupItem::Keys(_) | SetupItem::KeysRefused(_) => {
                self.change_keys_button(ui);
            }
            SetupItem::Typing(granted) => {
                if authorizing {
                    ui.label(
                        RichText::new(tr!(
                            "Répondez à la fenêtre de GNOME…",
                            "Answer GNOME's window…",
                            "请在 GNOME 窗口中回答…",
                        ))
                        .font(regular(13.0))
                        .color(pal().sub),
                    );
                    ui.spinner();
                    return;
                }
                let label = if *granted {
                    tr!("Autoriser de nouveau", "Allow again", "重新授权")
                } else {
                    tr!("Autoriser la frappe", "Allow typing", "允许输入")
                };
                let kind = if *granted {
                    Button::Quiet
                } else {
                    Button::Primary
                };
                let resp = kit::button(ui, icons::KEYBOARD, label, kind, enabled)
                    .on_disabled_hover_text(tr!(
                        "Activez la dictée d'abord.",
                        "Turn dictation on first.",
                        "请先开启听写。",
                    ));
                if resp.clicked() {
                    self.dictation.authorize();
                }
            }
            SetupItem::ReopenFromMenu | SetupItem::KeysLater | SetupItem::KeysWaiting => {}
        });
    }

    /// Ouvre les réglages de GNOME où se changent les touches.
    pub(super) fn change_keys_button(&mut self, ui: &mut Ui) {
        let change = kit::button(
            ui,
            icons::KEYBOARD,
            tr!("Changer les touches", "Change the keys", "更改按键"),
            Button::Quiet,
            true,
        )
        .on_hover_text(tr!(
            "Paramètres de GNOME → Applications → voxbridge → Raccourcis globaux.",
            "GNOME Settings → Apps → voxbridge → Global shortcuts.",
            "GNOME 设置 → 应用 → voxbridge → 全局快捷键。",
        ));
        if change.clicked() {
            self.assistant.settings_error = std::process::Command::new("gnome-control-center")
                .arg("applications")
                .spawn()
                .err()
                .map(|e| format!("gnome-control-center : {e}"));
        }
    }

    // ---- Essai ----

    /// Maintenir un bouton, parler : le texte s'affiche ici, sans frappe.
    fn trial_section(&mut self, ui: &mut Ui) {
        let p = pal();
        ui.add_space(26.0);
        section(
            ui,
            tr!("Essayer", "Try it", "试一试"),
            tr!(
                "Maintenez le bouton et parlez : le texte s'affiche ici, sans être écrit ailleurs.",
                "Hold the button and speak: the text shows up here, without being written anywhere else.",
                "按住按钮说话：文字只显示在这里，不会写到别处。",
            ),
        );
        ui.add_space(12.0);
        kit::group(ui, |ui| {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(18, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.trial_controls(ui);
                    let d = &self.dictation;
                    if let Some(o) = &d.last {
                        ui.add_space(14.0);
                        outcome_view(ui, o);
                    }
                    if let Some(t) = &d.typed {
                        ui.add_space(6.0);
                        let mut text = tr!(
                            format!("Écrit dans la fenêtre active ({} touches).", t.keys),
                            format!("Written into the active window ({} keys).", t.keys),
                            format!("已写入当前窗口（{} 次按键）。", t.keys),
                        );
                        let color = if t.missing.is_empty() {
                            p.sub
                        } else {
                            let chars: String = t.missing.iter().collect();
                            text.push(' ');
                            text.push_str(&tr!(
                                format!("Absents du clavier, non écrits : {chars}"),
                                format!("Not on the keyboard, not written: {chars}"),
                                format!("键盘上没有、未写出：{chars}"),
                            ));
                            p.warn
                        };
                        ui.add(
                            egui::Label::new(RichText::new(text).font(regular(12.8)).color(color))
                                .wrap(),
                        );
                    }
                    if let Some(engine) = &d.engine
                        && self.cfg.dictation.enabled
                        && let Some(listen) = self.dictation_settings().listen
                        && *engine != listen.name()
                    {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr!(
                                format!("Le relais écrit en ce moment : {engine}."),
                                format!("The backup is writing right now: {engine}."),
                                format!("当前由备用引擎写出：{engine}。"),
                            ))
                            .font(regular(12.8))
                            .color(p.sub),
                        );
                    }
                });
        });
    }

    /// Le bouton à maintenir et le niveau du micro.
    fn trial_controls(&mut self, ui: &mut Ui) {
        let p = pal();
        let d = &self.dictation;
        let enabled = self.cfg.dictation.enabled;
        let ready = d.ready() || d.trial_down;
        let listening = d.phase == Phase::Listening;
        let level = d.level;
        ui.horizontal(|ui| {
            let (label, kind) = if self.dictation.trial_down {
                (
                    tr!(
                        "Parlez… relâchez pour finir",
                        "Speak… let go to finish",
                        "请说话…松开结束",
                    ),
                    Button::Stop,
                )
            } else {
                (
                    tr!("Maintenir pour parler", "Hold to speak", "按住说话"),
                    Button::Quiet,
                )
            };
            let resp = kit::hold_button(ui, icons::MICROPHONE, label, kind, ready);
            let down = ready && resp.is_pointer_button_down_on();
            self.dictation.trial_button(down);
            ui.add_space(12.0);
            if listening {
                meter(ui, level);
            } else {
                let text = match (enabled, self.dictation.phase) {
                    (false, _) => tr!(
                        "Activez la dictée pour l'essayer.",
                        "Turn dictation on to try it.",
                        "开启听写后即可试用。",
                    ),
                    (true, Phase::Loading) => tr!(
                        "Chargement du moteur…",
                        "Loading the engine…",
                        "正在加载引擎…",
                    ),
                    (true, Phase::Transcribing) => {
                        tr!("Transcription…", "Transcribing…", "正在转写…")
                    }
                    (true, Phase::Correcting) => tr!("Correction…", "Correcting…", "正在纠正…"),
                    (true, Phase::Translating) => tr!("Traduction…", "Translating…", "正在翻译…"),
                    (true, Phase::Unavailable) => tr!(
                        "Le moteur n'a pas pu démarrer : voir le message plus haut.",
                        "The engine couldn't start: see the message above.",
                        "引擎无法启动：请查看上方的消息。",
                    ),
                    (true, _) => "",
                };
                ui.label(RichText::new(text).font(regular(13.0)).color(p.sub));
            }
        });
    }
}

/// Ce que dit une ligne de la mise en route.
fn setup_text(item: &SetupItem) -> (String, String) {
    let (title, sub) = match item {
        SetupItem::InstallLauncher => (
            tr!(
                "Ajouter voxbridge au menu des applications",
                "Add voxbridge to the applications menu",
                "把 voxbridge 加入应用菜单",
            ),
            tr!(
                "GNOME ne transmet les raccourcis qu'à une appli ouverte depuis son lanceur.",
                "GNOME only passes shortcuts to an app opened from its launcher.",
                "GNOME 只把快捷键传给从启动器打开的应用。",
            ),
        ),
        SetupItem::UpdateLauncher => (
            tr!(
                "Le lanceur ouvre une autre copie de voxbridge",
                "The launcher opens another copy of voxbridge",
                "启动器打开的是另一份 voxbridge",
            ),
            tr!(
                "Ou son icône a changé. À mettre à jour, puis rouvrir voxbridge depuis le menu.",
                "Or its icon changed. Update it, then reopen voxbridge from the menu.",
                "或其图标已更改。请更新，然后从菜单重新打开 voxbridge。",
            ),
        ),
        SetupItem::ReopenFromMenu => (
            tr!(
                "Rouvrir voxbridge depuis le menu",
                "Reopen voxbridge from the menu",
                "从菜单重新打开 voxbridge",
            ),
            tr!(
                "Ouvert autrement, il ne reçoit pas les raccourcis : fermez-le et rouvrez-le depuis le menu des applications.",
                "Opened another way, it doesn't get the shortcuts: close it and reopen it from the applications menu.",
                "以其他方式打开时收不到快捷键：请关闭后从应用菜单重新打开。",
            ),
        ),
        SetupItem::Keys(keys) => {
            return (
                tr!(
                    format!("Raccourci : {keys}"),
                    format!("Shortcut: {keys}"),
                    format!("快捷键：{keys}"),
                ),
                tr!(
                    "Depuis n'importe quelle fenêtre.",
                    "From any window.",
                    "在任何窗口中都可用。",
                )
                .to_owned(),
            );
        }
        SetupItem::KeysLater => (
            tr!("Raccourci", "Shortcut", "快捷键"),
            tr!(
                "Déclaré à l'activation : GNOME demande votre accord la première fois.",
                "Declared when you turn it on: GNOME asks for your consent the first time.",
                "开启时声明：第一次 GNOME 会请求您同意。",
            ),
        ),
        SetupItem::KeysWaiting => (
            tr!("Raccourci", "Shortcut", "快捷键"),
            tr!(
                "En attente de GNOME : répondez à sa fenêtre si elle s'est ouverte.",
                "Waiting for GNOME: answer its window if it opened.",
                "正在等待 GNOME：如果弹出了窗口，请回答。",
            ),
        ),
        SetupItem::KeysRefused(why) => {
            let title = tr!(
                "GNOME a refusé le raccourci",
                "GNOME refused the shortcut",
                "GNOME 拒绝了快捷键",
            )
            .to_owned();
            let sub = match why {
                Some(why) => why.clone(),
                None => tr!(
                    "Choisissez d'autres touches dans ses réglages.",
                    "Pick other keys in its settings.",
                    "请在其设置中选择其他按键。",
                )
                .to_owned(),
            };
            return (title, sub);
        }
        SetupItem::Typing(true) => (
            tr!("Frappe autorisée", "Typing allowed", "已允许输入"),
            tr!(
                "voxbridge ne s'en sert que pour écrire le texte dicté.",
                "voxbridge only uses it to write the dictated text.",
                "voxbridge 只用它写出听写的文字。",
            ),
        ),
        SetupItem::Typing(false) => (
            tr!("Autoriser la frappe", "Allow typing", "允许输入"),
            tr!(
                "GNOME demande une fois l'accord d'écrire dans les autres fenêtres. Sans lui, sa fenêtre s'ouvre à la première dictée et prend le clavier.",
                "GNOME asks once for consent to write into other windows. Without it, its window opens at the first dictation and takes the keyboard.",
                "GNOME 会请求一次在其他窗口中输入的许可。否则首次听写时会弹出其窗口并占用键盘。",
            ),
        ),
    };
    (title.to_owned(), sub.to_owned())
}

/// Ligne d'état : coche ou avertissement, titre, détail, action à droite.
fn status_row(
    ui: &mut Ui,
    status: Status,
    title: &str,
    sub: &str,
    control_width: f32,
    control: impl FnOnce(&mut Ui),
) {
    let p = pal();
    let (icon, color) = match status {
        Status::Done => (icons::CHECK_CIRCLE, p.local),
        Status::Todo => (icons::WARNING_CIRCLE, p.warn),
        Status::Later => (icons::CLOCK, p.faint),
    };
    egui::Frame::new()
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
                ui.label(RichText::new(icon).font(regular(19.0)).color(color));
                ui.add_space(6.0);
                let text_width = (ui.available_width() - control_width - 24.0).max(160.0);
                ui.vertical(|ui| {
                    ui.set_max_width(text_width);
                    ui.label(RichText::new(title).font(regular(15.0)).color(p.text));
                    ui.add(
                        egui::Label::new(RichText::new(sub).font(regular(12.8)).color(p.sub))
                            .wrap(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), control);
            });
        });
}

/// Titre d'une partie de la page et ce qu'elle contient.
fn section(ui: &mut Ui, title: &str, sub: &str) {
    let p = pal();
    ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(sub).font(regular(13.5)).color(p.sub)).wrap());
}

/// Une remarque dans une liste ouverte.
/// Niveau du micro pendant l'appui.
fn meter(ui: &mut Ui, level: f32) {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(vec2(160.0, 8.0), Sense::hover());
    let radius = CornerRadius::same(4);
    ui.painter().rect_filled(rect, radius, p.well);
    let mut fill = rect;
    fill.set_width(rect.width() * level.clamp(0.0, 1.0));
    ui.painter().rect_filled(fill, radius, p.local);
}

/// La dernière dictée : son texte, ce qu'elle a pris, avant correction.
fn outcome_view(ui: &mut Ui, o: &Outcome) {
    let p = pal();
    egui::Frame::new()
        .fill(p.well)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (text, color) = if o.text.is_empty() {
                (
                    tr!("Rien entendu.", "Nothing heard.", "什么也没听到。").to_owned(),
                    p.sub,
                )
            } else {
                (o.text.clone(), p.text)
            };
            ui.add(egui::Label::new(RichText::new(text).font(regular(15.0)).color(color)).wrap());
        });
    ui.add_space(6.0);
    let mut details = tr!(
        format!(
            "{} · {} s de parole · texte {} s après le relâchement",
            o.engine,
            number(o.speech.as_secs_f64(), 1),
            number(o.after_release.as_secs_f64(), 2)
        ),
        format!(
            "{} · {} s of speech · text {} s after letting go",
            o.engine,
            number(o.speech.as_secs_f64(), 1),
            number(o.after_release.as_secs_f64(), 2)
        ),
        format!(
            "{} · 语音 {} 秒 · 松开后 {} 秒出字",
            o.engine,
            number(o.speech.as_secs_f64(), 1),
            number(o.after_release.as_secs_f64(), 2)
        ),
    );
    match &o.correction {
        CorrectionResult::NotAsked => {}
        CorrectionResult::Applied { took, .. } => {
            let took = number(took.as_secs_f64(), 1);
            details.push_str(&tr!(
                format!(" · corrigé en {took} s"),
                format!(" · corrected in {took} s"),
                format!(" · 纠正用时 {took} 秒"),
            ));
        }
        CorrectionResult::Skipped(why) => {
            let why = match why {
                Skip::Quota => tr!(
                    "quota du jour atteint",
                    "daily quota reached",
                    "已达每日配额",
                ),
                Skip::NotACorrection => tr!("réponse écartée", "answer set aside", "回复已舍弃"),
                Skip::Failed(_) => tr!(
                    "le modèle a refusé ou n'a pas répondu",
                    "the model refused or didn't answer",
                    "模型拒绝或未响应",
                ),
            };
            details.push_str(&tr!(
                format!(" · non corrigé : {why}"),
                format!(" · not corrected: {why}"),
                format!(" · 未纠正：{why}"),
            ));
        }
    }
    match &o.translation {
        TranslationResult::NotAsked => {}
        TranslationResult::Applied { took, .. } => {
            let took = number(took.as_secs_f64(), 1);
            details.push_str(&tr!(
                format!(" · traduit en {took} s"),
                format!(" · translated in {took} s"),
                format!(" · 翻译用时 {took} 秒"),
            ));
        }
        TranslationResult::Skipped(why) => details.push_str(&tr!(
            format!(" · non traduit : {why}"),
            format!(" · not translated: {why}"),
            format!(" · 未翻译：{why}"),
        )),
    }
    let line =
        ui.add(egui::Label::new(RichText::new(details).font(regular(12.8)).color(p.sub)).wrap());
    // Le message du service, tel quel, au survol.
    if let CorrectionResult::Skipped(Skip::Failed(e)) = &o.correction {
        line.on_hover_text(e);
    }
    let mut before = |label: String| {
        ui.add(egui::Label::new(RichText::new(label).font(regular(12.8)).color(p.faint)).wrap());
    };
    if let CorrectionResult::Applied { raw, .. } = &o.correction {
        before(tr!(
            format!("Avant correction : {raw}"),
            format!("Before correction: {raw}"),
            format!("纠正前：{raw}"),
        ));
    }
    if let TranslationResult::Applied { original, .. } = &o.translation {
        before(tr!(
            format!("Avant traduction : {original}"),
            format!("Before translation: {original}"),
            format!("翻译前：{original}"),
        ));
    }
}

/// Tuile d'une étape facultative éteinte.
fn off_tile(slot: Slot) -> Tile {
    let (icon, stage, detail) = if slot == Slot::Translate {
        (
            icons::TRANSLATE,
            tr!("Traduction", "Translation", "翻译"),
            tr!(
                "Le texte reste dans la langue parlée.",
                "The text stays in the language spoken.",
                "文字保持所说的语言。",
            ),
        )
    } else {
        (
            icons::PENCIL_SIMPLE,
            tr!("Correction", "Correction", "纠正"),
            tr!(
                "Le texte est écrit tel que reconnu.",
                "The text is written as recognised.",
                "文字按识别结果写出。",
            ),
        )
    };
    Tile {
        kind: TileKind::Engine(slot),
        icon,
        stage: stage.into(),
        name: tr!("Éteinte", "Off", "关闭").into(),
        detail: detail.into(),
        badge: None,
        wanting: false,
    }
}

/// Nom du moteur tel que le service le donne quand il est prêt.
/// Premier relais de cet ordinateur derrière l'écoute.
fn local_relay(s: &DictationSettings) -> Option<LocalAsr> {
    s.relays.iter().find_map(Listener::local)
}

/// Développement : la mise en route vue comme chez l'utilisateur, tout
/// prêt (`VOXBRIDGE_SETUP=pret`) ; ne change rien aux services.
fn dev_setup() -> bool {
    std::env::var("VOXBRIDGE_SETUP").is_ok_and(|v| v == "pret")
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, Context, GeminiFamily, GeminiModel, Offer};
    use voxbridge_core::config::{
        AppConfig, Capability, ServiceConfig, ServiceModel, TriageProtocol,
    };

    fn ready() -> SetupInputs {
        SetupInputs {
            installed: true,
            up_to_date: true,
            from_menu: true,
            wanted: true,
            answered: Some(Some(DEFAULT_KEYS.to_owned())),
            refused: None,
            typing: Some(true),
        }
    }

    /// Chaque cas dit ce qui reste à faire, dans l'ordre ; rien n'est
    /// demandé qui dépende d'une étape pas encore faite.
    #[test]
    fn the_setup_says_what_is_left_in_order() {
        use SetupItem::*;
        let keys = || Keys(DEFAULT_KEYS.to_owned());
        let cases = [
            (ready(), vec![keys(), Typing(true)]),
            (
                SetupInputs {
                    installed: false,
                    from_menu: false,
                    ..ready()
                },
                vec![InstallLauncher, Typing(true)],
            ),
            (
                SetupInputs {
                    up_to_date: false,
                    from_menu: false,
                    ..ready()
                },
                vec![UpdateLauncher, ReopenFromMenu, Typing(true)],
            ),
            (
                SetupInputs {
                    up_to_date: false,
                    ..ready()
                },
                vec![UpdateLauncher, keys(), Typing(true)],
            ),
            (
                SetupInputs {
                    wanted: false,
                    ..ready()
                },
                vec![KeysLater, Typing(true)],
            ),
            (
                SetupInputs {
                    answered: None,
                    ..ready()
                },
                vec![KeysWaiting, Typing(true)],
            ),
            (
                SetupInputs {
                    answered: Some(None),
                    ..ready()
                },
                vec![KeysRefused(None), Typing(true)],
            ),
            (
                SetupInputs {
                    refused: Some("non".into()),
                    ..ready()
                },
                vec![KeysRefused(Some("non".into())), Typing(true)],
            ),
            (
                SetupInputs {
                    typing: Some(false),
                    ..ready()
                },
                vec![keys(), Typing(false)],
            ),
            (
                SetupInputs {
                    typing: None,
                    ..ready()
                },
                vec![keys()],
            ),
        ];
        for (inputs, expected) in cases {
            assert_eq!(setup_items(&inputs), expected, "{inputs:?}");
        }
        assert_eq!(KeysLater.status(), Status::Later);
        assert_eq!(Typing(false).status(), Status::Todo);
        assert_eq!(keys().status(), Status::Done);
    }

    /// Tout ce que les listes de la Dictée laissent prendre se garde dans sa
    /// chaîne et sert tel quel : écoute, correction, relais.
    #[test]
    fn every_dictation_pick_is_kept_and_served() {
        let listing = [
            GeminiModel {
                id: "gemini-9-transcribe-live".into(),
                family: GeminiFamily::Transcribe,
            },
            GeminiModel {
                id: "gemini-9-flash".into(),
                family: GeminiFamily::Text,
            },
            GeminiModel {
                id: "gemini-9-flash-lite".into(),
                family: GeminiFamily::Text,
            },
        ];
        // Un service déclaré avec un modèle d'écoute et un modèle de texte.
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:9/v1".into(),
            models: vec![
                ServiceModel {
                    id: "whisper".into(),
                    capability: Capability::Transcription,
                    ..ServiceModel::default()
                },
                ServiceModel {
                    id: "mini".into(),
                    capability: Capability::Text,
                    ..ServiceModel::default()
                },
            ],
            keyless: false,
        }];
        let hosted = Pick::new(EngineId::Service("s1".into()), Some("whisper".into()));
        let cx = Context {
            gemini_key: true,
            gemini_models: Some(&listing),
            services: &services,
            service_key: &|_| true,
            installed: &|_| true,
            gpu_fits: &|_| true,
            hibiki: Default::default(),
        };
        let mut cfg = AppConfig::default();
        cfg.services.clone_from(&services);
        let mut chains = catalog::Chains::default();
        let mut tried = 0;
        let mut hosted_listen = false;
        for slot in [Slot::Listen, Slot::Correct, Slot::Translate] {
            let chain = catalog::chain_of(&cfg, &chains, ACTIVITY);
            let langs = catalog::langs(&cfg, ACTIVITY);
            let offers: Vec<Offer> = catalog::offers(ACTIVITY, slot, &chain, &langs, false, &cx);
            for offer in offers
                .iter()
                .filter(|o| super::super::chain::selectable(&o.availability))
            {
                let chain = catalog::chain_of(&cfg, &chains, ACTIVITY);
                let (mut next, _) = catalog::choose(ACTIVITY, &chain, slot, offer.pick.clone());
                for step in &mut next.steps {
                    step.on = true;
                }
                catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, next)
                    .unwrap_or_else(|e| panic!("{slot:?} {:?} : {e:?}", offer.pick));
                let s = DictationSettings::new(&cfg, &catalog::chain_of(&cfg, &chains, ACTIVITY));
                if slot == Slot::Listen {
                    let listen = s.listen.clone().expect("l'écoute sert");
                    assert_eq!(listen, Listener::of(&offer.pick, &services));
                    assert!(
                        !matches!(listen, Listener::Unavailable { .. }),
                        "{listen:?}"
                    );
                    hosted_listen |= offer.pick.same_choice(&hosted);
                } else {
                    let served = match slot {
                        Slot::Correct => s.correction.as_ref().map(|c| c.pick.clone()),
                        _ => s.translation.as_ref().map(|t| t.pick.clone()),
                    };
                    assert!(
                        served.as_ref().is_some_and(|p| p.same_choice(&offer.pick)),
                        "{:?} sert {served:?}",
                        offer.pick
                    );
                }
                tried += 1;
                // Les relais que la liste propose : ils ne servent que
                // derrière une écoute en ligne.
                if slot == Slot::Listen {
                    let relays = [
                        None,
                        Some(Pick::engine(EngineId::Nemotron)),
                        Some(Pick::engine(EngineId::Cohere)),
                        Some(hosted.clone()),
                    ];
                    for relay in relays {
                        let mut chain = catalog::chain_of(&cfg, &chains, ACTIVITY);
                        chain.steps[0].backups = relay.clone().into_iter().collect();
                        catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, chain).unwrap();
                        let chain = catalog::chain_of(&cfg, &chains, ACTIVITY);
                        let s = DictationSettings::new(&cfg, &chain);
                        let online = s.listen.as_ref().is_some_and(|l| l.local().is_none());
                        let expected: Vec<Listener> = relay
                            .filter(|_| online)
                            .map(|r| Listener::of(&r, &services))
                            .into_iter()
                            .collect();
                        assert_eq!(s.relays, expected, "{:?}", offer.pick);
                    }
                }
            }
        }
        // Gemini (deux modèles de texte), les moteurs de cet ordinateur et
        // le modèle d'écoute du service.
        assert!(hosted_listen, "le modèle d'écoute du service est proposé");
        assert!(tried >= 6, "{tried} choix essayés");
    }
}
