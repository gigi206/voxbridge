//! Texte quelconque → morceaux que le modèle lit bien. Il ne sait lire ni
//! guillemet, ni parenthèse, ni tiret long, et se trompe sur les chiffres
//! (essais des 2026-12-18 et 26, retranscrits) : nombres en toutes lettres en
//! français ([`crate::letters`]) et dans les autres langues
//! ([`crate::numbers`]), le reste remplacé ou retiré. Les lettres rares (K, W,
//! ï, Ê…) et « ! » ne sont pas dans le vocabulaire français, mais il les
//! prononce bien (essayé le 2026-12-16, retranscrit par deux moteurs).

use std::sync::LazyLock;

use regex::Regex;

use crate::{Language, abbreviations, letters, numbers, rules, signs};

/// Morceaux d'au plus `max` jetons (comptés par `count`), à lire l'un après
/// l'autre : phrases entières si possible, sinon coupées aux virgules, puis
/// devant une liaison, enfin entre deux mots.
pub(crate) fn pieces(
    text: &str,
    language: Language,
    max: usize,
    count: impl Fn(&str) -> usize,
) -> Vec<String> {
    let text = readable(text, language);
    let mut segments: Vec<&str> = Vec::new();
    for sentence in split_after(&text, &['.', '!', '?'], language) {
        if count(sentence) <= max {
            segments.push(sentence);
            continue;
        }
        for clause in split_after(sentence, &[','], language) {
            segments.extend(split_before_links(clause, language, |s| count(s) <= max));
        }
    }
    let mut pieces: Vec<String> = Vec::new();
    for segment in segments {
        if let Some(last) = pieces.last_mut() {
            let joined = format!("{last} {segment}");
            if count(&joined) <= max {
                *last = joined;
                continue;
            }
        }
        pieces.push(segment.to_owned());
    }
    pieces.iter().filter_map(|p| finish(p)).collect()
}

/// `clause` en morceaux qui tiennent (`fits`), coupés devant une liaison ; à
/// défaut, ni après un nombre (« deux millions | quatre cent mille ») ni après
/// un petit mot (« de la | commune »).
fn split_before_links(clause: &str, language: Language, fits: impl Fn(&str) -> bool) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = clause;
    loop {
        let spaces = || rest.match_indices(' ').map(|(i, _)| i);
        // Compter le reste entier à chaque morceau serait long, sur un texte
        // sans ponctuation.
        let held: Vec<usize> = spaces().take_while(|&i| fits(&rest[..i])).collect();
        // Un mot seul qui déborde passe entier.
        let Some(first) = spaces().next() else {
            break;
        };
        if spaces().nth(held.len()).is_none() && fits(rest) {
            break;
        }
        let before = |i: usize| rest[..i].rsplit(' ').next().unwrap_or_default();
        // Le début ne suffit pas à faire un morceau.
        let late = &held[held.len() / 4..];
        let link = |&&i: &&usize| {
            rules::links(&rest[i + 1..], language)
                && before(i).chars().count() > 2
                && !rules::holds(before(i), &rest[i + 1..], language)
                && !rules::links(&rest[i - before(i).len()..], language)
        };
        let full = |&&i: &&usize| {
            let word = before(i);
            word.chars().count() > 3
                && !rules::counts(word, language)
                && !rules::announces(word, language)
                && !rules::holds(word, &rest[i + 1..], language)
        };
        let cut = (late.iter().rfind(link))
            .or_else(|| late.iter().rfind(full))
            .or(late.last());
        let cut = *cut.unwrap_or(&first);
        out.push(&rest[..cut]);
        rest = &rest[cut + 1..];
    }
    out.push(rest);
    out
}

/// Le point qui finit `text`, avant `next`, n'est pas celui d'une phrase :
/// « Mr. Smith », « J. Dupont », « the U.S. economy », « nine p.m. on Monday »,
/// « eg. five » ; « mon prof. », « 300 ms. », « la vitamine C. Elle » la
/// finissent. Une minuscule après lui n'en dit rien : un nombre, déjà en
/// lettres, commence aussi une phrase.
fn abbreviated(text: &str, next: &str, language: Language) -> bool {
    const SHORT: [&str; 9] = ["Mr", "Mrs", "Ms", "Dr", "Prof", "St", "eg", "ie", "cf"];
    let Some(text) = text.strip_suffix('.') else {
        return false;
    };
    let mut words = text.rsplit(|c: char| !c.is_alphabetic());
    let word = words.next().unwrap_or_default();
    let initials = text[..text.len() - word.len()].ends_with('.');
    let letter = match word.chars().count() {
        1 if word.starts_with(char::is_uppercase) => !rules::a_sentence_opens(next, language),
        1 => initials && next.starts_with(char::is_lowercase),
        _ => false,
    };
    letter || SHORT.contains(&word)
}

