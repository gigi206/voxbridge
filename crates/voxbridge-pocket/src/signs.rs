//! Écritures que les voix ne connaissent pas, remises en lettres ordinaires :
//! accents décomposés, ligatures, exposants, signes entre nombres. Perdu, un
//! signe change le sens (« 10⁶ » lu « dix », « < 5 » lu « cinq »).

use std::sync::LazyLock;

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use regex::{Captures, Regex};

use crate::Language;
use crate::rules::{self, SIGN, replace};

/// `text` en lettres d'un seul tenant : « e » suivi de son accent (texte d'un
/// Mac, d'un PDF), « ﬁ », « ₂ », « 𝗴𝗿𝗮𝘀 » ; sans les signes invisibles.
pub(crate) fn plain(text: &str) -> String {
    let composed = ComposingNormalizerBorrowed::new_nfc().normalize(text);
    let mut out = String::with_capacity(composed.len());
    for c in composed.chars() {
        match c {
            // Césure facultative, espaces sans largeur, sens d'écriture,
            // variante d'un émoji.
            '\u{ad}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2060}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' => {}
            // Traits d'union insécable et de césure.
            '‑' | '‐' => out.push('-'),
            // « 1⁄2 », « 10 000 » avec une espace fine.
            '⁄' => out.push('/'),
            '\u{2009}' => out.push('\u{202f}'),
            'ẞ' => out.push('ß'),
            // « Nguyễn » : la lettre, sans des accents que la voix ignore.
            '\u{1e00}'..='\u{1eff}' => {
                out.extend(
                    DecomposingNormalizerBorrowed::new_nfd()
                        .normalize_iter([c].into_iter())
                        .next(),
                );
            }
            // Variantes d'une lettre ou d'un chiffre. Pas les exposants :
            // « 10⁶ » deviendrait « 106 » ; mais « 1ʳᵉ », « XXIᵉ ».
            'ᵒ' => out.push('º'),
            'ʰ'..='ʸ'
            | 'ˡ'..='ˣ'
            | 'ᴬ'..='ᵡ'
            | 'Ĳ'
            | 'ĳ'
            | '₀'..='₉'
            | '①'..='⑳'
            | 'ﬀ'..='ﬆ'
            | '！'..='～'
            | '𝐀'..='𝟿' => {
                let same = ComposingNormalizerBorrowed::new_nfkc();
                out.push_str(&same.normalize(c.encode_utf8(&mut [0; 4])));
            }
            c => out.push(c),
        }
    }
    out
}

/// Les signes d'une langue, en mots.
struct Signs {
    plus_minus: &'static str,
    about: &'static str,
    less: &'static str,
    more: &'static str,
    at_most: &'static str,
    at_least: &'static str,
    times: &'static str,
    /// « 1920x1080 » ; `None` : [`crate::letters`] le lit.
    by: Option<&'static str>,
    divided: &'static str,
    section: &'static str,
    power: &'static str,
}

fn signs(language: Language) -> Signs {
    match language {
        Language::French => Signs {
            plus_minus: "plus ou moins",
            about: "environ",
            less: "inférieur à",
            more: "supérieur à",
            at_most: "inférieur ou égal à",
            at_least: "supérieur ou égal à",
            times: "fois",
            by: None,
            divided: "divisé par",
            section: "paragraphe",
            power: "puissance",
        },
        Language::English => Signs {
            plus_minus: "plus or minus",
            about: "about",
            less: "less than",
            more: "greater than",
            at_most: "at most",
            at_least: "at least",
            times: "times",
            by: Some("by"),
            divided: "divided by",
            section: "section",
            power: "to the power of",
        },
        Language::German => Signs {
            plus_minus: "plus minus",
            about: "ungefähr",
            less: "kleiner als",
            more: "größer als",
            at_most: "höchstens",
            at_least: "mindestens",
            times: "mal",
            by: Some("mal"),
            divided: "geteilt durch",
            section: "Paragraf",
            power: "hoch",
        },
        Language::Spanish => Signs {
            plus_minus: "más menos",
            about: "aproximadamente",
            less: "menor que",
            more: "mayor que",
            at_most: "menor o igual que",
            at_least: "mayor o igual que",
            times: "por",
            by: Some("por"),
            divided: "dividido por",
            section: "párrafo",
            power: "elevado a",
        },
        Language::Italian => Signs {
            plus_minus: "più o meno",
            about: "circa",
            less: "minore di",
            more: "maggiore di",
            at_most: "minore o uguale a",
            at_least: "maggiore o uguale a",
            times: "per",
            by: Some("per"),
            divided: "diviso",
            section: "paragrafo",
            power: "elevato a",
        },
        Language::Portuguese => Signs {
            plus_minus: "mais ou menos",
            about: "aproximadamente",
            less: "menor que",
            more: "maior que",
            at_most: "menor ou igual a",
            at_least: "maior ou igual a",
            times: "vezes",
            by: Some("por"),
            divided: "dividido por",
            section: "parágrafo",
            power: "elevado a",
        },
        Language::Dutch => Signs {
            plus_minus: "plus min",
            about: "ongeveer",
            less: "kleiner dan",
            more: "groter dan",
            at_most: "hoogstens",
            at_least: "minstens",
            times: "keer",
            by: Some("bij"),
            divided: "gedeeld door",
            section: "paragraaf",
            power: "tot de macht",
        },
    }
}

