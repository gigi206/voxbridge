//! Fenêtres d'appoint en X11 par XWayland (bulle de dictée, sous-titres en
//! superposition) : ce même programme relancé par `/proc/self/exe` avec une
//! sous-commande (la bonne variante dans l'AppImage ; marche encore si le
//! binaire a été remplacé depuis le lancement), sans `WAYLAND_DISPLAY` (winit
//! choisit alors X11). Ordres en lignes de texte sur son entrée standard ; il
//! s'arrête quand elle se ferme.

use std::io::{BufRead as _, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use eframe::egui::{self, Pos2, Rect, Vec2, ViewportCommand, X11WindowType};
use voxbridge_core::i18n::{Ui, io_reason};

use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{ConnectionExt as _, MonitorInfo, NotifyMask};
use x11rb::rust_connection::RustConnection;

use crate::theme;

/// Attente de l'arrêt de lui-même, entrée fermée, avant l'arrêt forcé.
const QUIT_WAIT: Duration = Duration::from_millis(500);
/// Délai laissé à la fenêtre pour se fermer, entrée finie.
const EXIT_AFTER: Duration = Duration::from_millis(200);
/// Ordre traité ici, avant ceux de la fenêtre : la langue de l'interface.
const LANGUAGE_ORDER: &str = "langue ";

fn language_order(line: &str) -> Option<Ui> {
    line.strip_prefix(LANGUAGE_ORDER).and_then(Ui::from_tag)
}

pub struct X11Child {
    child: Child,
    /// `None` une fois fermée (à l'arrêt).
    stdin: Option<ChildStdin>,
    /// Langue que le processus connaît.
    language: Ui,
}

impl X11Child {
    /// Lance `voxbridge <subcommand>` ; `name` nomme la fenêtre dans les
    /// erreurs. Sans XWayland (`DISPLAY`), rien n'est lancé.
    pub fn spawn(subcommand: &str, name: &str) -> Result<Self, String> {
        if std::env::var_os("DISPLAY").is_none() {
            return Err(crate::i18n::tr!("x11_child.no_x11_display_xwayland_for"));
        }
        let language = crate::i18n::ui();
        let mut child = Command::new("/proc/self/exe")
            .arg(subcommand)
            .env_remove("WAYLAND_DISPLAY")
            .env(voxbridge_core::i18n::CHILD_ENV, language.tag())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{name}{}{}", crate::i18n::colon(), io_reason(&e)))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| crate::i18n::tr!("x11_child.no_input"))?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            language,
        })
    }

    /// Envoie une ligne ; faux si le processus s'est arrêté. Une langue
    /// d'interface changée depuis la dernière ligne part avant elle.
    pub fn send_line(&mut self, line: &str) -> bool {
        let Some(stdin) = &mut self.stdin else {
            return false;
        };
        let language = crate::i18n::ui();
        if language != self.language {
            self.language = language;
            let _ = writeln!(stdin, "{LANGUAGE_ORDER}{}", language.tag());
        }
        writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok()
    }
}

/// Refuse de dessiner une fenêtre d'appoint hors de X11 ; `what` la nomme.
pub fn require_x11(what: &str) -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        bail!("{what} se lance sans WAYLAND_DISPLAY (X11 par XWayland)");
    }
    Ok(())
}

/// Fenêtre d'appoint : sans bordure, transparente, au-dessus de tout,
/// traversée par la souris et absente de la barre des tâches.
pub fn window(title: &str, size: [f32; 2]) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_override_redirect(true)
            .with_window_type(X11WindowType::Notification)
            .with_mouse_passthrough(true)
            .with_active(false)
            .with_always_on_top()
            .with_taskbar(false),
        // Sans attendre l'écran : hors de lui, XWayland ne rend la main qu'une
        // fois par seconde, et l'ordre de paraître attendait jusqu'à 2 s
        // (mesuré ; 15 ms ainsi).
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: false,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// L'écran principal, où se placent les fenêtres d'appoint. Suivi : un écran
/// se branche, se débranche, change de résolution pendant qu'elles tournent.
pub struct Screen {
    /// Connexion au serveur X et fenêtre racine.
    x: Option<(RustConnection, u32)>,
    /// En pixels.
    area: Option<Rect>,
}

impl Screen {
    pub fn watch() -> Self {
        let watch = || -> Result<(RustConnection, u32)> {
            let (x, screen) = x11rb::connect(None)?;
            let root = x.setup().roots[screen].root;
            // `RRGetMonitors` demande la version 1.5.
            x.randr_query_version(1, 5)?.reply()?;
            let changes =
                NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE | NotifyMask::OUTPUT_CHANGE;
            x.randr_select_input(root, changes)?.check()?;
            Ok((x, root))
        };
        let x = watch()
            .map_err(|e| eprintln!("voxbridge : écrans non suivis ({e})"))
            .ok();
        Self { x, area: None }
    }

