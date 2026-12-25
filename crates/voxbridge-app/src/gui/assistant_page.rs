//! L'assistant sur la page « Conversation » : ses réglages (une rangée
//! d'étapes : à dire, fiches, tri, secours, résumé) et, pendant et après la
//! session, ce qu'il a produit (réponses, fiches, résumés et questions).
//! Logique : [`super::assistant`] et [`super::recap`].

use eframe::egui::{self, Align, CornerRadius, Layout, RichText, Stroke, Ui, vec2};
use voxbridge_core::assistant::CardKind;
use voxbridge_core::calibration::{self, MAX_THRESHOLD, MIN_THRESHOLD};
use voxbridge_core::catalog::{Activity, Availability, EngineId, Slot};
use voxbridge_core::offers::State;
use voxbridge_core::recap::{self, Line, Piece};
use voxbridge_core::transcript::clock;

use super::VoxApp;
use super::assistant::{Applied, Tuning};
use super::chain::{ChainState, Need, Part, Tile, TileKind};
use super::conversation_page::{CARD, Place};
use super::subtitles::Phase;
use super::text_models::TrialOutcome;
use crate::dictation::launcher;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::overlay::{Answer, AnswerState};
use crate::seance::lock_transcript;
use crate::theme::{pal, regular, semibold};

/// Réponses et fiches montrées au plus (les plus récentes).
const SHOWN: usize = 30;
/// Largeur à partir de laquelle la question et « Résumer » tiennent sur
/// une ligne.
const ONE_ROW: f32 = 400.0;
/// Hauteur minimale de la liste des réponses.
const LIST_MIN: f32 = 80.0;