/// Coupe après chacun de `marks` suivi d'une espace.
fn split_after<'a>(text: &'a str, marks: &[char], language: Language) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, _) in text.match_indices(' ') {
        let sentence = &text[start..i];
        if sentence.ends_with(marks) && !abbreviated(sentence, &text[i + 1..], language) {
            out.push(sentence);
            start = i + 1;
        }
    }
    out.push(&text[start..]);
    out.retain(|s| !s.is_empty());
    out
}

/// Majuscule au début et ponctuation de fin, comme dans ses données
/// d'entraînement ; rien s'il n'y a rien à dire.
fn finish(piece: &str) -> Option<String> {
    let piece = piece.trim_matches([' ', ',', '-', '\'']);
    let piece = piece.trim_start_matches(['.', '!', '?', ' ']);
    if piece.is_empty() {
        return None;
    }
    let end = if piece.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    Some(format!("{}{end}", capitalized(piece)))
}

/// `text`, sa première lettre en majuscule.
fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(letters).collect()
}

/// « Section 2.B » : un seul numéro, pas deux phrases collées (« 2020.Then »,
/// « 20.I think », « 12.C'est »). Un signe muet y sépare la lettre du nombre,
/// qui en ferait une unité (« 2 H », « 3 L »).
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})\.([A-HJ-Z])($|[^\w'’])", ""));

/// « 5,- € », « 5,-- » : le tiret tient lieu de centimes.
static PRICE_DASH: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d),[-–—]{1,2}($|[^\d\p{L}–—-])", ""));

/// « file(s) », « au(x) » ; en français, « invité(e)s », « étudiant·e·s »,
/// « citoyen.ne.s » : le mot, puis le pluriel s'il y est. Une lettre seule
/// devant est une fonction (« f(x) ») ; après un point, « le », « ne » ou « se »
/// seuls sont des mots (« C'est fini.le lendemain »).
fn one_ending(text: &str, language: Language) -> String {
    const END: &str = r"($|[^\p{L}\d(])";
    static PLURAL: LazyLock<Regex> =
        LazyLock::new(|| rules::pattern(&format!(r"(\p{{L}}{{2}})\((e?s|ren|x)\){END}"), ""));
    static FEMININE: LazyLock<Regex> = LazyLock::new(|| {
        let e = "(?:[fln]?e|te|se|i?ère|[rt]?rice|euse)";
        let p =
            format!(r"(\p{{L}}{{2}})(?:\({e}\)(s)?|[·•‧⋅]{e}(?:[·•‧⋅]?(s))?|\.{e}\.(s)|\.e){END}");
        rules::pattern(&p, "")
    });
    let said = rules::replace(&PLURAL, text, |c, _| {
        // « au(x) », pas « max(x) ».
        if &c[2] == "x" && !c[1].ends_with('u') {
            c[0].to_owned()
        } else {
            format!("{}{}{}", &c[1], &c[2], &c[3])
        }
    });
    if language != Language::French {
        return said;
    }
    rules::replace(&FEMININE, &said, |c, _| {
        // « Paris·le 12 mai » : un article ; « log(e) » : une fonction.
        let ending = c[0][c[1].len()..].trim_start_matches(['·', '•', '‧', '⋅']);
        let article = ending.starts_with("le") && !c[1].ends_with('l');
        if article || ending.starts_with('(') && ["ln", "og", "xp"].contains(&&c[1]) {
            return c[0].to_owned();
        }
        let several = (2..=4).any(|i| c.get(i).is_some());
        // « tous·tes ».
        let plural = if several && !c[1].ends_with(['s', 'x']) {
            "s"
        } else {
            ""
        };
        format!("{}{plural}{}", &c[1], &c[5])
    })
}

/// Texte sur une ligne, sans chiffre ni signe inconnu du modèle.
fn readable(text: &str, language: Language) -> String {
    let mut out = String::new();
    for line in lines(&without_notes(&signs::plain(text)), language) {
        let line = LABEL.replace_all(&line, "${1}\u{2060}${2}${3}");
        let line = PRICE_DASH.replace_all(&line, "${1}${2}");
        let line = match language {
            Language::French | Language::English => one_ending(&line, language),
            _ => line.into_owned(),
        };
        let line = abbreviations::in_full(&line, language);
        let line = signs::in_words(&line, language);
        let line = match language {
            Language::French => letters::spell_out(&line),
            other => numbers::spell_out(&line, other),
        };
        // Deux phrases, même collées (« Je pense…oui »).
        let line = line.replace('…', ". ");
        out.extend(line.chars().map(|c| character(c, language)));
        out.push(' ');
    }
    tidy(&out)
}

/// Les appels de note d'un article de Wikipédia (« en 2020[1]. », « France.[2][3] »,
/// « [réf. nécessaire] »), collés à ce qu'ils suivent ; « as shown in [12] » se
/// lit, « list[i] », « a[4] », « xpg[46]/bin » et une ligne de code aussi.
fn without_notes(text: &str) -> String {
    static NOTES: LazyLock<Regex> = LazyLock::new(|| {
        rules::pattern(
            r#"(\p{L}{2}|[\d.,;:!?»”)%]|[\p{L}\d.,;:!?)%]")(?:\[(?:[1-9]\d{0,2}|[a-h]|(?:[nN]ote|N|nb) \d{1,2}|réf\. nécessaire|citation needed)\])+"#,
            "",
        )
    });
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| rules::pattern(r"\[0?\]| = |\{|\(\)|\barg[sv]\[|\$\p{L}\w*\[", ""));
    let glued = |after: &str| {
        let mut next = after.chars();
        next.next().is_some_and(|mark| {
            mark.is_alphanumeric()
                || !mark.is_whitespace() && next.next().is_some_and(char::is_alphanumeric)
        })
    };
    let kept = |line: &str| {
        rules::replace(&NOTES, line, |c, after| {
            if glued(after) { &c[0] } else { &c[1] }.to_owned()
        })
    };
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            if CODE.is_match(line) {
                line.to_owned()
            } else {
                kept(line)
            }
        })
        .collect();
    lines.join("\n")
}

