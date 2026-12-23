//! Thème de l'interface : la palette claire ou sombre ([`pal`]), les polices
//! (CJK chargées à la demande), le style d'egui, les champs de
//! saisie et le cadre de fenêtre maison (barre de titre, boutons, bords de
//! redimensionnement). Les éléments des pages sont dans [`crate::kit`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Id,
    LayerId, Margin, Order, Rect, RichText, Sense, Shadow, Stroke, StrokeKind, TextStyle,
    ViewportCommand, vec2, viewport::ResizeDirection,
};
use voxbridge_core::sync::LockExt as _;

use crate::i18n::tr;

/// Couleurs des pages, prises dans la palette en service ([`pal`] : claire
/// ou sombre). La superposition et la bulle, processus à part, n'en
/// changent jamais : elles restent en sombre.
pub mod col {
    use super::{Color32, DARK, Pal, mix, pal, rgb};

    pub fn text() -> Color32 {
        pal().text
    }
    pub fn text_sub() -> Color32 {
        pal().sub
    }
    pub fn text_faint() -> Color32 {
        pal().faint
    }
    pub fn accent() -> Color32 {
        accent_of(pal())
    }

    /// Entre la carte et le survol : boutons, fenêtres.
    pub fn surface_2_of(p: Pal) -> Color32 {
        mix(p.surface, p.hover, 0.5)
    }

    /// Accent (cyan), assombri en clair pour rester lisible sur blanc.
    pub fn accent_of(p: Pal) -> Color32 {
        if p.dark { rgb(0x19AAD8) } else { rgb(0x0B73A0) }
    }

    /// Couleurs de la superposition, toujours sombre.
    pub fn overlay() -> Pal {
        DARK
    }
}

/// Mélange de `color` sur `base` (`amount` de 0 à 1).
pub fn mix(base: Color32, color: Color32, amount: f32) -> Color32 {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(
        m(base.r(), color.r()),
        m(base.g(), color.g()),
        m(base.b(), color.b()),
    )
}

/// Polices d'interface déjà installées (Warp utilise Roboto, absente ici) :
/// première paire (normale, demi-grasse) lisible. Fichiers statiques : une
/// police variable ne donnerait que sa graisse par défaut.
const UI_FONTS: &[(&str, &str)] = &[
    (
        "/usr/share/fonts/truetype/lato/Lato-Regular.ttf",
        "/usr/share/fonts/truetype/lato/Lato-Semibold.ttf",
    ),
    (
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-M.ttf",
    ),
];
const SEMIBOLD: &str = "demi-gras";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Fichiers Noto Sans CJK connus ; ailleurs, fontconfig la trouve.
const CJK_FONTS: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
];

/// Face demandée d'une police CJK : son rang dans les collections
/// `NotoSansCJK` connues et la langue pour fontconfig. Les mêmes caractères
/// s'écrivent autrement en Chine et au Japon.
type CjkFace = (u32, &'static str);

/// Pour du texte CJK sous une interface qui n'a pas sa propre face : celle du
/// chinois simplifié.
const DEFAULT_FACE: CjkFace = (2, "zh-cn");

/// Celle que demande la langue de l'interface (catalogue), sinon
/// [`DEFAULT_FACE`].
fn interface_face() -> CjkFace {
    crate::i18n::ui().cjk().unwrap_or(DEFAULT_FACE)
}

/// Face CJK demandée (elle le reste : remise après chaque `set_fonts`).
static CJK_WANTED: Mutex<Option<CjkFace>> = Mutex::new(None);
/// Chaque face lue une seule fois ; `None` : pas de police CJK sur ce système.
static CJK_FACES: Mutex<BTreeMap<u32, Option<FontData>>> = Mutex::new(BTreeMap::new());
/// Fichiers de ces polices (une collection porte plusieurs faces), lus une
/// fois et gardés jusqu'à la fermeture : egui copie les octets d'une police
/// qu'il ne sait pas permanente.
static CJK_FILES: Mutex<BTreeMap<PathBuf, &'static [u8]>> = Mutex::new(BTreeMap::new());

fn font_file(path: impl AsRef<Path>) -> Option<&'static [u8]> {
    let path = path.as_ref();
    let mut files = CJK_FILES.locked();
    if let Some(bytes) = files.get(path) {
        return Some(bytes);
    }
    let bytes: &'static [u8] = std::fs::read(path).ok()?.leak();
    files.insert(path.to_owned(), bytes);
    Some(bytes)
}

