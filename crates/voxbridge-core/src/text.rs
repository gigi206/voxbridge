//! Petites mises en forme de texte communes.

/// Majuscule à la première lettre, le reste tel quel.
pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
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
