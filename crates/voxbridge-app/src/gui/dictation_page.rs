//! Page « Dictée » : maintenir le raccourci, parler, relâcher ; le texte
//! s'écrit là où se trouve le curseur. La chaîne (micro, écoute, correction,
//! traduction, fenêtre active), ce que GNOME demande une fois, et un essai
//! sans frappe.
//! Le service lui-même : [`super::dictation`].

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Sense, Ui, vec2};
use voxbridge_core::catalog::{
    self, Activity, Availability, DICTATION_TARGET, EngineId, Pick, Slot,
};
use voxbridge_core::config::LocalAsr;
use voxbridge_core::config::{DictationOutput, DictationTrigger};
use voxbridge_core::offers::State;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::chain::{
    ChainState, Need, Part, SearchedList, Tile, TileKind, relay_choices, relay_search_hint,
};
use super::dictation::Phase;
use super::languages;
use super::local_models::LocalModel;
use super::words;
use crate::dictation::{
    CorrectionResult, DictationSettings, Listener, Outcome, Skip, TranslationResult, launcher,
    longest_minutes, portal, silence_seconds,
};
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Dictation;
/// Touches proposées à GNOME (tests : telles qu'il les rend).
#[cfg(test)]
const DEFAULT_KEYS: &str = "Ctrl+Alt+Espace";

/// Touches proposées à GNOME tant qu'il n'a rien répondu, dans la langue de
/// l'interface.
pub(super) fn default_keys() -> &'static str {
    tr!("dictation_page.ctrl_alt_space")
}