fn wanted_face() -> Option<CjkFace> {
    *CJK_WANTED.locked()
}

/// Retient `face` ; `true` si elle change.
fn want_face(face: CjkFace) -> bool {
    let mut wanted = CJK_WANTED.locked();
    wanted.replace(face) != Some(face)
}

fn cached_face(face: CjkFace) -> Option<FontData> {
    let mut faces = CJK_FACES.locked();
    faces
        .entry(face.0)
        .or_insert_with(|| cjk_face(face))
        .clone()
}

/// Charge la police CJK (Noto Sans CJK : chinois, japonais, coréen ; une
/// face, +57 Mo de mémoire mesurés, donc seulement si besoin), en secours
/// des autres : interface d'une de ces langues, langue CJK choisie, ou texte
/// CJK reçu. Une fois chargée, elle le reste jusqu'à la fermeture ; sa face
/// suit la langue de l'interface.
pub fn need_cjk(ctx: &egui::Context) {
    if want_face(interface_face()) {
        // Les polices sont refaites, la CJK à sa place ([`fonts`]).
        ctx.set_fonts(fonts());
    }
}

/// Appelle [`need_cjk`] si `text` en a besoin.
pub fn note_text(ctx: &egui::Context, text: &str) {
    if wanted_face().is_none() && crate::i18n::has_cjk(text) {
        need_cjk(ctx);
    }
}

/// Place la police CJK avant celle des emoji d'egui : celle-ci dessine aussi
/// des « ！（）？ » et des chiffres pleine largeur, qui passeraient sinon devant
/// ceux du chinois. Les symboles des autres polices gardent leur place.
fn before_emoji(family: &mut Vec<String>, name: &str) {
    let at = family.iter().position(|f| f == "emoji-icon-font");
    family.insert(at.unwrap_or(family.len()), name.to_owned());
}

fn cjk_face((rank, language): CjkFace) -> Option<FontData> {
    let known = CJK_FONTS
        .iter()
        .find_map(|path| Some((font_file(path)?, rank)));
    let (bytes, index) = known.or_else(|| {
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{file}\n%{index}"])
            .arg(format!("sans-serif:lang={language}"))
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let (file, index) = text.split_once('\n')?;
        Some((font_file(file)?, index.trim().parse().ok()?))
    })?;
    let mut data = FontData::from_static(bytes);
    data.index = index;
    Some(data)
}

/// Polices et styles des deux thèmes ; sombre jusqu'au choix du thème
/// ([`set_dark`]). Les fenêtres annexes (superposition, bulle) restent en
/// sombre : elles passent sur des vidéos.
pub fn apply(ctx: &egui::Context) {
    crate::focus::install(ctx);
    // Interface d'une langue CJK : la police d'emblée, dans tout processus qui
    // dessine (les fenêtres annexes ont la langue dès leur lancement).
    if let Some(face) = crate::i18n::ui().cjk() {
        want_face(face);
    }
    ctx.set_fonts(fonts());
    ctx.style_mut_of(egui::Theme::Dark, |s| style(s, DARK));
    ctx.style_mut_of(egui::Theme::Light, |s| style(s, LIGHT));
    set_dark(ctx, true);
}

// ------------------------------------------------------- palette

