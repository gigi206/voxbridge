//! Capture d'écran d'essai d'une fenêtre : `<VAR>=fichier.ppm`, prise après
//! `<VAR>_DELAY` secondes (1,5 par défaut).

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

/// Attente de l'image avant d'abandonner : une fenêtre masquée n'est plus
/// redessinée par Wayland.
const GIVE_UP_S: f32 = 10.0;

pub struct DevShot {
    path: String,
    delay: f32,
    since: Instant,
    requested: bool,
}

impl DevShot {
    pub fn from_env(var: &str) -> Option<Self> {
        let path = std::env::var(var).ok()?;
        let delay = std::env::var(format!("{var}_DELAY"))
            .ok()
            .and_then(|d| d.parse().ok())
            .unwrap_or(1.5);
        Some(Self {
            path,
            delay,
            since: Instant::now(),
            requested: false,
        })
    }

    /// À chaque image : demande la capture à l'heure dite puis l'écrit. Vrai
    /// quand il n'y a plus rien à attendre (écrite, ou abandonnée).
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let elapsed = self.since.elapsed().as_secs_f32();
        if !self.requested && elapsed > self.delay {
            self.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        if let Some(image) = arrived(ctx) {
            let _ = std::fs::write(&self.path, ppm(&image));
            return true;
        }
        if self.requested && elapsed > self.delay + GIVE_UP_S {
            eprintln!("capture impossible (fenêtre masquée ?) : {}", self.path);
            return true;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        false
    }
}

/// L'image demandée à egui, arrivée à cette image-ci.
fn arrived(ctx: &egui::Context) -> Option<Arc<egui::ColorImage>> {
    ctx.input(|i| {
        i.raw.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    })
}

/// Image en PPM (P6, sans transparence).
fn ppm(image: &egui::ColorImage) -> Vec<u8> {
    let [w, h] = image.size;
    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
    for p in &image.pixels {
        ppm.extend_from_slice(&[p.r(), p.g(), p.b()]);
    }
    ppm
}
