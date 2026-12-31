//! Coquille de la fenêtre : barre de titre, barre latérale des activités,
//! page Réglages (langue, thème, superposition, raccourcis et lanceur, ce
//! qui part en ligne).

use std::time::{Duration, Instant};
use voxbridge_core::config::{DictationOutput, DictationTrigger};

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke};
use voxbridge_core::catalog::{self, Activity, Slot};
use voxbridge_core::config::{
    InterfaceLanguage, OverlayPosition, OverlaySize, SidebarChoice, ThemeChoice,
};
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

/// Pages de la barre latérale, de haut en bas : Alt+1 à Alt+9.
pub(super) const SIDEBAR: [Page; 9] = [
    Page::Voice,
    Page::App,
    Page::Conversation,
    Page::Dictation,
    Page::Reading,
    Page::Files,
    Page::Workflows,
    Page::Models,
    Page::Settings,
];

/// Alt+chiffre : le rang du chiffre, et si la touche est tenue. La touche
/// physique compte : sur un clavier français, la rangée des chiffres donne
/// « & é " » sans Maj. Alt et non Ctrl : Ctrl+« - » (la touche 6 d'un tel
/// clavier) rapetisse l'affichage.
fn alt_digit(event: &egui::Event) -> Option<(usize, bool)> {
    const DIGITS: [egui::Key; 9] = [
        egui::Key::Num1,
        egui::Key::Num2,
        egui::Key::Num3,
        egui::Key::Num4,
        egui::Key::Num5,
        egui::Key::Num6,
        egui::Key::Num7,
        egui::Key::Num8,
        egui::Key::Num9,
    ];
    match event {
        egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat,
            modifiers,
        } if modifiers.alt && !modifiers.command && !modifiers.ctrl && !modifiers.shift => {
            let at = physical_key.unwrap_or(*key);
            let rank = DIGITS.iter().position(|d| *d == at)?;
            Some((rank, *repeat))
        }
        _ => None,
    }
}

/// La page demandée par Alt+chiffre.
fn page_asked(events: &[egui::Event]) -> Option<Page> {
    let mut asked = events.iter().filter_map(alt_digit);
    asked.find(|(_, held)| !held).map(|(rank, _)| SIDEBAR[rank])
}

/// Un Alt+chiffre n'écrit pas dans le champ où l'on tape (egui donne aussi
/// son caractère comme texte), même tenu ou devant une question.
fn drop_digit_text(events: &mut Vec<egui::Event>) {
    if events.iter().any(|e| alt_digit(e).is_some()) {
        events.retain(|e| !matches!(e, egui::Event::Text(_)));
    }
}

/// Le raccourci d'une page, écrit.
fn page_keys(page: Page) -> Option<String> {
    let at = SIDEBAR.iter().position(|p| *p == page)?;
    Some(format!("Alt+{}", at + 1))
}

