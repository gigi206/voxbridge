//! Fenêtre « Séance » : la conversation et l'assistant sortis de la page,
//! à garder à côté d'un appel. La même vue, à un seul endroit à la fois :
//! détachée, la page en garde une ligne ; fermer la fenêtre l'y ramène.
//!
//! Fenêtre « différée » d'egui : elle se dessine d'elle-même, avec le même
//! code et le même état que la page ([`super::Windows`]). Une fenêtre
//! « immédiate », dessinée par la principale, resterait figée quand les deux
//! ont été réduites et qu'on ne rouvre qu'elle (vu à l'essai).

use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, CornerRadius, Layout, Margin, Rect, Ui, ViewportBuilder, ViewportCommand,
    ViewportId, vec2,
};

use super::conversation_page::{Place, TWO_COLUMNS};
use super::record::Asked;
use super::subtitles::Phase;
use super::{FRAME, VoxApp, lock_app, wake};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::theme::{self, pal};

/// Taille à la première ouverture : tient à côté d'une fenêtre d'appel.
const SIZE: egui::Vec2 = vec2(540.0, 860.0);
/// Place laissée au moins autour (barre du haut, dock).
const SCREEN_EDGE: egui::Vec2 = vec2(40.0, 120.0);
/// Les boutons de la barre de titre y tiennent sur une ligne.
const MIN_SIZE: egui::Vec2 = vec2(480.0, 640.0);
/// Hauteur gardée au fil quand l'assistant est dessous.
const THREAD_MIN: f32 = 400.0;
/// Marge autour des deux panneaux, et entre eux (la prise pour les régler).
const MARGIN: i8 = 14;
const GAP: i8 = 6;

/// Place de l'assistant dans la fenêtre, en proportion : elle suit la
/// taille de la fenêtre (egui retiendrait des points, et un panneau rétréci
/// avec elle le resterait).
struct Split {
    share: f32,
    /// Longueur partagée et place de l'assistant, à la dernière image.
    room: f32,
    shown: f32,
}

impl Default for Split {
    fn default() -> Self {
        Self {
            share: 0.4,
            room: 0.0,
            shown: 0.0,
        }
    }
}

impl Split {
    /// Place voulue sur `room` points ; vrai : la fenêtre a changé de
    /// taille, la remettre.
    fn wanted(&mut self, room: f32) -> (f32, bool) {
        let resized = room != self.room;
        self.room = room;
        if resized {
            self.shown = 0.0;
        }
        (room * self.share, resized)
    }

    /// Place montrée : si elle bouge sans la fenêtre, on a tiré la
    /// séparation.
    fn show(&mut self, size: f32) {
        if self.shown > 0.0 && (size - self.shown).abs() > 0.5 {
            self.share = size / self.room;
        }
        self.shown = size;
    }
}

/// La fenêtre de la séance : ouverte ou non, et sa dernière place.
#[derive(Default)]
pub(super) struct SeanceWindow {
    open: bool,
    /// Pas encore dessinée depuis son ouverture.
    fresh: bool,
    /// Place demandée à l'ouverture (celle d'avant) ; ne change pas tant
    /// que la fenêtre est ouverte, egui la remettrait en place.
    asked: Option<Rect>,
    /// Place actuelle, ou à la fermeture.
    last: Option<Rect>,
    /// Taille de la première ouverture : [`SIZE`], ou ce que l'écran permet.
    size: egui::Vec2,
    /// L'assistant dessous, ou à côté.
    below: Split,
    beside: Split,
}

impl SeanceWindow {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    fn id() -> ViewportId {
        ViewportId::from_hash_of("seance")
    }

    /// Ouvre la fenêtre, là où elle était ; ouverte, la met devant.
    pub(super) fn show(&mut self, ctx: &egui::Context) {
        if self.open {
            for order in [ViewportCommand::Minimized(false), ViewportCommand::Focus] {
                ctx.send_viewport_cmd_to(Self::id(), order);
            }
            return;
        }
        self.open = true;
        self.fresh = true;
        self.asked = self.last;
        let screen = ctx.input(|i| i.viewport().monitor_size);
        self.size = SIZE.min(screen.unwrap_or(egui::Vec2::INFINITY) - SCREEN_EDGE);
    }

    /// Retient la place de la fenêtre (agrandie, celle d'avant).
    fn remember(&mut self, place: Option<Rect>, maximized: bool) {
        if !maximized {
            self.last = place.or(self.last);
        }
    }

    /// Déclare la fenêtre à egui, à chaque image de la principale : sans
    /// cela, il la ferme.
    pub(super) fn declare(&self, ctx: &egui::Context, app: &Arc<Mutex<VoxApp>>) {
        if !self.open {
            return;
        }
        let app = Arc::downgrade(app);
        ctx.show_viewport_deferred(Self::id(), self.builder(), move |ui, _| {
            if let Some(app) = app.upgrade() {
                lock_app(&app).seance_view(ui);
            }
        });
    }