    /// Sa place et sa taille, en points ; `None` : pas encore connues.
    pub fn area(&mut self, ctx: &egui::Context) -> Option<Rect> {
        if let Some((x, root)) = &self.x {
            let mut changed = self.area.is_none();
            while let Ok(Some(_)) = x.poll_for_event() {
                changed = true;
            }
            if changed {
                let monitors = x.randr_get_monitors(*root, true).ok();
                let monitors = monitors.and_then(|asked| asked.reply().ok());
                // Plus aucun écran, le temps d'un changement : l'ancien reste.
                self.area = monitors
                    .and_then(|reply| main_area(&reply.monitors))
                    .or(self.area);
            }
        }
        match self.area {
            Some(area) => Some(area / ctx.pixels_per_point()),
            // Sans RandR : la taille de l'écran où s'est ouverte la fenêtre.
            None => {
                let size = ctx.input(|i| i.viewport().monitor_size)?;
                Some(Rect::from_min_size(Pos2::ZERO, size))
            }
        }
    }
}

/// L'écran principal ; à défaut, le premier.
fn main_area(monitors: &[MonitorInfo]) -> Option<Rect> {
    let main = monitors.iter().find(|m| m.primary).or(monitors.first())?;
    Some(Rect::from_min_size(
        Pos2::new(f32::from(main.x), f32::from(main.y)),
        Vec2::new(f32::from(main.width), f32::from(main.height)),
    ))
}

/// Place d'une fenêtre d'appoint cachée : hors de l'écran, en plus de ne rien
/// dessiner (au cas où la transparence manquerait).
const AWAY: Pos2 = Pos2::new(-4000.0, -4000.0);

/// Met la fenêtre à sa place, ou hors de l'écran quand elle ne montre rien.
#[derive(Default)]
pub struct Place(Option<Pos2>);

impl Place {
    pub fn set(&mut self, ctx: &egui::Context, shown_at: Option<Pos2>) {
        let at = shown_at.unwrap_or(AWAY);
        if self.0.replace(at) != Some(at) {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(at));
        }
    }
}

/// Côté fenêtre : lit dans son fil les lignes de l'entrée standard. `order`
/// reçoit chacune, puis `None` à la fin de l'entrée ; ce qu'il en tire va à la
/// fenêtre par `tx`. Entrée finie, le processus s'arrête peu après.
pub fn listen<T: Send + 'static>(
    ctx: egui::Context,
    tx: mpsc::Sender<T>,
    mut order: impl FnMut(Option<&str>) -> Option<T> + Send + 'static,
) {
    crate::end::when_x_server_dies(|| crate::end::LAST_WORDS, || {});
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Some(language) = language_order(&line) {
                voxbridge_core::i18n::set(language);
                theme::need_cjk(&ctx);
                ctx.request_repaint();
                continue;
            }
            theme::note_text(&ctx, &line);
            if let Some(order) = order(Some(&line))
                && tx.send(order).is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
        if let Some(end) = order(None) {
            let _ = tx.send(end);
        }
        ctx.request_repaint();
        exit_soon();
    });
}

/// Côté fenêtre, à la fin de l'entrée (session arrêtée, ou voxbridge tué) :
/// la fenêtre se ferme à sa prochaine image, mais cachée elle n'est presque
/// plus redessinée (≈ 2,8 s mesurées) ; le processus s'arrête donc peu après.
/// Sans `exit` : le serveur X disparu, il ne finirait pas ([`crate::end`]).
fn exit_soon() -> ! {
    std::thread::sleep(EXIT_AFTER);
    crate::end::now()
}

impl Drop for X11Child {
    fn drop(&mut self) {
        // Entrée fermée d'abord : le processus s'arrête de lui-même ; sinon,
        // arrêt forcé.
        drop(self.stdin.take());
        let deadline = Instant::now() + QUIT_WAIT;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Deux écrans côte à côte : la place compte celle de l'écran principal.
    #[test]
    fn the_main_screen_may_not_start_at_the_origin() {
        let monitor = |primary, x, width| MonitorInfo {
            name: 0,
            primary,
            automatic: true,
            x,
            y: 0,
            width,
            height: 1080,
            width_in_millimeters: 0,
            height_in_millimeters: 0,
            outputs: Vec::new(),
        };
        let area = |monitors: &[MonitorInfo]| main_area(monitors).map(|r| (r.left(), r.width()));
        let both = [monitor(false, 0, 1920), monitor(true, 1920, 2560)];
        assert_eq!(area(&both), Some((1920.0, 2560.0)));
        assert_eq!(area(&both[..1]), Some((0.0, 1920.0)));
        assert_eq!(area(&[]), None);
    }

    #[test]
    fn the_language_order_survives_the_pipe() {
        for lang in Ui::ALL {
            let line = format!("{LANGUAGE_ORDER}{}", lang.tag());
            assert_eq!(language_order(&line), Some(lang));
        }
        assert_eq!(language_order("afficher bonjour"), None);
    }
}