/// Expressions des signes, les mêmes dans toutes les langues ; `\x7E` : le
/// signe « ~ », que [`rules::pattern`] lit autrement.
struct Patterns {
    /// « 10⁶ », « 10⁻³ », « 2^10 ».
    power: Regex,
    /// « x² » ; « m² » est une unité.
    letter_power: Regex,
    /// « -> », « => » : muets, comme « → » ; « == » : un seul signe.
    arrow: Regex,
    /// « 1'000 », à la suisse.
    thousands: Regex,
    /// « × » entre deux espaces : une multiplication, ou la croix qui ferme.
    cross: Regex,
    /// « 1920×1080 », puis « 3 × 4 », puis « 1920x1080 ».
    size: Regex,
    times: Regex,
    by: Regex,
    /// La fin d'un nombre, puis une longueur (« 90 x 200 cm »).
    sized: Regex,
    /// « < 5 », « >= 10 % ».
    compared: Regex,
    /// « ~5 € ».
    about: Regex,
    section: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let number = format!(r"(?:{SIGN})?~[-−]?\d");
    Patterns {
        power: rules::pattern(r"\b(\d+)(?:\^([-−]?\d{1,3})|(⁻?[⁰¹²³⁴-⁹]+))", ""),
        letter_power: rules::pattern(r"(^|[^\d\p{L}/]|\p{L}~)\b([\p{L}--m])([²³⁴-⁹])", ""),
        arrow: rules::pattern("[-=]{1,2}>|={2,}", ""),
        thousands: rules::pattern(r"\b(\d{1,3})((?:['’]\d{3})+)\b", ""),
        cross: rules::pattern(r"(^|[\s(«“])×([\s.,;:!?)»”]|$)", ""),
        size: rules::pattern(r"(\d{3})~[x×]~(\d{3})", ""),
        times: rules::pattern(r"(\d)~×~(\d)", ""),
        by: rules::pattern(r"([\d.,]*\d)~[x*]~(\d)", ""),
        sized: rules::pattern(
            r"^[\d.,]*(?:~x~[\d.,]+)*~(?:[ckm]?m|px|ft|feet|inch(?:es)?|[pP]ixels?|p[ií]xeles|(?:[zZ]enti|centi)?[mM]eters?|(?:cent[ií])?metros?|(?:centi)?metri)\b",
            "",
        ),
        compared: rules::pattern(&format!(r"(^|[^-=<>])([<>])(=)?([^\S\r\n]?)({number})"), ""),
        about: rules::pattern(&format!(r"(^|[\s(])[\x7E∼]~({number})"), ""),
        section: rules::pattern("§{1,2}~", ""),
    }
});

/// Le nombre dont `after` donne la fin est multiplié : ce qu'il compte n'est
/// pas une longueur.
fn multiplies(after: &str) -> bool {
    const COUNTED: [&str; 27] = [
        "cl", "days", "g", "gram", "gramas", "grams", "h", "horas", "hours", "kg", "l", "liter",
        "liters", "litros", "mg", "min", "minuten", "minutes", "minutos", "ml", "s", "seconden",
        "seconds", "segundos", "uur", "weeks", "weken",
    ];
    let rest = after.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | ','));
    let rest = rest.trim_start();
    rest.starts_with(['=', '€', '$', '£', '%']) || COUNTED.contains(&rules::first_word(rest))
}

/// « × » entre `before` et `after` multiplie : un nombre d'un côté, une lettre
/// seule de chaque côté, ou une égalité dans la phrase. Sinon, c'est un bouton (« cliquez sur
/// × à côté du nom »), et il ne se dit pas.
fn multiplied(before: &str, after: &str) -> bool {
    const ENDS: [char; 4] = ['.', '!', '?', '\n'];
    let alone = |word: Option<&str>| {
        let mut letters = word
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_alphanumeric());
        letters.next().is_some() && letters.next().is_none()
    };
    let equal = |part: Option<&str>| part.is_some_and(|p| p.contains('='));
    before.ends_with(|c: char| c.is_ascii_digit())
        || after.starts_with(|c: char| c.is_ascii_digit())
        || alone(before.split_whitespace().last()) && alone(after.split_whitespace().next())
        || equal(before.rsplit(ENDS).next())
        || equal(after.split(ENDS).next())
}

