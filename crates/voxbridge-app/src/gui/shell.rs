//! Coquille de la fenêtre : barre de titre, barre latérale des activités,
//! page Réglages (langue, thème, superposition, raccourcis et lanceur, ce
//! qui part en ligne).

use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, RichText, Stroke};
use voxbridge_core::catalog::Activity;
use voxbridge_core::config::{InterfaceLanguage, OverlayPosition, OverlaySize, ThemeChoice};
use voxbridge_core::usages::{self, Sink};

use super::VoxApp;
use super::record::Asked;
use crate::dictation::launcher;
use crate::i18n::{self, tr};
use crate::overlay::{Answer, AnswerState, Line, Order, OverlayError, SharedOverlay};
use crate::{appearance, icons, kit, theme};

/// Durée de l'aperçu de la superposition (les sous-titres se cachent
/// d'eux-mêmes après [`crate::overlay::HIDE_AFTER`]).
const PREVIEW: Duration = crate::overlay::HIDE_AFTER;

/// Pages de la barre latérale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Page {
    /// Ma voix traduite vers une appli.
    Voice,
    /// Le son d'une appli traduit dans le casque.
    App,
    /// Sous-titres, résumé et assistant.
    Conversation,
    Dictation,
    Reading,
    /// Analyse de fichiers et d'enregistrements.
    Files,
    /// Enchaînements composés par l'utilisateur.
    Workflows,
    /// Services en ligne, modèles sur cette machine, usages.
    Models,
    /// Langue, thème, superposition, raccourcis, ce qui part en ligne.
    Settings,
    /// Premier lancement : en ligne ou sur cet ordinateur (hors de la barre).
    Welcome,
}

impl Page {
    /// Nom de la page dans la barre latérale.
    pub(super) fn label(self) -> &'static str {
        match self {
            Page::Voice => Activity::MyVoice.title(),
            Page::App => Activity::AppAudio.title(),
            Page::Conversation => Activity::Conversation.title(),
            Page::Dictation => Activity::Dictation.title(),
            Page::Reading => Activity::Reading.title(),
            Page::Files => tr!("Fichiers", "Files", "文件"),
            Page::Workflows => tr!("Workflows", "Workflows", "工作流"),
            Page::Models => tr!("Modèles et services", "Models and services", "模型与服务"),
            Page::Settings => tr!("Réglages", "Settings", "设置"),
            Page::Welcome => tr!("Bienvenue", "Welcome", "欢迎"),
        }
    }

    /// Page d'une activité.
    pub(super) fn of(activity: Activity) -> Self {
        match activity {
            Activity::MyVoice => Self::Voice,
            Activity::AppAudio => Self::App,
            Activity::Conversation => Self::Conversation,
            Activity::Dictation => Self::Dictation,
            Activity::Reading => Self::Reading,
        }
    }

    /// Développement : VOXBRIDGE_TAB=lecture ouvre la page de lecture (les
    /// anciens noms d'onglets restent compris).
    pub(super) fn from_env(name: &str) -> Option<Self> {
        Some(match name {
            "voix" | "traduction" => Self::Voice,
            "appli" => Self::App,
            "conversation" | "sous-titres" | "assistant" => Self::Conversation,
            "dictee" => Self::Dictation,
            "lecture" => Self::Reading,
            "fichiers" => Self::Files,
            "workflows" => Self::Workflows,
            "modeles" | "options" => Self::Models,
            "reglages" => Self::Settings,
            "accueil" => Self::Welcome,
            _ => return None,
        })
    }
}

