//! Page « Traduire ma voix » : votre voix traduite devient un micro,
//! « Micro traduit », à choisir dans l'appli d'appel. Chaîne, listes de
//! choix et phrases : [`super::chain`].

use std::sync::atomic::Ordering;

use eframe::egui::{self, Color32, Margin, RichText, Ui};
use voxbridge_core::catalog::{Activity, EngineId, Slot};
use voxbridge_core::config::{EngineKind, HIBIKI_CFG_RANGE, Side, virtual_mic_description};

use super::chain::{ChainState, Part, Tile, TileKind};
use super::{VoxApp, languages};
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit;
use crate::theme::{pal, regular};

const ACTIVITY: Activity = Activity::MyVoice;

impl VoxApp {
    /// La page entière.
    pub(super) fn voice_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Hibiki ne traduit que du français vers l'anglais : une
        // configuration écrite à la main ou d'une version précédente est
        // remise d'aplomb, comme la page l'affiche.
        if self.cfg.outgoing.flow.engine == EngineKind::Hibiki {
            super::chain::hibiki_languages(&mut self.cfg.outgoing.flow);
        }
        let mut cs = self.chain_state(ACTIVITY, Side::Outgoing);
        if self.mic_absent() {
            cs.block(tr!("common.the_chosen_microphone_isnt_plugged_in").to_owned());
        }
        let hibiki = self.voice_on_hibiki(&cs);
        let title = (
            ACTIVITY.title(),
            tr!("voice_page.your_voice_translated_as_the_microphone"),
        );
        self.page_header(ui, ctx, Side::Outgoing, title, cs.blocked);
        self.silent_mic_notice(ui);
        ui.add_space(22.0);
        let locked = self.outgoing.stopping();
        // En marche, le moteur du départ : un choix pas encore repris ne cache
        // pas ses phrases.
        let writes = self.flow_engine(Side::Outgoing).caps().text;
        let empty = writes.then(|| tr!("voice_page.what_you_say_and_its_translation"));
        let shown = empty.is_some() || self.outgoing.running() || self.outgoing.error.is_some();
        self.chain_and_sentences(ui, ctx, Side::Outgoing, &cs, empty, |app, ui| {
            ui.add_enabled_ui(!locked, |ui| {
                app.voice_languages(ui, hibiki);
                ui.add_space(14.0);
                let tiles = app.voice_tiles(&cs);
                app.draw_chain(ui, &cs, &tiles, VoxApp::voice_list);
            });
        });
        ui.add_space(if shown { 26.0 } else { 18.0 });
        kit::group(ui, |ui| {
            self.screen_row(ui, Side::Outgoing);
            if hibiki {
                kit::divider(ui);
                self.likeness_row(ui);
            }
        });
        self.screen_failure(ui, Side::Outgoing);
    }

    /// Le micro traduit reste sans traduction : dit que l'appel n'entend rien.
    fn silent_mic_notice(&self, ui: &mut Ui) {
        if self.outgoing.busy() || !self.virtual_mic.load(Ordering::Relaxed) {
            return;
        }
        ui.add_space(14.0);
        let mic = virtual_mic_description();
        kit::callout(ui, pal().warn, &tr!("voice_page.translated_mic_is_silent"));
    }

    fn voice_on_hibiki(&self, cs: &ChainState) -> bool {
        cs.chain
            .on(Slot::Interpret)
            .is_some_and(|s| s.pick.engine == EngineId::Hibiki)
    }

    // ---- Langues ----

    fn voice_languages(&mut self, ui: &mut Ui, hibiki: bool) {
        let p = pal();
        let label = |ui: &mut Ui, text: &str, color: Color32| {
            ui.label(RichText::new(text).font(regular(13.5)).color(color))
        };
        languages::lang_row(ui, |ui| {
            label(ui, tr!("common.i_speak"), p.sub);
            if hibiki {
                label(ui, tr!("voice_page.french"), p.text);
            } else {
                languages::lang_field(ui, |ui| {
                    languages::optional_lang_combo(
                        ui,
                        "voix_de",
                        &mut self.cfg.outgoing.flow.source_lang,
                        tr!("voice_page.detected_automatically"),
                    );
                });
            }
            label(ui, icons::ARROW_RIGHT, p.faint);
            label(ui, tr!("voice_page.translated_into"), p.sub);
            if hibiki {
                label(ui, tr!("voice_page.english"), p.text)
                    .on_hover_text(tr!("voice_page.hibiki_only_translates_from_french_into"));
            } else {
                languages::lang_field(ui, |ui| {
                    languages::lang_combo(ui, "voix_vers", &mut self.cfg.outgoing.flow.target_lang);
                });
            }
        });
    }

    // ---- La chaîne ----

    pub(super) fn mic_absent(&self) -> bool {
        self.mic_unplugged(self.cfg.outgoing.mic.as_ref())
    }

    fn voice_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let own = self.cfg.outgoing.mic.as_ref();
        let started = self.flow_settings(Side::Outgoing).0.outgoing.mic.as_deref();
        let mut tiles = vec![self.mic_tile(own, started)];
        tiles.extend(self.engine_tiles(cs));
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::WAVEFORM,
            stage: tr!("voice_page.to_the_call").into(),
            name: virtual_mic_description().into(),
            detail: tr!("voice_page.pick_it_as_the_microphone_in").into(),
            badge: None,
            wanting: false,
        });
        tiles
    }

    /// Listes des extrémités : le micro, et ce qu'il faut faire du micro
    /// traduit.
    fn voice_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        if part == Part::Top {
            return;
        }
        match kind {
            TileKind::Source => self.mic_list(
                ui,
                tr!("voice_page.the_one_whose_voice_is_translated"),
                |cfg| &mut cfg.outgoing.mic,
            ),
            TileKind::Output => translated_mic_help(ui),
            TileKind::Engine(_) | TileKind::Backup(_) => {}
        }
    }

    // ---- Réglage d'Hibiki ----

    fn likeness_row(&mut self, ui: &mut Ui) {
        kit::row(
            ui,
            icons::USER_SOUND,
            tr!("voice_page.likeness_to_your_voice"),
            tr!("voice_page.higher_the_translated_voice_sounds_more"),
            260.0,
            |ui| {
                ui.spacing_mut().slider_width = 190.0;
                ui.add(
                    egui::Slider::new(&mut self.cfg.hibiki.cfg_alpha, HIBIKI_CFG_RANGE)
                        .step_by(0.5)
                        .custom_formatter(|v, _| number(v, 1))
                        .custom_parser(i18n::parse_number),
                );
            },
        );
    }
}

