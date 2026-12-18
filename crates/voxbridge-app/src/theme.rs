//! Thème sombre inspiré de Warp (fond presque noir, cartes, accent cyan du
//! thème « Dark » de Warp) et éléments d'interface partagés : cartes,
//! pastilles, sélecteurs segmentés, barres de niveau, et cadre de fenêtre
//! maison (barre de titre, boutons, bords de redimensionnement).

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Id,
    LayerId, Margin, Order, Rect, RichText, Sense, Shadow, Stroke, StrokeKind, TextStyle,
    ViewportCommand, vec2, viewport::ResizeDirection,
};

pub const BG: Color32 = Color32::from_rgb(0x07, 0x07, 0x08);
pub const SURFACE: Color32 = Color32::from_rgb(0x12, 0x12, 0x14);
pub const SURFACE_2: Color32 = Color32::from_rgb(0x1b, 0x1b, 0x1f);
pub const SURFACE_3: Color32 = Color32::from_rgb(0x26, 0x26, 0x2b);
/// Fond des zones « creusées » : champs, transcriptions, sélecteurs.
pub const SUNKEN: Color32 = Color32::from_rgb(0x0b, 0x0b, 0x0d);
pub const BORDER: Color32 = Color32::from_rgb(0x27, 0x27, 0x2c);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x42);
pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xec);
pub const TEXT_SUB: Color32 = Color32::from_rgb(0xa0, 0xa0, 0xa8);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x80, 0x80, 0x89);
/// Accent du thème sombre par défaut de Warp (`dark_theme()`).
pub const ACCENT: Color32 = Color32::from_rgb(0x19, 0xaa, 0xd8);
/// Texte posé sur l'accent (contraste suffisant, contrairement au blanc).
const ON_ACCENT: Color32 = Color32::from_rgb(0x03, 0x16, 0x1d);
pub const SUCCESS: Color32 = Color32::from_rgb(0x3f, 0xcf, 0x8e);
pub const WARNING: Color32 = Color32::from_rgb(0xe8, 0xb8, 0x3c);
pub const ERROR: Color32 = Color32::from_rgb(0xf0, 0x65, 0x5f);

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

/// Mélange `color` sur la surface des cartes (fonds de pastilles, d'alertes).
pub fn tint(color: Color32, amount: f32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgb(
        mix(SURFACE.r(), color.r()),
        mix(SURFACE.g(), color.g()),
        mix(SURFACE.b(), color.b()),
    )
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Faces Noto Sans CJK SC connues (fichier, face dans la collection) ;
/// ailleurs, fontconfig la trouve.
const CJK_FONTS: &[(&str, u32)] = &[
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 2),
    (
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        2,
    ),
];
/// Police CJK demandée (elle le reste : remise après chaque `set_fonts`).
static CJK_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Face lue une seule fois ; aucune : pas de police CJK sur ce système.
static CJK_FACE: std::sync::OnceLock<Option<FontData>> = std::sync::OnceLock::new();

/// Charge la police CJK (Noto Sans CJK SC : chinois, japonais, coréen ; une
/// face, +57 Mo de mémoire mesurés, donc seulement si besoin), en secours
/// des autres : interface en chinois, langue CJK choisie, ou texte CJK reçu.
/// Une fois chargée, elle le reste jusqu'à la fermeture.
pub fn need_cjk(ctx: &egui::Context) {
    if !CJK_WANTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        add_cjk(ctx);
    }
}

/// Appelle [`need_cjk`] si `text` en a besoin.
pub fn note_text(ctx: &egui::Context, text: &str) {
    if !CJK_WANTED.load(std::sync::atomic::Ordering::Relaxed) && crate::i18n::has_cjk(text) {
        need_cjk(ctx);
    }
}

