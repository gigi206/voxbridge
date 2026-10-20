//! Sous-titres en superposition : deux lignes au plus, en bas au centre de
//! l'écran, par-dessus les fenêtres (vidéo en plein écran comprise : essai
//! D0.3), sous la bulle de dictée.
//!
//! Processus à part (`voxbridge overlay`), en X11 par XWayland comme la
//! bulle : fenêtre `override_redirect`, transparente, clics traversants,
//! jamais active. Il lit ses ordres sur l'entrée standard (lancé par
//! [`OverlayProcess`]) et s'arrête quand elle se ferme. La plus récente
//! phrase prend jusqu'à deux lignes (sa fin est gardée) ; la précédente
//! occupe la première ligne s'il reste de la place. Sans texte nouveau
//! pendant [`HIDE_AFTER`], la superposition se cache.
//!
//! Essais : `VOXBRIDGE_OVERLAY_SCREENSHOT=fichier.ppm` (capture de la fenêtre
//! après `VOXBRIDGE_OVERLAY_SCREENSHOT_DELAY` s, 1,5 par défaut) ;
//! `VOXBRIDGE_OVERLAY_LOG=fichier` (ordres reçus, datés).

use std::io::{BufRead as _, Write as _};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use eframe::egui::text::LayoutJob;
use eframe::egui::viewport::X11WindowType;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Galley, Pos2, Rect, TextFormat, Vec2, ViewportCommand,
};

use crate::theme;
use crate::x11_child::{self, X11Child};

const W: f32 = 1100.0;
const FONT: f32 = 22.0;
const PAD: Vec2 = Vec2::new(16.0, 8.0);
/// Deux lignes de texte et la marge.
const H: f32 = 76.0;
/// Marge au-dessus du bas de l'écran ; la bulle de dictée commence 90 px
/// au-dessus du bas.
const BOTTOM: f32 = 12.0;
const MAX_ROWS: usize = 2;
/// Sans texte nouveau pendant ce temps, la superposition se cache.
pub const HIDE_AFTER: Duration = Duration::from_secs(6);
/// Séparateurs des lignes et de leurs champs dans un ordre.
const LINE_SEP: char = '\u{1e}';
const FIELD_SEP: char = '\u{1f}';

/// Une phrase affichée : nom de la voix (s'il y en a plusieurs), couleur du
/// nom, texte.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub label: Option<String>,
    pub color: Color32,
    pub text: String,
}

/// Ordre envoyé à la superposition (une ligne de texte).
#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    /// Phrases à afficher, la plus récente en dernier.
    Lines(Vec<Line>),
    Hide,
}

/// Texte sans saut de ligne ni séparateur (un ordre par ligne).
fn clean(s: &str) -> String {
    s.replace(['\n', '\r', LINE_SEP, FIELD_SEP], " ")
}

