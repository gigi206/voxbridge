//! L'assistant sur la page « Conversation » : ses réglages (une rangée
//! d'étapes : à dire, fiches, tri, secours, résumé) et, pendant et après la
//! session, ce qu'il a produit (réponses, fiches, résumés et questions).
//! Logique : [`super::assistant`] et [`super::recap`].

use eframe::egui::{self, Align, CornerRadius, Layout, RichText, Stroke, Ui, vec2};
use voxbridge_core::assistant::CardKind;
use voxbridge_core::calibration;
use voxbridge_core::catalog::{Activity, Availability, EngineId, Slot};
use voxbridge_core::offers::State;
use voxbridge_core::recap::{self, Line, Piece};
use voxbridge_core::transcript::clock;

use super::assistant::Tuning;
use super::chain::{ChainState, Need, Part, Tile, TileKind};
use super::conversation_page::{CARD, Place};
use super::subtitles::{Phase, shown_label};
use super::text_models::TrialOutcome;
use super::{ASSISTANT_USAGES, VoxApp};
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
            RichText::new(tr!("Assistant", "Assistant", "助手"))
                .font(semibold(18.0))
                .color(p.text),
        );
        ui.add_space(2.0);
        ui.add(
            egui::Label::new(
                RichText::new(tr!(
                    "Il lit la conversation et les traductions, et vous aide à répondre ; il démarre avec la conversation, ou avec « Lancer » sur la séance en cours.",
                    "It reads the conversation and the translations, and helps you answer; it starts with the conversation, or with “Start” on the current session.",
                    "它阅读对话和翻译并帮您回答；随对话一起启动，或在当前会话中点“启动”。",
                ))
                .font(regular(13.5))
                .color(p.sub),
            )
            .wrap(),
        );
        ui.add_space(12.0);
        let tiles = self.assistant_tiles(&acs);
        self.draw_chain(ui, &acs, &tiles, VoxApp::assistant_list);
        ui.add_space(12.0);
        self.assistant_status(ui, ctx, &acs);
    }

    /// L'assistant peut démarrer avec la conversation : un mode allumé et
    /// un modèle de texte utilisable (décidé comme au lancement, secours
    /// compris). Un tri qui manque ne l'empêche pas : chaque réplique part.
    pub(super) fn assistant_ready(&mut self) -> bool {
        let a = &self.cfg.assistant;
        (a.solicited || a.auto) && self.text_blocked().is_none() && !self.assistant.trial_running()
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
                    tr!("Éteint", "Off", "关闭"),
                    tr!(
                        "« Demander » ne propose rien.",
                        "“Ask” suggests nothing.",
                        "“询问”不会给出建议。",
                    ),
                ),
                TileKind::Engine(Slot::Ask) if auto && !per_mode => {
                    tile.detail =
                        tr!("Comme les fiches.", "Same as the cards.", "与提示卡相同。").to_owned();
                }
                TileKind::Engine(Slot::Cards) if !auto => off(
                    tile,
                    tr!("Éteintes", "Off", "关闭"),
                    tr!(
                        "Pas de fiche automatique.",
                        "No automatic card.",
                        "不自动生成提示卡。",
                    ),
                ),
                TileKind::Engine(Slot::Triage) if !triage => off(
                    tile,
                    tr!("Éteint", "Off", "关闭"),
                    tr!(
                        "Toutes les répliques partent.",
                        "Every line is sent.",
                        "每句话都会发送。",
                    ),
                ),
                TileKind::Engine(Slot::Recap)
                    if acs.shown_pick.iter().any(|(s, _)| *s == Slot::Recap) =>
                {
                    tile.detail = tr!(
                        "Le modèle de « À dire ».",
                        "The “What to say” model.",
                        "与“回答建议”相同的模型。",
                    )
                    .to_owned();
                }
                _ => {}
            }
        }
        // Le secours (des trois modèles de texte), après le tri.
        let backup = acs
            .chain
            .step(Slot::Cards)
            .and_then(|s| s.backups.first())
            .map(|b| self.pick_name(b));
        let at = tiles
            .iter()
            .position(|t| t.kind == TileKind::Engine(Slot::Recap))
            .unwrap_or(tiles.len());
        tiles.insert(
            at,
            Tile {
                kind: TileKind::Backup(Slot::Cards),
                icon: icons::ARROWS_CLOCKWISE,
                stage: tr!("Secours", "Backup", "备用").into(),
                name: backup.unwrap_or_else(|| tr!("Aucun", "None", "无").into()),
                detail: tr!(
                    "Si le modèle choisi ne répond pas.",
                    "If the chosen model doesn't answer.",
                    "所选模型无响应时使用。",
                )
                .into(),
                badge: None,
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
                    tr!(
                        "« Demander » ou le raccourci : une réponse à la dernière réplique, à l'écran.",
                        "“Ask” or the shortcut: an answer to the last line, on screen.",
                        "“询问”或快捷键：在屏幕上显示对最后一句话的回答。",
                    ),
                );
                if a.auto {
                    let same = !a.per_mode;
                    if kit::choice(
                        ui,
                        same,
                        tr!("Comme les fiches", "Same as the cards", "与提示卡相同"),
                        tr!(
                            "Le modèle des fiches répond aussi.",
                            "The cards model answers too.",
                            "由提示卡的模型回答。",
                        ),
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
                    tr!(
                        "Question, vérification ou terme, sans rien demander. Un appel par réplique.",
                        "Question, check or term, without asking. One call per line.",
                        "问题、核实或术语，无需询问。每句话调用一次。",
                    ),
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
                        tr!("Aussi à l'écran", "Also on screen", "也显示在屏幕上"),
                        tr!(
                            "Au-dessus des sous-titres ; une réponse demandée passe avant.",
                            "Above the subtitles; a requested answer comes first.",
                            "显示在字幕上方；所请求的回答优先。",
                        ),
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
                    tr!(
                        "Un petit modèle juge chaque réplique ; celles qu'il écarte partent avec la suivante gardée. Bien moins d'appels pour les fiches.",
                        "A small model judges each line; the ones it drops go with the next kept one. Far fewer calls for the cards.",
                        "小模型评估每句话；被跳过的句子会随下一句保留的一起发送。提示卡的调用次数少得多。",
                    ),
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
                    tr!(
                        "Comme « À dire »",
                        "Same as “What to say”",
                        "与“回答建议”相同",
                    ),
                    tr!(
                        "Le modèle qui répond sur demande fait aussi les résumés.",
                        "The model that answers on request also writes the summaries.",
                        "由按需回答的模型生成摘要。",
                    ),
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
                tr!("Essayer", "Try", "试用"),
                Button::Quiet,
                blocked.is_none() && !running,
            )
            .on_hover_text(tr!(
                "Une conversation d'essai, jamais la vôtre : une demande de fiches et une « à dire », comptées dans les appels du jour.",
                "A test conversation, never yours: one cards request and one “What to say”, counted in today's calls.",
                "使用测试对话（不是您的对话）：一次提示卡请求和一次“回答建议”，计入今日调用次数。",
            ));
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
                    faint(ui, tr!("Essai…", "Trying…", "正在试用…"));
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
                    RichText::new(tr!("Adresse", "Address", "地址"))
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
        threshold_slider(ui, tr!("Seuil", "Threshold", "阈值"), &mut t.threshold);
        note(
            ui,
            if local {
                tr!(
                    "Au-dessous, la réplique ne part pas seule. 0,30 est validé pour d3-mini.",
                    "Below it, a line isn't sent alone. 0.30 is validated for d3-mini.",
                    "低于该值的句子不会单独发送。0.30 已针对 d3-mini 验证。",
                )
            } else {
                tr!(
                    "Au-dessous, la réplique ne part pas seule. Propre à chaque modèle : « Régler le seuil » le trouve.",
                    "Below it, a line isn't sent alone. Specific to each model: “Tune the threshold” finds it.",
                    "低于该值的句子不会单独发送。每个模型不同：“调整阈值”会找到合适的值。",
                )
            },
            p.faint,
        );
        self.triage_buttons(ui, false, local);
        self.tuning_lines(ui, false);
        // Le secours du tri, et son seuil.
        ui.add_space(8.0);
        kit::list_label(ui, tr!("Secours du tri", "Triage backup", "筛选备用"));
        let acs = self.assistant_state(false);
        self.backup_rows(ui, &acs, Slot::Triage, false, false);
        let backup_engine = chain
            .step(Slot::Triage)
            .and_then(|s| s.backups.first())
            .map(|b| b.engine.clone());
        if let Some(b) = self.cfg.assistant.triage.backup.as_mut() {
            ui.add_space(4.0);
            threshold_slider(
                ui,
                tr!("Seuil du secours", "Backup threshold", "备用阈值"),
                &mut b.threshold,
            );
            self.triage_buttons(ui, true, backup_engine == Some(EngineId::D3Mini));
            self.tuning_lines(ui, true);
        }
        let _ = p;
    }

    /// « Régler » le seuil (choix ou secours) ; « Essayer » le choix.
    /// `local` : d3-mini, qui ne tourne d'ordinaire qu'avec l'assistant.
    fn triage_buttons(&mut self, ui: &mut Ui, backup: bool, local: bool) {
        let on_demand = tr!(
            "d3-mini n'est lancé qu'avec l'assistant : ceci ne marche que s'il tourne déjà.",
            "d3-mini only starts with the assistant: this works only if it's already running.",
            "d3-mini 只随助手启动：仅当它已在运行时才有效。",
        );
        let busy = self.tuning_busy();
        let mut tune = false;
        let mut try_it = false;
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let tune_button = kit::button(
                ui,
                icons::FUNNEL,
                tr!("Régler le seuil", "Tune the threshold", "调整阈值"),
                Button::Quiet,
                !busy,
            )
            .on_hover_text(tr!(
                format!(
                    "Envoie au modèle {} phrases d'essai (jamais une conversation) et garde le seuil le plus haut qui garde toutes celles à garder, avec une marge. Sur un service, autant d'appels.",
                    calibration::samples().len()
                ),
                format!(
                    "Sends the model {} test sentences (never a conversation) and keeps the highest threshold that keeps all those to keep, with a margin. On a service, as many calls.",
                    calibration::samples().len()
                ),
                format!(
                    "向模型发送 {} 句测试句（绝不是对话），选取能保留所有应保留句子的最高阈值并留有余量。使用服务时会产生同样多的调用。",
                    calibration::samples().len()
                ),
            ));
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
                    tr!("Essayer", "Try", "试用"),
                    Button::Quiet,
                    !matches!(self.triage_tried(), Some(None)),
                )
                .on_hover_text(tr!(
                    "Envoie une phrase d'essai au modèle de tri.",
                    "Sends one test sentence to the triage model.",
                    "向筛选模型发送一句测试句。",
                ));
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
                    tr!(
                        format!("Réponse en {s} : phrase d'essai gardée ({n})."),
                        format!("Answer in {s}: test sentence kept ({n})."),
                        format!("{s} 内响应：测试句已保留（{n}）。"),
                    )
                } else {
                    tr!(
                        format!(
                            "Réponse en {s} : phrase d'essai écartée ({n}) ; le seuil est peut-être trop haut."
                        ),
                        format!(
                            "Answer in {s}: test sentence dropped ({n}); the threshold may be too high."
                        ),
                        format!("{s} 内响应：测试句被跳过（{n}）；阈值可能过高。"),
                    )
                };
                note(ui, &text, if keep { p.local } else { p.warn });
            }
            Some(Some(Err(e))) => note(
                ui,
                &tr!(
                    format!("Essai en échec : {e}"),
                    format!("Test failed: {e}"),
                    format!("试用失败：{e}"),
                ),
                p.warn,
            ),
            None => {}
        }
    }

    /// Avancement ou résultat du réglage du seuil, s'il porte sur `backup`.
    fn tuning_lines(&mut self, ui: &mut Ui, backup: bool) {
        let p = pal();
        let Some(tuning) = self.tuning() else {
            return;
        };
        let decimal = |v: f64| crate::i18n::number(v, 2);
        match tuning {
            Tuning::Running {
                backup: b,
                done,
                total,
            } if b == backup => {
                let mut stop = false;
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.spinner();
                    faint(
                        ui,
                        &tr!(
                            format!("Réglage : {done} / {total} phrases d'essai"),
                            format!("Tuning: {done} / {total} test sentences"),
                            format!("正在调整：{done} / {total} 句测试句"),
                        ),
                    );
                    stop = kit::button(ui, "", tr!("Arrêter", "Stop", "停止"), Button::Quiet, true)
                        .clicked();
                });
                if stop {
                    self.stop_tuning();
                }
            }
            Tuning::Failed { backup: b, error } if b == backup => note(
                ui,
                &tr!(
                    format!("Réglage impossible : {error}"),
                    format!("Tuning failed: {error}"),
                    format!("无法调整：{error}"),
                ),
                p.warn,
            ),
            Tuning::Done {
                backup: b,
                written,
                result: c,
            } if b == backup => {
                let value = decimal(f64::from(c.threshold) / 100.0);
                let (skipped, total) = (c.ordinary_skipped, c.ordinary);
                let text = if written {
                    tr!(
                        format!(
                            "Seuil réglé : {value}. Répliques courantes écartées : {skipped} sur {total}."
                        ),
                        format!(
                            "Threshold set: {value}. Ordinary lines dropped: {skipped} of {total}."
                        ),
                        format!("阈值已设为 {value}。跳过的普通句子：{total} 句中 {skipped} 句。"),
                    )
                } else if c.lost > 0 {
                    tr!(
                        format!(
                            "Ce modèle sépare mal : même au plus bas, il perdrait {} répliques à garder. Seuil non appliqué ; il n'est pas fait pour le tri.",
                            c.lost
                        ),
                        format!(
                            "This model separates poorly: even at the lowest, it would lose {} lines to keep. Threshold not applied; it isn't suited to triage.",
                            c.lost
                        ),
                        format!(
                            "此模型区分效果差：即使阈值最低，也会丢失 {} 句应保留的句子。未应用阈值；它不适合筛选。",
                            c.lost
                        ),
                    )
                } else {
                    tr!(
                        format!(
                            "Seuil trouvé : {value}, non appliqué : le modèle a changé pendant le réglage."
                        ),
                        format!(
                            "Threshold found: {value}, not applied: the model changed during tuning."
                        ),
                        format!("找到阈值 {value}，未应用：调整期间模型已更改。"),
                    )
                };
                note(ui, &text, if written { p.local } else { p.warn });
                if written && c.weak() {
                    note(
                        ui,
                        tr!(
                            "Ce modèle écarte moins de la moitié des répliques courantes : le tri économisera peu.",
                            "This model drops less than half of the ordinary lines: triage will save little.",
                            "此模型跳过的普通句子不到一半：筛选节省有限。",
                        ),
                        p.warn,
                    );
                }
            }
            _ => {}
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
        kit::list_label(ui, tr!("Raccourci", "Shortcut", "快捷键"));
        let (text, warn) = if !launcher::installed() {
            (
                tr!(
                    "GNOME ne transmet le raccourci qu'à une appli ouverte depuis son lanceur : installez-le dans Réglages.",
                    "GNOME only passes the shortcut to an app opened from its launcher: install it in Settings.",
                    "GNOME 只把快捷键传给从启动器打开的应用：请在“设置”中安装启动器。",
                )
                .to_owned(),
                true,
            )
        } else if !launcher::in_app_scope() {
            (
                tr!(
                    "voxbridge n'a pas été ouvert depuis le menu des applications : le raccourci n'y arriverait pas. Fermez-le et rouvrez-le depuis le menu.",
                    "voxbridge wasn't opened from the applications menu: the shortcut wouldn't reach it. Close it and reopen it from the menu.",
                    "voxbridge 不是从应用菜单打开的，快捷键无法传到它。请关闭后从菜单重新打开。",
                )
                .to_owned(),
                true,
            )
        } else if let Some(e) = &state.error {
            (e.clone(), true)
        } else if let Some(keys) = &keys {
            (
                tr!(
                    format!("{keys} : comme « Demander », depuis n'importe quelle fenêtre."),
                    format!("{keys}: same as “Ask”, from any window."),
                    format!("{keys}：与“询问”相同，在任何窗口中都可用。"),
                ),
                false,
            )
        } else if state.triggers.is_some() {
            (
                tr!(
                    "GNOME a refusé le raccourci de l'assistant.",
                    "GNOME refused the assistant's shortcut.",
                    "GNOME 拒绝了助手的快捷键。",
                )
                .to_owned(),
                true,
            )
        } else {
            (
                tr!(
                    "Ctrl+Alt+A par défaut, actif pendant que l'assistant tourne ; GNOME demande votre accord la première fois.",
                    "Ctrl+Alt+A by default, active while the assistant runs; GNOME asks for your consent the first time.",
                    "默认 Ctrl+Alt+A，助手运行时有效；第一次 GNOME 会请求您同意。",
                )
                .to_owned(),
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
            kit::hint(
                ui,
                tr!(
                    "Éteint : allumez « À dire » ou « Fiches » pour qu'il démarre avec la conversation. Le résumé reste possible.",
                    "Off: turn on “What to say” or “Cards” for it to start with the conversation. Summaries stay available.",
                    "已关闭：打开“回答建议”或“提示卡”，它就会随对话启动。摘要仍可使用。",
                ),
            );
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
                kit::callout(
                    ui,
                    p.warn,
                    &tr!(
                        format!(
                            "L'assistant ne démarrera pas : {e}. La conversation démarre sans lui."
                        ),
                        format!(
                            "The assistant won't start: {e}. The conversation starts without it."
                        ),
                        format!("助手无法启动：{e}。对话会在没有助手的情况下开始。"),
                    ),
                );
                ui.add_space(6.0);
                if let Some(pick) = no_key(Slot::Ask).or_else(|| no_key(Slot::Cards)) {
                    self.add_key_button(ui, Some(&pick));
                    ui.add_space(6.0);
                }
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
                    why.push(
                        tr!(
                            "il n'est pas téléchargé",
                            "it isn't downloaded",
                            "它尚未下载",
                        )
                        .to_owned(),
                    );
                }
                if no_key(Slot::Triage).is_some() {
                    why.push(tr!("il n'a pas de clé", "it has no key", "它没有密钥").to_owned());
                }
                let relay = backup.filter(|b| acs.usable(Slot::Triage, b));
                let relay = relay.map(|b| self.pick_name(&b));
                for w in &why {
                    match &relay {
                        Some(name) => kit::hint(
                            ui,
                            &tr!(
                                format!(
                                    "Le tri choisi ne tournera pas ({w}) : son secours, {name}, prend le relais."
                                ),
                                format!(
                                    "The chosen triage won't run ({w}): its backup, {name}, takes over."
                                ),
                                format!("所选筛选无法运行（{w}）：由备用 {name} 接替。"),
                            ),
                        ),
                        None => kit::callout(
                            ui,
                            p.warn,
                            &tr!(
                                format!(
                                    "Le tri ne tournera pas ({w}) : chaque réplique partira, avec bien plus d'appels."
                                ),
                                format!(
                                    "Triage won't run ({w}): every line will be sent, with far more calls."
                                ),
                                format!("筛选无法运行（{w}）：每句话都会发送，调用次数多得多。"),
                            ),
                        ),
                    }
                    ui.add_space(6.0);
                }
                if let Some(pick) = no_key(Slot::Triage) {
                    self.add_key_button(ui, Some(&pick));
                    ui.add_space(6.0);
                }
            }
        }
        let (sent, text) = self.online_text(ASSISTANT_USAGES);
        let (icon, color) = if sent {
            (icons::CLOUD, p.cloud)
        } else {
            (icons::SHIELD_CHECK, p.local)
        };
        kit::status_line(ui, icon, color, &text);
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
        let names = move |name: &str| {
            let given = recap::with_names(&lock_transcript(&transcript), name);
            shown_label(given)
        };
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(CARD)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("Assistant", "Assistant", "助手"))
                            .font(semibold(16.0))
                            .color(p.text),
                    );
                    let launched = self.assistant.launched();
                    let state = if self.assistant.starting()
                        || (launched && !view.running && view.error.is_none())
                    {
                        tr!("démarrage…", "starting…", "正在启动…")
                    } else if launched && view.running {
                        tr!("en marche", "running", "运行中")
                    } else if launched {
                        tr!("en échec", "failed", "失败")
                    } else if view.given.is_empty() && view.cards.is_empty() {
                        // Pas lancé de la session.
                        tr!("éteint", "off", "已关闭")
                    } else {
                        tr!("arrêté", "stopped", "已停止")
                    };
                    ui.label(RichText::new(state).font(regular(12.8)).color(p.faint));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if launched || self.assistant.starting() {
                            let stop = kit::button(
                                ui,
                                icons::STOP,
                                tr!("Arrêter", "Stop", "停止"),
                                Button::Quiet,
                                true,
                            )
                            .on_hover_text(tr!(
                                "Arrête l'assistant seul : la séance continue.",
                                "Stops the assistant only: the session goes on.",
                                "只停止助手：会话继续。",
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
                                tr!("Lancer", "Start", "启动"),
                                Button::Quiet,
                                ready,
                            )
                            .on_hover_text(tr!(
                                "Lit la séance en cours (conversation, traductions), sans rien redémarrer.",
                                "Reads the current session (conversation, translations), without restarting anything.",
                                "读取当前会话（对话、翻译），不会重新开始任何内容。",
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
                                tr!(
                                    format!("{today} appels aujourd'hui à {model}."),
                                    format!("{today} calls today to {model}."),
                                    format!("今天已调用 {model} {today} 次。"),
                                )
                            } else {
                                tr!(
                                    format!("{today} appel aujourd'hui à {model}."),
                                    format!("{today} call today to {model}."),
                                    format!("今天已调用 {model} {today} 次。"),
                                )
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
            tr!("À dire", "What to say", "回答建议"),
            tr!(
                "Sur « Demander » ou le raccourci.",
                "On “Ask” or the shortcut.",
                "按“询问”或快捷键时。",
            ),
            true,
        )
        .clicked()
        {
            a.solicited = !a.solicited;
        }
        if kit::check(
            ui,
            a.auto,
            tr!("Fiches", "Cards", "提示卡"),
            tr!(
                "Quand une réplique en appelle une.",
                "When a line calls for one.",
                "在需要时。",
            ),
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
            kit::hint(
                ui,
                &tr!(
                    format!("Il ne peut pas démarrer : {e}."),
                    format!("It can't start: {e}."),
                    format!("无法启动：{e}。"),
                ),
            );
        }
    }

    /// Poser une question sur la conversation, ou la résumer : sous les
    /// réponses, toujours à portée. Sur deux lignes si le panneau est
    /// étroit.
    pub(super) fn recap_row(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let written = !lock_transcript(&self.seance.transcript()).is_empty();
        let ready = matches!(self.subtitles.phase(), Phase::Idle | Phase::Running);
        let blocked = self.recap_blocked();
        // Sur la page des fichiers, il s'agit du texte du fichier.
        let file = self.seance.holds_file();
        let sent = self.recap_destination().map(|d| {
            tr!(
                format!("Le texte part chez {d}, sans les noms donnés aux voix."),
                format!("The text goes to {d}, without the names given to voices."),
                format!("文字会发送到 {d}，不含给声音起的名字。"),
            )
        });
        let running = self.subtitles.recap.running();
        let can_ask = ready && written && blocked.is_none() && !running;
        let why_not = match blocked {
            Some(e) => e,
            None if running => tr!(
                "Une réponse est en cours.",
                "An answer is coming.",
                "正在回答。",
            )
            .to_owned(),
            None if !written => tr!(
                "Rien n'est encore écrit.",
                "Nothing is written yet.",
                "还没有写下任何内容。",
            )
            .to_owned(),
            None => tr!(
                "La conversation démarre ou s'arrête.",
                "The conversation is starting or stopping.",
                "对话正在开始或停止。",
            )
            .to_owned(),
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
            summary = send_button(
                ui,
                icons::NOTE,
                tr!("Résumer", "Summarise", "总结"),
                can_ask,
            );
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
                tr!("Envoyer", "Send", "发送"),
                can_ask && asked,
            );
            let field = ui.add(
                crate::theme::field(&mut r.question)
                    .id_salt("conversation_question")
                    .hint_text(if file {
                        tr!(
                            "Une question sur ce texte",
                            "A question about this text",
                            "关于这段文字的问题",
                        )
                    } else {
                        tr!(
                            "Une question sur la conversation",
                            "A question about the conversation",
                            "关于对话的问题",
                        )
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
        let question = send.then(|| std::mem::take(&mut r.question));
        if summary || question.is_some() {
            r.show_latest = true;
            self.recap_ask(question, ctx);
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
        section(
            ui,
            tr!("Résumé et questions", "Summary and questions", "摘要与提问"),
        );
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
                            .unwrap_or_else(|| tr!("Résumé", "Summary", "摘要").to_owned());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let label = if a.done.is_some() {
                                tr!("Effacer", "Clear", "清除")
                            } else {
                                tr!("Annuler", "Cancel", "取消")
                            };
                            if kit::button(ui, "", label, Button::Quiet, true).clicked() {
                                closed = Some(i);
                            }
                            if matches!(a.done, Some(Ok(_)))
                                && kit::button(
                                    ui,
                                    "",
                                    tr!("Copier", "Copy", "复制"),
                                    Button::Quiet,
                                    true,
                                )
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
                                faint(ui, tr!("Réponse en cours…", "Answer coming…", "正在回答…"));
                            });
                        }
                        Some(Err(e)) => kit::callout(ui, p.warn, e),
                        Some(Ok(true)) => kit::hint(
                            ui,
                            tr!(
                                "Réponse coupée : trop longue.",
                                "Answer cut: too long.",
                                "回答被截断：太长。",
                            ),
                        ),
                        Some(Ok(false)) => {}
                    }
                });
            }
        }
        ui.add_space(6.0);
        faint(
            ui,
            tr!(
                "Le modèle peut se tromper : une heure mène au passage cité.",
                "The model can be wrong: a time leads to the quoted passage.",
                "模型可能出错：点击时间可查看引用的段落。",
            ),
        );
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
        ui.add(egui::Slider::new(value, 5..=90).show_value(false));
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
        .on_hover_text(tr!(
            "Voir ce passage dans la conversation",
            "See this passage in the conversation",
            "在对话中查看这一段",
        ))
}