/// Ajout aux polices en service. Jamais juste après un `set_fonts` : egui
/// n'ajoute pas une police que les polices en service ont déjà, et elles
/// seraient remplacées à l'image suivante (d'où la face dans [`fonts`]).
fn add_cjk(ctx: &egui::Context) {
    let Some(data) = CJK_FACE.get_or_init(cjk_face).clone() else {
        return;
    };
    let families = [FontFamily::Proportional, FontFamily::Name(SEMIBOLD.into())]
        .into_iter()
        .map(|family| egui::epaint::text::InsertFontFamily {
            family,
            priority: egui::epaint::text::FontPriority::Lowest,
        })
        .collect();
    ctx.add_font(egui::epaint::text::FontInsert::new("cjk", data, families));
}

fn cjk_face() -> Option<FontData> {
    let known = CJK_FONTS
        .iter()
        .find_map(|&(path, index)| Some((std::fs::read(path).ok()?, index)));
    let (bytes, index) = known.or_else(|| {
        let out = std::process::Command::new("fc-match")
            .args(["-f", "%{file}\n%{index}", "sans-serif:lang=zh-cn"])
            .output()
            .ok()?;
        let text = String::from_utf8(out.stdout).ok()?;
        let (file, index) = text.split_once('\n')?;
        Some((std::fs::read(file).ok()?, index.trim().parse().ok()?))
    })?;
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    Some(data)
}

/// Polices et styles des deux thèmes ; sombre jusqu'au choix du thème
/// ([`set_dark`]). Les fenêtres annexes (superposition, bulle) restent en
/// sombre : elles passent sur des vidéos.
pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.style_mut_of(egui::Theme::Dark, style);
    ctx.style_mut_of(egui::Theme::Light, light_style);
    set_dark(ctx, true);
}

// ------------------------------------------------------- palette nouvelle

/// Couleurs de la nouvelle interface : le vert dit « sur cet ordinateur »,
/// le violet « en ligne », le rouge « en cours ». Rien d'autre n'est en
/// couleur.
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
    pub primary: Color32,
    pub on_primary: Color32,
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
    primary: rgb(0xE9ECF2),
    on_primary: rgb(0x15181E),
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
    primary: rgb(0x161A22),
    on_primary: rgb(0xFFFFFF),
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

/// Style clair des widgets d'egui, aux couleurs de [`LIGHT`] (l'ancien
/// style sombre sert au thème sombre).
fn light_style(s: &mut egui::Style) {
    style(s);
    let p = LIGHT;
    let mut v = egui::Visuals::light();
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
    v.faint_bg_color = p.well;
    v.code_bg_color = p.well;
    v.weak_text_color = Some(p.sub);
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.live;
    v.hyperlink_color = p.cloud;
    v.selection.bg_fill = p.local.gamma_multiply(0.25);
    v.selection.stroke = Stroke::new(1.0, p.local);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);
    let radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    for (state, fill, stroke) in [
        (&mut w.noninteractive, p.surface, p.border),
        (&mut w.inactive, p.well, p.border),
        (&mut w.hovered, p.hover, p.border_strong),
        (&mut w.active, p.hover, p.text),
        (&mut w.open, p.hover, p.border_strong),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, stroke);
        state.fg_stroke = Stroke::new(1.0, p.text);
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    s.visuals = v;
}

/// Contenu des pages pas encore refaites (couleurs fixes, faites pour le
/// sombre) : en thème clair, sur un fond sombre à part.
pub fn legacy<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if pal().dark {
        return add(ui);
    }
    let ctx = ui.ctx().clone();
    legacy_popups(&ctx, || {
        let dark = ctx.style_of(egui::Theme::Dark);
        egui::Frame::new()
            .fill(BG)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_style(dark);
                ui.set_width(ui.available_width());
                add(ui)
            })
            .inner
    })
}