impl VoxApp {
    /// Les réglages de l'assistant, sous la chaîne (hors session).
    pub(super) fn assistant_section(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        let acs = self.assistant_state(false);
        ui.add_space(26.0);
        ui.label(
            RichText::new(tr!("common.assistant"))
                .font(semibold(18.0))
                .color(p.text),
        );
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(tr!("assistant_page.it_reads_the_conversation_and_the"))
                    .font(regular(13.5))
                    .color(p.sub),
            )
            .wrap(),
        );
        ui.add_space(12.0);
        let tiles = self.assistant_tiles(&acs);
        self.draw_chain(ui, &acs, &tiles, VoxApp::assistant_list);
        ui.add_space(12.0);
        self.outdated_line(ui);
        self.assistant_status(ui, ctx, &acs);
    }

    /// L'assistant déjà lancé (sur une traduction) garde les réglages de
    /// son départ : ceux qu'on vient de changer attendent son prochain
    /// lancement.
    fn outdated_line(&mut self, ui: &mut Ui) {
        if !self.assistant_outdated() {
            return;
        }
        let ready = self.assistant_ready();
        let mut restart = false;
        kit::callout_with(
            ui,
            pal().warn,
            tr!("assistant_page.running_with_its_starting_settings"),
            |ui| {
                restart = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr!("assistant_page.restart_it"),
                    Button::Quiet,
                    ready,
                )
                .clicked();
            },
        );
        ui.add_space(6.0);
        if restart {
            self.restart_assistant();
        }
    }

    /// L'assistant peut démarrer avec la conversation : un mode allumé et
    /// un modèle de texte utilisable (décidé comme au lancement, secours
    /// compris). Un tri qui manque ne l'empêche pas : chaque réplique part.
    /// Pendant l'essai de ses modèles, il attend sa fin pour partir.
    pub(super) fn assistant_ready(&mut self) -> bool {
        let a = &self.cfg.assistant;
        (a.solicited || a.auto) && self.text_blocked().is_none()
    }

    fn assistant_tiles(&mut self, acs: &ChainState) -> Vec<Tile> {
        let a = &self.cfg.assistant;
        let (solicited, auto, triage) = (a.solicited, a.auto, a.triage.enabled);
        let per_mode = a.per_mode;
        let mut tiles = self.engine_tiles(acs);
        let off = |tile: &mut Tile, name: &str, detail: &str| {
            tile.name = name.to_owned();
            tile.detail = detail.to_owned();
            tile.badge = None;
            tile.wanting = false;
        };
        for tile in &mut tiles {
            match tile.kind {
                TileKind::Engine(Slot::Ask) if !solicited => off(
                    tile,
                    tr!("assistant_page.off"),
                    tr!("assistant_page.ask_suggests_nothing"),
                ),
                TileKind::Engine(Slot::Ask) if auto && !per_mode => {
                    tile.detail = tr!("assistant_page.same_as_the_cards").to_owned();
                }
                TileKind::Engine(Slot::Cards) if !auto => off(
                    tile,
                    tr!("assistant_page.off_2"),
                    tr!("assistant_page.no_automatic_card"),
                ),
                TileKind::Engine(Slot::Triage) if !triage => off(
                    tile,
                    tr!("assistant_page.off"),
                    tr!("assistant_page.every_line_is_sent"),
                ),
                TileKind::Engine(Slot::Recap)
                    if acs.shown_pick.iter().any(|(s, _)| *s == Slot::Recap) =>
                {
                    tile.detail = tr!("assistant_page.the_what_to_say_model").to_owned();
                }
                _ => {}
            }
        }
        // Le secours (des trois modèles de texte), après le tri.
        // Sa pastille comme les autres étapes : où il envoie, ou ce qui lui
        // manque.
        let backup = acs
            .chain
            .step(Slot::Cards)
            .and_then(|s| s.backups.first())
            .cloned();
        let badge = backup
            .as_ref()
            .and_then(|b| self.pick_badge(acs, Slot::Cards, b));
        let backup = backup.map(|b| self.pick_name(&b));
        let at = tiles
            .iter()
            .position(|t| t.kind == TileKind::Engine(Slot::Recap))
            .unwrap_or(tiles.len());
        tiles.insert(
            at,
            Tile {
                kind: TileKind::Backup(Slot::Cards),
                icon: icons::ARROWS_CLOCKWISE,
                stage: tr!("common.backup").into(),
                name: backup.unwrap_or_else(|| tr!("common.none").into()),
                detail: tr!("assistant_page.if_the_chosen_model_doesnt_answer").into(),
                badge,
                wanting: false,
            },
        );
        tiles
    }

    /// Ce que la page ajoute aux listes de l'assistant : allumer ou
    /// éteindre un mode (avant les modèles), ses réglages (après).
    fn assistant_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        let a = &mut self.cfg.assistant;
        match (kind, part) {
            (TileKind::Engine(Slot::Ask), Part::Top) => {
                mode_check(
                    ui,
                    &mut a.solicited,
                    tr!("assistant_page.ask_or_the_shortcut_an_answer"),
                );
                if a.auto {
                    let same = !a.per_mode;
                    if kit::choice(
                        ui,
                        same,
                        tr!("assistant_page.same_as_the_cards_2"),
                        tr!("assistant_page.the_cards_model_answers_too"),
                        None,
                        None,
                        a.solicited,
                    )
                    .clicked()
                    {
                        a.per_mode = false;
                        ui.close();
                    }
                }
                if !a.solicited {
                    ui.disable();
                }
            }
            (TileKind::Engine(Slot::Ask), Part::Bottom) => {
                if a.solicited {
                    self.text_trial_row(ui);
                    ui.add_space(6.0);
                    self.shortcut_info(ui);
                }
            }
            (TileKind::Engine(Slot::Cards), Part::Top) => {
                mode_check(
                    ui,
                    &mut a.auto,
                    tr!("assistant_page.question_check_or_term_without_asking"),
                );
                if !a.auto {
                    ui.disable();
                }
            }
            (TileKind::Engine(Slot::Cards), Part::Bottom) => {
                if a.auto {
                    self.text_trial_row(ui);
                    ui.add_space(6.0);
                    let a = &mut self.cfg.assistant;
                    if kit::check(
                        ui,
                        a.cards_on_screen,
                        tr!("common.also_on_screen"),
                        tr!("assistant_page.above_the_subtitles_a_requested_answer"),
                        true,
                    )
                    .clicked()
                    {
                        a.cards_on_screen = !a.cards_on_screen;
                    }
                }
            }
            (TileKind::Engine(Slot::Triage), Part::Top) => {
                mode_check(
                    ui,
                    &mut a.triage.enabled,
                    tr!("assistant_page.a_small_model_judges_each_line"),
                );
                if !a.triage.enabled {
                    ui.disable();
                }
            }
            (TileKind::Engine(Slot::Triage), Part::Bottom) => {
                if a.triage.enabled {
                    ui.add_space(6.0);
                    self.triage_tools(ui);
                }
            }
            (TileKind::Engine(Slot::Recap), Part::Top) => {
                let same = self
                    .assistant_state(false)
                    .shown_pick
                    .iter()
                    .any(|(s, _)| *s == Slot::Recap);
                if kit::choice(
                    ui,
                    same,
                    tr!("assistant_page.same_as_what_to_say"),
                    tr!("assistant_page.the_model_that_answers_on_request"),
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    let a = &mut self.cfg.assistant;
                    a.recap_model.clear();
                    a.recap_service = None;
                    ui.close();
                }
            }
            _ => {}
        }
    }

    /// « Essayer » les modèles de texte (fiches et « à dire ») : une
    /// conversation d'essai, et ce qu'elle a donné.
    fn text_trial_row(&mut self, ui: &mut Ui) {
        let p = pal();
        let blocked = self.text_blocked();
        let running = self.assistant.trial_running();
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let button = kit::button(
                ui,
                icons::PLAY,
                tr!("assistant_page.try"),
                Button::Quiet,
                blocked.is_none() && !running,
            )
            .on_hover_text(tr!("assistant_page.a_test_conversation_never_yours_one"));
            let button = match &blocked {
                Some(e) => button.on_disabled_hover_text(e),
                None => button,
            };
            if button.clicked() {
                self.test_text_models(ui.ctx());
            }
        });
        match self.text_trial() {
            Some(TrialOutcome::Running) => {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.spinner();
                    faint(ui, tr!("assistant_page.trying"));
                });
            }
            Some(TrialOutcome::Failed(e)) => note(ui, &e, p.warn),
            Some(TrialOutcome::Done { lines, ok }) => {
                let color = if ok { p.local } else { p.warn };
                for line in lines {
                    note(ui, &line, color);
                }
            }
            None => {}
        }
    }

    /// Réglages du tri sous ses choix : seuil, réglage, essai, secours.
    fn triage_tools(&mut self, ui: &mut Ui) {
        let p = pal();
        let chain = self.chain(Activity::Conversation);
        let engine = chain.step(Slot::Triage).map(|s| s.pick.engine.clone());
        let local = engine == Some(EngineId::D3Mini);
        let t = &mut self.cfg.assistant.triage;
        // Serveur lancé à la main : son adresse.
        if engine == Some(EngineId::Server) {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new(tr!("common.address"))
                        .font(regular(13.0))
                        .color(p.sub),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut t.base_url)
                        .hint_text("http://127.0.0.1:8080/v1")
                        .desired_width(f32::INFINITY),
                );
            });
            ui.add_space(4.0);
        }
        threshold_slider(ui, tr!("assistant_page.threshold"), &mut t.threshold);
        note(
            ui,
            if local {
                tr!("assistant_page.below_it_a_line_isnt_sent")
            } else {
                tr!("assistant_page.below_it_a_line_isnt_sent_2")
            },
            p.faint,
        );
        self.triage_buttons(ui, false, local);
        self.tuning_lines(ui, false);
        // Le secours du tri, et son seuil.
        ui.add_space(8.0);
        kit::list_label(ui, tr!("assistant_page.triage_backup"));
        let acs = self.assistant_state(false);
        self.backup_rows(ui, &acs, Slot::Triage, false, false);
        let backup_engine = chain
            .step(Slot::Triage)
            .and_then(|s| s.backups.first())
            .map(|b| b.engine.clone());
        if let Some(b) = self.cfg.assistant.triage.backup.as_mut() {
            ui.add_space(4.0);
            threshold_slider(ui, tr!("assistant_page.backup_threshold"), &mut b.threshold);
            self.triage_buttons(ui, true, backup_engine == Some(EngineId::D3Mini));
            self.tuning_lines(ui, true);
        }
    }

    /// « Régler » le seuil (choix ou secours) ; « Essayer » le choix.
    /// `local` : d3-mini, qui ne tourne d'ordinaire qu'avec l'assistant.
    fn triage_buttons(&mut self, ui: &mut Ui, backup: bool, local: bool) {
        let on_demand = tr!("assistant_page.d3_mini_only_starts_with_the");
        let busy = self.tuning_busy();
        // Adresse ou modèle manquant, service retiré : rien à interroger.
        let blocked = self
            .triage_server(backup)
            .and_then(Result::err)
            .map(|e| e.to_string());
        let why = |button: egui::Response| match &blocked {
            Some(e) => button.on_disabled_hover_text(e),
            None => button,
        };
        let mut tune = false;
        let mut try_it = false;
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let tune_button = kit::button(
                ui,
                icons::FUNNEL,
                tr!("assistant_page.tune_the_threshold"),
                Button::Quiet,
                !busy && blocked.is_none(),
            )
            .on_hover_text(tr!(
                "assistant_page.sends_the_model_test_sentences_never",
                calibration::samples().len()
            ));
            let tune_button = why(tune_button);
            let tune_button = if local {
                tune_button.on_hover_text(on_demand)
            } else {
                tune_button
            };
            tune = tune_button.clicked();
            if !backup {
                let try_button = kit::button(
                    ui,
                    icons::PLAY,
                    tr!("assistant_page.try"),
                    Button::Quiet,
                    blocked.is_none() && !matches!(self.triage_tried(), Some(None)),
                )
                .on_hover_text(tr!("assistant_page.sends_one_test_sentence_to_the"));
                let try_button = why(try_button);
                let try_button = if local {
                    try_button.on_hover_text(on_demand)
                } else {
                    try_button
                };
                try_it = try_button.clicked();
            }
        });
        if tune {
            self.tune_threshold(backup, ui.ctx());
        }
        if try_it {
            self.try_triage(ui.ctx());
        }
        if backup {
            return;
        }
        let p = pal();
        match self.triage_tried() {
            Some(None) => {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.spinner();
                });
            }
            Some(Some(Ok((prob, took, keep)))) => {
                let n = crate::i18n::number(prob, 2);
                let s = crate::i18n::seconds(took.as_secs_f64(), 2);
                let text = if keep {
                    tr!("assistant_page.answer_in_test_sentence_kept")
                } else {
                    tr!("assistant_page.answer_in_test_sentence_dropped_the")
                };
                note(ui, &text, if keep { p.local } else { p.warn });
            }
            Some(Some(Err(e))) => note(ui, &tr!("assistant_page.test_failed"), p.warn),
            None => {}
        }
    }

    /// Avancement ou résultat du réglage du seuil, s'il porte sur `backup`.
    fn tuning_lines(&mut self, ui: &mut Ui, backup: bool) {
        let p = pal();
        let Some(tuning) = self.tuning(backup) else {
            return;
        };
        match tuning {
            Tuning::Running { done, total } => {
                let mut stop = false;
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.spinner();
                    faint(ui, &tr!("assistant_page.tuning_test_sentences"));
                    stop = kit::button(ui, "", tr!("common.stop"), Button::Quiet, true).clicked();
                });
                if stop {
                    self.stop_tuning();
                }
            }
            Tuning::Failed(error) => note(ui, &tr!("assistant_page.tuning_failed"), p.warn),
            Tuning::Done { applied, result: c } => {
                let value = crate::i18n::number(f64::from(c.threshold) / 100.0, 2);
                let (skipped, total) = (c.ordinary_skipped, c.ordinary);
                let written = applied == Applied::Written;
                let text = match applied {
                    Applied::Written => {
                        tr!("assistant_page.threshold_set_ordinary_lines_dropped_of")
                    }
                    Applied::Unsafe => {
                        tr!("assistant_page.this_model_separates_poorly_even_at", c.lost)
                    }
                    Applied::ModelChanged => {
                        tr!("assistant_page.threshold_found_not_applied_the_model")
                    }
                };
                note(ui, &text, if written { p.local } else { p.warn });
                if written && c.weak() {
                    note(
                        ui,
                        tr!("assistant_page.this_model_drops_less_than_half"),
                        p.warn,
                    );
                }
            }
        }
    }

    /// Le raccourci de « Demander », ou pourquoi il ne marchera pas.
    fn shortcut_info(&mut self, ui: &mut Ui) {
        let p = pal();
        let state = self.shortcut_state();
        let keys = state
            .triggers
            .as_ref()
            .and_then(|t| t.assistant.clone())
            .filter(|k| !k.is_empty());
        kit::list_label(ui, tr!("common.shortcut"));
        let (text, warn) = if !launcher::installed() {
            (
                tr!("assistant_page.gnome_only_passes_the_shortcut_to").to_owned(),
                true,
            )
        } else if !launcher::in_app_scope() {
            (
                tr!("assistant_page.voxbridge_wasnt_opened_from_the_applications").to_owned(),
                true,
            )
        } else if let Some(e) = &state.error {
            (e.clone(), true)
        } else if let Some(keys) = &keys {
            (tr!("assistant_page.same_as_ask_from_any_window"), false)
        } else if state.triggers.is_some() {
            (
                tr!("assistant_page.gnome_refused_the_assistants_shortcut").to_owned(),
                true,
            )
        } else {
            (
                tr!("assistant_page.ctrl_alt_a_by_default_active").to_owned(),
                false,
            )
        };
        let color = if warn { p.warn } else { p.sub };
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            self.change_keys_button(ui);
        });
        if let Some(n) = &state.notice {
            kit::hint(ui, n);
        }
        if let Some(e) = &self.assistant.settings_error {
            kit::hint(ui, e);
        }
    }

    /// Sous les étapes : ce qui manque à l'assistant, puis ce qui part en
    /// ligne. Rien ici n'empêche la conversation de démarrer.
    fn assistant_status(&mut self, ui: &mut Ui, ctx: &egui::Context, acs: &ChainState) {
        let p = pal();
        let a = &self.cfg.assistant;
        let (solicited, auto, triage) = (a.solicited, a.auto, a.triage.enabled);
        if !(solicited || auto) {
            kit::hint(ui, tr!("assistant_page.off_turn_on_what_to_say"));
        } else {
            let state_of = |slot: Slot| {
                acs.steps
                    .iter()
                    .zip(&acs.states)
                    .find(|(s, _)| s.slot == slot)
                    .map(|(s, a)| (s.clone(), a.clone()))
            };
            // Le choix de `slot`, s'il attend sa clé.
            let no_key = |slot: Slot| {
                state_of(slot)
                    .filter(|(_, a)| matches!(a, Availability::Model(State::NoKey)))
                    .map(|(s, _)| s.pick)
            };
            if let Some(e) = self.text_blocked() {
                let text = tr!("assistant_page.the_assistant_wont_start_the_conversation");
                kit::callout_with(ui, p.warn, &text, |ui| {
                    if let Some(pick) = no_key(Slot::Ask).or_else(|| no_key(Slot::Cards)) {
                        self.add_key_button(ui, Some(&pick));
                    }
                });
                ui.add_space(6.0);
            }
            // Le tri (avec les fiches) : sans lui, l'assistant tourne quand
            // même ; son secours prend le relais, sinon chaque réplique part.
            if auto
                && triage
                && let Some((step, state)) = state_of(Slot::Triage)
            {
                let backup = step.backups.first().cloned();
                let (steps, states) = (vec![step], vec![state]);
                let missing = self.missing_models(acs.activity, &steps, &states);
                if !missing.is_empty() {
                    self.download_box(ui, ctx, &missing, Need::Triage);
                    ui.add_space(8.0);
                }
                let mut why = self.stuck_steps(&steps, &states, false);
                if !missing.is_empty() {
                    why.push(tr!("assistant_page.it_isnt_downloaded").to_owned());
                }
                if no_key(Slot::Triage).is_some() {
                    why.push(tr!("assistant_page.it_has_no_key").to_owned());
                }
                let relay = backup.filter(|b| acs.usable(Slot::Triage, b));
                let relay = relay.map(|b| self.pick_name(&b));
                // La clé qui manque se colle depuis le dernier avertissement.
                let keyless = no_key(Slot::Triage);
                for (n, w) in why.iter().enumerate() {
                    let remedy = keyless.as_ref().filter(|_| n + 1 == why.len());
                    match &relay {
                        Some(name) => {
                            kit::hint(ui, &tr!("assistant_page.the_chosen_triage_wont_run_its"));
                            if let Some(pick) = remedy {
                                ui.add_space(6.0);
                                self.add_key_button(ui, Some(pick));
                            }
                        }
                        None => {
                            let text = tr!("assistant_page.triage_wont_run_every_line_will");
                            kit::callout_with(ui, p.warn, &text, |ui| {
                                if let Some(pick) = remedy {
                                    self.add_key_button(ui, Some(pick));
                                }
                            });
                        }
                    }
                    ui.add_space(6.0);
                }
            }
        }
    }

    // ---- Pendant et après la session ----

    /// Ce que l'assistant a produit, et le résumé ; `fill` : le panneau
    /// peut descendre jusqu'au bas de cet endroit (sinon, sous la
    /// conversation, la page défile).
    pub(super) fn assistant_panel(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        fill: Option<Place>,
    ) {
        let p = pal();
        let view = self.assistant.view();
        // Noms comme dans la conversation : ceux donnés aux voix, « Vous ».
        let transcript = self.seance.transcript();
        let names = move |name: &str| recap::shown_name(&lock_transcript(&transcript), name, true);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(CARD)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("common.assistant"))
                            .font(semibold(16.0))
                            .color(p.text),
                    );
                    let launched = self.assistant.launched();
                    let state = if self.assistant.starting()
                        || (launched && !view.running && view.error.is_none())
                    {
                        tr!("assistant_page.starting")
                    } else if launched && view.running {
                        tr!("assistant_page.running")
                    } else if launched {
                        tr!("assistant_page.failed")
                    } else if view.given.is_empty() && view.cards.is_empty() {
                        // Pas lancé de la session.
                        tr!("assistant_page.off_3")
                    } else {
                        tr!("assistant_page.stopped")
                    };
                    ui.label(RichText::new(state).font(regular(12.8)).color(p.faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if launched || self.assistant.starting() {
                            let stop = kit::button(
                                ui,
                                icons::STOP,
                                tr!("common.stop"),
                                Button::Quiet,
                                true,
                            )
                            .on_hover_text(tr!(
                                "assistant_page.stops_the_assistant_only_the_session"
                            ));
                            if stop.clicked() {
                                self.assistant.request_stop();
                            }
                        } else if self.assistant_reads()
                            && (self.cfg.assistant.solicited || self.cfg.assistant.auto)
                        {
                            let ready = self.assistant_ready();
                            let start = kit::button(
                                ui,
                                icons::PLAY,
                                tr!("assistant_page.start"),
                                Button::Quiet,
                                ready,
                            )
                            .on_hover_text(tr!(
                                "assistant_page.reads_the_current_session_conversation"
                            ));
                            if start.clicked() {
                                self.start_assistant();
                            }
                        }
                    });
                });
                for e in self.assistant.errors() {
                    ui.add_space(6.0);
                    kit::callout(ui, p.warn, &e);
                }
                for n in &view.notices {
                    ui.add_space(6.0);
                    kit::hint(ui, n);
                }
                // Pas lancé pendant la séance : ses modes, et pourquoi il
                // ne peut pas démarrer.
                if self.assistant_reads() && !launched_now(&self.assistant) {
                    self.assistant_modes(ui);
                }
                ui.add_space(8.0);
                let mut below = kit::Fill::new(ui, "sous_les_reponses");
                let room = fill.map_or(480.0, |place| {
                    let margin = f32::from(CARD.bottom) + place.margin();
                    below.room(ui, margin)
                });
                let top = ui.cursor().top();
                let launched = self.assistant.launched();
                egui::ScrollArea::vertical()
                    .id_salt("assistant_panneau")
                    .max_height(room.max(LIST_MIN))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let a = &self.cfg.assistant;
                        let (solicited, auto) = (a.solicited, a.auto);
                        if (launched && solicited) || !view.given.is_empty() {
                            answers(ui, &view, &names);
                        }
                        if (launched && auto) || !view.cards.is_empty() {
                            cards(ui, &view, &names);
                        }
                        self.recap_answers(ui);
                        if let Some((model, today)) = &view.calls {
                            ui.add_space(8.0);
                            let text = if *today > 1 {
                                tr!("assistant_page.calls_today_to")
                            } else {
                                tr!("assistant_page.call_today_to")
                            };
                            faint(ui, &text);
                        }
                    });
                // Dans la fenêtre, le cadre va jusqu'en bas, la question avec.
                if fill == Some(Place::Window) {
                    let list = ui.cursor().top() - top - ui.spacing().item_spacing.y;
                    ui.add_space((room - list).max(0.0));
                }
                below.listed(ui);
                ui.add_space(10.0);
                self.recap_row(ui, ctx);
                below.done(ui);
            });
    }

    /// Pendant la session, l'assistant pas lancé : ses deux modes, et ce
    /// qui l'empêche de démarrer.
    fn assistant_modes(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        let a = &mut self.cfg.assistant;
        if kit::check(
            ui,
            a.solicited,
            tr!("common.what_to_say"),
            tr!("assistant_page.on_ask_or_the_shortcut"),
            true,
        )
        .clicked()
        {
            a.solicited = !a.solicited;
        }
        if kit::check(
            ui,
            a.auto,
            tr!("common.cards"),
            tr!("assistant_page.when_a_line_calls_for_one"),
            true,
        )
        .clicked()
        {
            a.auto = !a.auto;
        }
        let a = &self.cfg.assistant;
        if (a.solicited || a.auto)
            && let Some(e) = self.text_blocked()
        {
            ui.add_space(4.0);
            kit::hint(ui, &tr!("assistant_page.it_cant_start"));
        }
    }

    /// Poser une question sur la conversation, ou la résumer : sous les
    /// réponses, toujours à portée. Sur deux lignes si le panneau est
    /// étroit.
    pub(super) fn recap_row(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let written = recap::has_text(&lock_transcript(&self.seance.transcript()));
        let ready = matches!(self.subtitles.phase(), Phase::Idle | Phase::Running);
        let blocked = self.recap_blocked();
        // Sur la page des fichiers, il s'agit du texte du fichier.
        let file = self.seance.holds_file();
        let sent = self.recap_notice();
        let running = self.subtitles.recap.running();
        let can_ask = ready && written && blocked.is_none() && !running;
        let why_not = match blocked {
            Some(e) => e,
            None if running => tr!("assistant_page.an_answer_is_coming").to_owned(),
            None if !written => tr!("assistant_page.nothing_is_written_yet").to_owned(),
            None => tr!("assistant_page.the_conversation_is_starting_or_stopping").to_owned(),
        };
        // Bouton d'envoi : où part le texte, ou pourquoi il ne part pas.
        let send_button = |ui: &mut Ui, icon: &str, label: &str, on: bool| {
            let button = kit::button(ui, icon, label, Button::Quiet, on);
            match &sent {
                _ if !can_ask => button.on_disabled_hover_text(&why_not),
                Some(s) => button.on_hover_text(s),
                None => button,
            }
            .clicked()
        };
        let r = &mut self.subtitles.recap;
        let asked = !r.question.trim().is_empty();
        let mut summary = false;
        let mut send = false;
        let mut summary_button = |ui: &mut Ui| {
            summary = send_button(ui, icons::NOTE, tr!("assistant_page.summarise"), can_ask);
        };
        let one_row = ui.available_width() >= ONE_ROW;
        let row = vec2(ui.available_width(), 32.0);
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            if one_row {
                summary_button(ui);
            }
            send = send_button(
                ui,
                icons::CHAT_TEXT,
                tr!("assistant_page.send"),
                can_ask && asked,
            );
            let field = ui.add(
                crate::theme::field(&mut r.question)
                    .id_salt("conversation_question")
                    .hint_text(if file {
                        tr!("assistant_page.a_question_about_this_text")
                    } else {
                        tr!("assistant_page.a_question_about_the_conversation")
                    })
                    .char_limit(500)
                    .desired_width(ui.available_width()),
            );
            send |= can_ask
                && asked
                && field.lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        if !one_row {
            summary_button(ui);
        }
        let question = send.then(|| r.question.clone());
        if summary || question.is_some() {
            r.show_latest = true;
            // La question reste dans le champ tant qu'elle n'est pas partie.
            if self.recap_ask(question, ctx) && send {
                self.subtitles.recap.question.clear();
            }
        }
    }

    /// Résumés et réponses aux questions, dont les heures mènent au passage
    /// cité ; pourquoi aucune demande ne peut partir.
    pub(super) fn recap_answers(&mut self, ui: &mut Ui) {
        let blocked = self.recap_blocked();
        let r = &mut self.subtitles.recap;
        if r.exchanges.is_empty() && blocked.is_none() {
            return;
        }
        // Une demande vient de partir : sa réponse, en tête, devant.
        if std::mem::take(&mut r.show_latest) {
            ui.scroll_to_cursor(Some(Align::Min));
        }
        section(ui, tr!("common.summary_and_questions"));
        if let Some(e) = &blocked {
            kit::hint(ui, e);
        }
        self.recap_exchanges(ui, pal());
    }

    fn recap_exchanges(&mut self, ui: &mut Ui, p: crate::theme::Pal) {
        let transcript = self.seance.transcript();
        if self.subtitles.recap.exchanges.is_empty() {
            return;
        }
        let mut clicked: Option<Line> = None;
        let mut closed = None;
        {
            let t = lock_transcript(&transcript);
            let r = &self.subtitles.recap;
            // La dernière demande en haut.
            for (i, e) in r.exchanges.iter().enumerate().rev() {
                let a = e.recap.answer();
                ui.add_space(10.0);
                ui.push_id(("echange", i), |ui| {
                    ui.horizontal(|ui| {
                        let title = e
                            .question
                            .clone()
                            .unwrap_or_else(|| tr!("common.summary").to_owned());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = if a.done.is_some() {
                                tr!("common.clear")
                            } else {
                                tr!("common.cancel")
                            };
                            if kit::button(ui, "", label, Button::Quiet, true).clicked() {
                                closed = Some(i);
                            }
                            if matches!(a.done, Some(Ok(_)))
                                && kit::button(ui, "", tr!("common.copy"), Button::Quiet, true)
                                    .clicked()
                            {
                                ui.ctx().copy_text(e.readable(&t, &a.text));
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(title).font(semibold(13.5)).color(p.text),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    });
                    let done = a.done.is_some();
                    let text = recap::with_names(&t, &a.text);
                    for line in recap::pieces(&text, &e.recap.lines, done) {
                        if line.is_empty() {
                            continue;
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            // Ponctuation collée à l'heure citée qui la
                            // précède : jamais seule en début de ligne.
                            let mut glued = String::new();
                            for (i, piece) in line.iter().enumerate() {
                                match piece {
                                    Piece::Text(text) => {
                                        let rest = &text[glued.len()..];
                                        glued.clear();
                                        if !rest.is_empty() {
                                            ui.label(
                                                RichText::new(rest)
                                                    .font(regular(13.5))
                                                    .color(p.text),
                                            );
                                        }
                                    }
                                    Piece::Cited(lines) => {
                                        if let Some(Piece::Text(next)) = line.get(i + 1)
                                            && !lines.is_empty()
                                        {
                                            glued = leading_punctuation(next).to_owned();
                                        }
                                        for (n, cited) in lines.iter().enumerate() {
                                            if n > 0 {
                                                ui.label(
                                                    RichText::new(", ")
                                                        .font(regular(12.0))
                                                        .color(p.faint),
                                                );
                                            }
                                            let last = n + 1 == lines.len();
                                            let tail = if last { glued.as_str() } else { "" };
                                            if cited_time(ui, cited.at, tail).clicked() {
                                                clicked = Some(*cited);
                                            }
                                        }
                                    }
                                }
                            }
                        });
                    }
                    match &a.done {
                        None => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                faint(ui, tr!("assistant_page.answer_coming"));
                            });
                        }
                        Some(Err(e)) => kit::callout(ui, p.warn, e),
                        Some(Ok(true)) => kit::hint(ui, tr!("assistant_page.answer_cut_too_long")),
                        Some(Ok(false)) => {}
                    }
                });
            }
        }
        ui.add_space(6.0);
        faint(ui, tr!("assistant_page.the_model_can_be_wrong_a"));
        if let Some(i) = closed {
            self.subtitles.recap.exchanges.remove(i);
        }
        if clicked.is_some() {
            self.subtitles.cite(clicked);
        }
    }
}