/// Un signe que la voix ne dit ni ne marque : émoji, flèche, espace.
fn silent(c: char) -> bool {
    !(c.is_alphanumeric() || c.is_ascii_punctuation() || "»«“”‘’€£¥°…–—".contains(c))
}

/// Une ligne qui n'écrit rien : « ===== » sous un titre, « --- », « |---|---| »,
/// des émojis.
fn blank(line: &str) -> bool {
    let line = line.trim();
    line.chars().all(silent)
        || line.chars().count() > 2 && line.chars().all(|c| "=-_*~+|: –—".contains(c))
}

/// En dessous, une ligne suivie d'une majuscule est un titre (caractères).
const SHORT_LINE: usize = 45;

/// Une puce, en tête de ligne : flèches, formes, cases cochées et émojis
/// compris, comme celle de Word, copiée d'un PDF (U+F0B7).
fn bullet(c: char) -> bool {
    "•·‣*#>–—".contains(c)
        || matches!(c, '←'..='⇿' | '■'..='➿' | '⬀'..='⯿')
        || matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{1f000}'..='\u{1faff}')
}

/// Le rang d'une ligne dans une liste : « 2. Mélanger », « 3) Servir », « b) ».
struct Rank {
    /// Une lettre, pas un nombre.
    letter: bool,
    n: u32,
    /// Finie par un point, comme un ordinal allemand (« 12. Mai »).
    dot: bool,
}

fn rank(line: &str) -> Option<Rank> {
    static RANK: LazyLock<Regex> =
        LazyLock::new(|| rules::pattern(r"^(?:(\d{1,2})([.)])|([a-zA-Z])\))\s", ""));
    let c = RANK.captures(line)?;
    let letter = c.get(3).and_then(|m| m.as_str().chars().next());
    Some(Rank {
        letter: letter.is_some(),
        n: match letter {
            Some(letter) => u32::from(letter.to_ascii_lowercase()) - u32::from('a') + 1,
            None => c[1].parse().ok()?,
        },
        dot: c.get(2).is_some_and(|m| m.as_str() == "."),
    })
}

/// Une ligne qui finit par un prénom et une initiale (« Julie M. ») : une
/// signature.
fn signed(line: &str) -> bool {
    let mut words = line.rsplit(' ');
    let (last, name) = (
        words.next().unwrap_or_default(),
        words.next().unwrap_or_default(),
    );
    last.len() == 2
        && last.starts_with(char::is_uppercase)
        && last.ends_with('.')
        && name.starts_with(char::is_uppercase)
        && name.ends_with(char::is_lowercase)
        && !rules::GREETINGS.contains(&name)
}

