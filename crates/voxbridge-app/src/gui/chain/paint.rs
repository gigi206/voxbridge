//! Dessin de la chaîne : les étapes, en rangée ou en colonne, et le fil qui
//! les relie.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Popup, Rect, RectAlign, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use voxbridge_core::catalog::{Activity, Slot};

use super::{ChainState, Part, Tile, TileKind, fixed_part_id, stage_icon, stage_name};
use crate::gui::VoxApp;
use crate::icons;
use crate::kit::{self, mix};
use crate::theme::{pal, regular, semibold};

/// Images après l'ouverture d'une liste (ou après le dernier changement de
/// sa partie fixe) pendant lesquelles son choix est amené en vue.
const OPENING_FRAMES: u64 = 3;
/// Au-delà, la liste ouverte n'est plus ramenée sur son choix, même si sa
/// partie fixe change encore (on la fait défiler à la main).
const OPENING_MAX_FRAMES: u64 = 12;

/// Largeur des listes qui s'ouvrent sous une étape.
const POPUP_WIDTH: f32 = 390.0;
/// Rangée d'une étape : marge du nom d'étape, et début minimal du texte.
const ROW_PAD: f32 = 14.0;
const ROW_TEXT_X: f32 = 130.0;
/// Ce qu'une liste qui s'ouvre laisse de la hauteur de la fenêtre : son
/// cadre et un peu d'air au bord.
const POPUP_MARGIN: f32 = 40.0;
/// Écart entre deux étapes de la chaîne.
const GAP: f32 = 22.0;
/// Largeur d'une étape en dessous de laquelle la chaîne passe en colonne.
const TILE_MIN: f32 = 150.0;

