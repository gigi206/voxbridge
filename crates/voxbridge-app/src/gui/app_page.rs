//! Page « Traduire une appli » : le son de l'appli choisie, traduit dans le
//! casque, et sa traduction à l'écran si on le veut. Chaîne, listes de
//! choix et phrases : [`super::chain`].

use eframe::egui::{self, Color32, Margin, Popup, RichText, Ui, vec2};
use voxbridge_core::catalog::{self, Activity, Chain, Slot};
use voxbridge_core::config::{AppSelector, Lang, OriginalMix, POCKET_LANGUAGES, Side};
use voxbridge_pocket::Language;

use super::chain::{Part, Tile, TileKind};
use super::{VoxApp, languages};
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit;
use crate::theme::{pal, regular};

const ACTIVITY: Activity = Activity::AppAudio;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;

/// Façon de traduire : l'interprète fait tout d'un bloc, ou une étape à la
/// fois.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Interpreter,
    Steps,
}

impl VoxApp {
    /// La page entière.
    pub(super) fn app_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // La liste des applis se relit d'elle-même : la page aussi.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let mut cs = self.chain_state(ACTIVITY, Side::Incoming);
        // Une sortie débranchée : PipeWire jouerait la traduction sur la
        // sortie par défaut, peut-être les haut-parleurs.
        if self.output_absent() {
            cs.block(tr!("common.the_chosen_output_isnt_plugged_in").to_owned());
        }
        let title = (ACTIVITY.title(), tr!("app_page.the_sound_of_the_app_you"));
        self.page_header(ui, ctx, Side::Incoming, title, cs.blocked);
        ui.add_space(22.0);
        let locked = self.incoming.stopping || self.incoming.restart_pending;
        ui.add_enabled_ui(!locked, |ui| {
            self.app_mode_and_languages(ui, &cs.chain);
            ui.add_space(14.0);
            let tiles = self.tiles(&cs);
            self.draw_chain(ui, &cs, &tiles, VoxApp::app_list);
        });
        ui.add_space(12.0);
        self.chain_status(ui, ctx, &cs);
        // Les phrases avant les réglages : c'est ce qu'on regarde en marche.
        ui.add_space(26.0);
        self.live_section(
            ui,
            Side::Incoming,
            Some(tr!("app_page.sentences_heard_and_their_translation_will")),
        );
        ui.add_space(26.0);
        self.app_options(ui);
    }

    /// Listes des extrémités de la chaîne : l'appli, la sortie.
    fn app_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        if part == Part::Top {
            return;
        }
        match kind {
            TileKind::Source => self.source_list(ui),
            TileKind::Output => self.output_list(
                ui,
                tr!("app_page.translation_output"),
                tr!("app_page.headphones_the_translation_must_not_go"),
                |cfg| &mut cfg.incoming.output,
            ),
            TileKind::Engine(_) | TileKind::Backup(_) => {}
        }
    }

    fn app_mode_and_languages(&mut self, ui: &mut Ui, chain: &Chain) {
        let interpreter = chain.on(Slot::Interpret).is_some();
        let mut mode = if interpreter {
            Mode::Interpreter
        } else {
            Mode::Steps
        };
        let labels = [
            (Mode::Interpreter, tr!("app_page.online_interpreter")),
            (Mode::Steps, tr!("app_page.step_by_step")),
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
            self.apply_chain(ACTIVITY, &next, &changes);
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
            text(tr!("app_page.the_language_heard"))
        } else {
            LANG_W
        };
        text(tr!("app_page.from"))
            + from
            + text(icons::ARROW_RIGHT)
            + text(tr!("app_page.into"))
            + LANG_W
            + 4.0 * 8.0
    }

    fn app_languages(&mut self, ui: &mut Ui, mode: Mode) {
        let p = pal();
        let combo = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            ui.allocate_ui(vec2(LANG_W, 30.0), |ui| add(ui));
        };
        ui.label(
            RichText::new(tr!("app_page.from"))
                .font(regular(13.5))
                .color(p.sub),
        );
        if mode == Mode::Interpreter {
            ui.label(
                RichText::new(tr!("app_page.the_language_heard"))
                    .font(regular(13.5))
                    .color(p.text),
            )
            .on_hover_text(tr!("app_page.the_interpreter_recognises_the_language_by"));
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
            RichText::new(tr!("app_page.into"))
                .font(regular(13.5))
                .color(p.sub),
        );
        let before = self.cfg.incoming.flow.target_lang.clone();
        let view = self.chain_views.get(ACTIVITY);
        let open = view.open.as_deref() == Some("vers");
        if open {
            view.open = None;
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

    fn chosen_app(&self) -> Option<String> {
        self.cfg
            .incoming
            .app
            .as_ref()
            .map(|AppSelector::Name(name)| name.clone())
    }

    pub(super) fn apps_playing(&self) -> Vec<String> {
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

    fn output_absent(&self) -> bool {
        self.output_unplugged(self.cfg.incoming.output.as_ref())
    }

    fn tiles(&mut self, cs: &super::chain::ChainState) -> Vec<Tile> {
        let apps = self.apps_playing();
        let app = self.chosen_app();
        let source = Tile {
            kind: TileKind::Source,
            icon: icons::APP_WINDOW,
            stage: tr!("app_page.app").into(),
            name: app.clone().unwrap_or_else(|| tr!("common.pick_one").into()),
            detail: match &app {
                None => tr!("app_page.the_one_whose_sound_to_translate").into(),
                Some(a) if apps.contains(a) => tr!("common.playing_sound").into(),
                Some(_) => tr!("common.silent_for_now").into(),
            },
            badge: None,
            wanting: app.is_none(),
        };
        let mut tiles = vec![source];
        tiles.extend(self.engine_tiles(cs));
        let headphones = tr!("app_page.headphones_advised");
        tiles.push(self.output_tile(
            icons::HEADPHONES,
            self.cfg.incoming.output.as_ref(),
            headphones,
            headphones,
        ));
        tiles
    }

    fn source_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr!("app_page.app_to_translate"),
            tr!("app_page.those_playing_sound_right_now"),
        );
        ui.add_space(4.0);
        let apps = self.apps_playing();
        let current = self.chosen_app();
        if let Some(c) = current.as_ref().filter(|c| !apps.contains(c)) {
            kit::choice(ui, true, c, tr!("common.silent_for_now"), None, None, true);
        }
        if apps.is_empty() {
            egui::Frame::new()
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    kit::hint(ui, tr!("app_page.no_app_is_playing_sound_start"));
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

    fn app_options(&mut self, ui: &mut Ui) {
        kit::group(ui, |ui| {
            self.original_row(ui);
            kit::divider(ui);
            self.screen_row(ui, Side::Incoming);
        });
        self.screen_failure(ui, Side::Incoming);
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
            (Mix::Lowered, tr!("app_page.lowered")),
            (Mix::Unchanged, tr!("app_page.unchanged")),
            (Mix::Muted, tr!("app_page.muted")),
        ];
        let sub = match mix_now {
            Mix::Lowered => tr!("app_page.lowered_while_the_translation_speaks"),
            Mix::Unchanged => tr!("app_page.left_as_it_is_under_the"),
            Mix::Muted => tr!("app_page.only_the_translation_is_heard"),
        };
        let width = kit::segmented_width(ui, &labels.map(|(_, l)| l));
        let mut chosen = mix_now;
        kit::row(
            ui,
            icons::SPEAKER_SIMPLE_HIGH,
            tr!("app_page.original_sound"),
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
                            RichText::new(tr!("app_page.during_the_translation"))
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{EngineId, Pick};
    use voxbridge_core::config::EngineKind;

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
}