/// Ce qui manque à un moteur pour servir : son modèle, sa clé ; mal réglé,
/// son libellé le dit déjà.
fn why_not_ready(e: &usages::Engine) -> String {
    let choice = &e.label;
    match e.sink {
        Sink::Nowhere => choice.clone(),
        // Un serveur déclaré de cet ordinateur n'attend que sa clé.
        Sink::Local if e.service.is_none() => tr!("shell.model_not_downloaded"),
        _ => tr!("shell.key_missing"),
    }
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
            Page::Files => tr!("common.files"),
            Page::Workflows => tr!("common.workflows"),
            Page::Models => tr!("shell.models_and_services"),
            Page::Settings => tr!("common.settings"),
            Page::Welcome => tr!("shell.welcome"),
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
            let logo = RichText::new(icons::LOGO)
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

    /// La barre latérale, et ce qui la replie ou la déplie : son bouton et
    /// Ctrl+B. `radius` : le coin de la fenêtre qu'elle touche.
    pub(super) fn sidebar_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, radius: u8) {
        let width = ctx.content_rect().width();
        let mut toggle = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::B));
        // Une question en attente bloque la souris : le clavier aussi.
        if ctx.memory(|m| m.top_modal_layer().is_none())
            && let Some(page) = ctx.input(|i| page_asked(&i.events))
        {
            self.page = page;
        }
        ctx.input_mut(|i| drop_digit_text(&mut i.events));
        let rail = rail_shown(self.cfg.interface.sidebar, width);
        egui::Panel::left("navigation")
            .exact_size(if rail { f32::from(RAIL_W) } else { SIDEBAR_W })
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::pal().sidebar)
                    .inner_margin(Margin {
                        left: SIDE,
                        right: SIDE,
                        top: 6,
                        bottom: 14,
                    })
                    .corner_radius(CornerRadius {
                        sw: radius,
                        ..CornerRadius::ZERO
                    }),
            )
            .show(ui, |ui| toggle |= self.sidebar(ui, rail));
        if toggle {
            self.cfg.interface.sidebar = toggled(self.cfg.interface.sidebar, width);
            ctx.request_repaint();
        }
    }

    /// Les activités en haut ; modèles, réglages et le bouton de repli en
    /// bas. `rail` : réduite à ses icônes. Vrai : le bouton est pressé.
    fn sidebar(&mut self, ui: &mut egui::Ui, rail: bool) -> bool {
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
            let keys = page_keys(page);
            if kit::nav_item(
                ui,
                icon,
                label,
                keys.as_deref(),
                self.page == page,
                live,
                rail,
            )
            .clicked()
            {
                self.page = page;
            }
        }
        let mut toggle = false;
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            // Une icône seule, même barre dépliée : ce n'est pas une page.
            let tip = if rail {
                tr!("shell.expand_the_sidebar")
            } else {
                tr!("shell.collapse_the_sidebar")
            };
            let item = f32::from(RAIL_W - 2 * SIDE);
            ui.allocate_ui(egui::vec2(item, 40.0), |ui| {
                toggle = kit::nav_item(
                    ui,
                    icons::SIDEBAR_SIMPLE,
                    tip,
                    Some("Ctrl+B"),
                    false,
                    false,
                    true,
                )
                .clicked();
            });
            ui.add_space(6.0);
            let bottom = [
                (Page::Settings, icons::GEAR_SIX, Page::Settings.label()),
                (Page::Models, icons::CUBE, Page::Models.label()),
            ];
            for (page, icon, label) in bottom {
                let keys = page_keys(page);
                if kit::nav_item(
                    ui,
                    icon,
                    label,
                    keys.as_deref(),
                    self.page == page,
                    false,
                    rail,
                )
                .clicked()
                {
                    self.page = page;
                }
            }
        });
        toggle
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
            tr!("common.settings"),
            tr!("shell.language_and_theme_sound_the_on"),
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
        ui.add_space(34.0);
        let version = crate::VERSION;
        kit::hint(ui, &tr!("shell.version"));
    }

    /// Taille et place de la superposition, et un aperçu.
    fn overlay_section(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        let showing = self.overlay_preview.is_some();
        let (icon, label) = if showing {
            (icons::EYE_SLASH, tr!("shell.hide_the_preview"))
        } else {
            (icons::EYE, tr!("shell.show_a_preview"))
        };
        // Une session affiche déjà la sienne (qui suit les changements) :
        // pas de seconde fenêtre par-dessus.
        let session = self.subtitles.busy()
            || self.assistant.busy()
            || self.incoming.running()
            || self.outgoing.running();
        let mut clicked = false;
        kit::section_head(
            ui,
            tr!("shell.overlay"),
            tr!("shell.subtitles_and_the_assistants_answers_on"),
            190.0,
            |ui| {
                clicked = kit::button(ui, icon, label, kit::Button::Quiet, showing || !session)
                    .on_disabled_hover_text(tr!("shell.a_session_is_running_its_overlay"))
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
            (OverlaySize::Small, tr!("shell.small")),
            (OverlaySize::Medium, tr!("shell.medium")),
            (OverlaySize::Large, tr!("shell.large")),
        ];
        let positions = [
            (OverlayPosition::Bottom, tr!("shell.bottom")),
            (OverlayPosition::Top, tr!("shell.top")),
        ];
        let size_width = kit::segmented_width(ui, &sizes.map(|(_, l)| l));
        let position_width = kit::segmented_width(ui, &positions.map(|(_, l)| l));
        let look = &mut self.cfg.interface.overlay;
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::TEXT_AA,
                tr!("shell.size"),
                tr!("shell.the_texts_the_room_taken_on"),
                size_width,
                |ui| {
                    kit::segmented(ui, &mut look.size, &sizes);
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::ARROWS_DOWN_UP,
                tr!("shell.position"),
                tr!("shell.centered_against_the_bottom_or_the"),
                position_width,
                |ui| {
                    kit::segmented(ui, &mut look.position, &positions);
                },
            );
        });
        ui.add_space(10.0);
        match &self.overlay_preview_error {
            Some(e) => kit::callout(ui, p.warn, e),
            None => kit::hint(ui, tr!("shell.a_change_applies_at_once_even")),
        }
    }

    /// La superposition avec un texte d'exemple, à la taille et à la place
    /// choisies ; un changement pendant l'aperçu s'y voit.
    fn show_overlay_preview(&mut self) {
        let overlay = SharedOverlay::default();
        let line = Line {
            label: None,
            color: Color32::WHITE,
            text: tr!("shell.this_is_the_size_and_place").to_owned(),
            heard: None,
        };
        let answer = Answer {
            state: AnswerState::Done,
            update: false,
            title: String::new(),
            text: tr!("shell.and_this_is_where_the_assistants").to_owned(),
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
            tr!("shell.shortcuts"),
            tr!("shell.they_work_from_any_window_if"),
            200.0,
            |ui| self.change_keys_button(ui),
        );
        ui.add_space(12.0);
        let state = dev_shortcuts().unwrap_or_else(|| self.shortcut_state());
        let given = state.triggers.as_ref();
        let dictation = given.and_then(|t| t.dictation_keys());
        let assistant = given.and_then(|t| t.assistant_keys());
        let declared = state.triggers.is_some();
        kit::group(ui, |ui| {
            self.launcher_row(ui);
            kit::divider(ui);
            shortcut_row(
                ui,
                icons::KEYBOARD,
                Activity::Dictation.title(),
                match (self.cfg.dictation.output, self.cfg.dictation.trigger) {
                    (DictationOutput::Type, DictationTrigger::Hold) => {
                        tr!("shell.hold_speak_let_go_the_text")
                    }
                    (DictationOutput::Copy, DictationTrigger::Hold) => {
                        tr!("shell.hold_speak_let_go_copy")
                    }
                    (DictationOutput::Type, DictationTrigger::HandsFree) => {
                        tr!("shell.press_speak_press_again_text")
                    }
                    (DictationOutput::Copy, DictationTrigger::HandsFree) => {
                        tr!("shell.press_speak_press_again_copy")
                    }
                },
                dictation.as_deref(),
                super::dictation_page::default_keys(),
                declared,
            );
            kit::divider(ui);
            shortcut_row(
                ui,
                icons::LIGHTBULB,
                tr!("shell.ask_the_assistant"),
                tr!("shell.an_answer_to_the_last_line"),
                assistant.as_deref(),
                super::dictation_page::default_ask_keys(),
                declared,
            );
        });
        let mut notes: Vec<(bool, String)> = Vec::new();
        if !declared {
            // Pas encore déclarés : les touches proposées à GNOME.
            notes.push((
                false,
                tr!("shell.suggested_keys_gnome_receives_them_when").to_owned(),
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
            tr!("shell.what_goes_online"),
            tr!("shell.for_each_activity_in_use_the"),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let rows = self.active_usages();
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
            for (profile, u) in &rows {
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
                let why = why_not_ready(&u.choice);
                let head = match at {
                    Some(0) => choice.clone(),
                    Some(i) => {
                        let relay = &engines[i].label;
                        tr!("shell.takes_over")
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
                    let later = later.join(tr!("common.list_comma"));
                    tr!("shell.only_as_a_backup")
                } else if at == Some(0) {
                    head
                } else {
                    tr!("shell.sentence")
                };
                let badge = match (at, &served) {
                    (None, _) => kit::Badge::new(icons::WARNING, tr!("shell.not_ready"), p.faint),
                    (Some(_), Some(d)) => kit::Badge::new(icons::CLOUD, d.clone(), p.cloud),
                    (Some(_), None) => {
                        kit::Badge::new(icons::DESKTOP, tr!("common.this_computer"), p.local)
                    }
                };
                let width = badge.width(ui);
                let usage = super::models_page::usage_title(u.name);
                let title = match profile {
                    Some(profile) => {
                        tr!("shell.usage_of_profile", usage = usage, profile = profile)
                    }
                    None => usage.to_owned(),
                };
                kit::row(ui, usage_icon(u.name), &title, &sub, width, |ui| {
                    badge.show(ui);
                });
            }
            if let Some((reach, text)) = &workflows {
                if !first {
                    kit::divider(ui);
                }
                // Comme les autres lignes : où tourne ce qui sert ; un secours
                // en ligne est dit dessous.
                let badge = if *reach == usages::Reach::Sent {
                    kit::Badge::new(icons::CLOUD, tr!("common.online"), p.cloud)
                } else {
                    kit::Badge::new(icons::DESKTOP, tr!("common.this_computer"), p.local)
                };
                let width = badge.width(ui);
                let title = Page::Workflows.label();
                kit::row(ui, icons::FLOW_ARROW, title, text, width, |ui| {
                    badge.show(ui);
                });
            }
        });
        ui.add_space(10.0);
        kit::hint(ui, tr!("shell.activities_turned_off_send_nothing_and"));
    }

    /// Usages allumés, chacun avec le profil d'application qui le change.
    pub(super) fn active_usages(&mut self) -> Vec<(Option<String>, usages::Usage)> {
        let list = usages::usages(&self.cfg, &self.chains);
        // Après les lignes de la dictée, ce qu'un profil d'application envoie
        // autrement.
        let added = if self.cfg.dictation.enabled {
            self.app_profile_usages(&list)
        } else {
            Vec::new()
        };
        let at = list
            .iter()
            .position(|u| u.name == usages::DICTATION_TRANSLATE)
            .map_or(list.len(), |i| i + 1);
        let mut rows: Vec<(Option<String>, usages::Usage)> =
            list.into_iter().map(|u| (None, u)).collect();
        rows.splice(at..at, added.into_iter().map(|(name, u)| (Some(name), u)));
        // Sans Gemini, personne ne traduit une conversation déjà dans la langue
        // demandée.
        let idle = catalog::idle(&self.cfg, Activity::Conversation, Slot::Translate);
        let ready = self.engine_ready();
        rows.retain(|(_, u)| {
            u.active && !(idle && u.name == usages::SUBTITLES_TRANSLATED && !ready(&u.choice))
        });
        rows
    }

    /// Le lanceur dans le menu des applications : les raccourcis globaux en
    /// dépendent (GNOME ne les transmet qu'à une appli ouverte par lui).
    fn launcher_row(&mut self, ui: &mut egui::Ui) {
        let (installed, current) = (launcher::installed(), launcher::up_to_date());
        let sub = match (installed, current) {
            (false, _) => tr!("shell.missing_the_shortcuts_dictation_ask_dont"),
            (true, false) => tr!("shell.it_opens_another_copy_of_voxbridge"),
            (true, true) => tr!("shell.voxbridge_opens_from_the_menu_the"),
        };
        let mut action = None;
        kit::row(
            ui,
            icons::APP_WINDOW,
            tr!("shell.launcher"),
            sub,
            240.0,
            |ui| {
                if installed {
                    let remove =
                        kit::button(ui, "", tr!("common.remove"), kit::Button::Quiet, true)
                            .on_hover_text(tr!(
                                "shell.removes_voxbridge_from_the_applications_menu"
                            ));
                    if remove.clicked() {
                        action = Some(false);
                    }
                }
                if !(installed && current) {
                    let label = if installed {
                        tr!("shell.update")
                    } else {
                        tr!("shell.install")
                    };
                    if kit::button(ui, "", label, kit::Button::Quiet, true).clicked() {
                        action = Some(true);
                    }
                }
            },
        );
        self.dictation.launcher_message = match action {
            Some(true) => Some(
                launcher::install()
                    .map(|_| tr!("common.launcher_ready_close_voxbridge_and_reopen").to_owned()),
            ),
            Some(false) => Some(
                launcher::remove()
                    .map(|()| tr!("shell.launcher_removed_from_the_applications_menu").to_owned()),
            ),
            None => self.dictation.launcher_message.take(),
        };
    }

    fn language_row(&mut self, ui: &mut egui::Ui) {
        let system = i18n::resolve(InterfaceLanguage::Auto, |n| std::env::var(n).ok());
        let label = |choice: InterfaceLanguage| match choice {
            InterfaceLanguage::Forced(lang) => lang.native_name().to_owned(),
            InterfaceLanguage::Auto => {
                let name = system.native_name();
                tr!("shell.system_language")
            }
        };
        let current = self.cfg.interface.language;
        let mut chosen = current;
        kit::row(
            ui,
            icons::TRANSLATE,
            tr!("shell.language"),
            tr!("shell.the_language_of_voxbridges_menus_and"),
            240.0,
            |ui| {
                egui::ComboBox::from_id_salt("langue_interface")
                    .width(240.0)
                    // Toutes les langues sans défilement.
                    .height(400.0)
                    .selected_text(label(current))
                    .show_ui(ui, |ui| {
                        for choice in InterfaceLanguage::choices() {
                            ui.selectable_value(&mut chosen, choice, label(choice));
                        }
                    });
            },
        );
        if chosen != current {
            self.cfg.interface.language = chosen;
            i18n::apply(chosen);
            if let Some(tray) = &self.tray {
                tray.refresh();
            }
        }
    }

    fn theme_row(&mut self, ui: &mut egui::Ui) {
        let system = self.system_theme.prefers_dark();
        let sub = match (self.cfg.interface.theme, system) {
            (ThemeChoice::Auto, Some(true)) => tr!("shell.the_systems_dark_right_now"),
            (ThemeChoice::Auto, Some(false)) => tr!("shell.the_systems_light_right_now"),
            (ThemeChoice::Auto, None) => tr!("shell.the_desktop_doesnt_share_its_theme"),
            _ => tr!("shell.forced_whatever_the_systems_theme"),
        };
        let options = [
            (ThemeChoice::Auto, tr!("shell.system")),
            (ThemeChoice::Light, tr!("shell.light")),
            (ThemeChoice::Dark, tr!("shell.dark")),
        ];
        let labels: Vec<&str> = options.iter().map(|(_, l)| *l).collect();
        let width = kit::segmented_width(ui, &labels);
        let icon = if theme::pal().dark {
            icons::MOON
        } else {
            icons::SUN
        };
        let mut choice = self.cfg.interface.theme;
        kit::row(ui, icon, tr!("shell.theme"), sub, width, |ui| {
            kit::segmented(ui, &mut choice, &options);
        });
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
            triggers: given(Some("Press <Super>d"), Some("Press <Control><Alt>a")),
            ..Default::default()
        },
        "refus" => ShortcutState {
            triggers: given(Some("Press <Control><Alt>space"), None),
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
        None if declared => (tr!("shell.refused_by_gnome").to_owned(), p.warn),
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

/// Largeur de la barre latérale, avec ses libellés ou réduite à ses icônes,
/// et ses marges de côté.
const SIDEBAR_W: f32 = 228.0;
const RAIL_W: i8 = 64;
const SIDE: i8 = 12;
/// Fenêtre plus étroite : barre réduite d'elle-même, pour que la page garde
/// la place de deux colonnes (la conversation et l'assistant).
const RAIL_BELOW: f32 = 1040.0;

/// La barre est-elle réduite, avec ce choix et une fenêtre de cette largeur ?
fn rail_shown(choice: SidebarChoice, width: f32) -> bool {
    match choice {
        SidebarChoice::Auto => width < RAIL_BELOW,
        SidebarChoice::Full => false,
        SidebarChoice::Rail => true,
    }
}

/// Le choix après un appui (bouton ou Ctrl+B) : la barre change d'état ;
/// revenue à ce que donne la largeur seule, elle redevient automatique.
fn toggled(choice: SidebarChoice, width: f32) -> SidebarChoice {
    let rail = !rail_shown(choice, width);
    if rail == rail_shown(SidebarChoice::Auto, width) {
        SidebarChoice::Auto
    } else if rail {
        SidebarChoice::Rail
    } else {
        SidebarChoice::Full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alt+chiffre suit la barre latérale, quel que soit le clavier ; avec
    /// Ctrl ou Maj en plus, ce n'est plus lui.
    #[test]
    fn alt_and_a_digit_open_the_page_at_that_rank() {
        let press = |key, physical_key, modifiers| egui::Event::Key {
            key,
            physical_key: Some(physical_key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let alt = egui::Modifiers::ALT;
        // Clavier français : la touche 4 donne une apostrophe.
        let azerty = press(egui::Key::Quote, egui::Key::Num4, alt);
        assert_eq!(page_asked(&[azerty]), Some(Page::Dictation));
        let nine = press(egui::Key::Num9, egui::Key::Num9, alt);
        assert_eq!(page_asked(&[nine]), Some(Page::Settings));
        for modifiers in [
            egui::Modifiers::NONE,
            egui::Modifiers::COMMAND,
            egui::Modifiers::ALT | egui::Modifiers::SHIFT,
            egui::Modifiers::ALT | egui::Modifiers::CTRL,
        ] {
            let other = press(egui::Key::Num1, egui::Key::Num1, modifiers);
            assert_eq!(page_asked(&[other]), None, "{modifiers:?}");
        }
        assert_eq!(page_keys(Page::Models).as_deref(), Some("Alt+8"));
        assert_eq!(page_keys(Page::Welcome), None);
    }

    /// Alt+chiffre change de page sans écrire dans le champ ouvert.
    #[test]
    fn alt_and_a_digit_write_nothing() {
        let held = |repeat, modifiers| {
            let mut events = vec![
                egui::Event::Key {
                    key: egui::Key::Minus,
                    physical_key: Some(egui::Key::Num6),
                    pressed: true,
                    repeat,
                    modifiers,
                },
                egui::Event::Text("-".into()),
            ];
            drop_digit_text(&mut events);
            events.len()
        };
        assert_eq!(held(false, egui::Modifiers::ALT), 1);
        assert_eq!(held(true, egui::Modifiers::ALT), 1, "touche tenue");
        assert_eq!(held(false, egui::Modifiers::NONE), 2);
        // AltGr+chiffre écrit « @ » ou « # » : ce n'est pas Alt.
        let altgr = egui::Modifiers::ALT | egui::Modifiers::CTRL;
        assert_eq!(held(false, altgr), 2);
    }

    #[test]
    fn a_missing_key_is_not_a_missing_model() {
        let engine = |sink, service: Option<&str>| usages::Engine {
            label: "moteur".into(),
            sink,
            service: service.map(str::to_owned),
            parts: Vec::new(),
        };
        let choice = "moteur";
        let model = tr!("shell.model_not_downloaded");
        let key = tr!("shell.key_missing");
        assert_eq!(why_not_ready(&engine(Sink::Local, None)), model);
        assert_eq!(why_not_ready(&engine(Sink::Local, Some("s1"))), key);
        assert_eq!(why_not_ready(&engine(Sink::Google, None)), key);
        assert_eq!(why_not_ready(&engine(Sink::Nowhere, None)), "moteur");
    }

    #[test]
    fn the_sidebar_toggles_and_goes_back_to_automatic() {
        use SidebarChoice::{Auto, Full, Rail};
        let (narrow, wide) = (900.0, 1200.0);
        assert!(rail_shown(Auto, narrow) && !rail_shown(Auto, wide));
        for (width, forced) in [(narrow, Full), (wide, Rail)] {
            assert_eq!(toggled(Auto, width), forced);
            assert_eq!(toggled(forced, width), Auto);
        }
        // Un choix fait à une largeur tient à l'autre, et un appui y change
        // toujours l'état de la barre.
        for choice in [Auto, Full, Rail] {
            for width in [narrow, wide] {
                let next = toggled(choice, width);
                assert_ne!(rail_shown(next, width), rail_shown(choice, width));
            }
        }
        assert!(!rail_shown(Full, narrow) && rail_shown(Rail, wide));
    }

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
