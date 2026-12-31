//! Éléments de l'interface, aux couleurs de la palette en service
//! ([`crate::theme::pal`]) : ils suivent le thème clair ou sombre.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::i18n::tr;
use crate::icons;
use crate::theme::{Pal, col, pal, regular, semibold};

pub use crate::theme::mix;

/// Liste qui s'ouvre au clic d'un bouton et se ferme au clic dehors.
pub fn popup<R>(
    button: &Response,
    align: egui::RectAlign,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<egui::InnerResponse<R>> {
    egui::Popup::from_toggle_button_response(button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(align)
        .gap(6.0)
        .frame(popup_frame())
        .width(width)
        .show(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 2.0;
            add(ui)
        })
}

/// Travail en cours : ce qu'il fait, « Annuler » et sa barre ; vrai quand
/// l'annulation est demandée.
pub fn running_row(ui: &mut Ui, text: String, fraction: Option<f32>, cancelling: bool) -> bool {
    let p = pal();
    let mut cancel = false;
    ui.horizontal(|ui| {
        let text = if cancelling {
            tr!("common.stopping").to_owned()
        } else {
            text
        };
        ui.label(RichText::new(text).font(regular(14.0)).color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = tr!("common.cancel");
            cancel = button(ui, icons::STOP, label, Button::Quiet, !cancelling).clicked();
        });
    });
    ui.add_space(6.0);
    progress_bar(ui, fraction, ui.available_width());
    cancel
}

/// Titre de page et sa phrase d'explication.
pub fn page_title(ui: &mut Ui, title: &str, subtitle: &str) {
    let p = pal();
    ui.label(RichText::new(title).font(semibold(25.0)).color(p.text));
    ui.add_space(2.0);
    ui.label(RichText::new(subtitle).font(regular(14.5)).color(p.sub));
}

/// Titre d'une partie de page : son nom, ce qu'elle contient, et à droite
/// (dans `right_width` points au plus) ce que `right` y met.
pub fn section_head(
    ui: &mut Ui,
    title: &str,
    sub: &str,
    right_width: f32,
    right: impl FnOnce(&mut Ui),
) {
    let p = pal();
    ui.horizontal(|ui| {
        let text_width = (ui.available_width() - right_width - 16.0).max(160.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_width);
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
            if !sub.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(sub).font(regular(13.0)).color(p.sub)).wrap(),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

/// Marge d'une carte ([`card`]).
pub const CARD: Margin = Margin::symmetric(18, 14);

/// Carte : surface bordée, sur toute la largeur.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(CARD)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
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

/// Titre d'une partie de page, et ce qu'elle fait.
pub fn section(ui: &mut Ui, title: &str, sub: &str) {
    let p = pal();
    ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(sub).font(regular(13.5)).color(p.sub)).wrap());
}

/// Trait entre deux lignes d'un groupe.
pub fn divider(ui: &mut Ui) {
    let y = ui.cursor().top();
    ui.painter()
        .hline(ui.min_rect().x_range(), y, Stroke::new(1.0, pal().border));
}

/// Hauteur d'un contrôle au bout d'une ligne de réglage.
const ROW_CONTROL: f32 = 30.0;

/// Ligne de réglage : icône, titre et explication à gauche, `control` à
/// droite, dans `control_width` points au plus (le texte passe à la ligne
/// avant). Sans explication, le titre est centré sur le contrôle.
pub fn row(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    sub: &str,
    control_width: f32,
    control: impl FnOnce(&mut Ui),
) -> Response {
    row_tinted(ui, (icon, pal().sub), title, sub, control_width, control)
}

/// [`row`], l'icône dans sa couleur : l'état de ce que la ligne nomme.
pub fn row_tinted(
    ui: &mut Ui,
    (icon, tint): (&str, Color32),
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
                // La hauteur d'un contrôle dès le départ : ce qui le précède
                // se centre dessus.
                if sub.is_empty() {
                    ui.set_min_height(ROW_CONTROL);
                }
                ui.label(RichText::new(icon).font(regular(19.0)).color(tint));
                ui.add_space(6.0);
                let text_width = (ui.available_width() - control_width - 24.0).max(120.0);
                let name = RichText::new(title).font(regular(15.0)).color(p.text);
                if sub.is_empty() {
                    let size = vec2(text_width, ROW_CONTROL);
                    let layout = Layout::left_to_right(Align::Center);
                    ui.allocate_ui_with_layout(size, layout, |ui| {
                        ui.set_min_width(text_width);
                        ui.add(egui::Label::new(name).wrap());
                    });
                } else {
                    ui.vertical(|ui| {
                        ui.set_max_width(text_width);
                        ui.label(name);
                        ui.add(
                            egui::Label::new(RichText::new(sub).font(regular(12.8)).color(p.sub))
                                .wrap(),
                        );
                    });
                }
                ui.with_layout(Layout::right_to_left(Align::Center), control);
            });
        })
        .response
}