    /// La principale vient de relever ce qui est arrivé : la Séance le
    /// montre aussi.
    pub(super) fn follow(&self, ctx: &egui::Context) {
        if self.open {
            ctx.request_repaint_after_for(FRAME, Self::id());
        }
    }

    fn builder(&self) -> ViewportBuilder {
        let builder = ViewportBuilder::default()
            .with_title(tr!(
                "Séance – voxbridge",
                "Session – voxbridge",
                "会话 – voxbridge",
            ))
            .with_app_id("voxbridge")
            .with_min_inner_size(MIN_SIZE)
            // Même cadre dessiné que la principale.
            .with_decorations(false)
            .with_transparent(true);
        match self.asked {
            Some(r) => builder.with_position(r.min).with_inner_size(r.size()),
            None => builder.with_inner_size(self.size),
        }
    }
}

impl VoxApp {
    /// La séance revient dans la page.
    fn attach_seance(&mut self) {
        self.seance_window.open = false;
        self.subtitles.place_list();
    }

    /// Une image de la fenêtre.
    fn seance_view(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if std::mem::take(&mut self.seance_window.fresh) {
            self.subtitles.place_list();
        }
        self.seance_panels(ui, &ctx);
        self.record_question(&ctx, Asked::Seance);
        let (place, closed, acted) = ctx.input(|i| {
            let acted = |e: &egui::Event| {
                use egui::Event::{Key, Paste, PointerButton, Text};
                matches!(e, Key { .. } | Paste(_) | PointerButton { .. } | Text(_))
            };
            let v = i.viewport();
            (
                v.outer_rect,
                v.close_requested(),
                i.events.iter().any(acted),
            )
        });
        self.seance_window
            .remember(place, theme::is_maximized(&ctx));
        if closed {
            self.attach_seance();
        }
        // Ce qu'un geste a changé (démarrer, un réglage…), la principale le
        // relève.
        if closed || acted {
            wake(&ctx);
        }
    }

    fn seance_panels(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        let radius = theme::window_radius(ctx);
        ui.painter()
            .rect_filled(ctx.viewport_rect(), CornerRadius::same(radius), p.canvas);
        egui::Panel::top("seance_titre")
            .exact_size(theme::TITLE_BAR)
            .show_separator_line(false)
            .frame(theme::title_bar_frame(radius, MARGIN))
            .show(ui, |ui| self.seance_title_bar(ui, ctx));
        // L'assistant à côté si la fenêtre est large, sinon dessous ; la
        // séparation se règle à la souris.
        let room = ui.available_size();
        let wide = room.x >= TWO_COLUMNS;
        let (id, length, split) = if wide {
            (
                "seance_assistant_cote",
                room.x,
                &mut self.seance_window.beside,
            )
        } else {
            (
                "seance_assistant_dessous",
                room.y,
                &mut self.seance_window.below,
            )
        };
        let id = egui::Id::new(id);
        let (size, resized) = split.wanted(length);
        if resized {
            ctx.data_mut(|d| d.remove::<egui::PanelState>(id));
        }
        let (panel, margin) = if wide {
            (
                egui::Panel::right(id).size_range(320.0..=room.x - 360.0),
                Margin {
                    left: GAP,
                    ..Margin::same(MARGIN)
                },
            )
        } else {
            (
                egui::Panel::bottom(id).size_range(150.0..=(room.y - THREAD_MIN).max(151.0)),
                Margin {
                    top: GAP,
                    ..Margin::same(MARGIN)
                },
            )
        };
        let shown = panel
            .default_size(size)
            .resizable(true)
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(margin))
            .show(ui, |ui| {
                scrolled(ui, "seance_assistant", |ui| {
                    self.assistant_panel(ui, ctx, Some(Place::Window));
                });
            })
            .response
            .rect;
        let w = &mut self.seance_window;
        if wide {
            w.beside.show(shown.width());
        } else {
            w.below.show(shown.height());
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(Margin {
                left: MARGIN,
                right: if wide { GAP } else { MARGIN },
                top: MARGIN,
                bottom: if wide { MARGIN } else { GAP },
            }))
            .show(ui, |ui| {
                scrolled(ui, "seance_fil", |ui| {
                    self.conversation_live(ui, Place::Window);
                });
            });
        theme::window_edges(ctx);
    }

    /// Barre de titre : le nom, « Demander », démarrer ou arrêter la
    /// conversation, les boutons de la fenêtre.
    fn seance_title_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        theme::title_bar_drag(ui, ui.max_rect());
        let idle = self.subtitles.phase() == Phase::Idle;
        // Une traduction tourne seule : elle s'arrête sur sa page, et
        // « Démarrer » (la conversation) semblerait parler d'elle.
        let button = !idle || !self.seance_busy();
        let blocked = idle && button && self.conversation_blocked();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            theme::title_bar_name(ui, tr!("Séance", "Session", "会话"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.scope(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    theme::window_buttons(ui);
                });
                ui.add_space(6.0);
                if button {
                    self.conversation_button(ui, ctx, blocked, Place::Window);
                }
                self.ask_button(ui);
                self.record_button(ui, Asked::Seance);
            });
        });
    }

    /// « Détacher », dans l'en-tête de la conversation.
    pub(super) fn detach_button(&mut self, ui: &mut Ui) {
        let detach = kit::button(
            ui,
            icons::ARROW_SQUARE_OUT,
            tr!("Détacher", "Detach", "分离"),
            Button::Quiet,
            true,
        )
        .on_hover_text(tr!(
            "La séance dans sa propre fenêtre, à garder à côté de l'appel.",
            "The session in its own window, to keep next to the call.",
            "在独立窗口中显示会话，可放在通话旁边。",
        ));
        if detach.clicked() {
            self.seance_window.show(ui.ctx());
        }
    }

    /// « Voir la séance », sur les pages des traductions ; rien tant que
    /// rien n'a tourné.
    pub(super) fn seance_button(&mut self, ui: &mut Ui) {
        if self.seance.started_at().is_none() {
            return;
        }
        let show = kit::button(
            ui,
            icons::CHATS,
            tr!("Voir la séance", "Show the session", "查看会话"),
            Button::Small,
            true,
        )
        .on_hover_text(tr!(
            "Tout ce qui s'écrit, traductions et conversation, dans une fenêtre à part : questions, résumé, enregistrement.",
            "Everything being written, translations and conversation, in its own window: questions, summary, saving.",
            "在独立窗口中显示写下的一切（翻译和对话）：提问、摘要、保存。",
        ));
        if show.clicked() {
            self.seance_window.show(ui.ctx());
        }
    }

    /// À la place de la séance, quand elle est dans sa fenêtre.
    pub(super) fn detached_row(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let mut show = false;
        let mut back = false;
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::APP_WINDOW,
                tr!(
                    "La séance est dans sa fenêtre",
                    "The session is in its own window",
                    "会话显示在独立窗口中",
                ),
                tr!(
                    "Les phrases, l'assistant, le résumé et l'enregistrement y sont.",
                    "The sentences, the assistant, the summary and saving are there.",
                    "句子、助手、摘要和保存都在那里。",
                ),
                250.0,
                |ui| {
                    show = kit::button(ui, "", tr!("Montrer", "Show", "显示"), Button::Quiet, true)
                        .clicked();
                    back = kit::button(
                        ui,
                        "",
                        tr!("Ramener ici", "Bring back here", "移回此处"),
                        Button::Quiet,
                        true,
                    )
                    .clicked();
                },
            );
        });
        if show {
            self.seance_window.show(ctx);
        }
        if back {
            self.attach_seance();
        }
    }
}