/// Listes, bulles d'aide et fenêtres ouvertes par `f` en sombre, même en
/// thème clair : egui les dessine avec le style du contexte, et les pages
/// pas encore refaites y mettent leurs couleurs fixes.
pub fn legacy_popups<R>(ctx: &egui::Context, f: impl FnOnce() -> R) -> R {
    if pal().dark {
        return f();
    }
    let light = ctx.style_of(egui::Theme::Light);
    ctx.set_style_of(egui::Theme::Light, ctx.style_of(egui::Theme::Dark));
    let result = f();
    ctx.set_style_of(egui::Theme::Light, light);
    result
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
    if CJK_WANTED.load(std::sync::atomic::Ordering::Relaxed)
        && let Some(data) = CJK_FACE.get_or_init(cjk_face).clone()
    {
        fonts.font_data.insert("cjk".into(), Arc::new(data));
        for family in [FontFamily::Proportional, FontFamily::Name(SEMIBOLD.into())] {
            if let Some(list) = fonts.families.get_mut(&family) {
                list.push("cjk".into());
            }
        }
    }
    fonts
}

fn style(style: &mut egui::Style) {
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
    v.dark_mode = true;
    v.panel_fill = BG;
    v.window_fill = SURFACE_2;
    v.window_stroke = Stroke::new(1.0, BORDER_STRONG);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    let shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.extreme_bg_color = SUNKEN;
    v.faint_bg_color = SURFACE_2;
    v.code_bg_color = SURFACE_2;
    v.weak_text_color = Some(TEXT_SUB);
    v.warn_fg_color = WARNING;
    v.error_fg_color = ERROR;
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = tint(ACCENT, 0.22);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);

    let radius = CornerRadius::same(6);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = radius;
    w.inactive.weak_bg_fill = SURFACE_2;
    w.inactive.bg_fill = SURFACE_3;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = radius;
    w.hovered.weak_bg_fill = SURFACE_3;
    w.hovered.bg_fill = SURFACE_3;
    w.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = SURFACE_3;
    w.active.bg_fill = SURFACE_3;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(2.0, Color32::WHITE);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = SURFACE_3;
    w.open.bg_fill = SURFACE_2;
    w.open.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = radius;
}

// ------------------------------------------------------------ éléments

/// Carte : surface arrondie et bordée, sur toute la largeur disponible.
pub fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            add(ui)
        })
        .inner
}

/// Zone creusée (transcriptions, indicateurs).
pub fn sunken<R>(ui: &mut egui::Ui, margin: Margin, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SUNKEN)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(margin)
        .show(ui, add)
        .inner
}

/// Titre de section en petites capitales espacées.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(title.to_uppercase())
            .font(semibold(10.5))
            .extra_letter_spacing(1.0)
            .color(TEXT_FAINT),
    );
}

pub fn sub(text: impl Into<String>) -> RichText {
    RichText::new(text).color(TEXT_SUB)
}

pub fn hint(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(TEXT_FAINT)
}

fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

/// Pastille arrondie : point coloré et texte.
pub fn pill(ui: &mut egui::Ui, color: Color32, text: &str) -> egui::Response {
    egui::Frame::new()
        .fill(tint(color, 0.12))
        .stroke(Stroke::new(1.0, tint(color, 0.35)))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // Dans une mise en page de droite à gauche, `horizontal` l'est aussi :
            // on inverse l'ordre pour garder le point à gauche du texte.
            let rtl = ui.layout().prefer_right_to_left();
            ui.horizontal(|ui| {
                if !rtl {
                    dot(ui, color);
                }
                ui.label(RichText::new(text).size(12.5).color(color));
                if rtl {
                    dot(ui, color);
                }
            });
        })
        .response
}

/// Encadré d'alerte (erreur, avertissement).
pub fn callout(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(tint(color, 0.08))
        .stroke(Stroke::new(1.0, tint(color, 0.35)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("⚠ {text}")).color(color));
        });
}

