//! Éléments de la nouvelle interface, aux couleurs de la palette en service
//! ([`theme::pal`]) : ils suivent le thème clair ou sombre, contrairement
//! aux couleurs fixes des pages pas encore refaites.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, Ui, pos2, vec2,
};

use crate::theme::{pal, regular, semibold};

/// Mélange de `color` sur `base` (`amount` de 0 à 1).
pub fn mix(base: Color32, color: Color32, amount: f32) -> Color32 {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(
        m(base.r(), color.r()),
        m(base.g(), color.g()),
        m(base.b(), color.b()),
    )
}

/// Titre de page et sa phrase d'explication.
pub fn page_title(ui: &mut Ui, title: &str, subtitle: &str) {
    let p = pal();
    ui.label(RichText::new(title).font(semibold(25.0)).color(p.text));
    ui.add_space(2.0);
    ui.label(RichText::new(subtitle).font(regular(14.5)).color(p.sub));
}

/// Groupe de réglages : surface bordée, lignes séparées par [`divider`].
pub fn group<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// Trait entre deux lignes d'un groupe.
pub fn divider(ui: &mut Ui) {
    let y = ui.cursor().top();
    ui.painter()
        .hline(ui.min_rect().x_range(), y, Stroke::new(1.0, pal().border));
}

/// Ligne de réglage : icône, titre et explication à gauche, `control` à
/// droite, dans `control_width` points au plus (le texte passe à la ligne
/// avant).
pub fn row(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    sub: &str,
    control_width: f32,
    control: impl FnOnce(&mut Ui),
) -> Response {
    let p = pal();
    egui::Frame::new()
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
                ui.label(RichText::new(icon).font(regular(19.0)).color(p.sub));
                ui.add_space(6.0);
                let text_width = (ui.available_width() - control_width - 24.0).max(120.0);
                ui.vertical(|ui| {
                    ui.set_max_width(text_width);
                    ui.label(RichText::new(title).font(regular(15.0)).color(p.text));
                    if !sub.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(sub).font(regular(12.8)).color(p.sub))
                                .wrap(),
                        );
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), control);
            });
        })
        .response
}

/// Choix exclusif en pastilles accolées ; vrai si la valeur a changé.
pub fn segmented<T: PartialEq + Clone>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let p = pal();
    let pad = 3.0;
    let font = regular(13.5);
    let widths: Vec<f32> = options
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), semibold(13.5), p.text)
                .size()
                .x
                + 28.0
        })
        .collect();
    let total = widths.iter().sum::<f32>() + 2.0 * pad;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 34.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(9), p.well);
    let mut x = rect.left() + pad;
    let mut changed = false;
    for (i, (option, label)) in options.iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(x, rect.top() + pad),
            vec2(widths[i], rect.height() - 2.0 * pad),
        );
        let resp = ui
            .interact(r, ui.id().with(("segment", i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let on = *value == *option;
        if on {
            ui.painter().rect(
                r,
                CornerRadius::same(7),
                p.surface,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(r, CornerRadius::same(7), mix(p.well, p.hover, 0.6));
        }
        let (font, color) = if on {
            (semibold(13.5), p.text)
        } else {
            (font.clone(), p.sub)
        };
        ui.painter()
            .text(r.center(), Align2::CENTER_CENTER, *label, font, color);
        if resp.clicked() && !on {
            *value = option.clone();
            changed = true;
        }
        x += widths[i];
    }
    changed
}

/// Largeur de [`segmented`] pour ces libellés (pour [`row`]).
pub fn segmented_width(ui: &Ui, labels: &[&str]) -> f32 {
    labels
        .iter()
        .map(|label| {
            ui.painter()
                .layout_no_wrap((*label).to_owned(), semibold(13.5), pal().text)
                .size()
                .x
                + 28.0
        })
        .sum::<f32>()
        + 6.0
}

/// Entrée de la barre latérale : icône, libellé, point rouge si l'activité
/// tourne.
pub fn nav_item(ui: &mut Ui, icon: &str, label: &str, selected: bool, live: bool) -> Response {
    let p = pal();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(9), p.hover);
    } else if resp.hovered() {
        painter.rect_filled(rect, CornerRadius::same(9), mix(p.sidebar, p.hover, 0.6));
    }
    let color = if selected { p.text } else { p.sub };
    painter.text(
        rect.left_center() + vec2(12.0, 0.0),
        Align2::LEFT_CENTER,
        icon,
        regular(18.0),
        color,
    );
    let font = if selected {
        semibold(14.5)
    } else {
        regular(14.5)
    };
    let room = rect.width() - 40.0 - if live { 30.0 } else { 8.0 };
    let galley = painter.layout(label.to_owned(), font, color, room);
    painter.galley(
        pos2(rect.left() + 40.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    if live {
        let c = rect.right_center() - vec2(16.0, 0.0);
        painter.circle_filled(c, 7.0, mix(p.sidebar, p.live, 0.22));
        painter.circle_filled(c, 3.5, p.live);
    }
    ui.add_space(2.0);
    resp
}

/// Message bordé de couleur (erreur : `p.live`, avertissement : `p.warn`).
pub fn callout(ui: &mut Ui, color: Color32, text: &str) {
    let p = pal();
    egui::Frame::new()
        .fill(mix(p.canvas, color, 0.08))
        .stroke(Stroke::new(1.0, mix(p.canvas, color, 0.45)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(crate::icons::WARNING)
                        .font(regular(16.0))
                        .color(color),
                );
                ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
            });
        });
}

/// Pastille cliquable de la barre de titre.
pub fn chip(ui: &mut Ui, dot: Color32, text: &str) -> Response {
    let p = pal();
    let font = regular(12.8);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, p.sub);
    let size = vec2(galley.size().x + 32.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if resp.hovered() { p.hover } else { p.sidebar };
    ui.painter().rect(
        rect,
        CornerRadius::same(13),
        fill,
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    ui.painter()
        .circle_filled(rect.left_center() + vec2(13.0, 0.0), 3.5, dot);
    ui.painter().galley(
        pos2(rect.left() + 23.0, rect.center().y - galley.size().y / 2.0),
        galley,
        p.sub,
    );
    resp
}

/// Petit texte d'aide, couleur estompée.
pub fn hint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(pal().faint)).wrap());
}

/// Rapport de contraste WCAG entre deux couleurs.
#[cfg(test)]
fn contrast(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let ch = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    };
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT};

    /// Textes lisibles (WCAG AA : 4,5 pour le texte, estompé compris, qui
    /// sert aux petites lignes d'aide ; 3 pour les couleurs de sens, qui
    /// marquent des points et des libellés) sur chaque fond des deux palettes.
    #[test]
    fn both_palettes_keep_text_readable() {
        for p in [DARK, LIGHT] {
            let backgrounds: [(&str, Color32); 3] = [
                ("sidebar", p.sidebar),
                ("canvas", p.canvas),
                ("surface", p.surface),
            ];
            for (name, bg) in backgrounds {
                assert!(contrast(p.text, bg) >= 4.5, "texte sur {name}");
                assert!(contrast(p.sub, bg) >= 4.5, "sous-texte sur {name}");
                assert!(contrast(p.faint, bg) >= 4.5, "estompé sur {name}");
                for (what, c) in [("local", p.local), ("cloud", p.cloud), ("live", p.live)] {
                    assert!(contrast(c, bg) >= 3.0, "{what} sur {name}, dark={}", p.dark);
                }
            }
            assert!(contrast(p.on_primary, p.primary) >= 4.5);
        }
    }
}