/// La suite d'une [`row`] : sous son texte, dans la même case.
pub fn under_row<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let margin = Margin {
        left: 51,
        right: 18,
        top: 0,
        bottom: 14,
    };
    let frame = egui::Frame::new().inner_margin(margin);
    frame.show(ui, add).inner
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
    // Pour les clics, un identifiant propre à ce sélecteur : des `Ui` frères
    // (une ligne de réglage chacun) partagent leur `ui.id()`.
    let base = ui.next_auto_id().with("segmented");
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
            .interact(r, base.with(i), Sense::click())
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
/// tourne. Barre réduite (`rail`) : l'icône seule, le libellé en bulle, au
/// survol comme au clavier. `keys` : son raccourci, écrit dans la bulle.
pub fn nav_item(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    keys: Option<&str>,
    selected: bool,
    live: bool,
    rail: bool,
) -> Response {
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
    let (at, anchor) = if rail {
        (rect.center(), Align2::CENTER_CENTER)
    } else {
        (rect.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER)
    };
    painter.text(at, anchor, icon, regular(18.0), color);
    if !rail {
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
    }
    if live {
        let c = if rail {
            rect.right_top() + vec2(-8.0, 9.0)
        } else {
            rect.right_center() - vec2(16.0, 0.0)
        };
        painter.circle_filled(c, 7.0, mix(p.sidebar, p.live, 0.22));
        painter.circle_filled(c, 3.5, p.live);
    }
    ui.add_space(2.0);
    if !rail {
        return match keys {
            Some(keys) => resp.on_hover_text(keys),
            None => resp,
        };
    }
    let tip = match keys {
        Some(keys) => format!("{label} ({keys})"),
        None => label.to_owned(),
    };
    if resp.has_focus() {
        resp.show_tooltip_text(tip.clone());
    }
    resp.on_hover_text(tip)
}

/// Message bordé de couleur (erreur : `p.live`, avertissement : `p.warn`).
pub fn callout(ui: &mut Ui, color: Color32, text: &str) {
    callout_with(ui, color, text, |_| {});
}

/// [`callout`] avec, dans le même cadre et sous le texte, ce qui y remédie.
pub fn callout_with(ui: &mut Ui, color: Color32, text: &str, remedy: impl FnOnce(&mut Ui)) {
    let p = pal();
    egui::Frame::new()
        .fill(mix(p.canvas, color, 0.08))
        .stroke(Stroke::new(1.0, mix(p.canvas, color, 0.45)))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.label(
                    RichText::new(crate::icons::WARNING)
                        .font(regular(16.0))
                        .color(color),
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
                    remedy(ui);
                });
            });
        });
}

/// Une ligne d'état sous une chaîne : son icône colorée, puis le texte
/// (« Rien ne quitte cet ordinateur. »).
pub fn status_line(ui: &mut Ui, icon: &str, color: Color32, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(icon).font(regular(16.0)).color(color));
        ui.label(RichText::new(text).font(regular(13.5)).color(pal().sub));
    });
}

/// Petit texte d'aide, couleur estompée.
pub fn hint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(pal().faint)).wrap());
}

/// Liste qui prend toute la place jusqu'au bas visible, sauf celle de ce
/// qui la suit : mesurée à l'image d'avant, elle change (un message, une
/// rangée de plus). [`Fill::new`], la liste, [`Fill::listed`], la suite,
/// [`Fill::done`].
pub struct Fill {
    id: egui::Id,
    /// Hauteur de ce qui suit la liste.
    after: f32,
    list_bottom: f32,
    /// La liste prend aussi la place de ce qui la suit.
    covering: bool,
}

impl Fill {
    pub fn new(ui: &Ui, id: &str) -> Self {
        let id = ui.id().with(id);
        Self {
            id,
            after: ui.data(|d| d.get_temp(id)).unwrap_or_default(),
            list_bottom: 0.0,
            covering: false,
        }
    }

    /// `covering` : la liste va jusqu'en bas et la suite passe dessous, à
    /// atteindre en défilant (fenêtre basse).
    pub fn covering(mut self, covering: bool) -> Self {
        self.covering = covering;
        self
    }

    /// Hauteur de la liste à partir d'ici ; `margin` : les marges des
    /// cadres, sous la liste et sous ce qui la suit. La même que la zone
    /// soit défilée ou non : sinon la liste grandirait à mesure, et ce qui
    /// la suit resterait hors d'atteinte.
    pub fn room(&self, ui: &Ui, margin: f32) -> f32 {
        let area = ui.clip_rect();
        let scrolled = ui
            .stack()
            .iter()
            .find(|s| s.kind() == Some(egui::UiKind::ScrollArea))
            .map_or(0.0, |s| area.top() - s.max_rect.top());
        // Un point de jeu : un arrondi ferait défiler la zone pour rien.
        let after = if self.covering { 0.0 } else { self.after };
        area.bottom() - ui.cursor().top() - scrolled - after - margin - 1.0
    }