/// `color` éclairci vers le blanc (`amount` de 0 à 1).
fn lighten(color: Color32, amount: f32) -> Color32 {
    let mix = |c: u8| (c as f32 + (255.0 - c as f32) * amount).round() as u8;
    Color32::from_rgb(mix(color.r()), mix(color.g()), mix(color.b()))
}

/// `color` assombri vers le noir (`amount` de 0 à 1).
fn darken(color: Color32, amount: f32) -> Color32 {
    let mix = |c: u8| (c as f32 * (1.0 - amount)).round() as u8;
    Color32::from_rgb(mix(color.r()), mix(color.g()), mix(color.b()))
}

/// Bouton d'action : fond et bord selon l'état (au repos, survolé,
/// appuyé ; désactivé : comme au repos, estompé par egui). Une couleur
/// fixe (`Button::fill`) annulerait l'effet de survol.
fn action_button(
    ui: &mut egui::Ui,
    enabled: bool,
    text: &str,
    color: Color32,
    fills: [Color32; 3],
    strokes: [Stroke; 3],
) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, fill, stroke) in [
            (&mut w.noninteractive, fills[0], strokes[0]),
            (&mut w.inactive, fills[0], strokes[0]),
            (&mut w.hovered, fills[1], strokes[1]),
            (&mut w.active, fills[2], strokes[2]),
        ] {
            state.weak_bg_fill = fill;
            state.bg_stroke = stroke;
            state.corner_radius = CornerRadius::same(8);
            state.expansion = 0.0;
        }
        ui.add_enabled(
            enabled,
            egui::Button::new(RichText::new(text).font(semibold(14.5)).color(color))
                .min_size(vec2(140.0, 34.0)),
        )
    })
    .inner
}

/// Bouton principal plein, couleur d'accent ; plus clair au survol.
pub fn primary_button(ui: &mut egui::Ui, enabled: bool, text: &str) -> egui::Response {
    action_button(
        ui,
        enabled,
        text,
        ON_ACCENT,
        [ACCENT, lighten(ACCENT, 0.2), darken(ACCENT, 0.15)],
        [Stroke::NONE; 3],
    )
}

/// Bouton d'arrêt, discret mais rouge ; plus marqué au survol.
pub fn danger_button(ui: &mut egui::Ui, enabled: bool, text: &str) -> egui::Response {
    action_button(
        ui,
        enabled,
        text,
        ERROR,
        [tint(ERROR, 0.12), tint(ERROR, 0.22), tint(ERROR, 0.32)],
        [
            Stroke::new(1.0, tint(ERROR, 0.45)),
            Stroke::new(1.0, tint(ERROR, 0.75)),
            Stroke::new(1.0, tint(ERROR, 0.75)),
        ],
    )
}

/// Sélecteur segmenté (choix exclusifs côte à côte) ; bulle d'aide facultative.
pub fn segmented<T: PartialEq + Clone>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[(T, &str, Option<&str>)],
) {
    egui::Frame::new()
        .fill(SUNKEN)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.spacing_mut().button_padding = vec2(12.0, 3.0);
            ui.horizontal(|ui| {
                for (option, label, help) in options {
                    let mut response = ui.add(
                        egui::Button::selectable(*value == *option, *label)
                            .corner_radius(CornerRadius::same(6)),
                    );
                    if let Some(help) = help {
                        response = response.on_hover_text(*help);
                    }
                    if response.clicked() {
                        *value = option.clone();
                    }
                }
            });
        });
}

/// Barre de niveau en dBFS (−60 à 0), arrondie, avec la valeur à droite.
pub fn meter(ui: &mut egui::Ui, label: &str, dbfs: f32) {
    let level = ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0);
    ui.horizontal(|ui| {
        ui.add_sized([52.0, 16.0], egui::Label::new(hint(label)));
        let width = (ui.available_width() - 64.0).max(60.0);
        let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(3), SUNKEN);
        if level > 0.0 {
            let mut fill = rect;
            fill.set_width(rect.width() * level);
            let color = if dbfs > -3.0 { WARNING } else { ACCENT };
            painter.rect_filled(fill, CornerRadius::same(3), color);
        }
        let value = if dbfs <= -199.0 {
            "—".to_owned()
        } else {
            format!("{dbfs:.0} dB")
        };
        ui.label(RichText::new(value).monospace().color(TEXT_SUB));
    });
}