/// Phrases et éléments du texte, sans puce ni marque de titre, chacun sur une
/// ligne. Une fin de ligne qui termine un titre, un élément de liste ou un
/// paragraphe reçoit un point ; un simple retour à la ligne au milieu d'une
/// phrase, non : avant une majuscule, seule une ligne courte compte comme un
/// titre (la ligne longue d'un texte coupé à largeur fixe peut s'arrêter avant
/// un nom propre), et un nombre n'ouvre un élément que s'il suit le précédent
/// (« un code de retour de⏎0. »).
fn lines(text: &str, language: Language) -> Vec<String> {
    let raw: Vec<&str> = text
        .lines()
        .map(|l| if blank(l) { "" } else { l.trim() })
        .collect();
    let mut out: Vec<String> = Vec::new();
    // Ce qui joint une ligne à la précédente, si leur phrase continue.
    let mut joint = None;
    // « Pour :⏎+ Rapide⏎+ Simple » : des puces ; pas « 500 €⏎+ charges ».
    let mut plus: Vec<bool> = Vec::with_capacity(raw.len());
    for (i, line) in raw.iter().enumerate() {
        let listed = i > 0 && (plus[i - 1] || raw[i - 1].ends_with(':'));
        let item = line.strip_prefix("+ ");
        plus.push(listed && item.is_some_and(|item| item.starts_with(char::is_alphabetic)));
    }
    // Le dernier nombre et la dernière lettre d'une liste.
    let mut last = [0, 0];
    for (i, line) in raw.iter().enumerate() {
        if let Some(rank) = rank(line).filter(|_| joint.is_none()) {
            last[usize::from(rank.letter)] = rank.n;
        }
        // « –5 », « –$5 », « #1 » en tête de ligne : un signe moins, un rang,
        // pas une puce.
        let sign = |rest: &str, others: &str| {
            rest.starts_with(|c: char| c.is_ascii_digit() || others.contains(c))
        };
        let said = line
            .strip_prefix('–')
            .is_some_and(|rest| sign(rest, "$€£¥"))
            || line.strip_prefix('#').is_some_and(|rest| sign(rest, ""));
        let unmarked = if said {
            line
        } else if plus[i] {
            &line[2..]
        } else {
            line.trim_start_matches(bullet)
                .trim_start()
                .trim_start_matches("- ")
        };
        let body = unmarked.trim_end_matches(['*', '#', ' ']);
        if body.is_empty() {
            continue;
        }
        let next = raw.get(i + 1).copied().unwrap_or_default();
        // « (s'il y en⏎a) est vérifié » : la parenthèse d'avant se ferme.
        let inside = body.matches('(').count() > body.matches(')').count();
        // « un code de retour de⏎2. », « findet am⏎3. Oktober statt ».
        // La fin d'un mot coupé (« wer-⏎den ») n'est pas un article.
        let word_end = joint == Some("") && !body.contains(' ');
        let unfinished = !word_end && rules::unfinished(body, language);
        let numbered = rank(next).filter(|rank| (rank.dot || !inside) && !unfinished);
        let item = next.starts_with(bullet)
            || next.starts_with("- ")
            || plus.get(i + 1) == Some(&true)
            || numbered.as_ref().is_some_and(|rank| {
                let first = rank.n == 1 && !(rank.dot && language == Language::German);
                // Un compte à rebours, des ex æquo, un numéro sauté ; pas
                // « il a gagné en⏎2024. ».
                let last = last[usize::from(rank.letter)];
                first || last > 0 && rank.n <= last + 3
            });
        // « une longue prépara-⏎tion » : la voix dit bien « prépara-tion » ; pas
        // « pré-⏎et post-opératoires », ni « A-⏎B- ».
        let word_goes_on = !item
            && next.starts_with(char::is_alphanumeric)
            && !["et", "ou", "and", "or"].contains(&rules::first_word(next))
            && body.strip_suffix('-').is_some_and(|start| {
                let mut letters = start.chars().rev();
                let (last, previous) = (letters.next(), letters.next());
                last.is_some_and(char::is_alphanumeric)
                    && (previous.is_some_and(char::is_alphanumeric)
                        || !last.is_some_and(char::is_uppercase))
            });
        // « la visite de M.⏎Dupont » n'en est pas un.
        let title = body.chars().count() < SHORT_LINE
            && !unfinished
            && (signed(body) || !abbreviated(body, next, language))
            && (numbered.is_some()
                || next.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit()));
        let ends = !word_goes_on && (next.is_empty() || item || title);
        let said = body.trim_end_matches(silent);
        let open = said.ends_with(|c: char| c.is_alphanumeric() || ")»”\"%€$£¥°".contains(c));
        let read = capitals(body, language) + if ends && open { "." } else { "" };
        match (joint, out.last_mut()) {
            (Some(space), Some(sentence)) => {
                sentence.push_str(space);
                sentence.push_str(&read);
            }
            _ => out.push(read),
        }
        joint = (!ends).then_some(if word_goes_on { "" } else { " " });
    }
    out
}

/// Majuscules : lues lettre par lettre ou de travers par le modèle. Une ligne
/// tout en majuscules et les mots longs passent en minuscules ; les sigles
/// sans voyelle (« SNCF ») sont épelés en français (noms des lettres
/// français), laissés tels quels ailleurs. Ceux qui se liraient en chiffres
/// romains (« CDD », « DVD », « CV ») aussi : la voix les épelle d'elle-même
/// (écoutés et retranscrits le 2026-12-25).
fn capitals(line: &str, language: Language) -> String {
    let words = |w: &str| w.chars().filter(|c| c.is_alphabetic()).count();
    let shout = !line.chars().any(char::is_lowercase)
        && line.split(' ').filter(|w| words(w) > 1).count() > 1;
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    // Une espace finale vide le dernier mot.
    for c in line.chars().chain([' ']) {
        if c.is_alphanumeric() {
            word.push(c);
            continue;
        }
        // « 5 MW » : une unité, que la conversion des nombres écrit.
        let unit = word == "MW" && out.trim_end().ends_with(|c: char| c.is_ascii_digit());
        if unit {
            out.push_str(&word);
            word.clear();
        } else {
            // « Cher M. DUPONT » : le nom garde sa majuscule, « M. » se lit
            // d'après elle.
            let name = word.chars().all(char::is_uppercase) && out.trim_end().ends_with("M.");
            let read = capital_word(&std::mem::take(&mut word), shout, language);
            out.push_str(&if name { capitalized(&read) } else { read });
        }
        out.push(c);
    }
    out.pop();
    out
}

