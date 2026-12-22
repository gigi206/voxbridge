//! Le clavier : un contour sur le contrôle visé, et ce contrôle amené à
//! l'écran. egui déplace le focus (Tab, Maj+Tab, flèches) mais les contrôles
//! dessinés à la main ne le montrent pas, et rien ne défile jusqu'à eux : les
//! deux se font ici, pour tous les contrôles de toutes les fenêtres.

use eframe::egui::{
    self, CornerRadius, Event, Id, Key, RawInput, Stroke, StrokeKind, Ui, ViewportId, accesskit,
};

use crate::theme::{col, pal};

/// Écart du contour autour du contrôle, et son épaisseur.
const OUT: f32 = 2.0;
const WIDTH: f32 = 2.0;
const RADIUS: u8 = 10;

#[derive(Default)]
struct FocusRing {
    /// On navigue au clavier : rien n'est dessiné après un clic.
    keyboard: bool,
    /// Dernier contrôle visé dans chaque fenêtre.
    last: Option<(ViewportId, Id)>,
    /// Contrôle à amener à l'écran à l'image suivante.
    reveal: Option<(ViewportId, Id)>,
}

/// Met le contour en service sur `ctx` (une seule fois, quel que soit le
/// nombre d'appels).
pub fn install(ctx: &egui::Context) {
    ctx.add_plugin(FocusRing::default());
}

impl egui::Plugin for FocusRing {
    fn debug_name(&self) -> &'static str {
        "contour_du_clavier"
    }

    fn input_hook(&mut self, _ctx: &egui::Context, input: &mut RawInput) {
        for event in &input.events {
            match event {
                Event::Key {
                    key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                    pressed: true,
                    ..
                } => self.keyboard = true,
                Event::PointerButton { pressed: true, .. } => self.keyboard = false,
                _ => {}
            }
        }
        // La demande des lecteurs d'écran : egui la traite à la création du
        // contrôle, donc dans la zone qui défile autour de lui.
        if let Some((viewport, id)) = self.reveal
            && viewport == input.viewport_id
        {
            self.reveal = None;
            input
                .events
                .push(Event::AccessKitActionRequest(accesskit::ActionRequest {
                    action: accesskit::Action::ScrollIntoView,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: id.accesskit_id(),
                    data: None,
                }));
        }
    }

    fn on_end_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        let Some(id) = ctx.memory(|m| m.focused()) else {
            self.last = None;
            return;
        };
        let viewport = ctx.viewport_id();
        let moved = self.last != Some((viewport, id));
        self.last = Some((viewport, id));
        // Un champ de saisie montre lui-même qu'il a le clavier.
        if !self.keyboard || ctx.text_edit_focused() {
            return;
        }
        let Some(response) = ctx.read_response(id) else {
            return;
        };
        let (whole, seen) = (response.rect, response.interact_rect);
        let cut = seen.height() < whole.height() - 0.5 || seen.width() < whole.width() - 0.5;
        if moved && cut {
            self.reveal = Some((viewport, id));
            ctx.request_repaint();
        }
        if seen.is_positive() {
            // Coupé comme le contrôle : il ne déborde ni sur la barre de
            // titre ni sur le pied de page.
            ctx.layer_painter(response.layer_id)
                .with_clip_rect(seen.expand(OUT + WIDTH))
                .rect_stroke(
                    whole.expand(OUT),
                    CornerRadius::same(RADIUS),
                    Stroke::new(WIDTH, col::accent_of(pal())),
                    StrokeKind::Outside,
                );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::{self, Button};

    /// Contours dessinés pendant une image : leurs cadres.
    fn rings(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::Rect> {
        shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Rect(r)
                    if r.stroke.width == WIDTH && r.stroke.color == col::accent_of(pal()) =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .collect()
    }

    fn key(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Une liste de boutons qui dépasse sa zone ; rend les contours dessinés,
    /// le cadre de chaque bouton et la zone.
    fn frame(
        ctx: &egui::Context,
        time: f64,
        events: Vec<Event>,
    ) -> (Vec<egui::Rect>, Vec<egui::Rect>, egui::Rect) {
        let input = egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 400.0),
            )),
            events,
            ..Default::default()
        };
        let mut buttons = Vec::new();
        let mut area = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(input, |ui| {
            let out = egui::ScrollArea::vertical()
                .max_height(120.0)
                .show(ui, |ui| {
                    for n in 0..12 {
                        let label = format!("Bouton {n}");
                        buttons.push(kit::button(ui, "", &label, Button::Quiet, true).rect);
                    }
                });
            area = out.inner_rect;
        });
        output.textures_delta.clear();
        (rings(&output.shapes), buttons, area)
    }

    #[test]
    fn tab_shows_a_ring_and_a_click_hides_it() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        assert!(frame(&ctx, 0.0, Vec::new()).0.is_empty());
        frame(&ctx, 0.1, vec![key(Key::Tab)]);
        let (ring, buttons, _) = frame(&ctx, 0.2, Vec::new());
        assert_eq!(ring, [buttons[0].expand(OUT)]);
        let press = Event::PointerButton {
            pos: egui::pos2(390.0, 390.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        };
        assert!(frame(&ctx, 0.3, vec![press]).0.is_empty());
    }

    #[test]
    fn the_control_reached_by_keyboard_is_scrolled_into_view() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut time = 0.0;
        let mut step = |events| {
            time += 0.1;
            frame(&ctx, time, events)
        };
        step(Vec::new());
        // Dixième bouton : bien sous la partie visible.
        for _ in 0..10 {
            step(vec![key(Key::Tab)]);
            step(Vec::new());
        }
        for _ in 0..4 {
            step(Vec::new());
        }
        let (ring, buttons, area) = step(Vec::new());
        assert!(
            area.contains_rect(buttons[9]),
            "{:?} hors de {area:?}",
            buttons[9]
        );
        assert_eq!(ring, [buttons[9].expand(OUT)]);
    }
}
