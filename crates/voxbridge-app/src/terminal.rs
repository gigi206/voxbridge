//! Ce qu'une commande écrit au terminal quand elle a encore à faire après : le
//! lecteur du tube peut être parti (`| tee` tué par le même Ctrl+C, `| head`),
//! et `println!` y arrêterait le programme avant que ses fichiers soient écrits.

use std::fmt::Arguments;
use std::io::Write;

/// Écrit une ligne ; `false` : plus personne ne lit.
pub(crate) fn line(mut to: impl Write, line: Arguments) -> bool {
    writeln!(to, "{line}").is_ok()
}

/// Une ligne sur la sortie ; `false` : plus personne ne lit.
macro_rules! say {
    ($($line:tt)*) => {
        $crate::terminal::line(std::io::stdout(), format_args!($($line)*))
    };
}

/// Une ligne sur la sortie d'erreur, si quelqu'un la lit.
macro_rules! tell {
    ($($line:tt)*) => {{
        $crate::terminal::line(std::io::stderr(), format_args!($($line)*));
    }};
}

pub(crate) use {say, tell};