/// Curseur d'un seuil du tri (centièmes), sa valeur devant.
fn threshold_slider(ui: &mut Ui, label: &str, value: &mut u8) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(RichText::new(label).font(regular(13.0)).color(p.sub));
        ui.label(
            RichText::new(crate::i18n::number(f64::from(*value) / 100.0, 2))
                .font(semibold(13.0))
                .color(p.text),
        );
        ui.add(egui::Slider::new(value, MIN_THRESHOLD..=MAX_THRESHOLD).show_value(false));
    });
}

/// Une ligne de résultat, en retrait, dans sa couleur.
fn note(ui: &mut Ui, text: &str, color: egui::Color32) {
    // Un cadre, pas une ligne : le texte replié garde le retrait.
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: 10,
            ..egui::Margin::ZERO
        })
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
        });
}

/// Ponctuation au début de `text` (espaces insécables compris), à coller
/// à ce qui précède.
fn leading_punctuation(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|(_, c)| {
            !matches!(
                c,
                '.' | ',' | ';' | ':' | '!' | '?' | ')' | '»' | '…' | '\u{a0}' | '\u{202f}'
            )
        })
        .map_or(text.len(), |(i, _)| i);
    &text[..end]
}

/// Heure citée d'un résumé, cliquable, suivie de `tail` (sa ponctuation) :
/// un seul bloc, qui passe à la ligne entier.
fn cited_time(ui: &mut Ui, at: f64, tail: &str) -> egui::Response {
    let p = pal();
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &clock(at),
        0.0,
        egui::TextFormat {
            font_id: regular(12.0),
            color: p.cloud,
            ..Default::default()
        },
    );
    job.append(
        tail,
        0.0,
        egui::TextFormat {
            font_id: regular(13.5),
            color: p.text,
            ..Default::default()
        },
    );
    ui.add(egui::Label::new(job).extend().sense(egui::Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tr!("assistant_page.see_this_passage_in_the_conversation"))
}

