//! Bulle de dictée façon Spokenly : pastille en bas au centre de l'écran,
//! barres qui suivent la voix pendant l'appui, puis « Transcription… ».
//!
//! Processus à part (`voxbridge bubble`), en X11 par XWayland : fenêtre
//! `override_redirect`, transparente, clics traversants, jamais active (le
//! clavier reste à la fenêtre où le texte sera tapé : vérifié au spike S-h
//! §14 et §16). Lancé sans `WAYLAND_DISPLAY` (winit choisit alors X11), il
//! lit ses ordres sur l'entrée standard et s'arrête quand elle se ferme.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::text::LayoutJob;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Stroke, Vec2,
    ViewportCommand,
};

use crate::i18n::tr;
use crate::theme;
use crate::x11_child::{self, Place, Screen, X11Child};

const W: f32 = 220.0;
const H: f32 = 52.0;
/// Marge au-dessus du bas de l'écran (barre des tâches, sous-titres).
const BOTTOM: f32 = 90.0;
const BARS: usize = 17;
const ACCENT: Color32 = Color32::from_rgb(0x19, 0xAA, 0xD8);
/// Durées d'affichage des messages de fin.
const NOTHING_FOR: Duration = Duration::from_millis(1200);
const ERROR_FOR: Duration = Duration::from_secs(5);
/// Place d'un message, loin des bords ronds.
const TEXT_W: f32 = W - 24.0;

/// Ordre envoyé à la bulle (une ligne de texte).
#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    /// Appuyé, mais le moteur se charge encore.
    Load,
    Listen,
    Level(f32),
    Transcribe,
    Correct,
    Translate,
    /// Rien entendu (affiché brièvement).
    Nothing,
    /// Le texte est dans le presse-papiers (affiché brièvement).
    Copied,
    Error(String),
    Hide,
}

impl Order {
    fn line(&self) -> String {
        match self {
            Order::Load => "chargement".into(),
            Order::Listen => "ecoute".into(),
            Order::Level(l) => format!("niveau {l:.3}"),
            Order::Transcribe => "transcription".into(),
            Order::Correct => "correction".into(),
            Order::Translate => "traduction".into(),
            Order::Nothing => "rien".into(),
            Order::Copied => "copie".into(),
            // Une ligne par ordre : pas de saut de ligne dans le message.
            Order::Error(e) => format!("erreur {}", e.replace(['\n', '\r'], " ")),
            Order::Hide => "cacher".into(),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match word {
            "chargement" => Order::Load,
            "ecoute" => Order::Listen,
            "niveau" => Order::Level(rest.trim().parse().ok()?),
            "transcription" => Order::Transcribe,
            "correction" => Order::Correct,
            "traduction" => Order::Translate,
            "rien" => Order::Nothing,
            "copie" => Order::Copied,
            "erreur" => Order::Error(rest.to_owned()),
            "cacher" => Order::Hide,
            _ => return None,
        })
    }
}

/// Bulle lancée par l'appli ; arrêtée quand elle est lâchée.
pub struct BubbleProcess(X11Child);

impl BubbleProcess {
    /// Lance `voxbridge bubble` ; sans XWayland (`DISPLAY`), pas de bulle.
    pub fn spawn() -> Result<Self, String> {
        X11Child::spawn("bubble", tr!("bubble.the_bubble")).map(Self)
    }

    /// Envoie un ordre ; faux si la bulle s'est arrêtée.
    pub fn send(&mut self, order: &Order) -> bool {
        self.0.send_line(&order.line())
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
    screen: Screen,
    place: Place,
}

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
            Order::Load => Show::Busy(tr!("bubble.loading")),
            Order::Transcribe => Show::Busy(tr!("common.transcribing")),
            Order::Correct => Show::Busy(tr!("bubble.correcting")),
            Order::Translate => Show::Busy(tr!("common.translating")),
            Order::Nothing => Show::Message {
                text: tr!("bubble.nothing_heard").into(),
                until: Instant::now() + NOTHING_FOR,
                error: false,
            },
            Order::Copied => Show::Message {
                text: tr!("bubble.copied").into(),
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
                let text = message(p, text, color);
                p.galley(rect.center() - text.size() / 2.0, text, color);
            }
            Show::Hidden => {}
        }
    }
}

/// Message sur une ligne ou, trop long, sur deux en plus petit. Coupé à la
/// largeur, et non à un nombre de signes : un signe chinois est bien plus
/// large.
fn message(p: &Painter, text: &str, color: Color32) -> Arc<Galley> {
    let lines = |max_rows, size| {
        let font = FontId::proportional(size);
        let mut job = LayoutJob::simple(text.to_owned(), font, color, TEXT_W);
        job.wrap.max_rows = max_rows;
        job.halign = Align::LEFT;
        p.layout_job(job)
    };
    let line = lines(1, 14.0);
    if line.elided { lines(2, 12.0) } else { line }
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
        let visible = self.show != Show::Hidden;
        // En bas de l'écran, au centre.
        let home = self
            .screen
            .area(&ctx)
            .map(|s| Pos2::new(s.center().x - W / 2.0, s.bottom() - H - BOTTOM));
        self.place.set(&ctx, home.filter(|_| visible));
        // Cachée : rien n'est dessiné (fenêtre transparente, clics traversants).
        if visible {
            self.draw(ui);
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

/// `voxbridge bubble` : la bulle elle-même.
pub fn run() -> Result<()> {
    x11_child::require_x11("la bulle")?;
    let options = x11_child::window("voxbridge-bulle", [W, H]);
    eframe::run_native(
        "voxbridge-bulle",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            let (tx, rx) = mpsc::channel();
            x11_child::listen(cc.egui_ctx.clone(), tx, |line| match line {
                Some(line) => Order::parse(line.trim_end()).map(Some),
                None => Some(None),
            });
            Ok(Box::new(Bubble {
                rx,
                show: Show::Hidden,
                levels: Vec::new(),
                start: Instant::now(),
                screen: Screen::watch(),
                place: Place::default(),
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
            Order::Load,
            Order::Listen,
            Order::Level(0.25),
            Order::Transcribe,
            Order::Correct,
            Order::Translate,
            Order::Nothing,
            Order::Error("Gemini : refus".into()),
            Order::Hide,
            Order::Copied,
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

    /// Un message long passe sur deux lignes, sans sortir de la bulle : sa fin,
    /// la raison d'un échec, se lit.
    #[test]
    fn a_long_message_takes_two_lines() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let lay = |text: &str| {
            let mut laid = None;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                laid = Some(message(ui.painter(), text, Color32::WHITE));
            });
            output.textures_delta.clear();
            let laid = laid.unwrap();
            assert!(laid.size().x <= TEXT_W && laid.size().y <= H - 8.0);
            (laid.rows.len(), laid.elided)
        };
        assert_eq!(lay("Micro perdu : texte incomplet"), (1, false));
        let refused = "Le texte n'a pas pu être copié : presse-papiers occupé";
        assert_eq!(lay(refused), (2, false));
        assert_eq!(lay(&refused.repeat(3)), (2, true));
        assert_eq!(lay(&"文".repeat(200)), (2, true));
    }
}