/// Couleurs de l'interface : le vert dit « sur cet ordinateur », le violet
/// « en ligne », le rouge « en cours » ou une erreur, l'ambre un
/// avertissement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pal {
    pub dark: bool,
    pub sidebar: Color32,
    pub canvas: Color32,
    /// Zones creusées : champs, sélecteurs segmentés.
    pub well: Color32,
    pub surface: Color32,
    pub hover: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub sub: Color32,
    pub faint: Color32,
    pub local: Color32,
    pub cloud: Color32,
    pub live: Color32,
    pub warn: Color32,
    /// Texte d'un bouton teinté (`kit::Button`) : aux couleurs de l'accent
    /// (valider) et de ce qui tourne (arrêter, supprimer), lisible sur son
    /// fond léger.
    pub accent_ink: Color32,
    pub live_ink: Color32,
    pub shadow: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const DARK: Pal = Pal {
    dark: true,
    sidebar: rgb(0x15181E),
    canvas: rgb(0x1B1F26),
    well: rgb(0x14171C),
    surface: rgb(0x232832),
    hover: rgb(0x2B313C),
    border: rgb(0x2E3440),
    border_strong: rgb(0x414A5A),
    text: rgb(0xE9ECF2),
    sub: rgb(0xA4ACBB),
    faint: rgb(0x8691A4),
    local: rgb(0x52CCA3),
    cloud: rgb(0xAA90FA),
    live: rgb(0xFF6B5B),
    warn: rgb(0xE9B64C),
    accent_ink: rgb(0x19AAD8),
    live_ink: rgb(0xFF6B5B),
    shadow: Color32::from_black_alpha(120),
};

pub const LIGHT: Pal = Pal {
    dark: false,
    sidebar: rgb(0xECEEF2),
    canvas: rgb(0xF8F9FB),
    well: rgb(0xE8EBF0),
    surface: rgb(0xFFFFFF),
    hover: rgb(0xE2E6EC),
    border: rgb(0xDDE1E8),
    border_strong: rgb(0xC3CAD5),
    text: rgb(0x161A22),
    sub: rgb(0x454C5A),
    faint: rgb(0x656B76),
    local: rgb(0x0E875F),
    cloud: rgb(0x6A4ED5),
    live: rgb(0xDF432E),
    warn: rgb(0x9E6600),
    accent_ink: rgb(0x085A7E),
    live_ink: rgb(0xB02A18),
    shadow: Color32::from_black_alpha(36),
};

static DARK_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Palette du thème en service.
pub fn pal() -> Pal {
    if DARK_ON.load(std::sync::atomic::Ordering::Relaxed) {
        DARK
    } else {
        LIGHT
    }
}

/// Met en service le thème sombre ou clair (couleurs seulement : les
/// polices ne changent pas).
pub fn set_dark(ctx: &egui::Context, dark: bool) {
    DARK_ON.store(dark, std::sync::atomic::Ordering::Relaxed);
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
}

pub fn regular(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Polices choisies en tête, celles d'egui derrière en secours : elles seules
/// ont les symboles (▶ ⏹ ✔ ⚠). Monospace : Hack, comme Warp (déjà dans egui).
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let defaults = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut semibold = defaults.clone();
    let pair = UI_FONTS.iter().find_map(|(regular, bold)| {
        Some((std::fs::read(regular).ok()?, std::fs::read(bold).ok()?))
    });
    let pair_loaded = pair.is_some();
    if let Some((regular, bold)) = pair {
        for (name, data) in [("ui", regular), ("ui-demi-gras", bold)] {
            fonts
                .font_data
                .insert(name.into(), Arc::new(FontData::from_owned(data)));
        }
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "ui".into());
        }
        semibold.insert(0, "ui-demi-gras".into());
    }
    // Icônes Phosphor derrière les polices de texte, avant celles d'egui
    // (qui ont d'autres symboles dans la même zone privée).
    fonts
        .font_data
        .insert("icones".into(), Arc::new(crate::icons::font()));
    let at = usize::from(pair_loaded);
    if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
        family.insert(at, "icones".into());
    }
    semibold.insert(at, "icones".into());
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    // Police CJK déjà demandée : `set_fonts` remplace tout, elle en fait partie.
    if let Some(data) = wanted_face().and_then(cached_face) {
        fonts.font_data.insert("cjk".into(), Arc::new(data));
        for family in [FontFamily::Proportional, FontFamily::Name(SEMIBOLD.into())] {
            if let Some(list) = fonts.families.get_mut(&family) {
                before_emoji(list, "cjk");
            }
        }
    }
    fonts
}