/// L'assistant tourne ou se branche.
fn launched_now(a: &super::assistant::AssistantUi) -> bool {
    a.launched() || a.starting()
}

/// Allumer ou éteindre un mode de l'assistant, en tête de sa liste.
fn mode_check(ui: &mut Ui, on: &mut bool, detail: &str) {
    if kit::check(ui, *on, tr!("assistant_page.on"), detail, true).clicked() {
        *on = !*on;
    }
    ui.add_space(4.0);
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).font(semibold(13.5)).color(pal().sub));
    ui.add_space(4.0);
}

fn faint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.5)).color(pal().faint)).wrap());
}

/// Réponses « à dire » : celle qui s'écrit, puis les dernières données.
fn answers(
    ui: &mut Ui,
    view: &crate::assistant::runner::AssistantView,
    names: &dyn Fn(&str) -> String,
) {
    let p = pal();
    section(ui, tr!("common.what_to_say"));
    if let Some(a) = &view.answer
        && matches!(
            a.state,
            AnswerState::Waiting | AnswerState::TextPending | AnswerState::NoText
        )
    {
        answer_text(ui, a, names);
        ui.add_space(6.0);
    }
    if view.given.is_empty() {
        faint(ui, tr!("assistant_page.ask_at_the_top_or_the"));
    }
    for (i, given) in view.given.iter().enumerate().rev().take(SHOWN) {
        // Temps écoulé, comme la conversation et le résumé.
        let mut head = vec![clock(given.at)];
        if let Some(r) = &given.about {
            head.push(super::assistant::about_reply(&names(&r.name), &r.text));
        }
        ui.horizontal_wrapped(|ui| {
            if view.given_on_screen == Some(i) {
                ui.label(
                    RichText::new(tr!("assistant_page.on_screen"))
                        .font(semibold(11.5))
                        .color(p.local),
                );
            }
            if !head.is_empty() {
                ui.label(
                    RichText::new(head.join(" · "))
                        .font(regular(12.0))
                        .color(p.faint),
                );
            }
        });
        answer_text(ui, &given.answer, names);
        ui.add_space(8.0);
    }
}

