//! Petites mises en forme de texte communes.

use unicode_segmentation::UnicodeSegmentation as _;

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

/// Caractère d'une écriture qui ne sépare pas les mots : chinois, japonais
/// ([`unspaced`]), et thaï, lao, tibétain, birman, khmer, qui mettent des
/// espaces entre les phrases mais pas entre les mots.
pub(crate) fn runs_words_together(c: char) -> bool {
    unspaced(c) || matches!(c as u32, 0x0E00..=0x109F | 0x1780..=0x17FF)
}

/// Voyelle thaïe ou lao écrite avant sa consonne : pas de coupe après elle.
fn leading_vowel(c: char) -> bool {
    matches!(c, '\u{0E40}'..='\u{0E44}' | '\u{0EC0}'..='\u{0EC4}')
}

/// Morceaux de `text` entre lesquels on peut couper, chacun avec son octet de
/// départ : les mots séparés par des espaces et, dans une écriture qui ne les
/// sépare pas, chaque caractère avec ses signes.
pub fn units(text: &str) -> Vec<(usize, &str)> {
    let mut out: Vec<(usize, &str)> = Vec::new();
    let mut word = None;
    for (at, sign) in text.grapheme_indices(true) {
        let alone = sign.starts_with(runs_words_together);
        let space = sign.starts_with(char::is_whitespace);
        if (alone || space)
            && let Some(from) = word.take()
        {
            out.push((from, &text[from..at]));
        }
        if alone {
            match out.last_mut() {
                Some((from, unit)) if unit.ends_with(leading_vowel) && *from + unit.len() == at => {
                    *unit = &text[*from..at + sign.len()];
                }
                _ => out.push((at, sign)),
            }
        } else if !space {
            word.get_or_insert(at);
        }
    }
    if let Some(from) = word {
        out.push((from, &text[from..]));
    }
    out
}

/// Longueur de `text` en mots ; dans une écriture qui ne les sépare pas, deux
/// caractères comptent pour un.
pub fn word_count(text: &str) -> usize {
    let (mut words, mut signs) = (0, 0_usize);
    for (_, unit) in units(text) {
        if unit.starts_with(runs_words_together) {
            signs += usize::from(unit.starts_with(char::is_alphanumeric));
        } else {
            words += 1;
        }
    }
    words + signs.div_ceil(2)
}

/// Début de `b` que `a` partage, morceau par morceau ([`units`]).
pub fn common_start<'a>(a: &str, b: &'a str) -> &'a str {
    let end = units(a)
        .into_iter()
        .zip(units(b))
        .take_while(|((_, x), (_, y))| x == y)
        .last()
        .map_or(0, |(_, (at, y))| at + y.len());
    &b[..end]
}

/// `text` sans son dernier morceau ([`units`]).
pub fn without_last_unit(text: &str) -> &str {
    let end = units(text).last().map_or(0, |&(at, _)| at);
    text[..end].trim_end()
}

/// Ponctuation qui finit une phrase : latine, chinoise et japonaise, arabe,
/// hindi, ourdoue, arménienne, birmane, khmère, amharique.
pub fn terminal(c: char) -> bool {
    matches!(
        c,
        '.' | '?' | '!' | '…' | '。' | '？' | '！' | '؟' | '।' | '۔' | '։' | '။' | '។' | '።'
    )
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
    let bare = bare_end(text);
    let Some(before) = bare.strip_suffix('.') else {
        return bare.ends_with(terminal);
    };
    !abbreviates(bare, before.len()) && !NEVER_LAST.contains(&last_word(before))
}

