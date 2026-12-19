//! Page « Conversation » : ce qui se dit pendant un appel (le son d'une
//! appli, votre micro), écrit en direct et traduit si on le veut ; et
//! l'assistant, qui lit la conversation. Chaîne et listes de choix :
//! [`super::chain`].

use eframe::egui::{self, Color32, Ui, vec2};
use voxbridge_core::catalog::{Activity, EngineId, GeminiFamily, Slot};
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::chain::{ChainState, Tile, TileKind};
use super::subtitles::Phase;
use super::{VoxApp, languages};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{pal, regular};

const ACTIVITY: Activity = Activity::Conversation;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;

impl VoxApp {
    /// La page entière.
    pub(super) fn conversation_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Les listes des applis et des micros se relisent d'elles-mêmes.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let phase = self.subtitles.phase();
        let app = self.cfg.subtitles.app.is_some();
        let mut cs = self.registry_state(ACTIVITY, app, phase == Phase::Running);
        cs.frozen = phase != Phase::Idle;
        if !app && !self.cfg.subtitles.mic_enabled {
            cs.block(
                tr(
                    "Choisissez qui écouter : cliquez sur « Qui ».",
                    "Choose who to listen to: click “Who”.",
                    "请选择要听的声音：点击“谁”。",
                )
                .to_owned(),
            );
        }
        if self.conversation_mic_absent() {
            cs.block(
                tr(
                    "Le micro choisi n'est pas branché : rebranchez-le, ou choisissez-en un autre dans « Qui ».",
                    "The chosen microphone isn't plugged in: plug it back in, or pick another one in “Who”.",
                    "所选麦克风未连接：请重新连接，或在“谁”中选择其他麦克风。",
                )
                .to_owned(),
            );
        }
        let title = (
            tr("Conversation", "Conversation", "对话"),
            tr(
                "Ce qui se dit pendant un appel, écrit en direct ; l'assistant vous aide à répondre.",
                "What is said during a call, written live; the assistant helps you answer.",
                "实时写下通话中所说的话；助手帮您回答。",
            ),
        );
        let blocked = cs.blocked;
        self.page_title(ui, title, 170.0, |app, ui| {
            app.conversation_button(ui, ctx, blocked);
        });
        ui.add_space(22.0);
        ui.add_enabled_ui(!cs.frozen, |ui| self.conversation_languages(ui));
        ui.add_space(14.0);
        let tiles = self.conversation_tiles(&cs);
        self.draw_chain(ui, &cs, &tiles, VoxApp::conversation_list);
        ui.add_space(12.0);
        if cs.frozen {
            kit::hint(
                ui,
                tr(
                    "Réglages figés pendant la session, sauf l'affichage.",
                    "Settings are locked during the session, except the display.",
                    "会话期间设置已锁定，显示方式除外。",
                ),
            );
            ui.add_space(6.0);
        }
        self.chain_status(ui, ctx, &cs);
    }

    fn conversation_button(&mut self, ui: &mut Ui, ctx: &egui::Context, blocked: bool) {
        match self.subtitles.phase() {
            Phase::Idle => {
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
                    self.start_subtitles(ctx);
                }
            }
            Phase::Starting => {
                kit::button(
                    ui,
                    icons::PLAY,
                    tr("Démarrage…", "Starting…", "正在启动…"),
                    Button::Primary,
                    false,
                );
            }
            Phase::Running => {
                let stop = kit::button(
                    ui,
                    icons::STOP,
                    tr("Arrêter", "Stop", "停止"),
                    Button::Stop,
                    true,
                );
                if stop.clicked() {
                    self.subtitles.request_stop();
                }
            }
            Phase::Stopping => {
                kit::button(
                    ui,
                    icons::STOP,
                    tr("Arrêt…", "Stopping…", "正在停止…"),
                    Button::Stop,
                    false,
                );
            }
        }
    }

    fn conversation_mic_absent(&self) -> bool {
        let s = &self.cfg.subtitles;
        let mics = self.mics();
        s.mic_enabled
            && s.mic
                .as_ref()
                .is_some_and(|m| !mics.iter().any(|(n, _)| n == m))
    }

    // ---- Langues ----

    /// Sa langue, la vôtre, et la traduction de ce qu'il dit : sur une
    /// ligne si la place suffit, sinon la traduction dessous.
    fn conversation_languages(&mut self, ui: &mut Ui) {
        let p = pal();
        let s = &self.cfg.subtitles;
        let (app, mic) = (s.app.is_some(), s.mic_enabled);
        if !app && !mic {
            return;
        }
        let labels = [
            tr("Sa langue", "Their language", "对方语言"),
            tr("Votre langue", "Your language", "您的语言"),
            tr("Traduire en", "Translate into", "翻译成"),
        ];
        let width = |ui: &Ui, text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), regular(13.5), Color32::WHITE)
                .size()
                .x
        };
        let group = |ui: &Ui, i: usize| width(ui, labels[i]) + 8.0 + LANG_W;
        let shown: Vec<usize> = [(0, app), (1, mic), (2, app)]
            .into_iter()
            .filter_map(|(i, on)| on.then_some(i))
            .collect();
        let total: f32 = shown.iter().map(|&i| group(ui, i)).sum::<f32>()
            + 24.0 * (shown.len().saturating_sub(1)) as f32;
        let one_row = total <= ui.available_width();
        let engines = self.cfg.subtitles.engine.local();
        let label = |ui: &mut Ui, text: &str| {
            ui.label(egui::RichText::new(text).font(regular(13.5)).color(p.sub));
        };
        let draw = |ui: &mut Ui, i: usize, s: &mut voxbridge_core::config::SubtitlesConfig| {
            label(ui, labels[i]);
            ui.allocate_ui(vec2(LANG_W, 30.0), |ui| match i {
                0 => {
                    languages::speech_lang_combo(ui, "conv_sa_langue", &mut s.app_language, engines)
                }
                1 => languages::speech_lang_combo(
                    ui,
                    "conv_votre_langue",
                    &mut s.mic_language,
                    engines,
                ),
                _ => {
                    let mut choice = s.translate.then(|| s.translate_language.clone());
                    languages::optional_lang_combo(
                        ui,
                        "conv_traduire_en",
                        &mut choice,
                        tr("pas de traduction", "no translation", "不翻译"),
                    );
                    s.translate = choice.is_some();
                    if let Some(lang) = choice {
                        s.translate_language = lang;
                    }
                }
            });
        };
        let s = &mut self.cfg.subtitles;
        if one_row {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (n, &i) in shown.iter().enumerate() {
                    if n > 0 {
                        ui.add_space(16.0);
                    }
                    draw(ui, i, s);
                }
            });
        } else {
            let (spoken, translation): (Vec<usize>, Vec<usize>) =
                shown.iter().partition(|&&i| i < 2);
            for row in [spoken, translation] {
                if row.is_empty() {
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (n, &i) in row.iter().enumerate() {
                        if n > 0 {
                            ui.add_space(16.0);
                        }
                        draw(ui, i, s);
                    }
                });
                ui.add_space(6.0);
            }
        }
    }

    // ---- La chaîne ----

    fn conversation_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let s = &self.cfg.subtitles;
        let apps = self.apps_playing();
        let mics = self.mics();
        let app_state = |app: &str| {
            if apps.iter().any(|a| a == app) {
                tr("Joue du son.", "Playing sound.", "正在播放声音。")
            } else {
                tr(
                    "Silencieuse pour l'instant.",
                    "Silent for now.",
                    "暂时没有声音。",
                )
            }
        };
        let mic_name = || match &s.mic {
            None => self.default_mic(&mics).unwrap_or_else(|| {
                tr("Micro par défaut", "Default microphone", "默认麦克风").into()
            }),
            Some(m) => mics.iter().find(|(n, _)| n == m).map_or_else(
                || tr("Micro absent", "Microphone missing", "麦克风未连接").to_owned(),
                |(_, d)| d.clone(),
            ),
        };
        let (name, detail) = match (&s.app, s.mic_enabled) {
            (Some(app), true) => (
                tr(
                    format!("{app} et vous"),
                    format!("{app} and you"),
                    format!("{app} 和您"),
                ),
                app_state(app).to_owned(),
            ),
            (Some(app), false) => (app.clone(), app_state(app).to_owned()),
            (None, true) => (tr("Vous", "You", "您").to_owned(), mic_name()),
            (None, false) => (
                tr("À choisir", "Pick one", "请选择").to_owned(),
                tr(
                    "L'appli de l'appel, votre micro, ou les deux.",
                    "The call app, your microphone, or both.",
                    "通话应用、您的麦克风，或两者。",
                )
                .to_owned(),
            ),
        };
        let wanting = (s.app.is_none() && !s.mic_enabled) || self.conversation_mic_absent();
        let mut tiles = vec![Tile {
            kind: TileKind::Source,
            icon: icons::CHATS,
            stage: tr("Qui", "Who", "谁").into(),
            name,
            detail,
            badge: None,
            wanting,
        }];
        tiles.extend(self.engine_tiles(cs));
        let overlay = self.cfg.subtitles.overlay;
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::SUBTITLES,
            stage: tr("Affichage", "Display", "显示").into(),
            name: if overlay {
                tr("Fenêtre et écran", "Window and screen", "窗口和屏幕")
            } else {
                tr("Cette fenêtre", "This window", "本窗口")
            }
            .into(),
            detail: if overlay {
                tr(
                    "Aussi en bas de l'écran.",
                    "Also at the bottom of the screen.",
                    "也显示在屏幕底部。",
                )
            } else {
                tr(
                    "Les phrases s'écrivent ci-dessous.",
                    "Sentences are written below.",
                    "句子显示在下方。",
                )
            }
            .into(),
            badge: None,
            wanting: false,
        });
        tiles
    }

    /// Listes des extrémités, et ce qui s'ajoute sous celles des moteurs.
    fn conversation_list(&mut self, ui: &mut Ui, kind: TileKind) {
        match kind {
            TileKind::Source => self.who_list(ui),
            TileKind::Output => self.display_list(ui),
            TileKind::Engine(Slot::Listen) => self.listen_extras(ui),
            TileKind::Engine(Slot::Speakers) => self.speakers_extras(ui),
            TileKind::Engine(_) => {}
        }
    }

    fn who_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Qui écouter", "Who to listen to", "要听谁"),
            tr(
                "Les voix à écrire : l'appli de l'appel, votre micro, ou les deux.",
                "The voices to write: the call app, your microphone, or both.",
                "要写下的声音：通话应用、您的麦克风，或两者。",
            ),
        );
        let apps = self.apps_playing();
        let mics = self.mics();
        let default = self.default_mic(&mics).unwrap_or_default();
        let s = &mut self.cfg.subtitles;
        let max = ui.ctx().content_rect().height() * 0.6;
        egui::ScrollArea::vertical()
            .id_salt("conv_qui")
            .max_height(max)
            .show(ui, |ui| {
                kit::list_label(
                    ui,
                    tr(
                        "L'interlocuteur · le son d'une appli",
                        "The other side · an app's sound",
                        "对方 · 应用的声音",
                    ),
                );
                if kit::choice(
                    ui,
                    s.app.is_none(),
                    tr("Personne", "No one", "无"),
                    tr(
                        "Seulement votre micro.",
                        "Only your microphone.",
                        "只用您的麦克风。",
                    ),
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.app = None;
                }
                if let Some(current) = s.app.clone().filter(|a| !apps.contains(a)) {
                    kit::choice(
                        ui,
                        true,
                        &current,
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
                for app in &apps {
                    let selected = s.app.as_deref() == Some(app.as_str());
                    if kit::choice(
                        ui,
                        selected,
                        app,
                        tr("Joue du son.", "Playing sound.", "正在播放声音。"),
                        None,
                        None,
                        true,
                    )
                    .clicked()
                    {
                        s.app = Some(app.clone());
                    }
                }
                if apps.is_empty() && s.app.is_none() {
                    kit::hint(
                        ui,
                        tr(
                            "Aucune appli ne joue de son : lancez l'appel, la liste se met à jour.",
                            "No app is playing sound: start the call, the list updates itself.",
                            "没有应用在播放声音：开始通话后列表会自动更新。",
                        ),
                    );
                }
                if s.app.is_some() {
                    ui.add_space(4.0);
                    if kit::check(
                        ui,
                        s.speakers,
                        tr("Plusieurs personnes", "Several people", "多人"),
                        tr(
                            "Visio à plusieurs : les voix sont distinguées.",
                            "Group call: the voices are told apart.",
                            "多人视频通话：区分不同的声音。",
                        ),
                        true,
                    )
                    .clicked()
                    {
                        s.speakers = !s.speakers;
                    }
                }
                ui.add_space(6.0);
                kit::list_label(
                    ui,
                    tr("Vous · votre micro", "You · your microphone", "您 · 您的麦克风"),
                );
                if kit::choice(
                    ui,
                    !s.mic_enabled,
                    tr("Pas mon micro", "Not my microphone", "不用我的麦克风"),
                    "",
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.mic_enabled = false;
                }
                if let Some(absent) = s
                    .mic
                    .clone()
                    .filter(|m| s.mic_enabled && !mics.iter().any(|(n, _)| n == m))
                {
                    kit::choice(
                        ui,
                        true,
                        tr("Micro absent", "Microphone missing", "麦克风未连接"),
                        &absent,
                        None,
                        None,
                        true,
                    );
                }
                if kit::choice(
                    ui,
                    s.mic_enabled && s.mic.is_none(),
                    tr("Micro par défaut", "Default microphone", "默认麦克风"),
                    &default,
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.mic_enabled = true;
                    s.mic = None;
                }
                for (name, description) in &mics {
                    let selected = s.mic_enabled && s.mic.as_deref() == Some(name.as_str());
                    if kit::choice(ui, selected, description, "", None, None, true).clicked() {
                        s.mic_enabled = true;
                        s.mic = Some(name.clone());
                    }
                }
                if s.mic_enabled && s.app.is_some() {
                    ui.add_space(4.0);
                    kit::hint(
                        ui,
                        tr(
                            "Gardez un casque : sinon votre micro entend aussi l'interlocuteur.",
                            "Keep headphones on: otherwise your microphone also hears the other side.",
                            "请戴耳机：否则您的麦克风也会听到对方。",
                        ),
                    );
                }
            });
    }

    fn display_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Affichage", "Display", "显示"),
            tr(
                "Où les phrases s'écrivent ; se change aussi en marche.",
                "Where the sentences are written; can change while running.",
                "句子显示的位置；运行中也可更改。",
            ),
        );
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.overlay,
            tr("Cette fenêtre", "This window", "本窗口"),
            tr(
                "Les phrases s'écrivent sous la chaîne.",
                "Sentences are written below the chain.",
                "句子显示在流程下方。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.overlay = false;
            ui.close();
        }
        if kit::choice(
            ui,
            s.overlay,
            tr("Aussi à l'écran", "Also on screen", "也显示在屏幕上"),
            tr(
                "Les dernières phrases en bas de l'écran, par-dessus les fenêtres.",
                "The latest sentences at the bottom of the screen, over the windows.",
                "最新的句子显示在屏幕底部，位于所有窗口之上。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.overlay = true;
            ui.close();
        }
        if let Some(why) = self.subtitles.overlay_error() {
            ui.add_space(6.0);
            kit::callout(ui, pal().warn, why);
        }
    }

    /// Sous la liste de l'écoute : le relais sur cet ordinateur, derrière
    /// Gemini.
    fn listen_extras(&mut self, ui: &mut Ui) {
        let gemini = catalog_listen(self) == Some(EngineId::Gemini(GeminiFamily::Transcribe));
        if !gemini {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr("Relais", "Backup", "备用"));
        let s = &mut self.cfg.subtitles;
        if kit::check(
            ui,
            s.fallback,
            tr(
                "Sur cet ordinateur si Gemini échoue",
                "On this computer if Gemini fails",
                "Gemini 出错时改用本机",
            ),
            tr(
                "Cohere, sinon Nemotron, prend la suite s'il est installé.",
                "Cohere, or else Nemotron, takes over if installed.",
                "如已安装，由 Cohere（或 Nemotron）接替。",
            ),
            true,
        )
        .clicked()
        {
            s.fallback = !s.fallback;
        }
    }

    /// Sous la liste des interlocuteurs : où calculer la distinction
    /// précise.
    fn speakers_extras(&mut self, ui: &mut Ui) {
        let precise =
            self.cfg.subtitles.speaker_engine == voxbridge_core::config::SpeakerEngine::Precise;
        if !(precise && GPU_BUILD) {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr("Calcul", "Computed on", "计算位置"));
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.speakers_gpu,
            tr("Processeur", "Processor", "处理器"),
            tr(
                "Quatre cœurs de plus que l'écoute ; avec Cohere, le texte peut arriver plus tard.",
                "Four more cores than listening; with Cohere, text may arrive later.",
                "比识别多占用四个核心；使用 Cohere 时文字可能更晚出现。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.speakers_gpu = false;
        }
        if kit::choice(
            ui,
            s.speakers_gpu,
            tr("Carte graphique", "Graphics card", "显卡"),
            tr(
                "NVIDIA ; un peu de sa mémoire.",
                "NVIDIA; a little of its memory.",
                "NVIDIA；占用少量显存。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.speakers_gpu = true;
        }
    }
}