/// Une réponse : son état (en attente, coupée…), puis son texte ; `names` :
/// noms actuels des voix.
fn answer_text(ui: &mut Ui, answer: &Answer, names: &dyn Fn(&str) -> String) {
    let p = pal();
    if let Some(status) = answer.status().map(|s| names(&s)) {
        let color = match answer.state {
            AnswerState::Failed | AnswerState::Incomplete => p.warn,
            _ => p.sub,
        };
        ui.label(RichText::new(status).font(regular(12.5)).color(color));
    }
    if !answer.text.trim().is_empty() {
        ui.add(
            egui::Label::new(
                RichText::new(names(&answer.text))
                    .font(regular(14.0))
                    .color(p.text),
            )
            .wrap(),
        );
    }
}

/// Fiches du mode auto, la plus récente en haut, et ce que fait le tri.
fn cards(
    ui: &mut Ui,
    view: &crate::assistant::runner::AssistantView,
    names: &dyn Fn(&str) -> String,
) {
    let p = pal();
    section(ui, tr!("common.cards"));
    if let Some(e) = &view.cards_error {
        kit::hint(ui, &tr!("assistant_page.last_request_failed"));
    }
    if let Some(t) = &view.triage {
        faint(
            ui,
            &tr!(
                "assistant_page.triage_lines_kept_dropped",
                kept = t.kept,
                skipped = t.skipped
            ),
        );
        if let Some(server) = &t.server {
            faint(ui, server);
        }
        if let Some(e) = &t.error {
            kit::hint(ui, &tr!("assistant_page.last_triage_incident"));
        }
    }
    if view.cards.is_empty() {
        faint(ui, tr!("assistant_page.cards_arrive_when_a_line_calls"));
    }
    for card in view.cards.iter().rev().take(SHOWN) {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(card_kind(card.kind))
                    .font(semibold(12.0))
                    .color(p.cloud),
            );
            ui.label(
                RichText::new(names(&card.name))
                    .font(regular(12.0))
                    .color(p.faint),
            );
        });
        let said = RichText::new(names(&card.text)).font(regular(14.0));
        ui.add(egui::Label::new(said.color(p.text)).wrap());
    }
}

pub(super) fn card_kind(kind: CardKind) -> &'static str {
    match kind {
        CardKind::Question => tr!("assistant_page.question"),
        CardKind::Verification => tr!("assistant_page.check"),
        CardKind::Term => tr!("assistant_page.term"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ce qui suit une heure citée : seule la ponctuation y reste collée.
    #[test]
    fn punctuation_after_a_cited_time_is_glued() {
        assert_eq!(leading_punctuation("."), ".");
        assert_eq!(leading_punctuation(".\u{a0}» Puis"), ".\u{a0}»");
        assert_eq!(leading_punctuation(", puis"), ",");
        assert_eq!(leading_punctuation(" et ensuite."), "");
        assert_eq!(leading_punctuation(""), "");
    }
}