fn last_word(text: &str) -> &str {
    text.rsplit(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or_default()
}

/// Titres écrits avec un point, devant un nom. Liste courte : un mot qui
/// finit aussi des phrases (« No. ») n'y a pas sa place.
const TITLES: [&str; 11] = [
    "Mr", "Mrs", "Ms", "Dr", "Dra", "Pr", "Prof", "Sr", "Sra", "St", "Sig",
];

/// Abrégés devant un numéro (« p. 12 », « No. 10 ») ; ailleurs, le point
/// finit la phrase.
const NUMBERED: [&str; 18] = [
    "p", "pp", "n", "ca", "Nr", "No", "Nos", "Art", "art", "Abs", "Vol", "vol", "Fig", "fig",
    "Kap", "chap", "cap", "pág",
];

/// Ceux d'entre eux qui ne finissent jamais une phrase : leur numéro n'est pas
/// encore arrivé (« Art » et « No » sont aussi des mots).
const NEVER_LAST: [&str; 5] = ["pp", "Nr", "Abs", "Fig", "Kap"];

/// Le point à l'octet `at` de `text` abrège ce qui le précède au lieu de finir
/// la phrase : une initiale (« M. », « U.S. » ; pas le « I » anglais) ou un
/// titre (« Dr. »).
fn abbreviates(text: &str, at: usize) -> bool {
    let word = last_word(&text[..at]);
    // « 5G. », « 4K. » : un nombre et son unité, pas une initiale.
    let numbered = text[..at - word.len()].ends_with(|c: char| c.is_numeric());
    let mut letters = word.chars();
    match (letters.next(), letters.next()) {
        (Some(c), None) => c.is_uppercase() && c != 'I' && !numbered,
        _ => TITLES.contains(&word),
    }
}

/// Noms allemands devant lesquels « 3. » est un ordinal (« am 3. Mai », « im
/// 19. Jahrhundert ») : les mois, et ce qui se compte le plus.
const GERMAN_COUNTED: [&str; 28] = [
    "Januar",
    "Jänner",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
    "Jahrhundert",
    "Jahrhunderts",
    "Jahrestag",
    "Geburtstag",
    "Weltkrieg",
    "Weltkriegs",
    "Platz",
    "Stock",
    "Etage",
    "Klasse",
    "Kapitel",
    "Runde",
    "Minute",
    "Tag",
    "Mal",
];

/// Le point à l'octet `at`, suivi de `after`, est de ceux que l'allemand met
/// au milieu d'une phrase : « z. B. », « d. h. », ou un ordinal.
fn german_dot(text: &str, at: usize, after: &str) -> bool {
    let word = text[..at]
        .rsplit(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default();
    let next = after.trim_start();
    let opens = |word: &str| matches!(word, "z" | "d" | "u");
    // « z. B. », « u. A. » : une minuscule seule, puis une lettre et son point.
    let letters = opens(word) && {
        let mut chars = next.chars();
        chars.next().is_some_and(char::is_alphabetic) && chars.next() == Some('.')
    };
    // « d. h. Autos » : la seconde lettre, un nom la suit.
    let second = matches!(word, "h" | "a") && !next.is_empty() && {
        let before = text[..at - word.len()].trim_end().strip_suffix('.');
        before.is_some_and(|b| {
            opens(
                b.rsplit(|c: char| !c.is_alphanumeric())
                    .next()
                    .unwrap_or_default(),
            )
        })
    };
    let ordinal = (1..=2).contains(&word.len())
        && word.bytes().all(|b| b.is_ascii_digit())
        && GERMAN_COUNTED.iter().any(|noun| {
            next.strip_prefix(noun)
                .is_some_and(|rest| !rest.starts_with(char::is_alphabetic))
        });
    letters || second || ordinal
}

/// Où chaque phrase finie de `text` s'arrête (l'octet qui suit sa
/// ponctuation, guillemets fermants compris). Une ponctuation latine n'en
/// finit une que devant une espace ou à la fin (« 3.5 » n'en finit pas), et un
/// point ni après une initiale ou un titre, ni devant une minuscule
/// (« etc. et », de même « … oui ») ; chinoise ou japonaise, elle se suffit.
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
        let after = text[end..].trim_start();
        let numbered = || {
            after.starts_with(|c: char| c.is_ascii_digit())
                && NUMBERED.contains(&last_word(&text[..i]))
        };
        let short = match c {
            '.' => {
                abbreviates(text, i)
                    || german_dot(text, i, after)
                    || numbered()
                    || after.starts_with(char::is_lowercase)
            }
            '…' => after.starts_with(char::is_lowercase),
            _ => false,
        };
        if wide || (!short && chars.peek().is_none_or(|(_, next)| next.is_whitespace())) {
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
    use super::{
        capitalized, common_start, ends_sentence, join, join_all, sentence_ends, units,
        without_last_unit, word_count,
    };

    /// Mots entre deux espaces ; un caractère à la fois sinon, jamais séparé
    /// de ses signes.
    /// Le point de l'ourdou, de l'arménien, du birman, du khmer et de
    /// l'amharique.
    #[test]
    fn a_full_stop_of_another_script_ends_a_sentence() {
        for stop in ['۔', '։', '။', '។', '።'] {
            let first = format!("ab{stop}");
            let both = format!("{first} cd{stop}");
            assert_eq!(sentence_ends(&both), [first.len(), both.len()], "{stop}");
            assert!(ends_sentence(&both), "{stop}");
        }
    }

    #[test]
    fn a_text_is_cut_between_words_or_signs() {
        let parts = |text| units(text).into_iter().map(|(_, u)| u).collect::<Vec<_>>();
        assert_eq!(parts("Oui,  bien sûr."), ["Oui,", "bien", "sûr."]);
        assert_eq!(parts("用iPhone拍照"), ["用", "iPhone", "拍", "照"]);
        assert_eq!(parts("ที่ดี"), ["ที่", "ดี"]);
        assert_eq!(word_count("one two three"), 3);
        assert_eq!(word_count("今天天气很好。"), 3);
        assert_eq!(word_count("用iPhone拍照"), 3);
        assert_eq!(common_start("Le chat dort", "Le chat noir"), "Le chat");
        assert_eq!(common_start("今天天气很好", "今天天气很热"), "今天天气很");
        // « ที่ » et « ที » : le même début, pas le même signe.
        assert_eq!(common_start("นี่ที่", "นี่ที"), "นี่");
        assert_eq!(parts("เราดี"), ["เร", "า", "ดี"]);
        assert_eq!(common_start("ดี เอา", "ดี เรา"), "ดี");
        assert_eq!(common_start("", "abc"), "");
        assert_eq!(without_last_unit("the sons of"), "the sons");
        assert_eq!(without_last_unit("今天天气"), "今天天");
        assert_eq!(without_last_unit("mot"), "");
    }

    /// Le numéro qu'annonce un abrégé n'est pas encore là.
    #[test]
    fn an_abbreviation_waits_for_its_number() {
        assert!(!ends_sentence("Siehe Nr."));
        assert!(!ends_sentence("voir pp."));
        assert!(ends_sentence("Das ist eine besondere Art."));
        assert!(ends_sentence("He said No."));
        assert!(ends_sentence("C'est de l'art."));
    }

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
        // Points que l'allemand met au milieu d'une phrase.
        assert_eq!(
            cut("Wir treffen uns am 3. Mai. Bis dann."),
            ["Wir treffen uns am 3. Mai.", "Bis dann.", ""]
        );
        assert_eq!(
            cut("Das ist z. B. ein Haus, d. h. ein Heim."),
            ["Das ist z. B. ein Haus, d. h. ein Heim.", ""]
        );
        assert_eq!(cut("Il en a 3. Mais non."), ["Il en a 3.", "Mais non.", ""]);
        // Une lettre seule finit la phrase quand rien ne s'abrège après elle.
        assert_eq!(
            cut("Siehe Anhang d. Danach geht es weiter."),
            ["Siehe Anhang d.", "Danach geht es weiter.", ""]
        );
        for whole in [
            "Im 19. Jahrhundert, d. h. Autos gab es nicht.",
            "Siehe Nr. 5 oder ca. 30 Seiten.",
            "Voir p. 12 du livre du Pr. Raoult.",
            "He lives at No. 10 Downing Street.",
            "Selon l'art. 5 du Code, voir fig. 2 et chap. 4.",
            "Je pense que… oui, peut-être.",
            "Je pense que... oui, peut-être.",
        ] {
            assert_eq!(cut(whole), [whole, ""], "{whole}");
        }
        assert_eq!(cut("He said No. Then left"), ["He said No.", "Then left"]);
        assert_eq!(cut("Attends… Puis viens"), ["Attends…", "Puis viens"]);
        assert_eq!(cut("هل أنت هنا؟ نعم"), ["هل أنت هنا؟", "نعم"]);
        // Un point qui abrège ne finit pas la phrase.
        assert_eq!(
            cut("M. Dupont est arrivé. Il part."),
            ["M. Dupont est arrivé.", "Il part.", ""]
        );
        assert_eq!(
            cut("I met Dr. Smith in the U.S. Army."),
            ["I met Dr. Smith in the U.S. Army.", ""]
        );
        assert_eq!(
            cut("Pommes, etc. et poires."),
            ["Pommes, etc. et poires.", ""]
        );
        assert_eq!(cut("So do I. Then"), ["So do I.", "Then"]);
        assert_eq!(
            cut("On passe à la 5G. Elle arrive."),
            ["On passe à la 5G.", "Elle arrive.", ""]
        );
        assert!(!ends_sentence("I met Dr.") && !ends_sentence("Appelle M."));
        assert!(ends_sentence("Il dit non."));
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
