//! Pendant que la chaîne tourne : phrases en direct, écran, niveaux, coût.

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use voxbridge_core::config::{EngineKind, OnScreen, Side, TranslatedView};
use voxbridge_core::engine::EngineStatus;

use crate::flow_text;
use crate::flows::FlowStats;
use crate::gui::chain::ChainState;
use crate::gui::conversation_page::history_lines;
use crate::gui::subtitles::history_of;
use crate::gui::{VoxApp, short_window};
use crate::i18n::{number, tr};
use crate::icons;
use crate::kit;
use crate::seance::lock_transcript;
use crate::theme::{pal, regular, semibold};

/// Tarif payant Gemini Live Translate, $ par million de jetons audio (pages
/// des modèles gemini-4-live-translate et gemini-3.5-live-translate-preview
/// d'AI Studio, vérifiées le 2026-12-18 : 0,0053 $/min en entrée, 0,0315 $/min
/// en sortie, 25 jetons par seconde de son).
const PRICE_INPUT: f64 = 3.50;
const PRICE_OUTPUT: f64 = 21.0;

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
                (tr!("chain.translated_voice"), output, p.text),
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

impl VoxApp {
    /// « Sous-titres à l'écran » d'un sens, réglable en marche ; éteint
    /// quand son moteur ne donne pas de texte.
    pub(in crate::gui) fn screen_row(&mut self, ui: &mut Ui, side: Side) {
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
    pub(in crate::gui) fn screen_failure(&self, ui: &mut Ui, side: Side) {
        if let Some(e) = &self.flow_ui(side).screen_error {
            ui.add_space(8.0);
            kit::callout(ui, pal().warn, &tr!("chain.subtitles_cant_be_shown"));
        }
    }

    /// La chaîne d'une page (`chain`) et ce qui lui manque (`status`). Fenêtre
    /// basse et page bloquée : ce qui manque d'abord, sans quoi la raison d'un
    /// bouton grisé tomberait sous le pli.
    pub(in crate::gui) fn chain_and_status(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        blocked: bool,
        chain: impl FnOnce(&mut VoxApp, &mut Ui),
        status: impl FnOnce(&mut VoxApp, &mut Ui),
    ) {
        if blocked && short_window(ctx) {
            status(self, ui);
            ui.add_space(12.0);
            chain(self, ui);
        } else {
            chain(self, ui);
            ui.add_space(12.0);
            status(self, ui);
        }
    }

    /// La chaîne d'un sens (`chain`), ce qui lui manque et ses phrases
    /// (`empty` : voir [`VoxApp::live_section`]). Fenêtre basse et séance en
    /// marche, ou en échec : les phrases passent avant la chaîne, sans quoi
    /// il faudrait défiler pour les lire.
    pub(in crate::gui) fn chain_and_sentences(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        side: Side,
        cs: &ChainState,
        empty: Option<&str>,
        chain: impl FnOnce(&mut VoxApp, &mut Ui),
    ) {
        let flow = self.flow_ui(side);
        let active = flow.busy();
        let shown = empty.is_some() || flow.running() || flow.error.is_some();
        if short_window(ctx) && (active || flow.error.is_some()) {
            let top = ui.cursor().top();
            self.chain_status(ui, ctx, cs);
            if ui.cursor().top() > top {
                ui.add_space(12.0);
            }
            self.live_section(ui, side, empty);
            ui.add_space(26.0);
            chain(self, ui);
            return;
        }
        self.chain_and_status(ui, ctx, cs.blocked, chain, |app, ui| {
            app.chain_status(ui, ctx, cs);
        });
        if shown {
            ui.add_space(26.0);
        }
        self.live_section(ui, side, empty);
    }

    /// Phrases entendues et traduites, avec l'heure ; `empty` : ce que dit
    /// la liste vide. Sans `empty` (un moteur qui ne donne pas de texte),
    /// seulement l'état en marche et les erreurs.
    pub(in crate::gui) fn live_section(&mut self, ui: &mut Ui, side: Side, empty: Option<&str>) {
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
            let cost = flow.tokens.0 as f64 * PRICE_INPUT / 1e6
                + flow.tokens.1 as f64 * PRICE_OUTPUT / 1e6;
            tr!("chain.about", number(cost, 3))
        })
    }

    /// Où en est la traduction, en une ligne (à droite de « En direct »).
    fn live_state(&self, side: Side) -> Option<String> {
        let flow = self.flow_ui(side);
        if flow.restarting() {
            return Some(tr!("chain.restarting_with_the_change").into());
        }
        if !flow.running() {
            return None;
        }
        if matches!(flow.status, Some(EngineStatus::Connecting) | None) {
            let local = match self.cfg.flow(side).engine {
                EngineKind::Hibiki | EngineKind::Local => true,
                EngineKind::Gemini => false,
            };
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
