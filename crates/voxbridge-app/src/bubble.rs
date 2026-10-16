//! Bulle de dictée façon Spokenly : pastille en bas au centre de l'écran,
//! barres qui suivent la voix pendant l'appui, puis « Transcription… ».
//!
//! Processus à part (`voxbridge bubble`), en X11 par XWayland : fenêtre
//! `override_redirect`, transparente, clics traversants, jamais active (le
//! clavier reste à la fenêtre où le texte sera tapé : vérifié au spike S-h
//! §14 et §16). Lancé sans `WAYLAND_DISPLAY` (winit choisit alors X11), il
//! lit ses ordres sur l'entrée standard et s'arrête quand elle se ferme.

use std::io::{BufRead as _, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use eframe::egui::viewport::X11WindowType;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, Vec2, ViewportCommand,
};

const W: f32 = 220.0;
const H: f32 = 52.0;
/// Marge au-dessus du bas de l'écran (barre des tâches, sous-titres).
const BOTTOM: f32 = 90.0;
const BARS: usize = 17;
const ACCENT: Color32 = Color32::from_rgb(0x19, 0xAA, 0xD8);
/// Durées d'affichage des messages de fin.
const NOTHING_FOR: Duration = Duration::from_millis(1200);
const ERROR_FOR: Duration = Duration::from_secs(3);

/// Ordre envoyé à la bulle (une ligne de texte).
#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    Listen,
    Level(f32),
    Transcribe,
    Correct,
    /// Rien entendu (affiché brièvement).
    Nothing,
    Error(String),
    Hide,
}

impl Order {
    fn line(&self) -> String {
        match self {
            Order::Listen => "ecoute".into(),
            Order::Level(l) => format!("niveau {l:.3}"),
            Order::Transcribe => "transcription".into(),
            Order::Correct => "correction".into(),
            Order::Nothing => "rien".into(),
            // Une ligne par ordre : pas de saut de ligne dans le message.
            Order::Error(e) => format!("erreur {}", e.replace(['\n', '\r'], " ")),
            Order::Hide => "cacher".into(),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match word {
            "ecoute" => Order::Listen,
            "niveau" => Order::Level(rest.trim().parse().ok()?),
            "transcription" => Order::Transcribe,
            "correction" => Order::Correct,
            "rien" => Order::Nothing,
            "erreur" => Order::Error(rest.to_owned()),
            "cacher" => Order::Hide,
            _ => return None,
        })
    }
}

/// Bulle lancée par l'appli ; arrêtée quand elle est lâchée.
pub struct BubbleProcess {
    child: Child,
    stdin: ChildStdin,
}

impl BubbleProcess {
    /// Lance `voxbridge bubble` : ce même programme par `/proc/self/exe`
    /// (la bonne variante dans l'AppImage ; marche encore si le binaire a été
    /// remplacé depuis le lancement). Sans XWayland (`DISPLAY`), pas de bulle.
    pub fn spawn() -> Result<Self, String> {
        if std::env::var_os("DISPLAY").is_none() {
            return Err("pas d'affichage X11 (XWayland) pour la bulle".into());
        }
        let mut child = Command::new("/proc/self/exe")
            .arg("bubble")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("bulle : {e}"))?;
        let stdin = child.stdin.take().ok_or("bulle : entrée absente")?;
        Ok(Self { child, stdin })
    }

    /// Envoie un ordre ; faux si la bulle s'est arrêtée.
    pub fn send(&mut self, order: &Order) -> bool {
        writeln!(self.stdin, "{}", order.line()).is_ok() && self.stdin.flush().is_ok()
    }
}