    /// La liste est dessinée.
    pub fn listed(&mut self, ui: &Ui) {
        self.list_bottom = ui.cursor().top();
    }

    /// Ce qui la suit aussi : sa hauteur sert à l'image suivante.
    pub fn done(self, ui: &Ui) {
        let after = ui.cursor().top() - self.list_bottom;
        if (after - self.after).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(self.id, after));
            ui.ctx().request_repaint();
        }
    }
}

/// Rôle d'un bouton.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// L'action principale de la page (fond plein).
    Primary,
    /// Une action secondaire (bordée).
    Quiet,
    /// Arrêter ce qui tourne (couleur « en cours »).
    Stop,
    /// Petite action dans une ligne de liste (bordée, basse).
    Small,
    /// Arrêter ce qui tourne, à la taille de `Small` (barre de titre).
    SmallStop,
    /// Valider une fenêtre ou un formulaire : teinté à l'accent, pour le
    /// distinguer d'« Annuler », à la taille de `Quiet` qu'il côtoie.
    Confirm,
    /// Action qu'on ne peut défaire (supprimer, retirer), à la taille de
    /// `Quiet`.
    Danger,
}

/// Bouton : icône et libellé ; grisé quand `enabled` est faux.
pub fn button(ui: &mut Ui, icon: &str, label: &str, kind: Button, enabled: bool) -> Response {
    sensing_button(ui, icon, label, kind, enabled, Sense::click(), None)
}

/// Ce qui lance une page : le bouton principal et, à côté, la raison `why`
/// qui le grise.
pub fn gated_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    enabled: bool,
    why: Option<&str>,
) -> Response {
    ui.horizontal(|ui| {
        let response = button(ui, icon, label, Button::Primary, enabled);
        if let Some(why) = why {
            ui.add_space(8.0);
            let why = RichText::new(why).font(regular(13.0)).color(pal().sub);
            ui.add(egui::Label::new(why).wrap());
        }
        response
    })
    .inner
}

/// Bouton à maintenir enfoncé ([`held_down`]). Il écoute le
/// glissé et non le clic : passé 0,8 s, egui ne tient plus un appui pour un
/// clic, et le bouton se relâcherait de lui-même.
///
/// Son identifiant est à lui (un seul par zone) : celui de son rang
/// changerait quand un message s'efface au-dessus, au début de l'écoute, et
/// egui lâcherait l'appui.
pub fn hold_button(ui: &mut Ui, icon: &str, label: &str, kind: Button, enabled: bool) -> Response {
    let id = ui.id().with("maintenir");
    sensing_button(ui, icon, label, kind, enabled, Sense::drag(), Some(id))
}

/// Le bouton à maintenir l'est : à la souris, ou par Espace ou Entrée quand le
/// clavier est sur lui.
pub fn held_down(ui: &Ui, button: &Response) -> bool {
    button.is_pointer_button_down_on() || button.has_focus() && ui.input(hold_key_down)
}

/// De quoi tenir un bouton l'est encore, souris ou clavier, où qu'il soit.
pub fn holding(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.pointer.primary_down() || hold_key_down(i))
}

fn hold_key_down(i: &egui::InputState) -> bool {
    i.key_down(egui::Key::Space) || i.key_down(egui::Key::Enter)
}

/// Le texte d'un bouton, sa police et la place qu'il prend.
fn button_layout(ui: &Ui, icon: &str, label: &str, kind: Button) -> (String, FontId, Vec2) {
    let (height, padding, font) = match kind {
        Button::Quiet | Button::Confirm | Button::Danger => (32.0, 26.0, semibold(13.5)),
        Button::Small | Button::SmallStop => (26.0, 18.0, regular(12.5)),
        Button::Primary | Button::Stop => (40.0, 40.0, semibold(15.0)),
    };
    // Sans libellé, l'icône seule : des espaces après elle la décentreraient.
    let text = match (icon.is_empty(), label.is_empty()) {
        (true, _) => label.to_owned(),
        (false, true) => icon.to_owned(),
        (false, false) => format!("{icon}  {label}"),
    };
    let width = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), pal().text)
        .size()
        .x;
    (text, font, vec2(width + padding, height))
}

/// La largeur que prendrait ce bouton.
pub fn button_width(ui: &Ui, icon: &str, label: &str, kind: Button) -> f32 {
    button_layout(ui, icon, label, kind).2.x
}