/// Style des widgets d'egui aux couleurs de la palette `p`.
fn style(style: &mut egui::Style, p: Pal) {
    style.text_styles = [
        (TextStyle::Heading, semibold(19.0)),
        (TextStyle::Body, FontId::proportional(14.5)),
        (TextStyle::Button, FontId::proportional(14.5)),
        (TextStyle::Small, FontId::proportional(12.0)),
        (TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();

    let spacing = &mut style.spacing;
    spacing.item_spacing = vec2(8.0, 8.0);
    spacing.button_padding = vec2(10.0, 5.0);
    spacing.interact_size.y = 26.0;
    spacing.combo_width = 230.0;
    spacing.slider_width = 170.0;
    spacing.menu_margin = Margin::same(6);
    // Barre fine et grise, toujours visible quand il y a de quoi défiler, à
    // côté du contenu et non par-dessus ; plus large et plus claire au survol.
    spacing.scroll = egui::style::ScrollStyle {
        bar_width: 8.0,
        floating_width: 4.0,
        floating_allocated_width: 12.0,
        bar_outer_margin: 2.0,
        handle_min_length: 36.0,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.0,
        dormant_handle_opacity: 0.11,
        active_handle_opacity: 0.16,
        interact_handle_opacity: 0.3,
        ..egui::style::ScrollStyle::floating()
    };

    let v = &mut style.visuals;
    v.dark_mode = p.dark;
    v.panel_fill = p.canvas;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border_strong);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    let shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: p.shadow,
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.extreme_bg_color = p.well;
    v.faint_bg_color = col::surface_2_of(p);
    v.code_bg_color = col::surface_2_of(p);
    v.weak_text_color = Some(p.sub);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.live;
    v.hyperlink_color = col::accent_of(p);
    v.selection.bg_fill = mix(p.surface, col::accent_of(p), 0.22);
    v.selection.stroke = Stroke::new(1.0, col::accent_of(p));
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let radius = CornerRadius::same(6);
    // Texte survolé ou appuyé : un cran au-dessus du texte normal.
    let strong = if p.dark {
        Color32::WHITE
    } else {
        Color32::BLACK
    };
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = radius;
    w.inactive.weak_bg_fill = col::surface_2_of(p);
    w.inactive.bg_fill = p.hover;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = radius;
    w.hovered.weak_bg_fill = p.hover;
    w.hovered.bg_fill = p.hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    w.hovered.fg_stroke = Stroke::new(1.5, strong);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = p.hover;
    w.active.bg_fill = p.hover;
    w.active.bg_stroke = Stroke::new(1.0, col::accent_of(p));
    w.active.fg_stroke = Stroke::new(2.0, strong);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = p.hover;
    w.open.bg_fill = col::surface_2_of(p);
    w.open.bg_stroke = Stroke::new(1.0, p.border_strong);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.open.corner_radius = radius;
}

// ------------------------------------------------------------ éléments

pub fn hint(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(col::text_faint())
}

/// Champ d'une ligne, de la hauteur des boutons et des listes : la marge
/// d'egui (4 × 2) le laisse plus bas qu'eux.
pub fn field(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(Margin::symmetric(10, 5))
}

/// Donne le focus au champ `field` et en sélectionne tout le texte (`text`) :
/// ce qu'on tape remplace la valeur proposée.
pub fn focus_all(ctx: &egui::Context, field: &egui::Response, text: &str) {
    use egui::text::{CCursor, CCursorRange};
    field.request_focus();
    let mut state = egui::TextEdit::load_state(ctx, field.id).unwrap_or_default();
    let end = CCursor::new(text.chars().count());
    state
        .cursor
        .set_char_range(Some(CCursorRange::two(CCursor::new(0), end)));
    state.store(ctx, field.id);
}

/// Largeur des listes et curseurs dans la colonne de droite d'une grille de
/// réglages : la place restante, dans des bornes raisonnables.
pub fn field_width(ui: &egui::Ui) -> f32 {
    ui.available_width().clamp(140.0, 300.0)
}

// ------------------------------------------------------------ cadre de fenêtre

/// Rayon des coins de la fenêtre quand elle n'est ni agrandie ni en plein écran.
pub const WINDOW_RADIUS: u8 = 10;
/// Épaisseur des bords qui servent à redimensionner, et taille des coins.
pub const RESIZE_EDGE: f32 = 6.0;
const RESIZE_CORNER: f32 = 14.0;

pub fn is_maximized(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        let viewport = i.viewport();
        viewport.maximized.unwrap_or(false) || viewport.fullscreen.unwrap_or(false)
    })
}