/// Contenu d'un panneau de la fenêtre ; il ne défile que si elle est trop
/// petite pour lui (les listes ont leur propre défilement).
fn scrolled(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, add);
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    /// La séparation suit la fenêtre en proportion, même passée par une
    /// taille où l'assistant était à l'étroit ; la tirer change la
    /// proportion.
    #[test]
    fn the_split_follows_the_window() {
        let mut s = Split::default();
        assert_eq!(s.wanted(800.0), (320.0, true));
        s.show(320.0);
        assert_eq!(s.wanted(800.0), (320.0, false));
        s.show(320.0);
        // Fenêtre réduite : egui borne l'assistant à 180.
        assert_eq!(s.wanted(500.0), (200.0, true));
        s.show(180.0);
        s.wanted(500.0);
        s.show(180.0);
        assert_eq!(s.wanted(800.0), (320.0, true));
        s.show(320.0);
        // Tirée.
        s.wanted(800.0);
        s.show(400.0);
        assert_eq!(s.wanted(1000.0), (500.0, true));
    }

    /// Rouverte, la fenêtre revient à sa place ; pendant qu'elle est
    /// ouverte, la déplacer ne change pas la place demandée (egui l'y
    /// remettrait) ; agrandie, sa place d'avant reste.
    #[test]
    fn the_window_comes_back_where_it_was() {
        let ctx = egui::Context::default();
        let mut w = SeanceWindow::default();
        w.show(&ctx);
        assert_eq!(w.builder().inner_size, Some(SIZE));
        assert_eq!(w.builder().position, None);
        let place = Rect::from_min_size(pos2(900.0, 60.0), vec2(600.0, 700.0));
        w.remember(Some(place), false);
        assert_eq!(w.builder().position, None);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1200.0));
        w.remember(Some(screen), true);
        // Réduite : egui ne donne pas de place.
        w.remember(None, false);
        w.open = false;
        w.show(&ctx);
        assert_eq!(w.builder().position, Some(place.min));
        assert_eq!(w.builder().inner_size, Some(place.size()));
    }
}