fn sensing_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    kind: Button,
    enabled: bool,
    sense: Sense,
    id: Option<egui::Id>,
) -> Response {
    let p = pal();
    // Taille d'abord (le texte est réécrit à sa couleur une fois l'état connu).
    let (text, font, size) = button_layout(ui, icon, label, kind);
    let sense = if enabled { sense } else { Sense::hover() };
    let (rect, resp) = match id {
        Some(id) => {
            let (_, rect) = ui.allocate_space(size);
            (rect, ui.interact(rect, id, sense))
        }
        None => ui.allocate_exact_size(size, sense),
    };
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        // Grisé pour egui aussi : les bulles qui disent pourquoi
        // (`on_disabled_hover_text`) en dépendent.
        ui.new_child(egui::UiBuilder::new().max_rect(rect).disabled())
            .interact(rect, resp.id.with("grisé"), sense)
    };
    let hovered = enabled && resp.hovered();
    let radius = CornerRadius::same(match kind {
        Button::Quiet | Button::Confirm | Button::Danger => 8,
        Button::Small | Button::SmallStop => 6,
        Button::Primary | Button::Stop => 10,
    });
    let (fill, stroke, fg) = match kind {
        _ if !enabled => (p.well, Stroke::new(1.0, p.border), p.faint),
        // Le bouton principal d'une page : relevé comme une carte, sans
        // aplat ; seule son icône porte l'accent.
        Button::Primary => primary_colors(p, hovered),
        Button::Confirm => tinted(p, col::accent_of(p), p.accent_ink, hovered),
        Button::Quiet | Button::Small => (
            if hovered { p.hover } else { p.surface },
            Stroke::new(1.0, p.border_strong),
            p.text,
        ),
        Button::Stop | Button::SmallStop | Button::Danger => tinted(p, p.live, p.live_ink, hovered),
    };
    let painter = ui.painter();
    painter.rect(rect, radius, fill, stroke, StrokeKind::Inside);
    let mut job = egui::text::LayoutJob::default();
    let format = |color| egui::TextFormat::simple(font.clone(), color);
    let marked = enabled && kind == Button::Primary && !icon.is_empty();
    if marked {
        job.append(icon, 0.0, format(col::accent_of(p)));
    }
    job.append(
        &text[if marked { icon.len() } else { 0 }..],
        0.0,
        format(fg),
    );
    let galley = painter.layout_job(job);
    painter.galley(rect.center() - galley.size() / 2.0, galley, fg);
    resp
}

/// Fond, contour et texte du bouton principal : un peu relevé sur la page,
/// au contour marqué (il se distingue ainsi des boutons discrets).
fn primary_colors(p: Pal, hovered: bool) -> (Color32, Stroke, Color32) {
    let fill = match (p.dark, hovered) {
        (true, false) => p.hover,
        (true, true) => mix(p.hover, p.text, 0.08),
        (false, false) => p.surface,
        (false, true) => p.hover,
    };
    let width = if p.dark { 1.0 } else { 1.5 };
    let stroke = Stroke::new(width, mix(p.border_strong, p.text, 0.25));
    (fill, stroke, p.text)
}

/// Fond léger de `color` (plus marqué au survol), son contour, et le texte
/// en `ink`.
fn tinted(p: Pal, color: Color32, ink: Color32, hovered: bool) -> (Color32, Stroke, Color32) {
    (
        mix(p.canvas, color, if hovered { 0.18 } else { 0.10 }),
        Stroke::new(1.0, mix(p.canvas, color, 0.7)),
        ink,
    )
}

/// Cadre des listes qui s'ouvrent sous un élément.
pub fn popup_frame() -> egui::Frame {
    let p = pal();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(CornerRadius::same(12))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: p.shadow,
        })
        .inner_margin(Margin::same(8))
}

/// Fenêtre qui attend une réponse : titre, contenu, puis à droite les
/// boutons que `buttons` y met (de droite à gauche : l'action d'abord).
/// Rend la réponse des boutons et si Échap ou un clic dehors l'a fermée.
pub fn modal<R>(
    ctx: &egui::Context,
    id: &str,
    width: f32,
    title: &str,
    body: impl FnOnce(&mut Ui),
    buttons: impl FnOnce(&mut Ui) -> R,
) -> (R, bool) {
    let p = pal();
    let response = egui::Modal::new(egui::Id::new(id))
        .frame(popup_frame().inner_margin(Margin::same(22)))
        .backdrop_color(Color32::from_black_alpha(if p.dark { 150 } else { 90 }))
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
            ui.add_space(2.0);
            body(ui);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), buttons)
                    .inner
            })
            .inner
        });
    let closed = response.should_close();
    (response.inner, closed)
}