/// Rayon des coins de la fenêtre dans son état actuel.
pub fn window_radius(ctx: &egui::Context) -> u8 {
    if is_maximized(ctx) { 0 } else { WINDOW_RADIUS }
}

/// Bord (ou coin) de la fenêtre sous le pointeur, s'il permet de la redimensionner.
pub fn resize_direction(ctx: &egui::Context) -> Option<ResizeDirection> {
    if is_maximized(ctx) {
        return None;
    }
    let rect = ctx.viewport_rect();
    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    let (l, r, t, b) = (
        pos.x - rect.left(),
        rect.right() - pos.x,
        pos.y - rect.top(),
        rect.bottom() - pos.y,
    );
    let edge = |d: f32| d <= RESIZE_EDGE;
    let corner = |d: f32| d <= RESIZE_CORNER;
    use ResizeDirection::*;
    Some(if (edge(t) && corner(l)) || (edge(l) && corner(t)) {
        NorthWest
    } else if (edge(t) && corner(r)) || (edge(r) && corner(t)) {
        NorthEast
    } else if (edge(b) && corner(l)) || (edge(l) && corner(b)) {
        SouthWest
    } else if (edge(b) && corner(r)) || (edge(r) && corner(b)) {
        SouthEast
    } else if edge(l) {
        West
    } else if edge(r) {
        East
    } else if edge(t) {
        North
    } else if edge(b) {
        South
    } else {
        return None;
    })
}