/// Celles de l'assistant.
pub(super) fn default_ask_keys() -> &'static str {
    tr!("dictation_page.ctrl_alt_a")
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
            cs.block(tr!("common.the_chosen_microphone_isnt_plugged_in").to_owned());
        }
        let keys = self.dictation_keys();
        let hands_free = self.hands_free();
        let title = (
            ACTIVITY.title(),
            match (self.cfg.dictation.output, hands_free) {
                (DictationOutput::Type, false) => tr!("dictation_page.hold_speak_let_go_the_text"),
                (DictationOutput::Copy, false) => tr!("dictation_page.hold_speak_let_go_copy"),
                (DictationOutput::Type, true) => tr!("dictation_page.press_speak_press_again_text"),
                (DictationOutput::Copy, true) => tr!("dictation_page.press_speak_press_again_copy"),
            },
        );
        let blocked = cs.blocked;
        self.page_title(ui, ACTIVITY, (title.0, &title.1), 280.0, |app, ui| {
            app.dictation_switch(ui, blocked);
        });
        ui.add_space(22.0);
        // Une dictée en cours garde ses réglages jusqu'au bout.
        let dictating = self.dictation.dictating();
        let chain = |app: &mut VoxApp, ui: &mut Ui| {
            ui.add_enabled_ui(!dictating, |ui| {
                app.dictation_language(ui);
                ui.add_space(14.0);
                let tiles = app.dictation_tiles(&cs);
                app.draw_chain(ui, &cs, &tiles, VoxApp::dictation_list);
            });
        };
        self.chain_and_status(ui, ctx, blocked, chain, |app, ui| {
            app.dictation_status(ui, ctx, &cs);
        });
        self.trigger_section(ui);
        self.setup_section(ui);
        self.trial_section(ui);
        self.app_profiles_section(ui);
        words::section(ui, words::List::Dictation, &mut self.cfg.words.dictation);
    }

    fn hands_free(&self) -> bool {
        self.cfg.dictation.trigger == DictationTrigger::HandsFree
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
                tr!("dictation_page.turn_on"),
                Button::Primary,
                !blocked,
            )
            .on_disabled_hover_text(tr!("common.whats_missing_is_shown_under_the"));
            if on.clicked() {
                self.cfg.dictation.enabled = true;
            }
            return;
        }
        let off = kit::button(
            ui,
            icons::POWER,
            tr!("dictation_page.turn_off"),
            Button::Stop,
            true,
        );
        if off.clicked() {
            self.cfg.dictation.enabled = false;
        }
        ui.add_space(10.0);
        let (color, text) = match self.dictation.phase {
            Phase::Loading => (p.warn, tr!("dictation_page.loading")),
            Phase::Ready => (p.local, tr!("dictation_page.ready")),
            Phase::Listening => (p.live, tr!("dictation_page.listening")),
            Phase::Transcribing => (p.text, tr!("common.transcribing")),
            Phase::Correcting => (p.text, tr!("dictation_page.correcting")),
            Phase::Translating => (p.text, tr!("common.translating")),
            Phase::Unavailable => (p.warn, tr!("dictation_page.unavailable")),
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
        languages::lang_row(ui, |ui| {
            ui.label(
                RichText::new(tr!("common.i_speak"))
                    .font(regular(13.5))
                    .color(p.sub),
            );
            languages::lang_field(ui, |ui| {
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
                    tr!("dictation_page.doesnt_recognise_the_language_by_itself")
                } else {
                    tr!("dictation_page.doesnt_know_this_language_it_wont")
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
                    tr!("dictation_page.backup_on_this_computer")
                } else {
                    tr!("dictation_page.backup")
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
        let (icon, name, detail) = match self.cfg.dictation.output {
            DictationOutput::Type => (
                icons::CURSOR_TEXT,
                tr!("dictation_page.the_active_window"),
                tr!("dictation_page.where_the_cursor_is"),
            ),
            DictationOutput::Copy => (
                icons::CLIPBOARD,
                tr!("dictation_page.the_clipboard"),
                tr!("dictation_page.you_paste_it_where_you_want"),
            ),
        };
        tiles.push(Tile {
            kind: TileKind::Output,
            icon,
            stage: tr!("dictation_page.written_into").into(),
            name: name.into(),
            detail: detail.into(),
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
                tr!("dictation_page.spelling_agreement_and_punctuation_checked"),
            ),
            (TileKind::Engine(Slot::Translate), Part::Top) => {
                self.step_switch(
                    ui,
                    Slot::Translate,
                    tr!("dictation_page.the_text_is_translated_into_english"),
                );
                if self.cfg.dictation.language.primary() == DICTATION_TARGET {
                    kit::list_note(
                        ui,
                        tr!("dictation_page.you_already_dictate_in_english_nothing"),
                    );
                }
            }
            (_, Part::Top) => {}
            (TileKind::Source, _) => {
                let open = if !self.hands_free() {
                    tr!("dictation_page.only_open_while_you_hold_the")
                } else if AsrModel::Silero.local_dir().is_some() {
                    tr!("dictation_page.open_until_you_press_again")
                } else {
                    tr!("dictation_page.open_until_you_press_again_no_detector")
                };
                self.mic_list(ui, open, |cfg| &mut cfg.dictation.mic);
            }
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
                kit::list_label(ui, tr!("dictation_page.written_text"));
                let smart = &mut self.cfg.dictation.smart;
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(10, 2))
                    .show(ui, |ui| {
                        kit::segmented(
                            ui,
                            smart,
                            &[
                                (false, tr!("dictation_page.word_for_word")),
                                (true, tr!("dictation_page.tidied_up")),
                            ],
                        );
                    });
                kit::list_note(
                    ui,
                    if *smart {
                        tr!("dictation_page.hesitations_removed_punctuation_and_numbers")
                    } else {
                        tr!("dictation_page.what_is_said_as_is")
                    },
                );
                self.relay_rows(ui, "Gemini", true);
            }
            Some(Listener::Service(s)) => self.relay_rows(ui, &s.name, false),
            Some(Listener::Local(LocalAsr::Nemotron)) => {
                ui.add_space(6.0);
                kit::list_note(
                    ui,
                    tr!("dictation_page.start_speaking_a_moment_after_pressing"),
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
        kit::list_label(ui, &tr!("dictation_page.backup_if_doesnt_answer"));
        let cs = self.registry_state(ACTIVITY, false, false);
        let chain = self.chain(ACTIVITY);
        let step = chain.step(Slot::Listen);
        let current = step.and_then(|s| s.backups.first()).cloned();
        let listening = step.map(|s| s.pick.clone());
        let mut chosen: Option<Option<Pick>> = None;
        if kit::choice(
            ui,
            current.is_none(),
            tr!("common.none"),
            tr!("dictation_page.nothing_is_written_a_message_says"),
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
        let relays = relay_choices(
            cs.offers(Slot::Listen),
            listening.as_ref(),
            current.as_ref(),
            |p| p.engine.local_asr().is_some() || matches!(p.engine, EngineId::Service(_)),
        );
        // Un service peut écouter avec des dizaines de modèles.
        let list = SearchedList {
            key: "relais_dictee",
            hint: relay_search_hint(),
            none: tr!("dictation_page.no_backup_matches"),
            height: 180.0,
            // Sous la liste des moteurs, qui a le focus.
            take_focus: false,
        };
        let relays: Vec<(Pick, bool, String, String)> = relays
            .into_iter()
            .map(|(relay, usable)| {
                let name = self.pick_name(&relay);
                let searched = self.searched(&relay);
                (relay, usable, name, searched)
            })
            .collect();
        let is_current = |relay: &Pick| current.as_ref().is_some_and(|c| c.same_choice(relay));
        let clicked = list.show(
            ui,
            &relays,
            |(.., searched)| searched.clone(),
            |(relay, ..)| is_current(relay),
            |(_, usable, ..)| *usable,
            |ui, (relay, usable, name, _), line| {
                let badge = self.pick_badge(&cs, Slot::Listen, relay);
                let detail = match relay.engine.local_asr() {
                    Some(LocalAsr::Nemotron) => tr!("dictation_page.the_fastest"),
                    Some(LocalAsr::Cohere) => tr!("dictation_page.more_accurate_more_memory"),
                    None => tr!("dictation_page.the_whole_utterance_sent_at_the_end"),
                };
                kit::choice_lit(
                    ui,
                    line.selected,
                    line.lit,
                    name,
                    detail,
                    badge.as_ref(),
                    None,
                    *usable,
                )
            },
        );
        if let Some((relay, ..)) = clicked {
            chosen = Some(Some(relay.clone()));
        }
        if let Some(relay) = chosen {
            self.set_backup(ACTIVITY, &chain, Slot::Listen, relay);
        }
        kit::list_note(
            ui,
            if gemini {
                tr!("dictation_page.takes_over_the_utterance_at_the")
            } else {
                tr!("dictation_page.takes_over_the_utterance_at_the_2")
            },
        );
    }

    /// En tête de la liste d'une étape facultative : l'allumer ou l'éteindre.
    fn step_switch(&mut self, ui: &mut Ui, slot: Slot, what: &str) {
        let chain = self.chain(ACTIVITY);
        let on = chain.on(slot).is_some();
        if kit::check(ui, on, tr!("dictation_page.on"), what, true).clicked() {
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
                        RichText::new(tr!("dictation_page.longest_wait"))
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
                        RichText::new(tr!("dictation_page.past_that_the_text_is_written"))
                            .font(regular(12.8))
                            .color(p.sub),
                    )
                    .wrap(),
                );
            });
    }

    /// Où va le texte, et comment il y arrive.
    fn output_help(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr!("dictation_page.where_the_text_goes"),
            tr!("dictation_page.what_the_shortcut_does_with"),
        );
        for (output, name, detail) in [
            (
                DictationOutput::Type,
                tr!("dictation_page.the_active_window"),
                tr!("dictation_page.the_text_is_written_where_the"),
            ),
            (
                DictationOutput::Copy,
                tr!("dictation_page.the_clipboard"),
                tr!("dictation_page.the_text_is_copied_nothing_typed"),
            ),
        ] {
            let chosen = self.cfg.dictation.output == output;
            if kit::choice(ui, chosen, name, detail, None, None, true).clicked() {
                self.cfg.dictation.output = output;
                ui.close();
            }
        }
        if self.cfg.dictation.output == DictationOutput::Copy {
            return;
        }
        let p = pal();
        let first_click = if self.hands_free() {
            tr!("dictation_page.first_click_then_press")
        } else {
            tr!("dictation_page.first_click_where_the_text_should")
        };
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for text in [
                    first_click,
                    tr!("dictation_page.characters_the_keyboard_layout_lacks_arent"),
                ] {
                    ui.add(
                        egui::Label::new(RichText::new(text).font(regular(13.5)).color(p.text))
                            .wrap(),
                    );
                }
            });
    }

    /// Sous la chaîne : téléchargements, clé, correction ; puis les messages
    /// du service.
    fn dictation_status(&mut self, ui: &mut Ui, ctx: &egui::Context, cs: &ChainState) {
        let p = pal();
        self.chain_status(ui, ctx, cs);
        // Correction allumée mais impossible : le texte part tel quel.
        if let Some((why, no_key)) = self.correction_problem(cs) {
            ui.add_space(6.0);
            kit::callout_with(ui, p.warn, &why, |ui| {
                if let Some(pick) = no_key {
                    self.add_key_button(ui, Some(&pick));
                }
            });
        }
        // Traduction allumée mais impossible : le texte part sans elle.
        self.translation_status(ui, ctx, cs);
        let relay = self.relay_missing();
        if !relay.is_empty() {
            ui.add_space(8.0);
            self.download_box(ui, ctx, &relay, Need::Relay);
        }
        self.untyped_text(ui);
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

    /// Ce qu'une frappe n'a pas écrit en entier, à copier.
    fn untyped_text(&mut self, ui: &mut Ui) {
        let Some(untyped) = &self.dictation.untyped else {
            return;
        };
        let mut close = false;
        ui.add_space(8.0);
        kit::callout_with(ui, pal().warn, &untyped.why, |ui| {
            ui.add(
                egui::Label::new(RichText::new(&untyped.text).font(regular(13.5)))
                    .wrap()
                    .selectable(true),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if kit::button(ui, "", tr!("common.copy"), Button::Quiet, true).clicked() {
                    ui.ctx().copy_text(untyped.text.clone());
                }
                close = kit::button(ui, "", tr!("common.close"), Button::Quiet, true).clicked();
            });
        });
        if close {
            self.dictation.untyped = None;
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
            Availability::Language => tr!("dictation_page.not_in_this_language").into(),
            _ => String::new(),
        };
        let reason = if reason.is_empty() {
            tr!("dictation_page.unavailable_2").into()
        } else {
            reason
        };
        let name = self.pick_name(&step.pick);
        let text = tr!("dictation_page.cant_correct_the_text_will_be");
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
            let spoken = &self.cfg.dictation.language;
            // Déjà dans la langue d'arrivée : rien n'est traduit.
            if spoken.primary() != DICTATION_TARGET {
                languages::unannounced_note(ui, &step.pick.engine, spoken);
            }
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
            &tr!("dictation_page.cant_translate_here_the_text_will"),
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

    fn setup_inputs(&mut self) -> SetupInputs {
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
            // Copier ne demande rien à GNOME.
            typing: self.dictation_may_type().then(portal::authorized),
        }
    }

    /// Ce que GNOME demande une fois : le lanceur, le raccourci, la frappe.
    fn setup_section(&mut self, ui: &mut Ui) {
        let items = setup_items(&self.setup_inputs());
        let todo = items.iter().filter(|i| i.status() == Status::Todo).count();
        ui.add_space(26.0);
        let sub = if todo == 0 {
            tr!("dictation_page.everything_is_ready").to_owned()
        } else {
            tr!("dictation_page.what_gnome_asks_for_once_before").to_owned()
        };
        let heading = match self.cfg.dictation.output {
            DictationOutput::Type => tr!("dictation_page.shortcut_and_typing"),
            DictationOutput::Copy => tr!("common.shortcut"),
        };
        kit::section(ui, heading, &sub);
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

    /// Comment un appui ouvre et ferme le micro, au raccourci comme au
    /// bouton d'essai.
    fn trigger_section(&mut self, ui: &mut Ui) {
        ui.add_space(26.0);
        let sub = tr!("dictation_page.what_a_press_does");
        kit::section(ui, tr!("dictation_page.how_you_speak"), sub);
        ui.add_space(12.0);
        kit::group(ui, |ui| self.trigger_choice(ui));
    }

    fn trigger_choice(&mut self, ui: &mut Ui) {
        // Une dictée en cours garde sa façon de s'arrêter.
        let free = !self.dictation.dictating();
        let seconds = silence_seconds();
        let minutes = longest_minutes();
        let stops = if AsrModel::Silero.local_dir().is_some() {
            tr!("dictation_page.one_press_starts_another_stops_pause")
        } else {
            tr!("dictation_page.one_press_starts_another_stops_no_detector")
        };
        for (trigger, name, detail) in [
            (
                DictationTrigger::Hold,
                tr!("dictation_page.hold_to_speak"),
                tr!("dictation_page.only_open_while_you_hold_the").to_owned(),
            ),
            (
                DictationTrigger::HandsFree,
                tr!("dictation_page.hands_free"),
                stops,
            ),
        ] {
            let chosen = self.cfg.dictation.trigger == trigger;
            if kit::choice(ui, chosen, name, &detail, None, None, free).clicked() {
                self.cfg.dictation.trigger = trigger;
            }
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
                    tr!("dictation_page.install_the_launcher")
                } else {
                    tr!("dictation_page.update_the_launcher")
                };
                if kit::button(ui, icons::DOWNLOAD_SIMPLE, label, Button::Quiet, true).clicked() {
                    self.dictation.launcher_message = Some(launcher::install().map(|_| {
                        tr!("common.launcher_ready_close_voxbridge_and_reopen").to_owned()
                    }));
                }
            }
            SetupItem::Keys(_) | SetupItem::KeysRefused(_) => {
                self.change_keys_button(ui);
            }
            SetupItem::Typing(granted) => {
                if authorizing {
                    ui.label(
                        RichText::new(tr!("dictation_page.answer_gnomes_window"))
                            .font(regular(13.0))
                            .color(pal().sub),
                    );
                    ui.spinner();
                    return;
                }
                let label = if *granted {
                    tr!("dictation_page.allow_again")
                } else {
                    tr!("dictation_page.allow_typing")
                };
                let kind = if *granted {
                    Button::Quiet
                } else {
                    Button::Primary
                };
                let resp = kit::button(ui, icons::KEYBOARD, label, kind, enabled)
                    .on_disabled_hover_text(tr!("dictation_page.turn_dictation_on_first"));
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
            tr!("dictation_page.change_the_keys"),
            Button::Quiet,
            true,
        )
        .on_hover_text(tr!(
            "dictation_page.gnome_settings_apps_voxbridge_global_shortcuts"
        ));
        if change.clicked() {
            let mut settings = std::process::Command::new("gnome-control-center");
            self.assistant.settings_error = crate::spawn_detached(settings.arg("applications"))
                .err()
                .map(|e| format!("gnome-control-center{}{e}", crate::i18n::colon()));
        }
    }

    // ---- Essai ----

    /// Maintenir un bouton, parler : le texte s'affiche ici, sans frappe.
    fn trial_section(&mut self, ui: &mut Ui) {
        let p = pal();
        ui.add_space(26.0);
        let how = if self.hands_free() {
            tr!("dictation_page.click_the_button_speak_click_again")
        } else {
            tr!("dictation_page.hold_the_button_and_speak_the")
        };
        kit::section(ui, tr!("dictation_page.try_it"), how);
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
                    if let Some(chars) = d.copied {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr!("dictation_page.copied_to_the_clipboard", chars))
                                .font(regular(12.8))
                                .color(p.sub),
                        );
                    }
                    if let Some(t) = &d.typed {
                        ui.add_space(6.0);
                        let mut text =
                            tr!("dictation_page.written_into_the_active_window", t.chars);
                        let color = if t.missing.is_empty() {
                            p.sub
                        } else {
                            let chars: String = t.missing.iter().collect();
                            text.push(' ');
                            text.push_str(&tr!("dictation_page.not_on_the_keyboard_not_written"));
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
                            RichText::new(tr!("dictation_page.the_backup_is_writing_right_now"))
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
        let hands_free = self.hands_free();
        ui.horizontal(|ui| {
            // Mains libres : un clic ouvre le micro, le suivant le ferme.
            let (label, kind) = match (hands_free, listening, self.dictation.trial_down) {
                (true, true, _) => (tr!("dictation_page.click_to_stop"), Button::Stop),
                (true, false, _) => (tr!("dictation_page.click_to_speak"), Button::Quiet),
                (false, _, true) => (tr!("dictation_page.speak_let_go_to_finish"), Button::Stop),
                (false, _, false) => (tr!("dictation_page.hold_to_speak"), Button::Quiet),
            };
            let resp = kit::hold_button(ui, icons::MICROPHONE, label, kind, ready);
            let down = ready && resp.is_pointer_button_down_on();
            self.dictation.trial_button(down);
            ui.add_space(12.0);
            if listening {
                meter(ui, level);
            } else {
                let text = match (enabled, self.dictation.phase) {
                    (false, _) => tr!("dictation_page.turn_dictation_on_to_try_it"),
                    (true, Phase::Loading) => tr!("dictation_page.loading_the_engine"),
                    (true, Phase::Transcribing) => {
                        tr!("common.transcribing")
                    }
                    (true, Phase::Correcting) => tr!("dictation_page.correcting"),
                    (true, Phase::Translating) => tr!("common.translating"),
                    (true, Phase::Unavailable) => {
                        tr!("dictation_page.the_engine_couldnt_start_see_the")
                    }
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
            tr!("dictation_page.add_voxbridge_to_the_applications_menu"),
            tr!("dictation_page.gnome_only_passes_shortcuts_to_an"),
        ),
        SetupItem::UpdateLauncher => (
            tr!("dictation_page.the_launcher_opens_another_copy_of"),
            tr!("dictation_page.or_its_icon_changed_update_it"),
        ),
        SetupItem::ReopenFromMenu => (
            tr!("dictation_page.reopen_voxbridge_from_the_menu"),
            tr!("dictation_page.opened_another_way_it_doesnt_get"),
        ),
        SetupItem::Keys(keys) => {
            return (
                tr!("dictation_page.shortcut"),
                tr!("dictation_page.from_any_window").to_owned(),
            );
        }
        SetupItem::KeysLater => (
            tr!("common.shortcut"),
            tr!("dictation_page.declared_when_you_turn_it_on"),
        ),
        SetupItem::KeysWaiting => (
            tr!("common.shortcut"),
            tr!("dictation_page.waiting_for_gnome_answer_its_window"),
        ),
        SetupItem::KeysRefused(why) => {
            let title = tr!("dictation_page.gnome_refused_the_shortcut").to_owned();
            let sub = match why {
                Some(why) => why.clone(),
                None => tr!("dictation_page.pick_other_keys_in_its_settings").to_owned(),
            };
            return (title, sub);
        }
        SetupItem::Typing(true) => (
            tr!("dictation_page.typing_allowed"),
            tr!("dictation_page.voxbridge_only_uses_it_to_write"),
        ),
        SetupItem::Typing(false) => (
            tr!("dictation_page.allow_typing"),
            tr!("dictation_page.gnome_asks_once_for_consent_to"),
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
                (tr!("dictation_page.nothing_heard").to_owned(), p.sub)
            } else {
                (o.text.clone(), p.text)
            };
            ui.add(egui::Label::new(RichText::new(text).font(regular(15.0)).color(color)).wrap());
        });
    ui.add_space(6.0);
    let mut details = tr!(
        "dictation_page.s_of_speech_text_s_after",
        engine = o.engine,
        speech = number(o.speech.as_secs_f64(), 1),
        after = number(o.after_release.as_secs_f64(), 2)
    );
    if let Some(profile) = &o.profile {
        details.push_str(&tr!("dictation_page.with_profile"));
    }
    match &o.correction {
        CorrectionResult::NotAsked => {}
        CorrectionResult::Applied { took, .. } => {
            let took = number(took.as_secs_f64(), 1);
            details.push_str(&tr!("dictation_page.corrected_in_s"));
        }
        CorrectionResult::Skipped(why) => {
            let why = match why {
                Skip::Quota => tr!("dictation_page.daily_quota_reached"),
                Skip::NotACorrection => tr!("dictation_page.answer_set_aside"),
                Skip::Failed(_) => tr!("dictation_page.the_model_refused_or_didnt_answer"),
            };
            details.push_str(&tr!("dictation_page.not_corrected"));
        }
    }
    match &o.translation {
        TranslationResult::NotAsked => {}
        TranslationResult::Applied { took, .. } => {
            let took = number(took.as_secs_f64(), 1);
            details.push_str(&tr!("dictation_page.translated_in_s"));
        }
        TranslationResult::Skipped(why) => details.push_str(&tr!("dictation_page.not_translated")),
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
        before(tr!("dictation_page.before_correction"));
    }
    if let TranslationResult::Applied { original, .. } = &o.translation {
        before(tr!("dictation_page.before_translation"));
    }
}

/// Tuile d'une étape facultative éteinte.
fn off_tile(slot: Slot) -> Tile {
    let (icon, stage, detail) = if slot == Slot::Translate {
        (
            icons::TRANSLATE,
            tr!("common.translation"),
            tr!("dictation_page.the_text_stays_in_the_language"),
        )
    } else {
        (
            icons::PENCIL_SIMPLE,
            tr!("common.correction"),
            tr!("dictation_page.the_text_is_written_as_recognised"),
        )
    };
    Tile {
        kind: TileKind::Engine(slot),
        icon,
        stage: stage.into(),
        name: tr!("dictation_page.off").into(),
        detail: detail.into(),
        badge: None,
        wanting: false,
    }
}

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