/// Avancement d'un téléchargement : barre fine, le texte à côté (jamais
/// par-dessus le remplissage, où il devenait illisible). Sans fraction
/// connue (extraction), un segment va et vient.
pub fn progress(ui: &mut egui::Ui, fraction: Option<f32>, text: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(140.0, 6.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(3), SURFACE_3);
        match fraction {
            Some(f) => {
                let f = f.clamp(0.0, 1.0);
                if f > 0.0 {
                    let mut fill = rect;
                    fill.set_width((rect.width() * f).max(6.0));
                    painter.rect_filled(fill, CornerRadius::same(3), ACCENT);
                }
                ui.label(
                    RichText::new(format!("{:.0}\u{202f}%", f * 100.0))
                        .strong()
                        .color(TEXT),
                );
            }
            None => {
                let t = ui.input(|i| i.time) as f32;
                let span = rect.width() * 0.3;
                let phase = (t * 0.8).fract();
                let x = rect.left() - span + (rect.width() + span) * phase;
                let seg = Rect::from_min_max(
                    egui::pos2(x.max(rect.left()), rect.top()),
                    egui::pos2((x + span).min(rect.right()), rect.bottom()),
                );
                painter.rect_filled(seg, CornerRadius::same(3), ACCENT);
                ui.ctx().request_repaint();
            }
        }
        ui.label(RichText::new(text).color(TEXT_SUB));
    });
}

/// Largeur des listes et curseurs dans la colonne de droite d'une grille de
/// réglages : la place restante, dans des bornes raisonnables.
/// Champ d'une ligne, de la hauteur des boutons et des listes : la marge
/// d'egui (4 × 2) le laisse plus bas qu'eux.
pub fn field(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(Margin::symmetric(10, 5))
}

pub fn field_width(ui: &egui::Ui) -> f32 {
    ui.available_width().clamp(140.0, 300.0)
}

/// Petite tuile de mesure : intitulé discret, valeur en monospace.
pub fn metric(ui: &mut egui::Ui, label: &str, value: &str) {
    sunken(ui, Margin::symmetric(10, 6), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.vertical(|ui| {
            ui.label(RichText::new(label).size(11.0).color(TEXT_FAINT));
            ui.label(RichText::new(value).monospace().size(13.5).color(TEXT));
        });
    });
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

/// Barre de titre : glisser pour déplacer, double-clic pour agrandir. À
/// appeler avant le contenu de la barre, dont les boutons restent prioritaires.
pub fn title_bar_drag(ui: &mut egui::Ui, rect: Rect) {
    let response = ui.interact(rect, Id::new("barre_de_titre"), Sense::click_and_drag());
    let ctx = ui.ctx();
    if response.double_clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!is_maximized(ctx)));
    } else if response.drag_started_by(egui::PointerButton::Primary)
        && resize_direction(ctx).is_none()
    {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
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
    if window_button(ui, WindowIcon::Close, "Fermer").clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
    let (icon, tip) = if maximized {
        (WindowIcon::Restore, "Restaurer")
    } else {
        (WindowIcon::Maximize, "Agrandir")
    };
    if window_button(ui, icon, tip).clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
    if window_button(ui, WindowIcon::Minimize, "Réduire").clicked() {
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

/// Image en PPM (P6, sans transparence) : captures d'écran des essais.
pub fn ppm(image: &egui::ColorImage) -> Vec<u8> {
    let [w, h] = image.size;
    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
    for p in &image.pixels {
        ppm.extend_from_slice(&[p.r(), p.g(), p.b()]);
    }
    ppm
}