/// Comment se servir du micro traduit.
fn translated_mic_help(ui: &mut Ui) {
    kit::popup_title(
        ui,
        virtual_mic_description(),
        tr!("voice_page.the_microphone_voxbridge_creates_for_your"),
    );
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let mic = virtual_mic_description();
            for text in [
                tr!("voice_page.in_your_call_app_zoom_teams"),
                tr!("voice_page.it_stays_until_voxbridge_closes").to_owned(),
                tr!("voice_page.keep_headphones_on_the_other_peoples").to_owned(),
            ] {
                ui.add(
                    egui::Label::new(RichText::new(text).font(regular(13.5)).color(pal().text))
                        .wrap(),
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, GeminiFamily, Pick};
    use voxbridge_core::config::{AppConfig, Lang};
    use voxbridge_core::validate::{Issue, ValidationContext, validate};

    /// Hibiki choisi depuis Gemini (avec les langues qu'il impose), puis
    /// Gemini de nouveau : chaque choix s'écrit, se relit, et Hibiki peut
    /// démarrer.
    #[test]
    fn hibiki_is_chosen_then_left() {
        let mut cfg = AppConfig::default();
        cfg.outgoing.flow.engine = EngineKind::Gemini;
        cfg.outgoing.flow.source_lang = None;
        cfg.outgoing.flow.target_lang = Lang::new("de");
        for engine in [EngineId::Hibiki, EngineId::Gemini(GeminiFamily::Translate)] {
            let chain = catalog::from_config(&cfg, ACTIVITY);
            let (next, _) = catalog::choose(
                ACTIVITY,
                &chain,
                Slot::Interpret,
                Pick::engine(engine.clone()),
            );
            let mut base = cfg.clone();
            if engine == EngineId::Hibiki {
                assert!(super::super::chain::hibiki_languages(
                    &mut base.outgoing.flow
                ));
            }
            catalog::apply(&mut base, ACTIVITY, &next).unwrap();
            cfg = base;
            let read = catalog::from_config(&cfg, ACTIVITY);
            assert_eq!(
                read.on(Slot::Interpret).map(|s| &s.pick.engine),
                Some(&engine)
            );
            if engine == EngineId::Hibiki {
                let issues = validate(
                    &crate::flows::single_flow(&cfg, Side::Outgoing),
                    &ValidationContext {
                        gemini_key_present: true,
                        hibiki_weights_present: true,
                        local_missing: None,
                    },
                );
                assert!(
                    !issues
                        .iter()
                        .any(|i| matches!(i, Issue::UnsupportedPair { .. })),
                    "{issues:?}"
                );
            }
        }
        assert_eq!(cfg.outgoing.flow.engine, EngineKind::Gemini);
        assert_eq!(cfg.outgoing.flow.source_lang, Some(Lang::new("fr")));
        assert_eq!(cfg.outgoing.flow.target_lang, Lang::new("en"));
    }
}