impl Order {
    fn line(&self) -> String {
        match self {
            Order::Lines(lines) => {
                let items: Vec<String> = lines
                    .iter()
                    .map(|l| {
                        let [r, g, b, _] = l.color.to_array();
                        format!(
                            "{r:02x}{g:02x}{b:02x}{FIELD_SEP}{}{FIELD_SEP}{}",
                            l.label.as_deref().map(clean).unwrap_or_default(),
                            clean(&l.text)
                        )
                    })
                    .collect();
                format!("lignes {}", items.join(&LINE_SEP.to_string()))
            }
            Order::Hide => "cacher".into(),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match word {
            "lignes" if rest.is_empty() => Order::Lines(Vec::new()),
            "lignes" => Order::Lines(
                rest.split(LINE_SEP)
                    .map(|item| {
                        let mut f = item.splitn(3, FIELD_SEP);
                        let hex = f.next()?;
                        let rgb = u32::from_str_radix(hex, 16)
                            .ok()
                            .filter(|_| hex.len() == 6)?;
                        let label = f.next()?;
                        let text = f.next()?;
                        Some(Line {
                            label: (!label.is_empty()).then(|| label.to_owned()),
                            color: Color32::from_rgb(
                                (rgb >> 16) as u8,
                                (rgb >> 8) as u8,
                                rgb as u8,
                            ),
                            text: text.to_owned(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()?,
            ),
            "cacher" => Order::Hide,
            _ => return None,
        })
    }
}

/// Superposition lancée par une session de sous-titres ; arrêtée quand elle
/// est lâchée.
pub struct OverlayProcess(X11Child);

impl OverlayProcess {
    /// Lance `voxbridge overlay` ; sans XWayland (`DISPLAY`), rien.
    pub fn spawn() -> Result<Self, String> {
        X11Child::spawn("overlay", "les sous-titres en superposition").map(Self)
    }

    /// Envoie un ordre ; faux si la superposition s'est arrêtée.
    pub fn send(&mut self, order: &Order) -> bool {
        self.0.send_line(&order.line())
    }
}

/// Position cachée : hors de l'écran, en plus de ne rien dessiner.
const AWAY: Pos2 = Pos2::new(-4000.0, -4000.0);

struct Overlay {
    rx: mpsc::Receiver<Option<Order>>,
    lines: Vec<Line>,
    /// Dernier changement du texte affiché.
    changed: Instant,
    /// Position à l'écran (bas, au centre), connue à la première image.
    home: Option<Pos2>,
    shown: bool,
    width: f32,
    screenshot: Option<(String, Instant, bool)>,
}

/// Mise en page d'une phrase : nom en couleur, texte en blanc, coupé à
/// `width`.
fn job(line: &Line, text: &str, width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    if let Some(label) = &line.label {
        job.append(
            &format!("{label} : "),
            0.0,
            TextFormat::simple(theme::semibold(FONT), line.color),
        );
    }
    job.append(
        text,
        0.0,
        TextFormat::simple(FontId::proportional(FONT), theme::TEXT),
    );
    job.wrap.max_width = width;
    job
}

/// Phrase tenue en `rows` lignes au plus : les premiers mots sont retirés
/// (« … » au début) jusqu'à ce qu'elle tienne ; la fin reste lisible.
fn fit(painter: &egui::Painter, line: &Line, width: f32, rows: usize) -> Arc<Galley> {
    let mut words: Vec<&str> = line.text.split_whitespace().collect();
    let mut cut = false;
    loop {
        let text = if cut {
            format!("…{}", words.join(" "))
        } else {
            words.join(" ")
        };
        let galley = painter.layout_job(job(line, &text, width));
        if galley.rows.len() <= rows || words.len() <= 1 {
            return galley;
        }
        words.remove(0);
        cut = true;
    }
}

impl Overlay {
    fn apply(&mut self, order: Order) {
        let lines = match order {
            Order::Lines(lines) => lines,
            Order::Hide => Vec::new(),
        };
        if lines != self.lines {
            self.lines = lines;
            self.changed = Instant::now();
        }
    }

    fn visible(&self) -> bool {
        !self.lines.is_empty() && self.changed.elapsed() < HIDE_AFTER
    }

    fn draw(&self, ui: &egui::Ui) {
        let painter = ui.painter();
        let width = self.width - 2.0 * PAD.x;
        let Some((newest, older)) = self.lines.split_last() else {
            return;
        };
        let mut last = fit(painter, newest, width, MAX_ROWS);
        let mut galleys = Vec::new();
        if last.rows.len() < MAX_ROWS
            && let Some(previous) = older.last()
        {
            galleys.push(fit(painter, previous, width, MAX_ROWS - last.rows.len()));
            // Même voix sur les deux lignes : son nom une seule fois.
            if previous.label.is_some() && previous.label == newest.label {
                let unnamed = Line {
                    label: None,
                    ..newest.clone()
                };
                last = fit(painter, &unnamed, width, 1);
            }
        }
        galleys.push(last);
        let text = Vec2::new(
            galleys.iter().map(|g| g.size().x).fold(0.0, f32::max),
            galleys.iter().map(|g| g.size().y).sum(),
        );
        // Cadre posé en bas de la fenêtre, centré, à la taille du texte.
        let size = text + 2.0 * PAD;
        let frame = Rect::from_min_size(Pos2::new((self.width - size.x) / 2.0, H - size.y), size);
        painter.rect_filled(
            frame,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(12, 12, 14, 215),
        );
        let mut y = frame.top() + PAD.y;
        for g in galleys {
            let x = (self.width - g.size().x) / 2.0;
            let h = g.size().y;
            painter.galley(Pos2::new(x, y), g, theme::TEXT);
            y += h;
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, since, requested)) = &mut self.screenshot else {
            return;
        };
        let delay = std::env::var("VOXBRIDGE_OVERLAY_SCREENSHOT_DELAY")
            .ok()
            .and_then(|d| d.parse::<f32>().ok())
            .unwrap_or(1.5);
        if !*requested && since.elapsed().as_secs_f32() > delay {
            *requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let _ = std::fs::write(&*path, theme::ppm(&image));
            self.screenshot = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl eframe::App for Overlay {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        loop {
            match self.rx.try_recv() {
                Ok(Some(order)) => self.apply(order),
                // Entrée fermée : la session s'est arrêtée.
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if self.home.is_none()
            && let Some(m) = ctx.input(|i| i.viewport().monitor_size)
        {
            // Écran plus étroit que la fenêtre : elle est rétrécie.
            if m.x < W + 40.0 {
                self.width = (m.x - 40.0).max(200.0);
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(self.width, H)));
            }
            self.home = Some(Pos2::new((m.x - self.width) / 2.0, m.y - H - BOTTOM));
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(AWAY));
        }
        let visible = self.visible();
        if visible != self.shown
            && let Some(home) = self.home
        {
            let pos = if visible { home } else { AWAY };
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            self.shown = visible;
        }
        if visible {
            self.draw(ui);
            // Se cacher à temps sans nouvel ordre.
            ctx.request_repaint_after(HIDE_AFTER.saturating_sub(self.changed.elapsed()));
        }
        self.handle_screenshot(&ctx);
    }
}

/// `voxbridge overlay` : la superposition elle-même.
pub fn run() -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        bail!("la superposition se lance sans WAYLAND_DISPLAY (X11 par XWayland)");
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("voxbridge-sous-titres")
            .with_inner_size([W, H])
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_override_redirect(true)
            .with_window_type(X11WindowType::Notification)
            .with_mouse_passthrough(true)
            .with_active(false)
            .with_always_on_top()
            .with_taskbar(false),
        ..Default::default()
    };
    eframe::run_native(
        "voxbridge-sous-titres",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            let mut log = std::env::var_os("VOXBRIDGE_OVERLAY_LOG").and_then(|p| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .ok()
            });
            let mut note = move |line: &str| {
                if let Some(f) = &mut log {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs_f64();
                    let _ = writeln!(f, "{now:.3}\t{line}");
                }
            };
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    note(&line);
                    if let Some(order) = Order::parse(line.trim_end())
                        && tx.send(Some(order)).is_err()
                    {
                        return;
                    }
                    ctx.request_repaint();
                }
                note("fin de l'entrée");
                let _ = tx.send(None);
                ctx.request_repaint();
                x11_child::exit_soon();
            });
            let screenshot = std::env::var("VOXBRIDGE_OVERLAY_SCREENSHOT")
                .ok()
                .map(|p| (p, Instant::now(), false));
            Ok(Box::new(Overlay {
                rx,
                lines: Vec::new(),
                changed: Instant::now(),
                home: None,
                shown: false,
                width: W,
                screenshot,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("superposition : {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_survive_the_pipe() {
        let lines = vec![
            Line {
                label: Some("Interlocuteur 2".into()),
                color: Color32::from_rgb(0xb1, 0x8c, 0xff),
                text: "Bonjour à tous.".into(),
            },
            Line {
                label: None,
                color: theme::ACCENT,
                text: "Oui, d'accord".into(),
            },
        ];
        for order in [Order::Lines(lines), Order::Lines(Vec::new()), Order::Hide] {
            assert_eq!(Order::parse(&order.line()), Some(order));
        }
        // Sauts de ligne et séparateurs retirés : un ordre reste une ligne.
        let dirty = Order::Lines(vec![Line {
            label: Some("a\u{1f}b".into()),
            color: theme::ACCENT,
            text: "x\ny\u{1e}z".into(),
        }]);
        let line = dirty.line();
        assert!(!line.contains('\n'));
        assert_eq!(
            Order::parse(&line),
            Some(Order::Lines(vec![Line {
                label: Some("a b".into()),
                color: theme::ACCENT,
                text: "x y z".into(),
            }]))
        );
        assert_eq!(Order::parse("inconnu"), None);
        assert_eq!(Order::parse("lignes zz\u{1f}\u{1f}t"), None);
    }
}