impl VoxApp {
    /// Barre de titre : logo et boutons de la fenêtre.
    pub(super) fn title_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        theme::title_bar_drag(ui, ui.max_rect());
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let logo = RichText::new(icons::WAVEFORM)
                .font(theme::regular(20.0))
                .color(p.text);
            ui.add(egui::Label::new(logo).selectable(false));
            theme::title_bar_name(ui, "voxbridge");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    theme::window_buttons(ui);
                });
                ui.add_space(6.0);
                self.record_button(ui, Asked::Main);
            });
        });
    }

    /// Barre latérale : les activités en haut, modèles et réglages en bas.
    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui) {
        let items = [
            (
                Page::Voice,
                icons::MICROPHONE,
                Page::Voice.label(),
                self.outgoing.running(),
            ),
            (
                Page::App,
                icons::HEADPHONES,
                Page::App.label(),
                self.incoming.running(),
            ),
            (
                Page::Conversation,
                icons::CHATS,
                Page::Conversation.label(),
                self.subtitles.busy() || self.assistant.busy(),
            ),
            (
                Page::Dictation,
                icons::KEYBOARD,
                Page::Dictation.label(),
                self.dictation.running(),
            ),
            (
                Page::Reading,
                icons::SPEAKER_HIGH,
                Page::Reading.label(),
                self.reading.running(),
            ),
            (
                Page::Files,
                icons::FILE_AUDIO,
                Page::Files.label(),
                self.analysis.running(),
            ),
            (
                Page::Workflows,
                icons::FLOW_ARROW,
                Page::Workflows.label(),
                self.workflows.running(),
            ),
        ];
        ui.add_space(4.0);
        for (page, icon, label, live) in items {
            if kit::nav_item(ui, icon, label, self.page == page, live).clicked() {
                self.page = page;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let bottom = [
                (Page::Settings, icons::GEAR_SIX, Page::Settings.label()),
                (Page::Models, icons::CUBE, Page::Models.label()),
            ];
            for (page, icon, label) in bottom {
                if kit::nav_item(ui, icon, label, self.page == page, false).clicked() {
                    self.page = page;
                }
            }
        });
    }

    /// Thème du moment : forcé ou celui du système ; appliqué s'il change.
    pub(super) fn follow_theme(&mut self, ctx: &egui::Context) {
        let dark = appearance::dark(self.cfg.interface.theme, self.system_theme.prefers_dark());
        if dark != theme::pal().dark {
            theme::set_dark(ctx, dark);
        }
    }

    /// Page Réglages : apparence, son, superposition, raccourcis,
    /// enregistrement, ce qui part en ligne.
    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        kit::page_title(
            ui,
            tr!("Réglages", "Settings", "设置"),
            tr!(
                "Langue et thème, le son, la superposition à l'écran, les raccourcis, et ce qui part en ligne.",
                "Language and theme, sound, the on-screen overlay, the shortcuts, and what goes online.",
                "语言和主题、声音、屏幕叠加、快捷键，以及哪些内容会上网。",
            ),
        );
        ui.add_space(24.0);
        kit::group(ui, |ui| {
            self.language_row(ui);
            kit::divider(ui);
            self.theme_row(ui);
        });
        ui.add_space(34.0);
        self.sound_section(ui);
        ui.add_space(34.0);
        self.overlay_section(ui);
        ui.add_space(34.0);
        self.shortcuts_section(ui);
        ui.add_space(34.0);
        self.recording_section(ui);
        ui.add_space(34.0);
        self.online_usages(ui);
    }

    /// Taille et place de la superposition, et un aperçu.
    fn overlay_section(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        let showing = self.overlay_preview.is_some();
        let (icon, label) = if showing {
            (
                icons::EYE_SLASH,
                tr!("Cacher l'aperçu", "Hide the preview", "隐藏预览"),
            )
        } else {
            (
                icons::EYE,
                tr!("Voir un aperçu", "Show a preview", "显示预览"),
            )
        };
        // Une session affiche déjà la sienne (qui suit les changements) :
        // pas de seconde fenêtre par-dessus.
        let session = self.subtitles.busy() || self.assistant.busy() || self.incoming.running();
        let mut clicked = false;
        kit::section_head(
            ui,
            tr!("Superposition", "Overlay", "屏幕叠加"),
            tr!(
                "Les sous-titres et les réponses de l'assistant, par-dessus les autres fenêtres, vidéo en plein écran comprise.",
                "Subtitles and the assistant's answers, on top of other windows, full-screen video included.",
                "字幕和助手的回答显示在其他窗口之上，包括全屏视频。",
            ),
            190.0,
            |ui| {
                clicked = kit::button(
                    ui,
                    icon,
                    label,
                    kit::Button::Quiet,
                    showing || !session,
                )
                .on_disabled_hover_text(tr!(
                    "Une session est en cours : sa superposition, si elle est affichée, suit vos changements.",
                    "A session is running: its overlay, if shown, follows your changes.",
                    "会话正在进行：如果它显示了屏幕叠加，会随您的更改变化。",
                ))
                .clicked();
            },
        );
        if clicked {
            if showing {
                self.hide_overlay_preview();
            } else {
                self.show_overlay_preview();
            }
        }
        ui.add_space(12.0);
        let sizes = [
            (OverlaySize::Small, tr!("Petite", "Small", "小")),
            (OverlaySize::Medium, tr!("Moyenne", "Medium", "中")),
            (OverlaySize::Large, tr!("Grande", "Large", "大")),
        ];
        let positions = [
            (OverlayPosition::Bottom, tr!("En bas", "Bottom", "底部")),
            (OverlayPosition::Top, tr!("En haut", "Top", "顶部")),
        ];
        let size_width = kit::segmented_width(ui, &sizes.map(|(_, l)| l));
        let position_width = kit::segmented_width(ui, &positions.map(|(_, l)| l));
        let look = &mut self.cfg.interface.overlay;
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::TEXT_AA,
                tr!("Taille", "Size", "大小"),
                tr!(
                    "Celle du texte ; la place prise à l'écran suit.",
                    "The text's; the room taken on screen follows.",
                    "文字的大小；在屏幕上占用的空间随之变化。",
                ),
                size_width,
                |ui| {
                    kit::segmented(ui, &mut look.size, &sizes);
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::ARROWS_DOWN_UP,
                tr!("Position", "Position", "位置"),
                tr!(
                    "Au centre, contre le bas ou le haut de l'écran ; la réponse de l'assistant se met juste à côté.",
                    "Centered, against the bottom or the top of the screen; the assistant's answer sits right next to it.",
                    "居中，靠屏幕底部或顶部；助手的回答紧挨着字幕。",
                ),
                position_width,
                |ui| {
                    kit::segmented(ui, &mut look.position, &positions);
                },
            );
        });
        ui.add_space(10.0);
        match &self.overlay_preview_error {
            Some(e) => kit::callout(ui, p.warn, e),
            None => kit::hint(
                ui,
                tr!(
                    "Un changement s'applique aussitôt, même pendant une session.",
                    "A change applies at once, even during a session.",
                    "更改会立即生效，会话进行中也一样。",
                ),
            ),
        }
    }

    /// La superposition avec un texte d'exemple, à la taille et à la place
    /// choisies ; un changement pendant l'aperçu s'y voit.
    fn show_overlay_preview(&mut self) {
        let overlay = SharedOverlay::default();
        let line = Line {
            label: None,
            color: Color32::WHITE,
            text: tr!(
                "Voici la taille et la place des sous-titres.",
                "This is the size and place of the subtitles.",
                "这是字幕的大小和位置。",
            )
            .to_owned(),
            heard: None,
        };
        let answer = Answer {
            state: AnswerState::Done,
            update: false,
            title: String::new(),
            text: tr!(
                "Et voici celles des réponses de l'assistant.",
                "And this is where the assistant's answers go.",
                "这是助手回答的位置。",
            )
            .to_owned(),
        };
        let sent = overlay
            .send(&Order::Lines(vec![line]))
            .and_then(|()| overlay.send(&Order::Answer(answer)));
        match sent {
            Ok(()) => {
                self.overlay_preview = Some((overlay, Instant::now()));
                self.overlay_preview_error = None;
            }
            Err(OverlayError::Failed(e)) => self.overlay_preview_error = Some(e),
            Err(OverlayError::Closed) => {}
        }
    }

    fn hide_overlay_preview(&mut self) {
        if let Some((overlay, _)) = self.overlay_preview.take() {
            // Arrêt (jusqu'à 0,5 s) hors de la fenêtre.
            std::thread::spawn(move || overlay.close());
        }
    }

    /// Fin de l'aperçu à son terme, quelle que soit la page affichée.
    pub(super) fn overlay_preview_tick(&mut self, ctx: &egui::Context) {
        if let Some((_, since)) = &self.overlay_preview {
            let left = PREVIEW.saturating_sub(since.elapsed());
            if left.is_zero() {
                self.hide_overlay_preview();
            } else {
                ctx.request_repaint_after(left);
            }
        }
    }

    /// Raccourcis globaux : le lanceur dont ils dépendent, leurs touches, et
    /// où les changer.
    fn shortcuts_section(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        kit::section_head(
            ui,
            tr!("Raccourcis", "Shortcuts", "快捷键"),
            tr!(
                "Ils marchent depuis n'importe quelle fenêtre, si voxbridge a été ouvert depuis le menu des applications.",
                "They work from any window, if voxbridge was opened from the applications menu.",
                "只要 voxbridge 是从应用菜单打开的，它们在任何窗口中都可用。",
            ),
            200.0,
            |ui| self.change_keys_button(ui),
        );
        ui.add_space(12.0);
        let state = dev_shortcuts().unwrap_or_else(|| self.shortcut_state());
        let known = |k: Option<&String>| k.filter(|k| !k.is_empty()).cloned();
        let dictation = state
            .triggers
            .as_ref()
            .and_then(|t| known(t.dictation.as_ref()));
        let assistant = state
            .triggers
            .as_ref()
            .and_then(|t| known(t.assistant.as_ref()));
        let declared = state.triggers.is_some();
        kit::group(ui, |ui| {
            self.launcher_row(ui);
            kit::divider(ui);
            shortcut_row(
                ui,
                icons::KEYBOARD,
                Activity::Dictation.title(),
                tr!(
                    "Maintenir, parler, relâcher : le texte s'écrit là où se trouve le curseur.",
                    "Hold, speak, let go: the text is written where the cursor is.",
                    "按住、说话、松开：文字会写在光标所在处。",
                ),
                dictation.as_deref(),
                super::dictation_page::default_keys(),
                declared,
            );
            kit::divider(ui);
            shortcut_row(
                ui,
                icons::LIGHTBULB,
                tr!("Demander à l'assistant", "Ask the assistant", "询问助手"),
                tr!(
                    "Une réponse à la dernière réplique, pendant que l'assistant tourne.",
                    "An answer to the last line, while the assistant runs.",
                    "助手运行时，针对最后一句话给出回答。",
                ),
                assistant.as_deref(),
                "Ctrl+Alt+A",
                declared,
            );
        });
        let mut notes: Vec<(bool, String)> = Vec::new();
        if !declared {
            // Pas encore déclarés : les touches proposées à GNOME.
            notes.push((
                false,
                tr!(
                    "Touches proposées : GNOME les reçoit quand la dictée est activée ou l'assistant démarré, et demande votre accord la première fois.",
                    "Suggested keys: GNOME receives them when dictation is on or the assistant is started, and asks for your consent the first time.",
                    "建议的按键：开启听写或启动助手时 GNOME 会收到它们，并在第一次请求您同意。",
                )
                .to_owned(),
            ));
        }
        match &self.dictation.launcher_message {
            Some(Ok(m)) => notes.push((false, m.clone())),
            Some(Err(e)) => notes.push((true, e.clone())),
            None => {}
        }
        if let Some(e) = &state.error {
            notes.push((true, e.clone()));
        }
        if let Some(e) = &self.assistant.settings_error {
            notes.push((true, e.clone()));
        }
        for (warn, text) in notes {
            ui.add_space(10.0);
            if warn {
                kit::callout(ui, p.warn, &text);
            } else {
                kit::hint(ui, &text);
            }
        }
    }

    /// Ce qui part en ligne : pour chaque activité en marche, le moteur
    /// choisi, ses relais et où vont les données.
    fn online_usages(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        kit::section_head(
            ui,
            tr!("Ce qui part en ligne", "What goes online", "哪些内容会上网"),
            tr!(
                "Pour chaque activité en service, le moteur qui servira et où vont les données. Un relais ne sert que si le premier choix ne répond pas.",
                "For each activity in use, the engine that will serve and where the data goes. A backup only serves if the first choice doesn't answer.",
                "每项启用的功能将使用的引擎及数据去向。只有首选无响应时才会使用备用。",
            ),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let list = usages::usages(&self.cfg, &self.chains);
        let ready = self.engine_ready();
        let services = self.cfg.services.clone();
        // Les enchaînements enregistrés, réunis en une ligne : ils ne partent
        // que lancés.
        let workflows = usages::of_workflows(self.workflows.list(), &services);
        let workflows =
            (!workflows.is_empty()).then(|| self.online_sentence(workflows, &[usages::WORKFLOWS]));
        // Où part ce moteur : Google, le nom du service, cet ordinateur.
        let destination = |e: &usages::Engine| match &e.sink {
            Sink::Google => Some("Google".to_owned()),
            Sink::Remote(host) => Some(
                e.service
                    .as_ref()
                    .and_then(|id| services.iter().find(|s| &s.id == id))
                    .map_or_else(|| host.clone(), |s| s.name.clone()),
            ),
            Sink::Local | Sink::Nowhere => None,
        };
        kit::group(ui, |ui| {
            let mut first = true;
            for u in list.iter().filter(|u| u.active) {
                if !first {
                    kit::divider(ui);
                }
                first = false;
                // Le premier moteur prêt est celui qui sert : le choix, ou un
                // relais quand il lui manque sa clé ou son modèle.
                let engines: Vec<&usages::Engine> =
                    std::iter::once(&u.choice).chain(&u.backups).collect();
                let at = engines.iter().position(|e| ready(e));
                let choice = &u.choice.label;
                // Ce qui manque au choix : son modèle (sur cet ordinateur), sa
                // clé (en ligne) ; mal réglé, son libellé le dit déjà.
                let why = match u.choice.sink {
                    Sink::Nowhere => choice.clone(),
                    Sink::Local => tr!(
                        format!("{choice} : modèle pas téléchargé"),
                        format!("{choice}: model not downloaded"),
                        format!("{choice}：模型未下载"),
                    ),
                    _ => tr!(
                        format!("{choice} : clé manquante"),
                        format!("{choice}: key missing"),
                        format!("{choice}：缺少密钥"),
                    ),
                };
                let head = match at {
                    Some(0) => choice.clone(),
                    Some(i) => {
                        let relay = &engines[i].label;
                        tr!(
                            format!("{why} ; {relay} prend le relais"),
                            format!("{why}; {relay} takes over"),
                            format!("{why}；由 {relay} 接替"),
                        )
                    }
                    None => why,
                };
                let served = at.and_then(|i| destination(engines[i]));
                let mut later: Vec<String> = Vec::new();
                for e in at.map_or(&[][..], |i| &engines[i + 1..]) {
                    if ready(e)
                        && let Some(d) = destination(e)
                        && Some(&d) != served.as_ref()
                        && !later.contains(&d)
                    {
                        later.push(d);
                    }
                }
                let sub = if !later.is_empty() {
                    let later = later.join(", ");
                    tr!(
                        format!("{head} ; en secours seulement : {later}."),
                        format!("{head}; only as a backup: {later}."),
                        format!("{head}；仅作备用：{later}。"),
                    )
                } else if at == Some(0) {
                    head
                } else {
                    tr!(format!("{head}."), format!("{head}."), format!("{head}。"))
                };
                let badge = match (at, &served) {
                    (None, _) => kit::Badge::new(
                        icons::WARNING,
                        tr!("Pas prêt", "Not ready", "未就绪"),
                        p.faint,
                    ),
                    (Some(_), Some(d)) => kit::Badge::new(icons::CLOUD, d.clone(), p.warn),
                    (Some(_), None) => kit::Badge::new(
                        icons::DESKTOP,
                        tr!("Cet ordinateur", "This computer", "本机"),
                        p.local,
                    ),
                };
                let width = badge.width(ui);
                kit::row(
                    ui,
                    usage_icon(u.name),
                    super::models_page::usage_title(u.name),
                    &sub,
                    width,
                    |ui| {
                        badge.show(ui);
                    },
                );
            }
            if let Some((sends, text)) = &workflows {
                if !first {
                    kit::divider(ui);
                }
                let badge = if *sends {
                    kit::Badge::new(icons::CLOUD, tr!("En ligne", "Online", "在线"), p.warn)
                } else {
                    kit::Badge::new(
                        icons::DESKTOP,
                        tr!("Cet ordinateur", "This computer", "本机"),
                        p.local,
                    )
                };
                let width = badge.width(ui);
                let title = Page::Workflows.label();
                kit::row(ui, icons::FLOW_ARROW, title, text, width, |ui| {
                    badge.show(ui);
                });
            }
        });
        ui.add_space(10.0);
        kit::hint(
            ui,
            tr!(
                "Les activités désactivées n'envoient rien et ne sont pas listées.",
                "Activities turned off send nothing and are not listed.",
                "已关闭的功能不会发送任何内容，也不在此列出。",
            ),
        );
    }

    /// Le lanceur dans le menu des applications : les raccourcis globaux en
    /// dépendent (GNOME ne les transmet qu'à une appli ouverte par lui).
    fn launcher_row(&mut self, ui: &mut egui::Ui) {
        let (installed, current) = (launcher::installed(), launcher::up_to_date());
        let sub = match (installed, current) {
            (false, _) => tr!(
                "Absent : les raccourcis (dictée, « Demander ») ne marchent pas sans lui.",
                "Missing: the shortcuts (dictation, “Ask”) don't work without it.",
                "未安装：没有它，快捷键（听写、“询问”）无法使用。",
            ),
            (true, false) => tr!(
                "Il ouvre une autre copie de voxbridge, ou son icône a changé : à mettre à jour.",
                "It opens another copy of voxbridge, or its icon changed: update it.",
                "它打开的是另一份 voxbridge，或其图标已更改：请更新。",
            ),
            (true, true) => tr!(
                "voxbridge s'ouvre depuis le menu ; les raccourcis en ont besoin.",
                "voxbridge opens from the menu; the shortcuts need it.",
                "可从菜单打开 voxbridge；快捷键需要它。",
            ),
        };
        let mut action = None;
        kit::row(
            ui,
            icons::APP_WINDOW,
            tr!("Lanceur", "Launcher", "启动器"),
            sub,
            240.0,
            |ui| {
                if installed {
                    let remove = kit::button(
                        ui,
                        "",
                        tr!("Retirer", "Remove", "移除"),
                        kit::Button::Quiet,
                        true,
                    )
                    .on_hover_text(tr!(
                        "Retire voxbridge du menu des applications (le lanceur et son icône).",
                        "Removes voxbridge from the applications menu (the launcher and its icon).",
                        "从应用菜单中移除 voxbridge（启动器及其图标）。",
                    ));
                    if remove.clicked() {
                        action = Some(false);
                    }
                }
                if !(installed && current) {
                    let label = if installed {
                        tr!("Mettre à jour", "Update", "更新")
                    } else {
                        tr!("Installer", "Install", "安装")
                    };
                    if kit::button(ui, "", label, kit::Button::Quiet, true).clicked() {
                        action = Some(true);
                    }
                }
            },
        );
        self.dictation.launcher_message = match action {
            Some(true) => Some(launcher::install().map(|_| {
                tr!(
                    "Lanceur prêt : fermez voxbridge et rouvrez-le depuis le menu des applications.",
                    "Launcher ready: close voxbridge and reopen it from the applications menu.",
                    "启动器已就绪：请关闭 voxbridge，然后从应用菜单重新打开。",
                )
                .to_owned()
            })),
            Some(false) => Some(launcher::remove().map(|()| {
                tr!(
                    "Lanceur retiré du menu des applications.",
                    "Launcher removed from the applications menu.",
                    "已从应用菜单中移除启动器。",
                )
                .to_owned()
            })),
            None => self.dictation.launcher_message.take(),
        };
    }

    fn language_row(&mut self, ui: &mut egui::Ui) {
        let system = i18n::resolve(InterfaceLanguage::Auto, |n| std::env::var(n).ok());
        let label = |choice: InterfaceLanguage| match choice {
            InterfaceLanguage::Auto => {
                let name = system.native_name();
                tr!(
                    format!("Celle du système ({name})"),
                    format!("System language ({name})"),
                    format!("跟随系统（{name}）"),
                )
            }
            InterfaceLanguage::Fr => i18n::Ui::Fr.native_name().to_owned(),
            InterfaceLanguage::En => i18n::Ui::En.native_name().to_owned(),
            InterfaceLanguage::Zh => i18n::Ui::Zh.native_name().to_owned(),
        };
        let current = self.cfg.interface.language;
        let mut chosen = current;
        kit::row(
            ui,
            icons::TRANSLATE,
            tr!("Langue", "Language", "语言"),
            tr!(
                "Celle des menus et des messages de voxbridge.",
                "The language of voxbridge's menus and messages.",
                "voxbridge 菜单和消息使用的语言。",
            ),
            240.0,
            |ui| {
                let combo = egui::ComboBox::from_id_salt("langue_interface")
                    .width(240.0)
                    .selected_text(label(current))
                    .show_ui(ui, |ui| {
                        for choice in InterfaceLanguage::ALL {
                            ui.selectable_value(&mut chosen, choice, label(choice));
                        }
                    });
                // Le nom du chinois s'écrit en chinois : la police avant la liste.
                if combo.response.hovered() || combo.inner.is_some() {
                    theme::need_cjk(ui.ctx());
                }
            },
        );
        if chosen != current {
            self.cfg.interface.language = chosen;
            if i18n::apply(chosen) == i18n::Ui::Zh {
                theme::need_cjk(ui.ctx());
            }
        }
    }

    fn theme_row(&mut self, ui: &mut egui::Ui) {
        let system = self.system_theme.prefers_dark();
        let sub = match (self.cfg.interface.theme, system) {
            (ThemeChoice::Auto, Some(true)) => tr!(
                "Celui du système : sombre en ce moment.",
                "The system's: dark right now.",
                "跟随系统：当前为深色。",
            ),
            (ThemeChoice::Auto, Some(false)) => tr!(
                "Celui du système : clair en ce moment.",
                "The system's: light right now.",
                "跟随系统：当前为浅色。",
            ),
            (ThemeChoice::Auto, None) => tr!(
                "Le bureau ne donne pas son thème : sombre.",
                "The desktop doesn't share its theme: dark.",
                "桌面未提供主题：使用深色。",
            ),
            _ => tr!(
                "Imposé, quel que soit le thème du système.",
                "Forced, whatever the system's theme.",
                "固定使用，不随系统主题变化。",
            ),
        };
        let options = [
            (ThemeChoice::Auto, tr!("Système", "System", "系统")),
            (ThemeChoice::Light, tr!("Clair", "Light", "浅色")),
            (ThemeChoice::Dark, tr!("Sombre", "Dark", "深色")),
        ];
        let labels: Vec<&str> = options.iter().map(|(_, l)| *l).collect();
        let width = kit::segmented_width(ui, &labels);
        let icon = if theme::pal().dark {
            icons::MOON
        } else {
            icons::SUN
        };
        let mut choice = self.cfg.interface.theme;
        kit::row(
            ui,
            icon,
            tr!("Thème", "Theme", "主题"),
            sub,
            width,
            |ui| {
                kit::segmented(ui, &mut choice, &options);
            },
        );
        if choice != self.cfg.interface.theme {
            self.cfg.interface.theme = choice;
            self.follow_theme(ui.ctx());
        }
    }
}