/// L'assistant tourne ou se branche.
fn launched_now(a: &super::assistant::AssistantUi) -> bool {
    a.launched() || a.starting()
}

/// Allumer ou éteindre un mode de l'assistant, en tête de sa liste.
fn mode_check(ui: &mut Ui, on: &mut bool, detail: &str) {
    if kit::check(ui, *on, tr!("Allumé", "On", "开启"), detail, true).clicked() {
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
    section(ui, tr!("À dire", "What to say", "回答建议"));
    if let Some(a) = &view.answer
        && matches!(
            a.state,
            AnswerState::Waiting | AnswerState::TextPending | AnswerState::NoText
        )
    {
        answer_text(ui, a);
        ui.add_space(6.0);
    }
    if view.given.is_empty() {
        faint(
            ui,
            tr!(
                "« Demander », en haut, ou le raccourci, après une réplique.",
                "“Ask”, at the top, or the shortcut, after a line.",
                "在一句话之后按顶部的“询问”或快捷键。",
            ),
        );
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
                    RichText::new(tr!("à l'écran", "on screen", "屏幕上"))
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
        answer_text(ui, &given.answer);
        ui.add_space(8.0);
    }
}

/// Une réponse : son état (en attente, coupée…), puis son texte.
fn answer_text(ui: &mut Ui, answer: &Answer) {
    let p = pal();
    if let Some(status) = answer.status() {
        let color = match answer.state {
            AnswerState::Failed | AnswerState::Incomplete => p.warn,
            _ => p.sub,
        };
        ui.label(RichText::new(status).font(regular(12.5)).color(color));
    }
    if !answer.text.trim().is_empty() {
        ui.add(
            egui::Label::new(
                RichText::new(&answer.text)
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
    section(ui, tr!("Fiches", "Cards", "提示卡"));
    if let Some(e) = &view.cards_error {
        kit::hint(
            ui,
            &tr!(
                format!("Dernière demande en échec : {e}"),
                format!("Last request failed: {e}"),
                format!("上一次请求失败：{e}"),
            ),
        );
    }
    if let Some(t) = &view.triage {
        faint(
            ui,
            &tr!(
                format!(
                    "Tri : {} répliques gardées, {} écartées.",
                    t.kept, t.skipped
                ),
                format!("Triage: {} lines kept, {} dropped.", t.kept, t.skipped),
                format!("筛选：保留 {} 句，跳过 {} 句。", t.kept, t.skipped),
            ),
        );
        if let Some(server) = &t.server {
            faint(ui, server);
        }
        if let Some(e) = &t.error {
            kit::hint(
                ui,
                &tr!(
                    format!("Dernier incident du tri : {e}"),
                    format!("Last triage incident: {e}"),
                    format!("筛选最近的问题：{e}"),
                ),
            );
        }
    }
    if view.cards.is_empty() {
        faint(
            ui,
            tr!(
                "Les fiches arrivent quand une réplique en appelle une.",
                "Cards arrive when a line calls for one.",
                "当某句话需要时会出现提示卡。",
            ),
        );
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
        ui.add(
            egui::Label::new(RichText::new(&card.text).font(regular(14.0)).color(p.text)).wrap(),
        );
    }
}

pub(super) fn card_kind(kind: CardKind) -> &'static str {
    match kind {
        CardKind::Question => tr!("Question", "Question", "问题"),
        CardKind::Verification => tr!("Vérification", "Check", "核实"),
        CardKind::Term => tr!("Terme", "Term", "术语"),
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