/// Le clic d'une étape, en case comme en rangée. Son identifiant est fixe :
/// celui de sa liste en découle, et elle reste ouverte quand un champ ou un
/// avertissement apparaît au-dessus, ou quand la chaîne passe en colonne.
/// L'activité distingue deux chaînes d'une même page.
fn tile_click(ui: &Ui, rect: Rect, activity: Activity, kind: TileKind) -> Response {
    ui.interact(
        rect,
        ui.id().with(("etape", activity, kind)),
        Sense::click(),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Hauteur d'une étape en ligne : celle de son nom replié et de son détail.
fn tile_height(ui: &Ui, tile: &Tile, width: f32) -> f32 {
    let p = pal();
    let inner = width - 28.0;
    let painter = ui.painter();
    let name = painter
        .layout(tile.name.clone(), semibold(15.5), p.text, inner)
        .size()
        .y;
    let detail = painter
        .layout(tile.detail.clone(), regular(13.0), p.sub, inner)
        .size()
        .y;
    let badge = if tile.badge.is_some() { 32.0 } else { 0.0 };
    13.0 + 24.0 + name + 2.0 + detail + badge + 13.0
}

fn tile_style(tile: &Tile, hovered: bool, open: bool) -> (Color32, Stroke) {
    let p = pal();
    let fill = match tile.kind {
        TileKind::Engine(_) => p.surface,
        _ => mix(p.canvas, p.surface, 0.5),
    };
    let stroke = if open {
        Stroke::new(1.5, mix(p.canvas, p.text, 0.7))
    } else if tile.wanting {
        Stroke::new(1.5, mix(p.canvas, p.warn, 0.8))
    } else if hovered {
        Stroke::new(1.0, p.border_strong)
    } else {
        Stroke::new(1.0, p.border)
    };
    (fill, stroke)
}

fn paint_tile(ui: &Ui, rect: Rect, tile: &Tile, hovered: bool, open: bool) {
    let p = pal();
    let painter = ui.painter();
    let (fill, stroke) = tile_style(tile, hovered, open);
    painter.rect(
        rect,
        CornerRadius::same(12),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(14.0, 13.0));
    let head = painter.layout_no_wrap(
        format!("{}  {}", tile.icon, tile.stage),
        semibold(12.5),
        p.sub,
    );
    painter.galley(inner.left_top(), head, p.sub);
    painter.text(
        inner.right_top() + vec2(0.0, 1.0),
        Align2::RIGHT_TOP,
        icons::CARET_DOWN,
        regular(13.0),
        if hovered || open { p.text } else { p.faint },
    );
    let name = painter.layout(tile.name.clone(), semibold(15.5), p.text, inner.width());
    let name_h = name.size().y;
    painter.galley(inner.left_top() + vec2(0.0, 24.0), name, p.text);
    let detail = painter.layout(tile.detail.clone(), regular(13.0), p.sub, inner.width());
    painter.galley(inner.left_top() + vec2(0.0, 26.0 + name_h), detail, p.sub);
    if let Some(badge) = &tile.badge {
        badge.paint_within(ui, inner.left_bottom() - vec2(0.0, 22.0), inner.width());
    }
}

/// Largeur sous laquelle une case couperait un mot de son nom, ou écrirait
/// son étape sur la flèche. `cut` : un mot s'y coupe où egui le fait
/// lui-même, après un tiret ou un signe
/// (`meta-llama/Llama-3.3-70B-Instruct`).
fn tile_min_width(ui: &Ui, tile: &Tile, cut: bool) -> f32 {
    let width = |text: String, size| {
        let galley = ui.painter().layout_no_wrap(text, semibold(size), pal().sub);
        galley.size().x
    };
    let head = width(format!("{}  {}", tile.icon, tile.stage), 12.5) + 20.0;
    tile.name
        .split_whitespace()
        .flat_map(|word| word.split_inclusive(|c: char| cut && c.is_ascii_punctuation()))
        .map(|word| width(word.to_owned(), 15.5))
        .fold(head, f32::max)
        .ceil()
        + 28.0
}

/// Les minimums des cases en ligne, si `total` les contient : noms aux mots
/// entiers, sinon coupés. `None` : l'une sous l'autre.
fn inline_mins(ui: &Ui, total: f32, tiles: &[Tile]) -> Option<Vec<f32>> {
    if total < TILE_MIN * tiles.len() as f32 {
        return None;
    }
    [false, true]
        .into_iter()
        .map(|cut| tiles.iter().map(|t| tile_min_width(ui, t, cut)).collect())
        .find(|mins: &Vec<f32>| mins.iter().sum::<f32>() <= total)
}

/// `total` partagé au prorata de `weights`, aucune part sous son minimum
/// (`mins`) : ce qu'une case prend en plus, les autres le cèdent.
fn shares(total: f32, weights: &[f32], mins: &[f32]) -> Vec<f32> {
    let mut at_min = vec![false; weights.len()];
    loop {
        let (mut free, mut weight) = (total, 0.0);
        for (i, &fixed) in at_min.iter().enumerate() {
            if fixed {
                free -= mins[i];
            } else {
                weight += weights[i];
            }
        }
        let share = |i: usize| free * weights[i] / weight;
        let short: Vec<usize> = (0..weights.len())
            .filter(|&i| !at_min[i] && share(i) < mins[i])
            .collect();
        if short.is_empty() {
            return (0..weights.len())
                .map(|i| if at_min[i] { mins[i] } else { share(i) })
                .collect();
        }
        for i in short {
            at_min[i] = true;
        }
    }
}

/// Début du texte d'une rangée : après le plus long nom d'étape, pour que
/// les chaînes d'une page restent alignées. Sa longueur dépend de la langue.
fn row_text_x(ui: &Ui, tiles: &[Tile]) -> f32 {
    let width = |head: String| {
        let galley = ui.painter().layout_no_wrap(head, semibold(12.5), pal().sub);
        galley.size().x
    };
    let stages = Slot::ALL.map(|s| (stage_icon(s), stage_name(s)));
    let own = tiles.iter().map(|t| (t.icon, t.stage.clone()));
    stages
        .into_iter()
        .chain(own)
        .map(|(icon, stage)| width(format!("{icon}  {stage}")))
        .fold(ROW_TEXT_X, |x, head| x.max(ROW_PAD + head + 12.0))
}

/// Fenêtre étroite : une étape par rangée.
fn paint_row(ui: &Ui, rect: Rect, tile: &Tile, text_x: f32, hovered: bool, open: bool) {
    let p = pal();
    let (fill, stroke) = tile_style(tile, hovered, open);
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(10),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    painter.text(
        rect.left_center() + vec2(ROW_PAD, 0.0),
        Align2::LEFT_CENTER,
        format!("{}  {}", tile.icon, tile.stage),
        semibold(12.5),
        p.sub,
    );
    let text_x = rect.left() + text_x;
    let badge_w = tile.badge.as_ref().map_or(0.0, |b| b.width(ui) + 12.0);
    let text_w = (rect.right() - 36.0 - badge_w - text_x).max(60.0);
    let name = painter.layout(tile.name.clone(), semibold(14.5), p.text, text_w);
    let detail = painter.layout(tile.detail.clone(), regular(12.5), p.sub, text_w);
    let top = rect.center().y - (name.size().y + detail.size().y) / 2.0;
    let name_h = name.size().y;
    painter.galley(pos2(text_x, top), name, p.text);
    painter.galley(pos2(text_x, top + name_h), detail, p.sub);
    painter.text(
        rect.right_center() - vec2(14.0, 0.0),
        Align2::RIGHT_CENTER,
        icons::CARET_DOWN,
        regular(13.0),
        if hovered || open { p.text } else { p.faint },
    );
    if let Some(badge) = &tile.badge {
        badge.paint(
            ui,
            pos2(
                rect.right() - 36.0 - badge.width(ui),
                rect.center().y - 11.0,
            ),
        );
    }
}

/// Liaison entre deux étapes : un fil et un point ; couleur « en cours »
/// quand la traduction tourne.
fn wire(ui: &Ui, a: egui::Pos2, b: egui::Pos2, running: bool) {
    let p = pal();
    let color = if running {
        mix(p.canvas, p.live, 0.6)
    } else {
        p.border_strong
    };
    ui.painter().line_segment([a, b], Stroke::new(1.5, color));
    ui.painter().circle_filled(a.lerp(b, 0.5), 3.0, color);
}

impl VoxApp {
    /// Les étapes, reliées, et la liste de chacune ; `list` dessine celles
    /// des extrémités, propres à la page.
    pub(in crate::gui) fn draw_chain(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        tiles: &[Tile],
        list: fn(&mut VoxApp, &mut Ui, TileKind, Part),
    ) {
        let clicked = place_tiles(ui, cs, tiles);
        let middle = ui.max_rect().center().x;
        for (kind, resp) in clicked {
            // Sous l'étape, du côté où la liste a la place.
            let align = if resp.rect.center().x > middle {
                RectAlign::BOTTOM_END
            } else {
                RectAlign::BOTTOM_START
            };
            self.tile_popup(ui, cs, kind, &resp, align, list);
        }
        if let Some((text, refused)) = &self.chain_views.get(cs.activity).note {
            ui.add_space(10.0);
            let color = if *refused { pal().warn } else { pal().sub };
            ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
        }
    }

    /// La liste d'une étape, sous elle : ouverte d'un clic (ou par les essais),
    /// ramenée sur son choix.
    fn tile_popup(
        &mut self,
        ui: &mut Ui,
        cs: &ChainState,
        kind: TileKind,
        resp: &Response,
        align: RectAlign,
        list: fn(&mut VoxApp, &mut Ui, TileKind, Part),
    ) {
        let view = self.chain_views.get(cs.activity);
        // Liste qui s'ouvre : son choix est amené en vue pendant ses
        // premières images (la première ne sert qu'à mesurer la fenêtre
        // surgissante, et la partie qui défile ne prend sa hauteur
        // qu'une fois le reste mesuré).
        let mut opened_now = resp.clicked();
        if view.open.as_deref() == Some(kind.dev_name()) {
            view.open = None;
            opened_now = true;
            Popup::open_id(ui.ctx(), Popup::default_response_id(resp));
        }
        let open_id = egui::Id::new(("liste_ouverte", cs.activity, kind.dev_name()));
        let frame = ui.ctx().cumulative_frame_nr();
        if opened_now {
            ui.data_mut(|d| d.insert_temp(open_id, (frame, frame)));
        }
        // (ouverte à l'image, ramenée sur son choix jusqu'à)
        let opening: Option<(u64, u64)> = ui.data(|d| d.get_temp(open_id));
        let opened = opening.is_some_and(|(_, at)| frame <= at + OPENING_FRAMES);
        let shown = kit::popup(resp, align, POPUP_WIDTH, |ui| {
            // Les étapes de moteur : la liste du registre, puis ce que la
            // page y ajoute.
            if let TileKind::Engine(slot) = kind {
                self.engine_list(ui, cs, slot, opened, |app, ui| {
                    list(app, ui, kind, Part::Top)
                });
                list(self, ui, kind, Part::Bottom);
                return;
            }
            // Le reste ne se mesure pas d'avance (relais de la lecture :
            // voix en ligne puis locales, dites par la page) : jamais
            // plus haut que la fenêtre, quitte à défiler en entier.
            let max = ui.ctx().content_rect().height() - POPUP_MARGIN;
            egui::ScrollArea::vertical()
                .id_salt(("liste_page", cs.activity, kind.dev_name()))
                .auto_shrink([false, true])
                // Demandée, pas seulement permise : à sa première image,
                // une fenêtre surgissante n'offre que 400 points.
                .min_scrolled_height(max)
                .max_height(max)
                .show(ui, |ui| {
                    if let TileKind::Backup(slot) = kind
                        && cs.activity != Activity::Reading
                    {
                        self.backup_list(ui, cs, slot, opened);
                    }
                    list(self, ui, kind, Part::Bottom);
                });
        });
        if let (Some(shown), TileKind::Engine(slot)) = (shown, kind) {
            let height = shown.response.rect.height();
            if remember_fixed_part(ui.ctx(), cs.activity, slot, height)
                // Encore en train de s'ouvrir : la partie qui défile change de
                // hauteur, son choix y est ramené.
                && let Some((first, _)) = opening.filter(|_| opened)
                && frame <= first + OPENING_MAX_FRAMES
            {
                ui.data_mut(|d| d.insert_temp(open_id, (first, frame)));
            }
        }
    }
}

/// Dessine les étapes, reliées : en ligne si chacune a sa place, sinon l'une
/// sous l'autre. Rend chaque étape et ce qu'on en a cliqué.
fn place_tiles(ui: &mut Ui, cs: &ChainState, tiles: &[Tile]) -> Vec<(TileKind, Response)> {
    let n = tiles.len();
    let width = ui.available_width();
    let total = width - GAP * (n - 1) as f32;
    let running = cs.running;
    let mut rects: Vec<Rect> = Vec::new();
    let mut clicked: Vec<(TileKind, Response)> = Vec::new();
    if let Some(mins) = inline_mins(ui, total, tiles) {
        // Les extrémités (appli, sortie) un peu plus étroites que les moteurs.
        let weights: Vec<f32> = tiles
            .iter()
            .map(|t| match t.kind {
                TileKind::Engine(_) if n == 3 => 2.2,
                TileKind::Engine(_) => 1.0,
                _ => 0.95,
            })
            .collect();
        let widths = shares(total, &weights, &mins);
        let height = tiles
            .iter()
            .zip(&widths)
            .map(|(t, &w)| tile_height(ui, t, w))
            .fold(108.0_f32, f32::max);
        let (area, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let mut x = area.left();
        for (tile, &w) in tiles.iter().zip(&widths) {
            let rect = Rect::from_min_size(pos2(x, area.top()), vec2(w, height));
            x += rect.width() + GAP;
            let resp = tile_click(ui, rect, cs.activity, tile.kind);
            let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
            paint_tile(ui, rect, tile, resp.hovered(), open);
            rects.push(rect);
            clicked.push((tile.kind, resp));
        }
        for pair in rects.windows(2).filter(|_| cs.linked) {
            wire(
                ui,
                pair[0].right_center() + vec2(1.0, 0.0),
                pair[1].left_center() - vec2(1.0, 0.0),
                running,
            );
        }
    } else {
        let text_x = row_text_x(ui, tiles);
        for (i, tile) in tiles.iter().enumerate() {
            if i > 0 {
                ui.add_space(8.0);
            }
            let (rect, _) = ui.allocate_exact_size(vec2(width, 50.0), Sense::hover());
            let resp = tile_click(ui, rect, cs.activity, tile.kind);
            let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
            paint_row(ui, rect, tile, text_x, resp.hovered(), open);
            if let Some(prev) = rects.last().filter(|_| cs.linked) {
                let x = rect.left() + 26.0;
                wire(
                    ui,
                    pos2(x, prev.bottom() + 1.0),
                    pos2(x, rect.top() - 1.0),
                    running,
                );
            }
            rects.push(rect);
            clicked.push((tile.kind, resp));
        }
    }
    clicked
}

/// Ce qui ne défile pas dans la liste d'un moteur (titre, recherche, réglages
/// dessous), d'après la hauteur `shown` de la liste entière : la partie qui
/// défile lui laisse sa place à l'image suivante, pour que tout tienne dans la
/// fenêtre. Vrai si cela vient de changer.
fn remember_fixed_part(ctx: &egui::Context, activity: Activity, slot: Slot, shown: f32) -> bool {
    let id = fixed_part_id(activity, slot);
    let scrolled: f32 = ctx.data(|d| d.get_temp(id.with("défile"))).unwrap_or(0.0);
    let fixed = shown - scrolled;
    let before: f32 = ctx.data(|d| d.get_temp(id)).unwrap_or(0.0);
    let changed = (fixed - before).abs() > 1.0;
    if changed {
        ctx.data_mut(|d| d.insert_temp(id, fixed));
        ctx.request_repaint();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tile_gets_its_minimum_at_the_expense_of_the_others() {
        let widths = |mins: &[f32]| shares(400.0, &[1.0, 2.0, 1.0], mins);
        assert_eq!(widths(&[10.0, 10.0, 10.0]), [100.0, 200.0, 100.0]);
        assert_eq!(widths(&[130.0, 10.0, 10.0]), [130.0, 180.0, 90.0]);
        // Une case rabotée passe à son tour à son minimum.
        assert_eq!(widths(&[130.0, 10.0, 95.0]), [130.0, 175.0, 95.0]);
        // Plus de minimums que de place : chacun garde le sien.
        assert_eq!(widths(&[200.0, 200.0, 200.0]), [200.0, 200.0, 200.0]);
    }

    /// Un nom de service sans espace ne pousse pas les dernières étapes hors
    /// de la page.
    #[test]
    fn long_names_are_cut_then_stacked() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let long = "meta-llama/Llama-3.3-70B-Instruct · openrouter";
        let tiles = ["Cohere", long, long, long, "Micro par défaut"].map(|name| Tile {
            kind: TileKind::Source,
            icon: icons::EAR,
            stage: "Écoute".into(),
            name: name.into(),
            detail: String::new(),
            badge: None,
            wanting: false,
        });
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let whole: Vec<f32> = tiles.iter().map(|t| tile_min_width(ui, t, false)).collect();
            let needed: f32 = whole.iter().sum();
            assert_eq!(inline_mins(ui, needed, &tiles), Some(whole.clone()));
            // La place de la page à la taille de départ de la fenêtre.
            assert!(needed > 796.0, "{needed}");
            let cut = inline_mins(ui, 796.0, &tiles).expect("en ligne");
            assert!(cut.iter().sum::<f32>() <= 796.0 && cut[1] < whole[1]);
            let less = cut.iter().sum::<f32>() - 1.0;
            assert_eq!(inline_mins(ui, less, &tiles), None);
        });
        output.textures_delta.clear();
    }

    /// Une liste ouverte survit à ce qui apparaît au-dessus de son étape
    /// (champ de langue, avertissement) : son identifiant ne doit rien à
    /// l'ordre des éléments.
    #[test]
    fn a_tile_keeps_its_id_when_something_appears_above_it() {
        let ctx = egui::Context::default();
        let id_after = |above: usize| {
            let mut seen = None;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                for _ in 0..above {
                    ui.label("au-dessus");
                }
                let (rect, _) = ui.allocate_exact_size(vec2(200.0, 50.0), Sense::hover());
                seen = Some(tile_click(ui, rect, Activity::Conversation, TileKind::Source).id);
            });
            output.textures_delta.clear();
            seen
        };
        assert_eq!(id_after(0), id_after(2));
    }
}