impl Drop for BubbleProcess {
    fn drop(&mut self) {
        // Entrée fermée : la bulle s'arrête d'elle-même ; sinon, arrêt forcé.
        let _ = self.stdin.flush();
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Show {
    Hidden,
    Listening,
    Busy(&'static str),
    Message {
        text: String,
        until: Instant,
        error: bool,
    },
}

struct Bubble {
    rx: mpsc::Receiver<Option<Order>>,
    show: Show,
    levels: Vec<f32>,
    start: Instant,
    /// Position à l'écran (bas, au centre), connue à la première image.
    home: Option<Pos2>,
    /// La fenêtre est à sa place (sinon hors de l'écran).
    shown: bool,
}

/// Position de la bulle cachée : hors de l'écran, en plus de ne rien
/// dessiner (au cas où la transparence manquerait).
const AWAY: Pos2 = Pos2::new(-4000.0, -4000.0);

impl Bubble {
    fn apply(&mut self, order: Order) {
        self.show = match order {
            Order::Listen => {
                self.levels.clear();
                Show::Listening
            }
            Order::Level(l) => {
                self.levels.push(l.clamp(0.0, 1.0));
                let excess = self.levels.len().saturating_sub(BARS);
                self.levels.drain(..excess);
                return;
            }
            Order::Transcribe => Show::Busy("Transcription…"),
            Order::Correct => Show::Busy("Correction…"),
            Order::Nothing => Show::Message {
                text: "Rien entendu".into(),
                until: Instant::now() + NOTHING_FOR,
                error: false,
            },
            Order::Error(e) => Show::Message {
                text: e,
                until: Instant::now() + ERROR_FOR,
                error: true,
            },
            Order::Hide => Show::Hidden,
        };
    }

    fn draw(&self, ui: &egui::Ui) {
        let t = self.start.elapsed().as_secs_f32();
        let p = ui.painter();
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(W, H));
        p.rect(
            rect.shrink(1.0),
            CornerRadius::same((H / 2.0) as u8),
            Color32::from_rgba_unmultiplied(24, 24, 27, 235),
            Stroke::new(1.0, Color32::from_gray(70)),
            egui::StrokeKind::Inside,
        );
        let mid = H / 2.0;
        match &self.show {
            Show::Listening => {
                p.circle_filled(Pos2::new(26.0, mid), 6.0, Color32::from_rgb(230, 70, 70));
                // Niveaux les plus récents à droite ; les absents en barres basses.
                let offset = BARS - self.levels.len();
                for k in 0..BARS {
                    let level = k.checked_sub(offset).map_or(0.0, |i| self.levels[i]);
                    let h = 4.0 + level * 30.0;
                    let x = 48.0 + k as f32 * 9.0;
                    p.rect_filled(
                        Rect::from_center_size(Pos2::new(x, mid), Vec2::new(4.0, h)),
                        CornerRadius::same(2),
                        ACCENT,
                    );
                }
            }
            Show::Busy(label) => {
                let c = Pos2::new(36.0, mid);
                for k in 0..8 {
                    let a = t * 6.0 + k as f32 * std::f32::consts::TAU / 8.0;
                    let alpha = (40 + k * 26) as u8;
                    p.circle_filled(
                        c + Vec2::angled(a) * 8.0,
                        2.2,
                        Color32::from_rgba_unmultiplied(0x19, 0xAA, 0xD8, alpha),
                    );
                }
                p.text(
                    Pos2::new(56.0, mid),
                    Align2::LEFT_CENTER,
                    *label,
                    FontId::proportional(15.0),
                    Color32::from_gray(230),
                );
            }
            Show::Message { text, error, .. } => {
                let color = if *error {
                    Color32::from_rgb(240, 150, 90)
                } else {
                    Color32::from_gray(200)
                };
                let shown: String = text.chars().take(26).collect();
                let shown = if shown.len() < text.len() {
                    format!("{shown}…")
                } else {
                    shown
                };
                p.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    shown,
                    FontId::proportional(14.0),
                    color,
                );
            }
            Show::Hidden => {}
        }
    }
}

impl eframe::App for Bubble {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        loop {
            match self.rx.try_recv() {
                Ok(Some(order)) => self.apply(order),
                // Entrée fermée : l'appli s'est arrêtée.
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if let Show::Message { until, .. } = self.show
            && Instant::now() >= until
        {
            self.show = Show::Hidden;
        }
        if self.home.is_none()
            && let Some(m) = ctx.input(|i| i.viewport().monitor_size)
        {
            self.home = Some(Pos2::new((m.x - W) / 2.0, m.y - H - BOTTOM));
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(AWAY));
        }
        let visible = self.show != Show::Hidden;
        if visible != self.shown
            && let Some(home) = self.home
        {
            let pos = if visible { home } else { AWAY };
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            self.shown = visible;
        }
        // Cachée : rien n'est dessiné (fenêtre transparente, clics traversants).
        if self.show != Show::Hidden {
            self.draw(ui);
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

/// `voxbridge bubble` : la bulle elle-même.
pub fn run() -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        bail!("la bulle se lance sans WAYLAND_DISPLAY (X11 par XWayland)");
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("voxbridge-bulle")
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
        "voxbridge-bulle",
        options,
        Box::new(|cc| {
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    if let Some(order) = Order::parse(line.trim_end())
                        && tx.send(Some(order)).is_err()
                    {
                        return;
                    }
                    ctx.request_repaint();
                }
                let _ = tx.send(None);
                ctx.request_repaint();
            });
            Ok(Box::new(Bubble {
                rx,
                show: Show::Hidden,
                levels: Vec::new(),
                start: Instant::now(),
                home: None,
                shown: false,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("bulle : {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_survive_the_pipe() {
        for order in [
            Order::Listen,
            Order::Level(0.25),
            Order::Transcribe,
            Order::Correct,
            Order::Nothing,
            Order::Error("Gemini : refus".into()),
            Order::Hide,
        ] {
            assert_eq!(Order::parse(&order.line()), Some(order));
        }
        assert_eq!(
            Order::parse(&Order::Error("a\nb".into()).line()),
            Some(Order::Error("a b".into()))
        );
        assert_eq!(Order::parse("inconnu"), None);
        assert_eq!(Order::parse("niveau x"), None);
    }
}
