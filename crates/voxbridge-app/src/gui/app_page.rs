//! Page « Traduire une appli » : le son de l'appli choisie, traduit dans le
//! casque, et sa traduction à l'écran si on le veut. Chaîne, listes de
//! choix et phrases : [`super::chain`].

use eframe::egui::{self, Color32, Margin, Popup, RichText, Ui, vec2};
use voxbridge_audio_pw::REDIRECT_SINK;
use voxbridge_core::catalog::{self, Activity, Chain, Slot};
use voxbridge_core::config::{
    AppSelector, Lang, OWN_APP_NAME, OnScreen, OriginalMix, POCKET_LANGUAGES, Side,
};
use voxbridge_pocket::Language;

use super::chain::{Part, Tile, TileKind};
use super::{VoxApp, languages};
use crate::i18n::{self, number, tr};
use crate::kit;
use crate::theme::{pal, regular};
use crate::{icons, overlay};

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
            cs.block(
                tr(
                    "La sortie choisie n'est pas branchée : rebranchez-la, ou choisissez-en une autre dans « Sortie ».",
                    "The chosen output isn't plugged in: plug it back in, or pick another one in “Output”.",
                    "所选输出设备未连接：请重新连接，或在“输出”中选择其他设备。",
                )
                .to_owned(),
            );
        }
        let title = (
            tr("Traduire une appli", "Translate an app", "翻译应用声音"),
            tr(
                "Le son de l'appli choisie, traduit dans votre casque.",
                "The sound of the app you pick, translated in your headphones.",
                "将所选应用的声音翻译后播放到耳机。",
            ),
        );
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
            Some(tr(
                "Les phrases entendues et leur traduction s'afficheront ici.",
                "Sentences heard and their translation will show up here.",
                "听到的句子及其译文会显示在这里。",
            )),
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
            TileKind::Output => self.output_list(ui),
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
        let outputs = self.outputs();
        self.cfg
            .incoming
            .output
            .as_ref()
            .is_some_and(|o| !outputs.iter().any(|(n, _)| n == o))
    }

    pub(super) fn outputs(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .filter(|n| n.class == "Audio/Sink" && n.name != REDIRECT_SINK && n.app != OWN_APP_NAME)
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect()
    }

    fn tiles(&mut self, cs: &super::chain::ChainState) -> Vec<Tile> {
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
        tiles.extend(self.engine_tiles(cs));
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
        tiles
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
