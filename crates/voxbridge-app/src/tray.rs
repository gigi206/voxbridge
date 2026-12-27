//! Icône dans la barre du haut (StatusNotifierItem, affichée par l'extension
//! AppIndicator de GNOME) : clic → réafficher la fenêtre ; clic droit →
//! « Afficher voxbridge » ou « Quitter ». Tant que l'icône est affichée, la
//! croix de la fenêtre la cache seulement (voir `gui/closing.rs`) : on quitte
//! alors par ce menu.
//!
//! Essai isolé du 2026-10-16 (ksni 0.3.6, fenêtre X11) : icône enregistrée en
//! 0,03 s, fenêtre cachée puis réaffichée et active après un clic. L'extension
//! qui affiche les icônes est coupée quand l'écran est verrouillé (vu le même
//! soir) : l'icône se réinscrit à son retour, et [`Tray::shown`] dit si elle
//! est affichée (sinon la croix ferme voxbridge plutôt que de le cacher).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui;
use ksni::blocking::TrayMethods as _;

/// Icônes de la barre (packaging/voxbridge-barre.svg rendu par make_icons.py).
const PIXMAPS: [&[u8]; 5] = [
    include_bytes!("../../../packaging/icones/barre-16.png"),
    include_bytes!("../../../packaging/icones/barre-22.png"),
    include_bytes!("../../../packaging/icones/barre-24.png"),
    include_bytes!("../../../packaging/icones/barre-32.png"),
    include_bytes!("../../../packaging/icones/barre-48.png"),
];

/// Ordre donné depuis l'icône.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayOrder {
    Show,
    Quit,
}

struct Item {
    tx: mpsc::Sender<TrayOrder>,
    /// La fenêtre, même cachée, est redessinée à chaque ordre (vérifié en X11).
    ctx: egui::Context,
    icons: Vec<ksni::Icon>,
    shown: Arc<AtomicBool>,
}

impl Item {
    fn order(&self, order: TrayOrder) {
        let _ = self.tx.send(order);
        crate::gui::wake(&self.ctx);
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "voxbridge".into()
    }

    fn title(&self) -> String {
        "voxbridge".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: "voxbridge".into(),
            description: crate::i18n::tr!("tray.click_show_right_click_quit").into(),
            ..Default::default()
        }
    }

    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
        crate::gui::wake(&self.ctx);
    }

    /// Zone de notification absente (écran verrouillé, extension coupée) :
    /// l'icône reste prête et se réinscrit à son retour.
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        crate::gui::wake(&self.ctx);
        true
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.order(TrayOrder::Show);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        vec![
            StandardItem {
                label: crate::i18n::tr!("tray.show_voxbridge").into(),
                activate: Box::new(|item: &mut Self| item.order(TrayOrder::Show)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: crate::i18n::tr!("tray.quit").into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|item: &mut Self| item.order(TrayOrder::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Icône en marche ; retirée quand elle est lâchée.
pub struct Tray {
    handle: ksni::blocking::Handle<Item>,
    shown: Arc<AtomicBool>,
}

impl Tray {
    /// Démarre l'icône, affichée dès que la zone de notification est là.
    pub fn spawn(tx: mpsc::Sender<TrayOrder>, ctx: egui::Context) -> Result<Self, String> {
        let icons = PIXMAPS
            .iter()
            .map(|png| argb_icon(png))
            .collect::<Result<_, _>>()?;
        let shown = Arc::new(AtomicBool::new(true));
        let item = Item {
            tx,
            ctx,
            icons,
            shown: shown.clone(),
        };
        // Zone absente au lancement (écran verrouillé, session qui démarre) :
        // pas une erreur, `watcher_offline` est appelé et l'icône attend.
        let handle = item
            .assume_sni_available(true)
            .spawn()
            .map_err(|e| format!("icône de la barre du haut : {e}"))?;
        Ok(Self { handle, shown })
    }

    /// Redit le menu et l'infobulle, gardés en mémoire par la zone de
    /// notification (la langue a changé).
    pub fn refresh(&self) {
        self.handle.update(|_| {});
    }

    /// L'icône est affichée en ce moment (de quoi réafficher la fenêtre).
    pub fn shown(&self) -> bool {
        self.shown.load(Ordering::Relaxed)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.handle.shutdown().wait();
    }
}

/// PNG → pixmap ARGB32, octets dans l'ordre du réseau (format du protocole).
fn argb_icon(png_data: &[u8]) -> Result<ksni::Icon, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_data));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let size = reader.output_buffer_size().ok_or("image trop grande")?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!("icône non RGBA 8 bits : {:?}", info.color_type));
    }
    let data = buf[..info.buffer_size()]
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, a]| [a, r, g, b])
        .collect();
    Ok(ksni::Icon {
        width: info.width as i32,
        height: info.height as i32,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icons_decode_to_argb() {
        let sizes: Vec<i32> = PIXMAPS
            .iter()
            .map(|png| {
                let icon = argb_icon(png).unwrap();
                assert_eq!(icon.width, icon.height);
                assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
                // Fond transparent : premier pixel (coin) d'opacité nulle.
                assert_eq!(icon.data[0], 0);
                icon.width
            })
            .collect();
        assert_eq!(sizes, [16, 22, 24, 32, 48]);
        // Pixel opaque quelque part (le dessin).
        let big = argb_icon(PIXMAPS[4]).unwrap();
        assert!(big.data.as_chunks::<4>().0.iter().any(|px| px[0] == 255));
    }
}