/// Le moteur d'écoute choisi.
fn catalog_listen(app: &VoxApp) -> Option<EngineId> {
    voxbridge_core::catalog::from_config(&app.cfg, ACTIVITY)
        .step(Slot::Listen)
        .map(|s| s.pick.engine.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, Pick};
    use voxbridge_core::config::{AppConfig, SubtitleEngine};

    /// Le relais (case sous Gemini) s'écrit dans la configuration, se relit
    /// derrière Gemini, et survit au passage par un moteur local.
    #[test]
    fn the_relay_is_written_and_read_back() {
        let mut cfg = AppConfig::default();
        cfg.subtitles.app = Some("appli".into());
        let listen = |cfg: &AppConfig| {
            catalog::from_config(cfg, ACTIVITY)
                .step(Slot::Listen)
                .cloned()
                .unwrap()
        };
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let gemini = Pick::engine(EngineId::Gemini(GeminiFamily::Transcribe));
        let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Listen, gemini);
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Gemini);
        for on in [true, false, true] {
            cfg.subtitles.fallback = on;
            let backups: Vec<EngineId> = listen(&cfg)
                .backups
                .iter()
                .map(|p| p.engine.clone())
                .collect();
            let expected = if on {
                vec![EngineId::Cohere, EngineId::Nemotron]
            } else {
                Vec::new()
            };
            assert_eq!(backups, expected);
            // Relu puis réécrit tel quel : la case ne bouge pas.
            let read = catalog::from_config(&cfg, ACTIVITY);
            catalog::apply(&mut cfg, ACTIVITY, &read).unwrap();
            assert_eq!(cfg.subtitles.fallback, on);
        }
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let (next, _) = catalog::choose(
            ACTIVITY,
            &chain,
            Slot::Listen,
            Pick::engine(EngineId::Nemotron),
        );
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Nemotron);
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let gemini = Pick::engine(EngineId::Gemini(GeminiFamily::Transcribe));
        let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Listen, gemini);
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert!(cfg.subtitles.fallback, "relais perdu au retour sur Gemini");
    }
}
