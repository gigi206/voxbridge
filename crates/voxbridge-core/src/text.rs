//! Petites mises en forme de texte communes.

/// Majuscule à la première lettre, le reste tel quel.
pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Caractère d'une écriture sans espaces entre les mots (chinois, japonais) :
/// on peut couper ou joindre un texte avant ou après lui.
pub fn unspaced(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FDF      // radicaux
        | 0x3000..=0x30FF    // ponctuation CJK, hiragana, katakana
        | 0x3400..=0x4DBF    // extension A
        | 0x4E00..=0x9FFF    // idéogrammes unifiés
        | 0xF900..=0xFAFF    // compatibilité
        | 0xFF00..=0xFFEF    // pleine chasse
        | 0x20000..=0x2FA1F) // extensions B et suivantes
}

#[cfg(test)]
mod tests {
    use super::capitalized;

    #[test]
    fn only_the_first_letter_changes() {
        assert_eq!(capitalized("éléphant de mer"), "Éléphant de mer");
        assert_eq!(capitalized("English"), "English");
        assert_eq!(capitalized("葡萄牙语"), "葡萄牙语");
        assert_eq!(capitalized(""), "");
    }
}