pub(crate) fn capital_word(word: &str, shout: bool, language: Language) -> String {
    let len = word.chars().count();
    if len < 2 || !word.chars().all(char::is_uppercase) {
        return word.to_owned();
    }
    // Chiffres romains : laissés à la conversion des nombres.
    let roman = word.chars().all(|c| "IVXLCDM".contains(c));
    let vowel = |c: char| "AEIOUYÀÂÉÈÊËÎÏÔÖÙÛÜŒÆ".contains(c);
    if !roman && len <= 5 && !word.chars().any(vowel) {
        if language == Language::French {
            letters::spell(word)
        } else {
            word.to_owned()
        }
    } else if !roman && (shout || len > 5) {
        word.to_lowercase()
    } else {
        word.to_owned()
    }
}

/// Signe absent du vocabulaire → ce qui se lit à la place. L'anglais lit
/// aussi « & », « : » et, sans nombre, « % » et « $ ».
fn character(c: char, language: Language) -> char {
    match c {
        '&' | ':' | '%' | '$' if language == Language::English => c,
        '’' | '‘' | 'ʼ' | '´' => '\'',
        ';' | ':' | '–' | '—' | '(' | ')' | '[' | ']' | '{' | '}' | '|' => ',',
        '‑' | '‐' => '-',
        '.' | ',' | '!' | '?' | '\'' | '-' => c,
        // Lettres latines, accents étrangers compris.
        c if c.is_alphabetic() && c < '\u{250}' => c,
        // Guillemets retirés avec les espaces en trop ; émojis et autres
        // écritures : rien à dire.
        _ => ' ',
    }
}

/// `text` finit sur un point qui n'a pas d'espace après lui : dans un sigle ou
/// une abréviation (« p.m. », « U.S. », « av. J.-C. »), une adresse
/// (« example.com », `next` en minuscule).
fn inner_dot(text: &str, next: char) -> bool {
    let mut before = text.chars().rev();
    if before.next() != Some('.') {
        return false;
    }
    let last = before.next();
    if next.is_uppercase() {
        // Une initiale : une lettre seule (« 2020.Then » finit une phrase).
        last.is_some_and(char::is_alphabetic) && before.next().is_none_or(|c| !c.is_alphabetic())
    } else {
        last.is_some_and(char::is_alphanumeric)
    }
}

