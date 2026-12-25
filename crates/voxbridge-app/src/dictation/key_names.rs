//! Touches d'un raccourci telles qu'on les lit. GNOME les décrit par une
//! phrase dans sa langue, touches écrites comme GTK les note : « Appuyer sur
//! <Control><Alt>space » (vu sur GNOME 50).

use crate::i18n::tr;

/// « Ctrl+Alt+Espace » d'après la `description` de GNOME ; rien si elle est
/// vide.
pub(super) fn readable(description: &str) -> Option<String> {
    let words = || description.split_whitespace();
    let combinations: Vec<String> = words()
        .filter_map(|word| word.find('<').map(|at| combination(&word[at..])))
        .collect();
    if !combinations.is_empty() {
        return Some(combinations.join(" / "));
    }
    // Une touche seule (« Appuyer sur F9 »), ou des touches déjà en clair.
    let alone = words().rfind(|word| word.is_ascii());
    alone.or_else(|| words().next_back()).map(key)
}

/// Une combinaison, de `<Control><Alt>space` à « Ctrl+Alt+Espace ».
fn combination(written: &str) -> String {
    let mut names = Vec::new();
    let mut rest = written;
    while let Some((modifier, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        names.push(match modifier {
            "Control" | "Primary" => tr!("dictation_portal.key_ctrl").to_owned(),
            "Shift" => tr!("dictation_portal.key_shift").to_owned(),
            other => other.to_owned(),
        });
        rest = after;
    }
    // La phrase peut continuer sans espace, dans une autre écriture.
    let end = rest.find(|c: char| !c.is_ascii()).unwrap_or(rest.len());
    names.push(key(&rest[..end]));
    names.join("+")
}

fn key(name: &str) -> String {
    match name {
        "space" => tr!("dictation_portal.key_space").to_owned(),
        letter if letter.len() == 1 => letter.to_ascii_uppercase(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_read_out_of_the_sentence() {
        let cases = [
            ("Appuyer sur <Control><Alt>space", "Ctrl+Alt+Espace"),
            ("Press <Primary><Shift>a", "Ctrl+Maj+A"),
            ("Press <Super>F9 or <Alt>d", "Super+F9 / Alt+D"),
            ("按<Control><Alt>space键", "Ctrl+Alt+Espace"),
            // Sans modificateur, ou déjà en clair.
            ("Appuyer sur F9", "F9"),
            ("Ctrl+Alt+Espace", "Ctrl+Alt+Espace"),
        ];
        for (description, expected) in cases {
            assert_eq!(readable(description).as_deref(), Some(expected));
        }
        assert_eq!(readable(""), None);
        assert_eq!(readable(" "), None);
    }
}
