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

/// Ponctuation qui finit une phrase : latine, chinoise et japonaise, arabe,
/// hindi.
fn terminal(c: char) -> bool {
    matches!(c, '.' | '?' | '!' | '…' | '。' | '？' | '！' | '؟' | '।')
}

/// Guillemets et parenthèses qui se ferment après elle.
fn closing(c: char) -> bool {
    matches!(
        c,
        '"' | '\'' | '»' | '”' | '’' | ')' | ']' | '」' | '』' | '）'
    )
}

/// `text` sans les guillemets, parenthèses et espaces qui le terminent.
pub fn bare_end(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || closing(c))
}

/// `text` finit une phrase.
pub fn ends_sentence(text: &str) -> bool {
    bare_end(text).ends_with(terminal)
}

/// Où chaque phrase finie de `text` s'arrête (l'octet qui suit sa
/// ponctuation, guillemets fermants compris). Une ponctuation latine n'en
/// finit une que devant une espace ou à la fin (« 3.5 » n'en finit pas) ;
/// chinoise ou japonaise, elle se suffit.
pub fn sentence_ends(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !terminal(c) {
            continue;
        }
        let mut end = i + c.len_utf8();
        while let Some(&(j, next)) = chars.peek() {
            // En français, une espace précède le guillemet fermant.
            let spaced = next.is_whitespace() && text[j + next.len_utf8()..].starts_with('»');
            if !closing(next) && !spaced {
                break;
            }
            if !spaced {
                end = j + next.len_utf8();
            }
            chars.next();
        }
        let wide = matches!(c, '。' | '？' | '！');
        if wide || chars.peek().is_none_or(|(_, next)| next.is_whitespace()) {
            out.push(end);
        }
    }
    out
}

/// `a` puis `b`, séparés d'une espace, sauf entre deux caractères d'une
/// écriture qui n'en met pas.
pub fn join(a: &str, b: &str) -> String {
    let (a, b) = (a.trim(), b.trim());
    let glued = a.chars().next_back().is_none_or(unspaced) && b.chars().next().is_none_or(unspaced);
    let space = if glued || a.is_empty() || b.is_empty() {
        ""
    } else {
        " "
    };
    format!("{a}{space}{b}")
}

/// Morceaux d'un texte réunis un à un par [`join`].
pub fn join_all<S: AsRef<str>>(parts: &[S]) -> String {
    parts
        .iter()
        .fold(String::new(), |all, part| join(&all, part.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::{capitalized, ends_sentence, join, join_all, sentence_ends};

    /// Une seule idée de la fin de phrase, pour toutes les langues lues.
    #[test]
    fn sentences_end_in_every_script() {
        let cut = |text: &str| {
            let mut from = 0;
            let mut out: Vec<String> = Vec::new();
            for end in sentence_ends(text) {
                out.push(text[from..end].trim().to_owned());
                from = end;
            }
            out.push(text[from..].trim().to_owned());
            out
        };
        assert_eq!(
            cut("Il fait 3.5 degrés. Puis"),
            ["Il fait 3.5 degrés.", "Puis"]
        );
        assert_eq!(cut("Il dit « oui. » Puis"), ["Il dit « oui. »", "Puis"]);
        assert_eq!(
            cut("Attends... (Really?) ok"),
            ["Attends...", "(Really?)", "ok"]
        );
        assert_eq!(cut("今日は。明日は？"), ["今日は。", "明日は？", ""]);
        assert_eq!(cut("هل أنت هنا؟ نعم"), ["هل أنت هنا؟", "نعم"]);
        assert!(ends_sentence("यह ठीक है।"));
        assert!(!ends_sentence("the sons of"));
        assert_eq!(join("今日は。", "明日は"), "今日は。明日は");
        assert_eq!(join("Oui.", "Non."), "Oui. Non.");
        assert_eq!(join("", "Non."), "Non.");
        assert_eq!(join_all(&["今天", "", "天气", "很好"]), "今天天气很好");
        assert_eq!(join_all(&[" Oui ", "non "]), "Oui non");
    }

    #[test]
    fn only_the_first_letter_changes() {
        assert_eq!(capitalized("éléphant de mer"), "Éléphant de mer");
        assert_eq!(capitalized("English"), "English");
        assert_eq!(capitalized("葡萄牙语"), "葡萄牙语");
        assert_eq!(capitalized(""), "");
    }
}