/// Développement : `VOXBRIDGE_SHORTCUTS=gnome|refus|erreur` montre dans
/// Réglages les touches données par GNOME, refusées, ou une erreur du portail
/// (sans ouvrir de session du portail).
fn dev_shortcuts() -> Option<crate::shortcuts::ShortcutState> {
    use crate::dictation::portal::Triggers;
    use crate::shortcuts::ShortcutState;
    let given = |dictation: Option<&str>, assistant: Option<&str>| {
        Some(Triggers {
            dictation: dictation.map(str::to_owned),
            assistant: assistant.map(str::to_owned),
        })
    };
    Some(match std::env::var("VOXBRIDGE_SHORTCUTS").ok()?.as_str() {
        "gnome" => ShortcutState {
            triggers: given(Some("Super+D"), Some("Ctrl+Alt+A")),
            ..Default::default()
        },
        "refus" => ShortcutState {
            triggers: given(Some("Ctrl+Alt+Espace"), None),
            ..Default::default()
        },
        "erreur" => ShortcutState {
            error: Some("Le portail des raccourcis ne répond pas.".to_owned()),
            ..Default::default()
        },
        _ => return None,
    })
}

/// Un raccourci : ce qu'il fait et ses touches (`keys` : celles que GNOME a
/// données ; sinon `proposed`, en gris, si rien n'est encore déclaré).
fn shortcut_row(
    ui: &mut egui::Ui,
    icon: &str,
    title: &str,
    sub: &str,
    keys: Option<&str>,
    proposed: &str,
    declared: bool,
) {
    let p = theme::pal();
    let (text, color) = match keys {
        Some(k) => (k.to_owned(), p.text),
        None if declared => (
            tr!("Refusé par GNOME", "Refused by GNOME", "被 GNOME 拒绝").to_owned(),
            p.warn,
        ),
        None => (proposed.to_owned(), p.sub),
    };
    kit::row(ui, icon, title, sub, 200.0, |ui| {
        // Dessinées à la taille du texte (un cadre s'étirerait à la hauteur
        // de la ligne quand sa description passe sur deux lignes).
        let galley = ui
            .painter()
            .layout_no_wrap(text, theme::semibold(13.0), color);
        let size = galley.size() + egui::vec2(18.0, 10.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, p.border_strong),
            egui::StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, color);
    });
}