/// Bords de la fenêtre : redimensionnement à la souris et liseré. À appeler
/// après le contenu (le curseur de redimensionnement l'emporte).
pub fn window_edges(ctx: &egui::Context) {
    if let Some(direction) = resize_direction(ctx) {
        use ResizeDirection::*;
        ctx.set_cursor_icon(match direction {
            North => CursorIcon::ResizeNorth,
            South => CursorIcon::ResizeSouth,
            East => CursorIcon::ResizeEast,
            West => CursorIcon::ResizeWest,
            NorthEast => CursorIcon::ResizeNorthEast,
            SouthEast => CursorIcon::ResizeSouthEast,
            NorthWest => CursorIcon::ResizeNorthWest,
            SouthWest => CursorIcon::ResizeSouthWest,
        });
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
    if !is_maximized(ctx) {
        ctx.layer_painter(LayerId::new(Order::Foreground, Id::new("bord_fenetre")))
            .rect_stroke(
                ctx.viewport_rect(),
                CornerRadius::same(WINDOW_RADIUS),
                Stroke::new(1.0, pal().border_strong),
                StrokeKind::Inside,
            );
    }
}

/// Hauteur d'une barre de titre.
pub const TITLE_BAR: f32 = 46.0;

/// Cadre d'une barre de titre : les coins du haut de la fenêtre, `side` de
/// chaque côté.
pub fn title_bar_frame(radius: u8, side: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(pal().sidebar)
        .inner_margin(Margin::symmetric(side, 0))
        .corner_radius(CornerRadius {
            nw: radius,
            ne: radius,
            ..CornerRadius::ZERO
        })
}

/// Barre de titre : glisser pour déplacer, double-clic pour agrandir. À
/// appeler avant le contenu de la barre, dont les boutons restent prioritaires.
pub fn title_bar_drag(ui: &mut egui::Ui, rect: Rect) {
    // Sans le clavier : ce serait un arrêt de Tab où rien ne se voit.
    let response = ui.interact(rect, Id::new("barre_de_titre"), Sense::CLICK | Sense::DRAG);
    let ctx = ui.ctx();
    if response.double_clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized(ctx)));
    } else if response.drag_started_by(egui::PointerButton::Primary)
        && resize_direction(ctx).is_none()
    {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

/// Nom dans la barre de titre ; pas sélectionnable, pour que glisser ou
/// double-cliquer dessus agisse sur la fenêtre.
pub fn title_bar_name(ui: &mut egui::Ui, name: &str) {
    let name = RichText::new(name).font(semibold(15.5)).color(pal().text);
    ui.add(egui::Label::new(name).selectable(false));
}

#[derive(Clone, Copy, PartialEq)]
enum WindowIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Boutons réduire, agrandir/restaurer et fermer, dans une mise en page de
/// droite à gauche (fermer tout à droite).
pub fn window_buttons(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let maximized = is_maximized(&ctx);
    if window_button(ui, WindowIcon::Close, tr!("common.close")).clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
    let (icon, tip) = if maximized {
        (WindowIcon::Restore, tr!("theme.restore"))
    } else {
        (WindowIcon::Maximize, tr!("theme.maximise"))
    };
    if window_button(ui, icon, tip).clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    if window_button(ui, WindowIcon::Minimize, tr!("theme.minimise")).clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

fn window_button(ui: &mut egui::Ui, icon: WindowIcon, tip: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(32.0, 28.0), Sense::click());
    let hovered = response.hovered();
    let close = icon == WindowIcon::Close;
    let painter = ui.painter();
    let p = pal();
    if hovered {
        let fill = if close { p.live } else { p.hover };
        painter.rect_filled(rect, CornerRadius::same(7), fill);
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let color = match (hovered, close) {
        (true, true) => Color32::WHITE,
        (true, false) => p.text,
        (false, _) => p.sub,
    };
    let stroke = Stroke::new(1.2, color);
    let c = rect.center();
    let s = 4.5;
    let square = |center, half: f32| Rect::from_center_size(center, vec2(2.0 * half, 2.0 * half));
    match icon {
        WindowIcon::Minimize => {
            painter.line_segment([c + vec2(-s, 0.0), c + vec2(s, 0.0)], stroke);
        }
        WindowIcon::Maximize => {
            painter.rect_stroke(
                square(c, s),
                CornerRadius::same(1),
                stroke,
                StrokeKind::Middle,
            );
        }
        WindowIcon::Restore => {
            // Deux fenêtres superposées : celle de derrière dépasse en haut à droite.
            let front = square(c + vec2(-1.0, 1.0), s - 1.0);
            let back = front.translate(vec2(2.5, -2.5));
            painter.line_segment([back.left_top(), back.right_top()], stroke);
            painter.line_segment([back.right_top(), back.right_bottom()], stroke);
            painter.rect_stroke(front, CornerRadius::same(1), stroke, StrokeKind::Middle);
        }
        WindowIcon::Close => {
            painter.line_segment([c + vec2(-s, -s), c + vec2(s, s)], stroke);
            painter.line_segment([c + vec2(-s, s), c + vec2(s, -s)], stroke);
        }
    }
    response.on_hover_text(tip)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La ponctuation chinoise ne vient pas de la police des emoji, et les
    /// symboles des polices d'egui gardent leur place.
    #[test]
    fn the_cjk_face_comes_before_the_emoji_font() {
        let mut list = FontDefinitions::default().families[&FontFamily::Proportional].clone();
        before_emoji(&mut list, "cjk");
        let at = |name: &str| list.iter().position(|f| f == name).expect(name);
        assert!(at("Ubuntu-Light") < at("cjk") && at("NotoEmoji-Regular") < at("cjk"));
        assert!(at("cjk") < at("emoji-icon-font"));
    }
}
