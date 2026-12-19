//! Coquille de la fenêtre : barre de titre, barre latérale des activités,
//! page Réglages (langue, thème, lanceur, ce qui part en ligne).

use eframe::egui::{self, Align, Layout, RichText};
use voxbridge_core::config::{InterfaceLanguage, ThemeChoice};
use voxbridge_core::usages::{self, Sink};

use super::VoxApp;
use crate::dictation::launcher;
use crate::i18n::{self, tr};
use crate::{appearance, icons, kit, theme};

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
    /// Services en ligne, modèles sur cette machine, usages.
    Models,
    /// Langue et thème.
    Settings,
}

impl Page {
    /// Nom de la page dans la barre latérale.
    pub(super) fn label(self) -> &'static str {
        match self {
            Page::Voice => tr("Traduire ma voix", "Translate my voice", "翻译我的声音"),
            Page::App => tr("Traduire une appli", "Translate an app", "翻译应用声音"),
            Page::Conversation => tr("Conversation", "Conversation", "对话"),
            Page::Dictation => tr("Dictée", "Dictation", "听写"),
            Page::Reading => tr("Lecture à voix haute", "Read aloud", "朗读"),
            Page::Models => tr("Modèles et services", "Models and services", "模型与服务"),
            Page::Settings => tr("Réglages", "Settings", "设置"),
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
            "modeles" | "options" => Self::Models,
            "reglages" => Self::Settings,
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
            ui.label(
                RichText::new(icons::WAVEFORM)
                    .font(theme::regular(20.0))
                    .color(p.text),
            );
            ui.label(
                RichText::new("voxbridge")
                    .font(theme::semibold(15.5))
                    .color(p.text),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                theme::window_buttons(ui);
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

    /// Page Réglages : langue de l'interface et thème.
    pub(super) fn settings_page(&mut self, ui: &mut egui::Ui) {
        kit::page_title(
            ui,
            tr("Réglages", "Settings", "设置"),
            tr(
                "Langue et apparence de voxbridge, sa place dans le menu des applications, ce qui part en ligne.",
                "Language and appearance of voxbridge, its place in the applications menu, what goes online.",
                "voxbridge 的语言和外观、它在应用菜单中的位置，以及哪些内容会上网。",
            ),
        );
        ui.add_space(24.0);
        kit::group(ui, |ui| {
            self.language_row(ui);
            kit::divider(ui);
            self.theme_row(ui);
            kit::divider(ui);
            self.launcher_row(ui);
        });
        match &self.dictation.launcher_message {
            Some(Ok(m)) => {
                ui.add_space(10.0);
                kit::hint(ui, m);
            }
            Some(Err(e)) => {
                ui.add_space(10.0);
                kit::callout(ui, theme::pal().warn, e);
            }
            None => {}
        }
        ui.add_space(34.0);
        self.online_usages(ui);
    }

    /// Ce qui part en ligne : pour chaque activité en marche, le moteur
    /// choisi, ses relais et où vont les données.
    fn online_usages(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        kit::section_head(
            ui,
            tr("Ce qui part en ligne", "What goes online", "哪些内容会上网"),
            tr(
                "Pour chaque activité en service, le moteur choisi et où vont les données. Un relais ne sert que si le premier choix manque.",
                "For each activity in use, the chosen engine and where the data goes. A backup only serves if the first choice is missing.",
                "每项启用的功能所选的引擎及数据去向。只有首选不可用时才会使用备用。",
            ),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let list = usages::usages(&self.cfg);
        let shown = list.iter().filter(|u| u.active);
        kit::group(ui, |ui| {
            let mut first = true;
            for u in shown {
                if !first {
                    kit::divider(ui);
                }
                first = false;
                let mut sub = u.choice.label.clone();
                if !u.backups.is_empty() {
                    let backups: Vec<&str> = u.backups.iter().map(|b| b.label.as_str()).collect();
                    let backups = backups.join(tr(", puis ", ", then ", "，然后 "));
                    sub = tr(
                        format!("{sub} ; relais : {backups}"),
                        format!("{sub}; backup: {backups}"),
                        format!("{sub}；备用：{backups}"),
                    );
                }
                let badge = match &u.choice.sink {
                    Sink::Google => kit::Badge::new(icons::CLOUD, "Google", p.warn),
                    Sink::Remote(host) => kit::Badge::new(icons::CLOUD, host.clone(), p.warn),
                    Sink::Local => kit::Badge::new(
                        icons::DESKTOP,
                        tr("Cet ordinateur", "This computer", "本机"),
                        p.local,
                    ),
                    Sink::Nowhere => kit::Badge::new(
                        icons::WARNING,
                        tr("Pas de moteur", "No engine", "无引擎"),
                        p.faint,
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
        });
        ui.add_space(10.0);
        kit::hint(
            ui,
            tr(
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
            (false, _) => tr(
                "Absent : les raccourcis (dictée, « Demander ») ne marchent pas sans lui.",
                "Missing: the shortcuts (dictation, “Ask”) don't work without it.",
                "未安装：没有它，快捷键（听写、“询问”）无法使用。",
            ),
            (true, false) => tr(
                "Il ouvre une autre copie de voxbridge, ou son icône a changé : à mettre à jour.",
                "It opens another copy of voxbridge, or its icon changed: update it.",
                "它打开的是另一份 voxbridge，或其图标已更改：请更新。",
            ),
            (true, true) => tr(
                "voxbridge s'ouvre depuis le menu ; les raccourcis en ont besoin.",
                "voxbridge opens from the menu; the shortcuts need it.",
                "可从菜单打开 voxbridge；快捷键需要它。",
            ),
        };
        let mut action = None;
        kit::row(
            ui,
            icons::APP_WINDOW,
            tr("Lanceur", "Launcher", "启动器"),
            sub,
            240.0,
            |ui| {
                if installed {
                    let remove = kit::button(
                        ui,
                        "",
                        tr("Retirer", "Remove", "移除"),
                        kit::Button::Quiet,
                        true,
                    )
                    .on_hover_text(tr(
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
                        tr("Mettre à jour", "Update", "更新")
                    } else {
                        tr("Installer", "Install", "安装")
                    };
                    if kit::button(ui, "", label, kit::Button::Quiet, true).clicked() {
                        action = Some(true);
                    }
                }
            },
        );
        self.dictation.launcher_message = match action {
            Some(true) => Some(launcher::install().map(|_| {
                tr(
                    "Lanceur prêt : fermez voxbridge et rouvrez-le depuis le menu des applications.",
                    "Launcher ready: close voxbridge and reopen it from the applications menu.",
                    "启动器已就绪：请关闭 voxbridge，然后从应用菜单重新打开。",
                )
                .to_owned()
            })),
            Some(false) => Some(launcher::remove().map(|()| {
                tr(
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
                tr(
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
            tr("Langue", "Language", "语言"),
            tr(
                "Les pages refaites suivent cette langue ; les autres restent en français pour l'instant.",
                "Redesigned pages follow this language; the others stay in French for now.",
                "已重新设计的页面使用此语言；其他页面暂时仍为法语。",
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
            (ThemeChoice::Auto, Some(true)) => tr(
                "Celui du système : sombre en ce moment.",
                "The system's: dark right now.",
                "跟随系统：当前为深色。",
            ),
            (ThemeChoice::Auto, Some(false)) => tr(
                "Celui du système : clair en ce moment.",
                "The system's: light right now.",
                "跟随系统：当前为浅色。",
            ),
            (ThemeChoice::Auto, None) => tr(
                "Le bureau ne donne pas son thème : sombre.",
                "The desktop doesn't share its theme: dark.",
                "桌面未提供主题：使用深色。",
            ),
            _ => tr(
                "Imposé, quel que soit le thème du système.",
                "Forced, whatever the system's theme.",
                "固定使用，不随系统主题变化。",
            ),
        };
        let options = [
            (ThemeChoice::Auto, tr("Système", "System", "系统")),
            (ThemeChoice::Light, tr("Clair", "Light", "浅色")),
            (ThemeChoice::Dark, tr("Sombre", "Dark", "深色")),
        ];
        let labels: Vec<&str> = options.iter().map(|(_, l)| *l).collect();
        let width = kit::segmented_width(ui, &labels);
        let icon = if theme::pal().dark {
            icons::MOON
        } else {
            icons::SUN
        };
        let mut choice = self.cfg.interface.theme;
        kit::row(ui, icon, tr("Thème", "Theme", "主题"), sub, width, |ui| {
            kit::segmented(ui, &mut choice, &options);
        });
        if choice != self.cfg.interface.theme {
            self.cfg.interface.theme = choice;
            self.follow_theme(ui.ctx());
        }
    }
}

/// Icône d'un usage de [`usages`], celle de sa page.
fn usage_icon(name: &str) -> &'static str {
    match name {
        usages::OUTGOING => icons::MICROPHONE,
        usages::INCOMING => icons::HEADPHONES,
        usages::DICTATION | usages::DICTATION_FIX => icons::KEYBOARD,
        usages::READING => icons::SPEAKER_HIGH,
        usages::SUBTITLES | usages::SUBTITLES_TRANSLATED => icons::SUBTITLES,
        usages::SPEAKERS => icons::USERS,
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