/// Confirmation d'une action qu'on ne peut défaire : `action` en rouge et
/// « Annuler ». `Some(true)` : confirmée ; `Some(false)` : annulée (bouton,
/// Échap, clic dehors) ; `None` : pas encore répondu.
pub fn confirm(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    action: &str,
    body: impl FnOnce(&mut Ui),
) -> Option<bool> {
    let ((yes, no), closed) = modal(ctx, id, 400.0, title, body, |ui| {
        let yes = button(ui, "", action, Button::Danger, true).clicked();
        let no = button(
            ui,
            "",
            crate::i18n::tr!("common.cancel"),
            Button::Quiet,
            true,
        )
        .clicked();
        (yes, no)
    });
    if yes {
        Some(true)
    } else if no || closed {
        Some(false)
    } else {
        None
    }
}

/// Texte d'une fenêtre : ce qui va se passer (`faint` : précision moins
/// importante).
pub fn modal_text(ui: &mut Ui, text: &str, faint: bool) {
    let p = pal();
    let (size, color) = if faint { (12.8, p.sub) } else { (14.0, p.text) };
    ui.add(egui::Label::new(RichText::new(text).font(regular(size)).color(color)).wrap());
}

/// Mise en garde d'une fenêtre : icône orange, puis le texte (ce qui ne
/// marchera plus après l'action).
pub fn modal_warning(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.label(
            RichText::new(crate::icons::WARNING)
                .font(regular(14.0))
                .color(pal().warn),
        );
        modal_text(ui, text, true);
    });
}

/// Titre d'une liste qui s'ouvre : ce qu'on choisit, et en quelques mots ce
/// que c'est.
pub fn popup_title(ui: &mut Ui, title: &str, sub: &str) {
    let p = pal();
    egui::Frame::new()
        .inner_margin(Margin {
            left: 10,
            right: 10,
            top: 6,
            bottom: 2,
        })
        .show(ui, |ui| {
            ui.label(RichText::new(title).font(semibold(14.5)).color(p.text));
            if !sub.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(sub).font(regular(12.5)).color(p.sub)).wrap(),
                );
            }
        });
}

/// Ligne choisie d'une liste déroulante : fond discret et texte plein,
/// sans l'accent de la sélection.
pub fn list_look(ui: &mut Ui) {
    let p = pal();
    let v = ui.visuals_mut();
    v.selection.bg_fill = mix(p.surface, p.hover, 0.85);
    v.selection.stroke = Stroke::new(1.0, p.text);
}

/// Jauge d'un son, de −60 dBFS (rien) à 0 dBFS (plein).
pub fn level_meter(ui: &mut Ui, db: f32, width: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    let round = CornerRadius::same(3);
    ui.painter().rect_filled(rect, round, pal().well);
    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = rect;
        fill.set_width(rect.width() * fraction);
        ui.painter().rect_filled(fill, round, color);
    }
}

/// Intertitre d'une liste (« Sur cet ordinateur », « En ligne »).
pub fn list_label(ui: &mut Ui, text: &str) {
    ui.add_space(8.0);
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(regular(12.0)).color(pal().faint));
        });
    ui.add_space(2.0);
}

/// Explication dans une liste, sous un intitulé ou un choix.
pub fn list_note(ui: &mut Ui, text: &str) {
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| note(ui, text));
}

/// Ce que dit une commande juste au-dessus : son état, son échec.
pub fn note(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(pal().sub)).wrap());
}

/// Ce qui n'est pas un choix, dans une liste : aligné sur le texte des choix.
pub fn in_list<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = egui::Frame::new().inner_margin(Margin::symmetric(10, 0));
    frame.show(ui, add).inner
}

/// Fond et texte d'une pastille de couleur `color` : un léger voile de cette
/// couleur, et un texte rapproché de celui des pages pour rester lisible en
/// petit sur ce voile.
fn badge_colors(p: Pal, color: Color32) -> (Color32, Color32) {
    (mix(p.surface, color, 0.14), mix(color, p.text, 0.2))
}

/// Pastille : icône, texte, couleur (où tourne un moteur, ce qui lui manque).
#[derive(Debug, Clone, PartialEq)]
pub struct Badge {
    pub icon: &'static str,
    pub text: String,
    pub color: Color32,
}

impl Badge {
    pub fn new(icon: &'static str, text: impl Into<String>, color: Color32) -> Self {
        Self {
            icon,
            text: text.into(),
            color,
        }
    }

    fn galley(&self, ui: &Ui) -> std::sync::Arc<egui::Galley> {
        ui.painter().layout_no_wrap(
            format!("{} {}", self.icon, self.text),
            regular(12.0),
            badge_colors(pal(), self.color).1,
        )
    }

    pub fn width(&self, ui: &Ui) -> f32 {
        self.galley(ui).size().x + 14.0
    }

    /// Placée dans le cours de `ui`, comme un élément.
    pub fn show(&self, ui: &mut Ui) -> Response {
        let (rect, resp) = ui.allocate_exact_size(vec2(self.width(ui), 22.0), Sense::hover());
        self.paint(ui, rect.min);
        resp
    }

    /// Dessinée à `pos` (coin haut gauche) ; rend sa place.
    pub fn paint(&self, ui: &Ui, pos: egui::Pos2) -> Rect {
        self.paint_within(ui, pos, f32::INFINITY)
    }