/// Icône d'un usage de [`usages`], celle de sa page.
fn usage_icon(name: &str) -> &'static str {
    match name {
        usages::OUTGOING => icons::MICROPHONE,
        usages::INCOMING => icons::HEADPHONES,
        usages::DICTATION | usages::DICTATION_FIX | usages::DICTATION_TRANSLATE => icons::KEYBOARD,
        usages::READING => icons::SPEAKER_HIGH,
        usages::SUBTITLES | usages::SUBTITLES_TRANSLATED => icons::SUBTITLES,
        usages::SPEAKERS => icons::USERS,
        usages::ANALYSIS => icons::FILE_AUDIO,
        usages::RECAP => icons::NOTE,
        usages::ASSISTANT_TRIAGE => icons::FUNNEL,
        _ => icons::LIGHTBULB,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_tab_names_still_open_their_page() {
        assert_eq!(Page::from_env("options"), Some(Page::Models));
        assert_eq!(Page::from_env("assistant"), Some(Page::Conversation));
        assert_eq!(Page::from_env("sous-titres"), Some(Page::Conversation));
        assert_eq!(Page::from_env("lecture"), Some(Page::Reading));
        assert_eq!(Page::from_env("reglages"), Some(Page::Settings));
        assert_eq!(Page::from_env("inconnu"), None);
    }
}
