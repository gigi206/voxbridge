//! Page « Traduire ma voix » : votre voix traduite devient un micro,
//! « Micro traduit », à choisir dans l'appli d'appel. Chaîne, listes de
//! choix et phrases : [`super::chain`].

use eframe::egui::{self, Color32, Margin, RichText, Ui, vec2};
use voxbridge_core::catalog::{Activity, EngineId, Slot};
use voxbridge_core::config::{
    AppConfig, EngineKind, HIBIKI_CFG_RANGE, OWN_APP_NAME, Side, VIRTUAL_MIC_NODE_NAME,
    virtual_mic_description,
};

use super::chain::{ChainState, Part, Tile, TileKind};
use super::{VoxApp, languages};
use crate::i18n::{self, number, tr};
use crate::icons;
use crate::kit;
use crate::theme::{pal, regular};

const ACTIVITY: Activity = Activity::MyVoice;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;

impl VoxApp {
    /// La page entière.
    pub(super) fn voice_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // La liste des micros se relit d'elle-même : la page aussi.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        // Hibiki ne traduit que du français vers l'anglais : une
        // configuration écrite à la main ou d'une version précédente est
        // remise d'aplomb, comme la page l'affiche.
        if self.cfg.outgoing.flow.engine == EngineKind::Hibiki {
            super::chain::hibiki_languages(&mut self.cfg.outgoing.flow);
        }
        let mut cs = self.chain_state(ACTIVITY, Side::Outgoing);
        if self.mic_absent() {
            cs.block(
                tr(
                    "Le micro choisi n'est pas branché : rebranchez-le, ou choisissez-en un autre dans « Micro ».",
                    "The chosen microphone isn't plugged in: plug it back in, or pick another one in “Microphone”.",
                    "所选麦克风未连接：请重新连接，或在“麦克风”中选择其他设备。",
                )
                .to_owned(),
            );
        }
        let hibiki = self.voice_on_hibiki(&cs);
        let title = (
            ACTIVITY.title(),
            tr(
                "Votre voix traduite, comme micro de vos appels.",
                "Your voice, translated, as the microphone of your calls.",
                "将您的声音翻译后，作为通话中的麦克风。",
            ),
        );
        self.page_header(ui, ctx, Side::Outgoing, title, cs.blocked);
        ui.add_space(22.0);
        let locked = self.outgoing.stopping || self.outgoing.restart_pending;
        ui.add_enabled_ui(!locked, |ui| {
            self.voice_languages(ui, hibiki);
            ui.add_space(14.0);
            let tiles = self.voice_tiles(&cs);
            self.draw_chain(ui, &cs, &tiles, VoxApp::voice_list);
        });
        ui.add_space(12.0);
        self.chain_status(ui, ctx, &cs);
        let empty = (!hibiki).then(|| {
            tr(
                "Ce que vous dites et sa traduction s'afficheront ici.",
                "What you say and its translation will show up here.",
                "您说的话及其译文会显示在这里。",
            )
        });
        let shown = empty.is_some() || self.outgoing.running() || self.outgoing.error.is_some();
        if shown {
            ui.add_space(26.0);
        }
        self.live_section(ui, Side::Outgoing, empty);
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
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            label(ui, tr("Je parle", "I speak", "我说"), p.sub);
            if hibiki {
                label(ui, tr("français", "French", "法语"), p.text);
            } else {
                ui.allocate_ui(vec2(LANG_W, 30.0), |ui| {
                    languages::optional_lang_combo(
                        ui,
                        "voix_de",
                        &mut self.cfg.outgoing.flow.source_lang,
                        tr("reconnu tout seul", "Detected automatically", "自动识别"),
                    );
                });
            }
            label(ui, icons::ARROW_RIGHT, p.faint);
            label(ui, tr("Traduit en", "Translated into", "译成"), p.sub);
            if hibiki {
                label(ui, tr("anglais", "English", "英语"), p.text).on_hover_text(tr(
                    "Hibiki ne traduit que du français vers l'anglais.",
                    "Hibiki only translates from French into English.",
                    "Hibiki 只能从法语译成英语。",
                ));
            } else {
                ui.allocate_ui(vec2(LANG_W, 30.0), |ui| {
                    languages::lang_combo(ui, "voix_vers", &mut self.cfg.outgoing.flow.target_lang);
                });
            }
        });
    }

    // ---- La chaîne ----

    /// Micros de cette machine (le micro virtuel de voxbridge exclu).
    pub(super) fn mics(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .filter(|n| {
                n.class.starts_with("Audio/Source")
                    && n.name != VIRTUAL_MIC_NODE_NAME
                    && n.app != OWN_APP_NAME
            })
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect()
    }

    fn mic_absent(&self) -> bool {
        self.mic_unplugged(self.cfg.outgoing.mic.as_ref())
    }

    /// Le micro choisi (`None` : celui par défaut) n'est pas branché.
    pub(super) fn mic_unplugged(&self, chosen: Option<&String>) -> bool {
        let mics = self.mics();
        chosen.is_some_and(|m| !mics.iter().any(|(n, _)| n == m))
    }

    /// Nom du micro par défaut du système, s'il est connu.
    pub(super) fn default_mic(&self, mics: &[(String, String)]) -> Option<String> {
        self.default_source
            .as_ref()
            .and_then(|d| mics.iter().find(|(n, _)| n == d))
            .map(|(_, description)| description.clone())
    }

    fn voice_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = vec![self.mic_tile(self.cfg.outgoing.mic.as_ref())];
        tiles.extend(self.engine_tiles(cs));
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::WAVEFORM,
            stage: tr("Vers l'appel", "To the call", "送往通话").into(),
            name: virtual_mic_description().into(),
            detail: tr(
                "À choisir comme micro dans l'appli d'appel.",
                "Pick it as the microphone in your call app.",
                "在通话应用中把它选为麦克风。",
            )
            .into(),
            badge: None,
            wanting: false,
        });
        tiles
    }

    /// L'étape « Micro » d'une chaîne : le micro choisi (`None` : celui par
    /// défaut).
    pub(super) fn mic_tile(&self, chosen: Option<&String>) -> Tile {
        let mics = self.mics();
        let (name, detail, wanting) = match chosen {
            None => (
                tr("Micro par défaut", "Default microphone", "默认麦克风").to_owned(),
                self.default_mic(&mics).unwrap_or_default(),
                false,
            ),
            Some(m) => match mics.iter().find(|(n, _)| n == m) {
                Some((_, description)) => (description.clone(), String::new(), false),
                None => (
                    tr("Micro absent", "Microphone missing", "麦克风未连接").to_owned(),
                    tr(
                        "Rebranchez-le, ou choisissez un autre micro.",
                        "Plug it back in, or pick another microphone.",
                        "请重新连接，或选择其他麦克风。",
                    )
                    .to_owned(),
                    true,
                ),
            },
        };
        Tile {
            kind: TileKind::Source,
            icon: icons::MICROPHONE,
            stage: tr("Micro", "Microphone", "麦克风").into(),
            name,
            detail,
            badge: None,
            wanting,
        }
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
                tr(
                    "Celui dont la voix est traduite.",
                    "The one whose voice is translated.",
                    "要翻译其声音的麦克风。",
                ),
                |cfg| &mut cfg.outgoing.mic,
            ),
            TileKind::Output => translated_mic_help(ui),
            TileKind::Engine(_) | TileKind::Backup(_) => {}
        }
    }

    /// Liste des micros : `field` est le réglage qu'elle change.
    pub(super) fn mic_list(
        &mut self,
        ui: &mut Ui,
        sub: &str,
        field: fn(&mut AppConfig) -> &mut Option<String>,
    ) {
        kit::popup_title(ui, tr("Votre micro", "Your microphone", "您的麦克风"), sub);
        ui.add_space(4.0);
        let mics = self.mics();
        let current = field(&mut self.cfg).clone();
        if let Some(absent) = current
            .as_ref()
            .filter(|c| !mics.iter().any(|(n, _)| n == *c))
        {
            kit::choice(
                ui,
                true,
                tr("Micro absent", "Microphone missing", "麦克风未连接"),
                absent,
                None,
                None,
                true,
            );
        }
        let default = self.default_mic(&mics).unwrap_or_default();
        if kit::choice(
            ui,
            current.is_none(),
            tr("Micro par défaut", "Default microphone", "默认麦克风"),
            &default,
            None,
            None,
            true,
        )
        .clicked()
        {
            *field(&mut self.cfg) = None;
            ui.close();
        }
        for (name, description) in mics {
            let selected = current.as_deref() == Some(name.as_str());
            if kit::choice(ui, selected, &description, "", None, None, true).clicked() {
                *field(&mut self.cfg) = Some(name);
                ui.close();
            }
        }
    }

    // ---- Réglage d'Hibiki ----

    fn likeness_row(&mut self, ui: &mut Ui) {
        kit::row(
            ui,
            icons::USER_SOUND,
            tr(
                "Ressemblance de votre voix",
                "Likeness to your voice",
                "与您声音的相似度",
            ),
            tr(
                "Plus haut, la voix traduite ressemble davantage à la vôtre. 1 : sans ; 3 : conseillé.",
                "Higher, the translated voice sounds more like yours. 1: none; 3: advised.",
                "数值越高，译文语音越像您的声音。1：不模仿；3：推荐。",
            ),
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
        tr(
            "Le micro que voxbridge crée pour vos appels.",
            "The microphone voxbridge creates for your calls.",
            "voxbridge 为通话创建的麦克风。",
        ),
    );
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let mic = virtual_mic_description();
            for text in [
                tr(
                    format!("Dans l'appli d'appel (Zoom, Teams, Meet, Discord…), choisissez « {mic} » comme micro."),
                    format!("In your call app (Zoom, Teams, Meet, Discord…), pick “{mic}” as the microphone."),
                    format!("在通话应用（Zoom、Teams、Meet、Discord 等）中，把“{mic}”选为麦克风。"),
                ),
                tr(
                    "Il n'existe que pendant la traduction : démarrez-la d'abord.".to_owned(),
                    "It only exists while translating: start the translation first.".to_owned(),
                    "它只在翻译时存在：请先开始翻译。".to_owned(),
                ),
                tr(
                    "Gardez un casque : la voix de vos correspondants ne doit pas repartir dans votre micro.".to_owned(),
                    "Keep headphones on: the other people's voices must not go back into your microphone.".to_owned(),
                    "请戴耳机：对方的声音不能再传回您的麦克风。".to_owned(),
                ),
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
