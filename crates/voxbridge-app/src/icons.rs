//! Icônes de l'interface : police Phosphor (egui-phosphor), toutes ici pour
//! qu'un changement de jeu d'icônes ne touche qu'un fichier.

pub use egui_phosphor::regular::{
    APP_WINDOW, ARROW_RIGHT, ARROW_SQUARE_OUT, ARROWS_CLOCKWISE, ARROWS_DOWN_UP, CARDS, CARET_DOWN,
    CARET_RIGHT, CARET_UP_DOWN, CHAT_TEXT, CHATS, CHECK, CHECK_CIRCLE, CLIPBOARD, CLOCK, CLOUD,
    CUBE, CURSOR_TEXT, DESKTOP, DOWNLOAD_SIMPLE, EAR, ERASER, EYE, EYE_SLASH, FILE_AUDIO,
    FLOPPY_DISK, FLOW_ARROW, FUNNEL, GEAR_SIX, GLOBE_SIMPLE, HARD_DRIVES, HEADPHONES, KEY,
    KEYBOARD, LIGHTBULB, MICROPHONE, MOON, NOTE, PENCIL_SIMPLE, PLAY, PLUS, POWER, RECORD,
    SHIELD_CHECK, SIDEBAR_SIMPLE, SLIDERS_HORIZONTAL, SPEAKER_HIGH, SPEAKER_SIMPLE_HIGH, STOP,
    SUBTITLES, SUN, TEXT_AA, TRANSLATE, TRASH, USER_SOUND, USERS, WARNING, WARNING_CIRCLE,
    WAVEFORM, X,
};

/// Le logo, dans la barre de titre. `packaging/make_icons.py` en tire l'icône
/// de l'AppImage, du lanceur et de la barre du haut.
pub const LOGO: &str = WAVEFORM;

/// La police d'icônes, à ajouter derrière les polices de texte.
pub fn font() -> eframe::egui::FontData {
    eframe::egui::FontData::from_static(egui_phosphor::bytes::regular::FONT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    /// Une barre : axe, haut et bas.
    type Bar = [f32; 3];

    /// Centrées en hauteur, à l'échelle de l'écart entre la première et la
    /// dernière : deux dessins du même logo y sont égaux.
    fn normalized(bars: &[Bar]) -> Vec<Bar> {
        let (left, right) = (bars[0][0], bars[bars.len() - 1][0]);
        let top = bars.iter().map(|b| b[1]).fold(f32::INFINITY, f32::min);
        let bottom = bars.iter().map(|b| b[2]).fold(0.0, f32::max);
        let middle = f32::midpoint(top, bottom);
        bars.iter()
            .map(|[x, top, bottom]| [x - left, top - middle, bottom - middle])
            .map(|bar| bar.map(|v| v / (right - left)))
            .collect()
    }

    /// Les barres d'un SVG de `make_icons.py`, bouts ronds compris.
    fn drawn(svg: &str) -> Vec<Bar> {
        let number = |line: &str, name: &str| -> f32 {
            let (_, rest) = line.split_once(&format!(" {name}=\"")).expect(name);
            rest.split('"').next().unwrap().parse().unwrap()
        };
        let group = svg.lines().find(|l| l.contains("<g ")).expect("l'onde");
        let cap = number(group, "stroke-width") / 2.0;
        svg.lines()
            .filter(|l| l.contains("<line "))
            .map(|l| {
                [
                    number(l, "x1"),
                    number(l, "y1") - cap,
                    number(l, "y2") + cap,
                ]
            })
            .collect()
    }

    /// Les barres de l'icône telle que la police la rend.
    fn rendered(icon: &str) -> Vec<Bar> {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::empty();
        fonts.font_data.insert("icones".into(), font().into());
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts.families.insert(family, vec!["icones".into()]);
        }
        ctx.set_fonts(fonts);
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        ctx.fonts_mut(|f| {
            let font = egui::FontId::proportional(256.0);
            let galley = f.layout_no_wrap(icon.into(), font, egui::Color32::WHITE);
            let uv = galley.rows[0].glyphs[0].uv_rect;
            let image = f.image();
            let ink = |x: u16, y: u16| image[(x.into(), y.into())].a() > 127;
            // Une barre : des colonnes encrées qui se suivent.
            let mut bars = Vec::new();
            let mut open: Option<[u16; 4]> = None;
            for x in uv.min[0]..=uv.max[0] {
                let mut rows = (uv.min[1]..uv.max[1]).filter(|&y| x < uv.max[0] && ink(x, y));
                match (rows.next(), open.as_mut()) {
                    (Some(top), bar) => {
                        let bottom = rows.next_back().unwrap_or(top) + 1;
                        match bar {
                            Some(b) => *b = [b[0], x + 1, b[2].min(top), b[3].max(bottom)],
                            None => open = Some([x, x + 1, top, bottom]),
                        }
                    }
                    (None, Some(&mut [left, right, top, bottom])) => {
                        let axis = f32::midpoint(left.into(), right.into());
                        bars.push([axis, top.into(), bottom.into()]);
                        open = None;
                    }
                    (None, None) => {}
                }
            }
            bars
        })
    }

    /// Vu le 2026-12-26 : la barre de titre avait changé de logo, l'AppImage
    /// et la barre du haut gardaient l'ancien.
    #[test]
    fn every_icon_draws_the_logo_of_the_title_bar() {
        let logo = normalized(&rendered(LOGO));
        assert_eq!(logo.len(), 5);
        for svg in [
            include_str!("../../../packaging/voxbridge.svg"),
            include_str!("../../../packaging/voxbridge-petite.svg"),
            include_str!("../../../packaging/voxbridge-barre.svg"),
            include_str!("../../../packaging/voxbridge-logo-clair.svg"),
            include_str!("../../../packaging/voxbridge-logo-sombre.svg"),
        ] {
            let icon = normalized(&drawn(svg));
            assert_eq!(icon.len(), logo.len(), "{svg}");
            for (a, b) in icon.iter().flatten().zip(logo.iter().flatten()) {
                assert!((a - b).abs() < 0.015, "{icon:?}\n{logo:?}\n{svg}");
            }
        }
    }
}