/// Espaces et virgules en double retirés, pas d'espace avant la ponctuation
/// basse ; la ponctuation de fin de phrase l'emporte sur la virgule.
fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        match c {
            ' ' => space = !out.is_empty(),
            ',' if out.is_empty() || out.ends_with([',', '!', '?']) => {}
            // Celle de « 3 p.m., we left » reste.
            ',' if out.ends_with('.') && (space || !inner_dot(&out, 'A')) => {}
            ',' | '.' | '!' | '?' => {
                if out.ends_with(',') {
                    out.pop();
                }
                // Points de suspension gardés ; « ?. », « !. » et « . . » (un
                // guillemet retiré entre les deux) non.
                if c != '.' || !(out.ends_with(['!', '?']) || space && out.ends_with('.')) {
                    out.push(c);
                }
                // Signe collé au mot suivant (« fin.Puis ») : deux phrases.
                space = false;
            }
            _ => {
                if space || out.ends_with([',', '.', '!', '?']) && !inner_dot(&out, c) {
                    out.push(' ');
                }
                out.push(c);
                space = false;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un jeton par mot.
    fn words(text: &str) -> usize {
        text.split_whitespace().count()
    }

    fn one(text: &str) -> String {
        pieces(text, Language::French, 1000, words).join(" | ")
    }

    /// `read_aloud.txt` : « langue|écrit → dit », une phrase par ligne. Autant
    /// de voisines que de formes visées : une règle de plus ne doit changer que
    /// ce qu'elle vise.
    #[test]
    fn what_is_written_is_read_as_it_is_said() {
        for line in include_str!("read_aloud.txt").lines() {
            let (code, rest) = line.split_once('|').unwrap();
            let (written, said) = rest.split_once(" → ").unwrap();
            let language = Language::ALL
                .into_iter()
                .find(|l| l.code() == code)
                .unwrap_or_else(|| panic!("langue inconnue : {line}"));
            assert_eq!(
                pieces(written, language, 1000, words).join(" | "),
                said,
                "{code} {written:?}"
            );
        }
    }

    #[test]
    fn unknown_signs_become_readable() {
        for (text, read) in [
            ("bonjour", "Bonjour."),
            ("Il a dit : « Oui » (enfin).", "Il a dit, Oui, enfin."),
            (
                "Le prix — très élevé — surprend…",
                "Le prix, très élevé, surprend.",
            ),
            ("Vraiment ?! Ah !", "Vraiment?! Ah!"),
            ("L’été, c’est “bien”.", "L'été, c'est bien."),
            ("Bravo 🎉🎉 !", "Bravo!"),
            ("et/ou snake_case `code`", "Et ou snake case code."),
            (
                "Kévin, Zoé et Noël à WhatsApp.",
                "Kévin, Zoé et Noël à WhatsApp.",
            ),
            ("Fin.Puis suite", "Fin. Puis suite."),
            ("Je pense…oui", "Je pense. oui."),
            (
                "Rendez-vous à St.Jean, av. Foch",
                "Rendez-vous à Saint Jean, avenue Foch.",
            ),
            (
                "Va sur impots.gouv.fr",
                "Va sur impots point gouv point effe-erre.",
            ),
            ("Il est 14 h 35.", "Il est quatorze heures trente-cinq."),
        ] {
            assert_eq!(one(text), read, "{text:?}");
        }
        for empty in ["", "  \n ", "***", "🎉", "—", "...", "日本語"] {
            assert!(
                pieces(empty, Language::French, 50, words).is_empty(),
                "{empty:?}"
            );
        }
    }

    #[test]
    fn line_breaks_end_titles_and_items_only() {
        assert_eq!(
            one(
                "# Courses\n\n- du pain\n- 2 œufs\n• du lait\n\nUne phrase coupée\nen deux lignes."
            ),
            "Courses. Du pain. Deux œufs. Du lait. Une phrase coupée en deux lignes."
                .replace("Du pain", "du pain")
                .replace("Deux", "deux")
                .replace("Du lait", "du lait")
        );
    }

    #[test]
    fn a_wrapped_sentence_keeps_its_proper_noun() {
        assert_eq!(
            one("Titre court\nCette ligne est coupée à largeur fixe juste avant\nParis."),
            "Titre court. Cette ligne est coupée à largeur fixe juste avant Paris."
        );
    }

    #[test]
    fn capitals_are_spelled_or_lowered() {
        assert_eq!(one("La SNCF et l'ONU."), "La esse-enne-cé-effe et l'ONU.");
        assert_eq!(one("ATTENTION AUX MARCHES"), "Attention aux marches.");
        assert_eq!(one("Attention DANGER ici"), "Attention danger ici.");
        assert_eq!(
            one("Louis XIV et le XXe siècle"),
            "Louis quatorze et le vingtième siècle."
        );
        assert_eq!(one("OK"), "OK.");
    }

    #[test]
    fn english_is_read_in_words() {
        let en = |t: &str| pieces(t, Language::English, 1000, words).join(" | ");
        assert_eq!(
            en("GDP is 3.5% lower, or $1.5 billion; 1,500 jobs at 3:30 pm."),
            "GDP is three point five percent lower, or one point five billion dollars, \
             one thousand five hundred jobs at three thirty p.m."
        );
        assert_eq!(
            en("The UK and the US: €25 each."),
            "The UK and the US: twenty-five euros each."
        );
        assert_eq!(en("One.Two"), "One. Two.");
        assert_eq!(
            en("At 3 p.m. the U.S. economy grew."),
            "At three p.m. the U.S. economy grew."
        );
        for text in ["R&D: the % of what we do.", "In the U.S., it grew."] {
            assert_eq!(en(text), text);
        }
        // Le signe moins en tête, pris sinon pour un tiret ou une puce.
        for (text, read) in [
            ("-5 degrees tonight.", "Minus five degrees tonight."),
            ("It was −5", "It was minus five."),
            ("–5°C tonight.", "Minus five degrees tonight."),
            ("– 5 people came.", "Five people came."),
        ] {
            assert_eq!(en(text), read, "{text:?}");
        }
    }

    #[test]
    fn pieces_stay_under_the_limit() {
        assert_eq!(
            pieces(
                "Un deux. Trois quatre cinq. Six.",
                Language::French,
                4,
                words
            ),
            ["Un deux.", "Trois quatre cinq. Six."]
        );
        assert_eq!(
            pieces(
                "Un deux, trois quatre cinq, six.",
                Language::French,
                4,
                words
            ),
            ["Un deux.", "Trois quatre cinq, six."]
        );
        let long = "mot ".repeat(100);
        let cut = pieces(&long, Language::French, 30, words);
        assert_eq!(cut.iter().map(|p| words(p)).sum::<usize>(), 100);
        assert!(
            cut.iter().all(|p| words(p) <= 30 && p.ends_with('.')),
            "{cut:?}"
        );
    }

    /// Une ligne qui finit par un article n'est ni un titre ni un élément ;
    /// « + » n'est une puce qu'après « : ».
    #[test]
    fn a_line_that_goes_on_is_not_an_item() {
        for (language, text, read) in [
            (
                Language::French,
                "1. Ouvrir\n2. Fermer\nIl renvoie un code de\n2. Rien. Le retour de\nPaul.",
                "un. Ouvrir. deux. Fermer. Il renvoie un code de deux. Rien. Le retour de Paul.",
            ),
            (
                Language::German,
                "1. Ofen\n2. Mehl\nDie Sitzung findet am\n3. Oktober statt.",
                "eins. Ofen. zwei. Mehl. Die Sitzung findet am dritten Oktober statt.",
            ),
            (
                Language::French,
                "Pour :\n+ Rapide\n+ Simple\n\nLoyer\n+ charges",
                "Pour, Rapide. Simple. Loyer plus charges.",
            ),
        ] {
            assert_eq!(readable(text, language), read, "{text}");
        }
    }

    /// Un numéro, une séparation, un émoji finissent la ligne d'avant.
    #[test]
    fn lists_and_rules_do_not_run_into_the_next_line() {
        for (text, read) in [
            (
                "1. Préchauffer le four pendant une bonne dizaine de minutes\n2. Mélanger",
                "Un. Préchauffer le four pendant une bonne dizaine de minutes. deux. Mélanger.",
            ),
            (
                "Cette ligne est coupée à largeur fixe juste avant les\n12 personnes.",
                "Cette ligne est coupée à largeur fixe juste avant les douze personnes.",
            ),
            (
                "On se voit demain 😊\n\nBonne soirée",
                "On se voit demain. Bonne soirée.",
            ),
            (
                "Installation\n============\nLancer",
                "Installation. Lancer.",
            ),
            (
                "fin du point.\n\n---\n\nLe second",
                "Fin du point. Le second.",
            ),
            ("| a | b |\n|---|---|\n| c | d |", "A, b, c, d."),
            (
                "● Du pain\n● du lait\n● des œufs",
                "Du pain. du lait. des œufs.",
            ),
            (
                "Avantages :\n✅ rapide\n✔️ gratuit\n\u{f0b7} sans compte",
                "Avantages, rapide. gratuit. sans compte.",
            ),
            (
                "a) ouvrir le fichier\nb) fermer la fenêtre\nc) partir",
                "A, ouvrir le fichier. b, fermer la fenêtre. c, partir.",
            ),
            // Un nombre qui ne suit pas le précédent, une parenthèse qui se
            // ferme : la phrase continue.
            (
                "Le contrôle d'intégrité de la partition (s'il y en\na) est fait.",
                "Le contrôle d'intégrité de la partition, s'il y en a, est fait.",
            ),
            (
                "Le programme renvoie dans ce cas précis un code de retour de\n0. Rien à faire.",
                "Le programme renvoie dans ce cas précis un code de retour de zéro. Rien à faire.",
            ),
            (
                "Une longue prépara-\ntion, un porte-\nmonnaie, avec Jean-\nPierre.",
                "Une longue prépara-tion, un porte-monnaie, avec Jean-Pierre.",
            ),
            (
                "Des soins pré-\net post-opératoires, groupe A-\nB- absent.",
                "Des soins pré- et post-opératoires, groupe A- B- absent.",
            ),
            (
                "1. Arriver\n2. Raconter en détail tout ce que l'équipe a fait de bien en\n2024. Puis partir",
                "Un. Arriver. deux. Raconter en détail tout ce que l'équipe a fait de bien en deux mille vingt-quatre. Puis partir.",
            ),
            // Un compte à rebours, une signature.
            (
                "9. Les Affranchis, de Martin Scorsese, sorti en salles en 1990\n8. Pulp Fiction",
                "Neuf. Les Affranchis, de Martin Scorsese, sorti en salles en mille neuf cent quatre-vingt-dix. huit. Pulp Fiction.",
            ),
            (
                "Avis de Julie M.\nTrès bon produit.",
                "Avis de Julie emme. Très bon produit.",
            ),
            (
                "Paris est grande\n- Lyon aussi",
                "Paris est grande. Lyon aussi.",
            ),
        ] {
            assert_eq!(one(text), read, "{text:?}");
        }
    }

    /// Coupé à largeur fixe : un nombre et ce qui le suit se lisent ensemble.
    #[test]
    fn a_wrapped_sentence_is_read_as_one() {
        use Language::{English, French, German};
        for (language, text, read) in [
            (
                English,
                "The young company raised no less than $5\nmillion in new funding.",
                "The young company raised no less than five million dollars in new funding.",
            ),
            (
                French,
                "Le budget de la commune atteint cette année 3 500 000\n€ selon le maire.",
                "Le budget de la commune atteint cette année trois millions cinq cent mille euros selon le maire.",
            ),
            (
                French,
                "Elle a reçu hier la visite de M.\nDupont.",
                "Elle a reçu hier la visite de Monsieur Dupont.",
            ),
            (
                German,
                "Die nächste Sitzung des Gemeinderats findet am Montag, dem\n12. Mai statt.",
                "Die nächste Sitzung des Gemeinderats findet am Montag, dem zwölften Mai statt.",
            ),
            (
                German,
                "1. Den Ofen vorheizen und eine gute Viertelstunde warten\n2. Mehl mischen",
                "Eins. Den Ofen vorheizen und eine gute Viertelstunde warten. zwei. Mehl mischen.",
            ),
        ] {
            assert_eq!(pieces(text, language, 1000, words).join(" | "), read);
        }
    }

    /// Une phrase trop longue se coupe sans défaire « plutôt que » ni « three
    /// point five ».
    #[test]
    fn a_long_sentence_is_cut_where_it_can_breathe() {
        use Language::{English, French};
        for (language, text, read) in [
            (
                French,
                "Il préfère marcher longtemps plutôt que prendre le bus du matin",
                "Il préfère marcher longtemps. | Plutôt que prendre. | Le bus du matin.",
            ),
            (
                English,
                "The new release brings version three point five to everyone here",
                "The new release brings version. | Three point five to everyone here.",
            ),
        ] {
            assert_eq!(pieces(text, language, 6, words).join(" | "), read);
        }
    }

    #[test]
    fn a_piece_never_ends_on_a_title() {
        let cut = |t: &str| pieces(t, Language::English, 4, words);
        assert_eq!(
            cut("One two three. Mr. Smith left."),
            ["One two three.", "Mr. Smith left."]
        );
        assert_eq!(
            cut("One. The U.S. economy grew."),
            ["One.", "The U.S. economy grew."]
        );
        assert_eq!(
            cut("We dine. At five p.m. daily."),
            ["We dine.", "At five p.m. daily."]
        );
    }

    /// Une phrase finie par un mot d'une lettre, ou suivie d'un nombre, se coupe
    /// à son point.
    #[test]
    fn a_sentence_ends_before_a_number_or_after_a_short_word() {
        let cut = |t: &str| pieces(t, Language::French, 6, words);
        for sentences in [
            [
                "On embauche dans le pays.",
                "Quinze mille postes sont créés.",
            ],
            ["Voyons combien il y en a.", "Ensuite il faudra appeler."],
            ["Il est tard, allons-y.", "Le magasin ferme bientôt."],
            ["C'est encore mon ancien prof.", "Il arrive demain."],
            ["Il prend de la vitamine C.", "Elle est bonne pour lui."],
            ["On déploie partout la cinq G.", "L'opérateur est content."],
            [
                "Attendre au moins trois cents ms.",
                "Relancer ensuite le programme.",
            ],
        ] {
            assert_eq!(cut(&sentences.join(" ")), sentences);
        }
        assert_eq!(
            cut("On embauche dans le pays. 15 000 postes sont créés."),
            [
                "On embauche dans le pays.",
                "Quinze mille postes sont créés."
            ]
        );
    }

    /// Une longue phrase sans virgule se coupe devant une liaison, pas au milieu
    /// d'un nombre.
    #[test]
    fn a_long_clause_is_cut_before_a_link() {
        assert_eq!(
            pieces(
                "La commune a dépensé 2 450 000 euros pour rénover l'école et vingt et un gymnases",
                Language::French,
                12,
                words
            ),
            [
                "La commune a dépensé deux millions quatre cent cinquante mille euros.",
                "Pour rénover l'école et vingt et un gymnases."
            ]
        );
        assert_eq!(
            pieces(
                "The empire fell after World War I. It left two and a half million people without a home.",
                Language::English,
                9,
                words
            ),
            [
                "The empire fell after World War I.",
                "It left two and a half million people.",
                "Without a home."
            ]
        );
        assert_eq!(
            pieces(
                "La commune a dépensé 2 450 000 euros cette année, soit une hausse de 40 % depuis janvier.",
                Language::French,
                8,
                words
            ),
            [
                "La commune a dépensé.",
                "Deux millions quatre cent cinquante mille euros.",
                "Cette année.",
                "Soit une hausse de quarante pour cent.",
                "Depuis janvier."
            ]
        );
    }

    /// Quel que soit le texte : jamais de chiffre ni de signe inconnu.
    #[test]
    fn nothing_unreadable_is_left() {
        let alphabet: Vec<char> =
            "01234567899,.:;/-–—() hke€%°MXIVSNnm$+x\u{a0}²½٣\n\t«»!?…_*#&@'é🎉日"
                .chars()
                .collect();
        let mut seed = 12_345u64;
        for _ in 0..20_000 {
            let text: String = (0..16)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    alphabet[(seed % alphabet.len() as u64) as usize]
                })
                .collect();
            for piece in pieces(&text, Language::French, 50, words) {
                let known = |c: char| c.is_alphabetic() && c < '\u{250}' || " .,!?'-".contains(c);
                assert!(piece.chars().all(known), "{text:?} → {piece:?}");
                assert!(piece.ends_with(['.', '!', '?']), "{text:?} → {piece:?}");
            }
        }
    }
}