/// Les signes de `text` en mots ; les nombres restent.
pub(crate) fn in_words(text: &str, language: Language) -> String {
    let p = &*PATTERNS;
    let said = signs(language);
    let mut s = replace(&p.cross, text, |c, after| {
        let before = &text[..c.get(0).map_or(0, |m| m.start())];
        match multiplied(before, after) {
            true => c[0].to_owned(),
            false => format!("{}{}", &c[1], &c[2]),
        }
    });
    s = replace(&p.power, &s, |c, _| {
        let exponent = match (c.get(2), c.get(3)) {
            (Some(plain), _) => plain.as_str().to_owned(),
            (None, small) => {
                let small = small.map_or("", |m| m.as_str());
                // « en 2020² », « 12¹ » : un renvoi de note.
                if c[1].len() > 3 || small == "¹" {
                    return c[1].to_owned();
                }
                let digits = ComposingNormalizerBorrowed::new_nfkc();
                digits.normalize(small).into_owned()
            }
        };
        format!("{} {} {exponent}", &c[1], said.power)
    });
    s = replace(&p.letter_power, &s, |c, _| {
        let digits = ComposingNormalizerBorrowed::new_nfkc();
        let exponent = digits.normalize(&c[3]).into_owned();
        format!("{}{} {} {exponent}", &c[1], &c[2], said.power)
    });
    s = replace(&p.arrow, &s, |c, _| {
        let said = if c[0].ends_with('>') { " " } else { "=" };
        said.to_owned()
    });
    s = replace(&p.thousands, &s, |c, _| {
        c[0].chars().filter(char::is_ascii_digit).collect()
    });
    // « x » seul ne dit pas lequel : « 3 x 1 » est aussi un score.
    let crosses = |by| {
        [
            (&p.size, Some(by)),
            (&p.times, Some(said.times)),
            (&p.by, None),
        ]
    };
    for (re, word) in said.by.map(crosses).into_iter().flatten() {
        // Deux fois : un chiffre seul entre deux signes sert aux deux.
        for _ in 0..2 {
            s = replace(re, &s, |c, after| {
                // « 0x01 = » : un hexadécimal.
                if c[0].starts_with("0x") {
                    return c[0].to_owned();
                }
                let once = language == Language::Portuguese && c[1] == *"1";
                // « 2 x 200 g », « 2 * 3 », « 2 x 3 = 6 » : pas des dimensions.
                let word = match c[0].contains('*') || multiplies(after) {
                    true if once => Some("vez"),
                    true => Some(said.times),
                    false => word.or(said.by.filter(|_| p.sized.is_match(after))),
                };
                match word {
                    Some(word) => format!("{} {word} {}", &c[1], &c[2]),
                    None => c[0].to_owned(),
                }
            });
        }
    }
    s = replace(&p.compared, &s, |c, after| {
        // « I <3 you » : un cœur.
        let digits = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | '%');
        let heart = c.get(3).is_none() && &c[2] == "<" && c[4].is_empty() && &c[5] == "3";
        if heart && !after.trim_start().starts_with(digits) {
            return c[1].to_owned();
        }
        let word = match (&c[2], c.get(3).is_some()) {
            ("<", false) => said.less,
            ("<", true) => said.at_most,
            (_, false) => said.more,
            (_, true) => said.at_least,
        };
        format!("{} {word} {}", &c[1], c[5].trim_start())
    });
    s = replace(&p.about, &s, |c, _| {
        format!("{}{} {}", &c[1], said.about, c[2].trim_start())
    });
    s = replace(&p.section, &s, |_: &Captures, _| {
        format!("{} ", said.section)
    });
    for (sign, word) in [
        ("+/-", said.plus_minus),
        ("±", said.plus_minus),
        ("≈", said.about),
        ("≤", said.at_most),
        ("≥", said.at_least),
        ("×", said.times),
        ("÷", said.divided),
    ] {
        // Le français lit « × » lui-même.
        if s.contains(sign) && (sign != "×" || said.by.is_some()) {
            s = s.replace(sign, &format!(" {word} "));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composed_letters_are_one_character() {
        for (written, plainly) in [
            ("l'e\u{301}le\u{300}ve", "l'élève"),
            ("La ﬁn de l'aﬄux", "La fin de l'afflux"),
            ("ex\u{ad}emple\u{200b}", "exemple"),
            ("CO₂ et ĳs", "CO2 et ijs"),
            ("𝗕𝗼𝗻𝗷𝗼𝘂𝗿", "Bonjour"),
            ("10⁶ ½ …", "10⁶ ½ …"),
        ] {
            assert_eq!(plain(written), plainly);
        }
    }

    #[test]
    fn a_reference_mark_is_not_a_power() {
        for (written, said) in [
            ("10⁶ et 2^10", "10 puissance 6 et 2 puissance 10"),
            ("10⁻³", "10 puissance −3"),
            ("en 2020² et 12¹", "en 2020 et 12"),
            ("1'000 et 1'250'000", "1000 et 1250000"),
            ("I <3 you, a->b, a ==> 5", "I  you, a b, a   5"),
            ("a == 5", "a = 5"),
        ] {
            assert_eq!(in_words(written, Language::French), said);
        }
    }
}