    /// Comme [`Badge::paint`], le texte coupé (« … ») au-delà de `max_width`.
    pub fn paint_within(&self, ui: &Ui, pos: egui::Pos2, max_width: f32) -> Rect {
        let (fill, ink) = badge_colors(pal(), self.color);
        let galley = if self.width(ui) <= max_width {
            self.galley(ui)
        } else {
            let mut job = egui::text::LayoutJob::simple_singleline(
                format!("{} {}", self.icon, self.text),
                regular(12.0),
                ink,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width((max_width - 14.0).max(20.0));
            ui.painter().layout_job(job)
        };
        let rect = Rect::from_min_size(pos, vec2(galley.size().x + 14.0, 22.0));
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        ui.painter().galley(
            pos2(rect.left() + 7.0, rect.center().y - galley.size().y / 2.0),
            galley,
            ink,
        );
        rect
    }
}

/// Ligne d'une liste de choix : rond coché, nom, détail, pastille à droite.
/// Grisée (sans clic) quand `enabled` est faux ; `note` dit pourquoi, ou ce
/// que le choix change en plus.
pub fn choice(
    ui: &mut Ui,
    selected: bool,
    name: &str,
    detail: &str,
    badge: Option<&Badge>,
    note: Option<&str>,
    enabled: bool,
) -> Response {
    choice_lit(ui, selected, false, name, detail, badge, note, enabled)
}

/// Comme [`choice`], `lit` : la ligne est en surbrillance (flèches du
/// clavier), comme survolée.
#[allow(clippy::too_many_arguments)]
pub fn choice_lit(
    ui: &mut Ui,
    selected: bool,
    lit: bool,
    name: &str,
    detail: &str,
    badge: Option<&Badge>,
    note: Option<&str>,
    enabled: bool,
) -> Response {
    list_row(
        ui,
        Mark::Radio,
        selected,
        lit,
        name,
        detail,
        badge,
        note,
        enabled,
    )
}

/// Ligne d'une liste qui s'allume ou s'éteint : case cochée, nom, détail.
pub fn check(ui: &mut Ui, checked: bool, name: &str, detail: &str, enabled: bool) -> Response {
    list_row(
        ui,
        Mark::Check,
        checked,
        false,
        name,
        detail,
        None,
        None,
        enabled,
    )
}

#[derive(PartialEq)]
enum Mark {
    Radio,
    Check,
}

#[allow(clippy::too_many_arguments)]
fn list_row(
    ui: &mut Ui,
    mark: Mark,
    selected: bool,
    lit: bool,
    name: &str,
    detail: &str,
    badge: Option<&Badge>,
    note: Option<&str>,
    enabled: bool,
) -> Response {
    let p = pal();
    let width = ui.available_width();
    let badge_w = badge.map_or(0.0, |b| b.width(ui) + 10.0);
    let text_w = (width - 36.0 - badge_w - 12.0).max(80.0);
    let painter = ui.painter();
    let (name_c, detail_c) = if enabled {
        (p.text, p.sub)
    } else {
        (p.faint, p.faint)
    };
    let name_g = painter.layout(name.to_owned(), regular(14.5), name_c, text_w);
    let detail_g = (!detail.is_empty())
        .then(|| painter.layout(detail.to_owned(), regular(12.5), detail_c, text_w));
    let note_g = note.map(|n| painter.layout(n.to_owned(), regular(12.0), p.warn, width - 48.0));
    let height = 16.0
        + name_g.size().y
        + detail_g.as_ref().map_or(0.0, |g| g.size().y + 1.0)
        + note_g.as_ref().map_or(0.0, |g| g.size().y + 3.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let floor = if detail.is_empty() && note.is_none() {
        34.0
    } else {
        44.0
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height.max(floor)), sense);
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    let painter = ui.painter();
    if selected && mark == Mark::Radio {
        painter.rect_filled(rect, CornerRadius::same(8), mix(p.surface, p.hover, 0.7));
    } else if enabled && (resp.hovered() || lit) {
        painter.rect_filled(rect, CornerRadius::same(8), mix(p.surface, p.hover, 0.5));
    }
    // Ligne des flèches du clavier : cernée, même quand c'est le choix.
    if lit && enabled {
        painter.rect_stroke(
            rect.shrink(0.5),
            CornerRadius::same(8),
            egui::Stroke::new(1.0, p.border_strong),
            egui::StrokeKind::Inside,
        );
    }
    let radio = pos2(rect.left() + 18.0, rect.top() + 8.0 + name_g.size().y / 2.0);
    let ring = if selected {
        p.text
    } else if enabled {
        p.border_strong
    } else {
        p.border
    };
    match mark {
        Mark::Radio => {
            painter.circle_stroke(radio, 7.0, Stroke::new(1.5, ring));
            if selected {
                painter.circle_filled(radio, 3.5, p.text);
            }
        }
        Mark::Check => {
            let square = Rect::from_center_size(radio, vec2(15.0, 15.0));
            if selected {
                let fill = if enabled { p.text } else { p.faint };
                painter.rect_filled(square, CornerRadius::same(4), fill);
                painter.text(
                    radio,
                    Align2::CENTER_CENTER,
                    crate::icons::CHECK,
                    regular(11.0),
                    p.canvas,
                );
            } else {
                painter.rect_stroke(
                    square,
                    CornerRadius::same(4),
                    Stroke::new(1.5, ring),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    let mut y = rect.top() + 8.0;
    let name_h = name_g.size().y;
    painter.galley(pos2(rect.left() + 36.0, y), name_g, name_c);
    y += name_h + 1.0;
    if let Some(g) = detail_g {
        let h = g.size().y;
        painter.galley(pos2(rect.left() + 36.0, y), g, detail_c);
        y += h;
    }
    if let Some(g) = note_g {
        painter.galley(pos2(rect.left() + 36.0, y + 3.0), g, p.warn);
    }
    if let Some(b) = badge {
        b.paint(
            ui,
            pos2(rect.right() - 10.0 - b.width(ui), rect.top() + 8.0),
        );
    }
    resp
}

/// La barre seule, `width` points de large ; `fraction` absente : durée
/// inconnue, un segment qui passe.
pub fn progress_bar(ui: &mut Ui, fraction: Option<f32>, width: f32) {
    let p = pal();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), p.well);
    let shown = fraction.unwrap_or_else(|| {
        ui.ctx().request_repaint();
        (ui.input(|i| i.time) as f32 * 0.8).fract()
    });
    let fill = if fraction.is_some() {
        Rect::from_min_size(rect.min, vec2(rect.width() * shown.clamp(0.0, 1.0), 6.0))
    } else {
        let x = rect.left() + (rect.width() - 40.0) * shown;
        Rect::from_min_size(pos2(x, rect.top()), vec2(40.0, 6.0))
    };
    ui.painter()
        .rect_filled(fill, CornerRadius::same(3), p.text);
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
            // Une pastille s'écrit en petit : le seuil du texte.
            for c in [p.local, p.cloud, p.live, p.warn, p.faint, p.sub] {
                let (fill, ink) = badge_colors(p, c);
                assert!(
                    contrast(ink, fill) >= 4.5,
                    "pastille {c:?}, dark={}",
                    p.dark
                );
            }
            for hovered in [false, true] {
                let buttons = [
                    ("principal", primary_colors(p, hovered)),
                    (
                        "valider",
                        tinted(p, col::accent_of(p), p.accent_ink, hovered),
                    ),
                    ("arrêter", tinted(p, p.live, p.live_ink, hovered)),
                ];
                for (what, (fill, _, ink)) in buttons {
                    let dark = p.dark;
                    assert!(
                        contrast(ink, fill) >= 4.5,
                        "{what}, {dark}, survol={hovered}"
                    );
                }
            }
        }
    }

    /// Un bouton grisé l'est pour egui : ses bulles « pourquoi pas » s'y
    /// montrent, et il ne se clique pas.
    #[test]
    fn a_greyed_button_is_disabled_for_egui() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        for enabled in [true, false] {
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let resp = button(ui, "", "Essai", Button::Quiet, enabled);
                assert_eq!(resp.enabled(), enabled);
                assert_eq!(resp.sense.senses_click(), enabled);
            });
            output.textures_delta.clear();
        }
    }

    /// Un bouton à maintenir reste enfoncé tant qu'on le tient (l'essai de
    /// dictée se relâchait de lui-même au bout de 0,8 s).
    #[test]
    fn a_hold_button_stays_down_while_held() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let frame = |time: f64, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut seen = (egui::Pos2::ZERO, false);
            let mut output = ctx.run_ui(input, |ui| {
                let resp = hold_button(ui, "", "Essai", Button::Quiet, true);
                seen = (resp.rect.center(), held_down(ui, &resp));
            });
            output.textures_delta.clear();
            seen
        };
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let (at, _) = frame(0.0, Vec::new());
        frame(0.1, vec![egui::Event::PointerMoved(at)]);
        frame(0.2, vec![press(at, true)]);
        for time in [0.5, 1.5, 6.0] {
            assert!(frame(time, Vec::new()).1, "relâché tout seul à {time} s");
        }
        // Le pointeur qui glisse hors du bouton ne le relâche pas non plus.
        let away = at + egui::vec2(300.0, 0.0);
        assert!(frame(6.1, vec![egui::Event::PointerMoved(away)]).1);
        assert!(!frame(6.2, vec![press(away, false)]).1);
    }

    /// Au clavier : Tab l'atteint, Espace ou Entrée le tiennent.
    #[test]
    fn a_hold_button_is_held_with_the_keyboard() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut time = 0.0;
        let mut frame = |key: Option<(egui::Key, bool)>| {
            time += 1.0;
            let event = |(key, pressed)| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Default::default(),
            };
            let input = egui::RawInput {
                time: Some(time),
                events: key.map(event).into_iter().collect(),
                ..Default::default()
            };
            let mut held = false;
            let mut output = ctx.run_ui(input, |ui| {
                let resp = hold_button(ui, "", "Essai", Button::Quiet, true);
                held = held_down(ui, &resp);
            });
            output.textures_delta.clear();
            held
        };
        use egui::Key::{Enter, Space, Tab};
        // Le clavier est ailleurs.
        frame(None);
        assert!(!frame(Some((Space, true))));
        frame(Some((Space, false)));
        frame(Some((Tab, true)));
        frame(Some((Tab, false)));
        for key in [Space, Enter] {
            assert!(!frame(None));
            assert!(frame(Some((key, true))));
            assert!(frame(None), "{key:?} relâchée toute seule");
            assert!(!frame(Some((key, false))));
        }
    }

    /// L'appui tient quand la page change au-dessus du bouton : un message
    /// d'erreur s'efface au début de l'écoute.
    #[test]
    fn a_hold_button_stays_down_when_a_message_above_it_goes_away() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let frame = |time: f64, message: bool, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut seen = (egui::Pos2::ZERO, false);
            let mut output = ctx.run_ui(input, |ui| {
                if message {
                    let _ = ui.button("un message");
                }
                ui.horizontal(|ui| {
                    let resp = hold_button(ui, "", "Essai", Button::Quiet, true);
                    seen = (resp.rect.center(), held_down(ui, &resp));
                });
            });
            output.textures_delta.clear();
            seen
        };
        let press = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let (at, _) = frame(0.0, true, Vec::new());
        frame(0.1, true, vec![egui::Event::PointerMoved(at)]);
        assert!(frame(0.2, true, vec![press(at, true)]).1);
        for time in [0.3, 0.4, 2.0] {
            assert!(
                frame(time, false, Vec::new()).1,
                "relâché à {time} s, le message parti"
            );
        }
        assert!(!frame(2.1, false, vec![press(at, false)]).1);
    }

    /// La liste laisse visible ce qui la suit, et s'ajuste à l'image
    /// d'après quand cela grandit (un message sous les boutons) ; défiler
    /// la page ne change pas sa hauteur.
    #[test]
    fn a_filling_list_leaves_room_for_what_follows() {
        let ctx = egui::Context::default();
        let frame = |after: f32, scrolled: f32| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 600.0))),
                ..Default::default()
            };
            let (mut list, mut end) = (0.0, 0.0);
            let mut output = ctx.run_ui(input, |ui| {
                egui::ScrollArea::vertical()
                    .vertical_scroll_offset(scrolled)
                    .show(ui, |ui| {
                        let mut fill = Fill::new(ui, "essai");
                        let room = fill.room(ui, 34.0);
                        list = ui
                            .allocate_exact_size(vec2(200.0, room), Sense::hover())
                            .0
                            .height();
                        fill.listed(ui);
                        end = ui
                            .allocate_exact_size(vec2(200.0, after), Sense::hover())
                            .0
                            .bottom();
                        fill.done(ui);
                        // Le reste de la page, plus bas.
                        ui.add_space(900.0);
                    });
            });
            output.textures_delta.clear();
            (list, end)
        };
        frame(40.0, 0.0);
        let (tall, end) = frame(40.0, 0.0);
        assert!((end - 565.0).abs() <= 1.0, "fin à {end}");
        let (scrolled, _) = frame(40.0, 200.0);
        assert!((scrolled - tall).abs() <= 1.0, "{tall} puis {scrolled}");
        frame(100.0, 0.0);
        let (short, end) = frame(100.0, 0.0);
        assert!((end - 565.0).abs() <= 1.0, "fin à {end}");
        assert!((tall - short - 60.0).abs() <= 1.0, "{tall} puis {short}");
    }

    /// Accent et noms des interlocuteurs : du texte, donc 4,5 sur le fond
    /// des pages et des cartes, dans les deux palettes.
    #[test]
    fn accent_and_speaker_names_stay_readable() {
        use crate::subtitles::colors::speaker_colors;
        use crate::theme::col::accent_of;
        for p in [DARK, LIGHT] {
            for bg in [p.canvas, p.surface] {
                assert!(contrast(accent_of(p), bg) >= 4.5, "accent, dark={}", p.dark);
                for (i, c) in speaker_colors(p).into_iter().enumerate() {
                    assert!(contrast(c, bg) >= 4.5, "interlocuteur {i}, dark={}", p.dark);
                }
            }
        }
    }
}
