//! Fenêtres d'appoint en X11 par XWayland (bulle de dictée, sous-titres en
//! superposition) : ce même programme relancé par `/proc/self/exe` avec une
//! sous-commande (la bonne variante dans l'AppImage ; marche encore si le
//! binaire a été remplacé depuis le lancement), sans `WAYLAND_DISPLAY` (winit
//! choisit alors X11). Ordres en lignes de texte sur son entrée standard ; il
//! s'arrête quand elle se ferme.

use std::io::Write as _;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

/// Attente de l'arrêt de lui-même, entrée fermée, avant l'arrêt forcé.
const QUIT_WAIT: Duration = Duration::from_millis(500);
/// Délai laissé à la fenêtre pour se fermer, entrée finie.
const EXIT_AFTER: Duration = Duration::from_millis(200);

pub struct X11Child {
    child: Child,
    /// `None` une fois fermée (à l'arrêt).
    stdin: Option<ChildStdin>,
}

impl X11Child {
    /// Lance `voxbridge <subcommand>` ; `name` nomme la fenêtre dans les
    /// erreurs. Sans XWayland (`DISPLAY`), rien n'est lancé.
    pub fn spawn(subcommand: &str, name: &str) -> Result<Self, String> {
        if std::env::var_os("DISPLAY").is_none() {
            return Err(crate::i18n::tr!(
                format!("pas d'affichage X11 (XWayland) pour {name}"),
                format!("no X11 display (XWayland) for {name}"),
                format!("{name}没有 X11 显示（XWayland）"),
            ));
        }
        let mut child = Command::new("/proc/self/exe")
            .arg(subcommand)
            .env_remove("WAYLAND_DISPLAY")
            .env(voxbridge_core::i18n::CHILD_ENV, crate::i18n::ui().tag())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{name} : {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| {
            crate::i18n::tr!(
                format!("{name} : entrée absente"),
                format!("{name}: no input"),
                format!("{name}：没有输入"),
            )
        })?;
        Ok(Self {
            child,
            stdin: Some(stdin),
        })
    }

    /// Envoie une ligne ; faux si le processus s'est arrêté.
    pub fn send_line(&mut self, line: &str) -> bool {
        let Some(stdin) = &mut self.stdin else {
            return false;
        };
        writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok()
    }
}

/// Côté fenêtre, à la fin de l'entrée (session arrêtée, ou voxbridge tué) :
/// la fenêtre se ferme à sa prochaine image, mais cachée elle n'est presque
/// plus redessinée (≈ 2,8 s mesurées) ; le processus s'arrête donc peu après.
pub fn exit_soon() -> ! {
    std::thread::sleep(EXIT_AFTER);
    std::process::exit(0)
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
