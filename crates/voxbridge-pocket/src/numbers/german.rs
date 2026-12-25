//! Allemand : nombres, dates et heures en toutes lettres.

use std::sync::LazyLock;

use regex::{Match, Regex};

use super::abbreviated::{ends_sentence, replace};
use super::{Tongue, Unit, plain_date};
use crate::Language;
use crate::rules;

const UNITS: [&str; 20] = [
    "null",
    "eins",
    "zwei",
    "drei",
    "vier",
    "fünf",
    "sechs",
    "sieben",
    "acht",
    "neun",
    "zehn",
    "elf",
    "zwölf",
    "dreizehn",
    "vierzehn",
    "fünfzehn",
    "sechzehn",
    "siebzehn",
    "achtzehn",
    "neunzehn",
];
const TENS: [&str; 10] = [
    "", "", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig",
];

/// Moins de 100 ; `prefix` : devant un autre mot (« ein » et non « eins »).
fn below_100(n: u64, prefix: bool) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        1 if prefix => "ein".into(),
        0..20 => UNITS[n as usize].into(),
        _ if u == 0 => TENS[t].into(),
        _ => format!("{}und{}", if u == 1 { "ein" } else { UNITS[u] }, TENS[t]),
    }
}
fn below_1000(n: u64, prefix: bool) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = if h > 0 {
        format!("{}hundert", below_100(h, true))
    } else {
        String::new()
    };
    match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", below_100(r, prefix)),
    }
}
fn cardinal(n: u64) -> String {
    if n == 0 {
        return "null".into();
    }
    let mut parts = Vec::new();
    let mut rest = n;
    for (size, one, many) in [
        (1_000_000_000_000, "Billion", "Billionen"),
        (1_000_000_000, "Milliarde", "Milliarden"),
        (1_000_000, "Million", "Millionen"),
    ] {
        let q = rest / size;
        rest %= size;
        match q {
            0 => {}
            1 => parts.push(format!("eine {one}")),
            q => parts.push(format!("{} {many}", cardinal(q))),
        }
    }
    let (t, r) = (rest / 1000, rest % 1000);
    let mut low = String::new();
    if t > 0 {
        low.push_str(&format!("{}tausend", below_1000(t, true)));
    }
    if r > 0 {
        low.push_str(&below_1000(r, false));
    }
    if !low.is_empty() {
        parts.push(low);
    }
    parts.join(" ")
}
fn year(n: u64) -> String {
    match n {
        1100..2000 => {
            let r = n % 100;
            let tail = if r > 0 {
                below_100(r, false)
            } else {
                String::new()
            };
            format!("{}hundert{tail}", below_100(n / 100, true))
        }
        _ => cardinal(n),
    }
}
/// Ordinal au datif, après « am » (« am einunddreißigsten Januar »).
fn day(n: u64) -> String {
    match n {
        1 => "ersten".into(),
        3 => "dritten".into(),
        7 => "siebten".into(),
        8 => "achten".into(),
        2..20 => format!("{}ten", cardinal(n)),
        _ => format!("{}sten", cardinal(n)),
    }
}
fn counted(n: u64, female: bool) -> Option<String> {
    (n == 1).then(|| if female { "eine" } else { "ein" }.to_owned())
}
fn time(h: u64, m: u64) -> String {
    let hour = counted(h, false).unwrap_or_else(|| cardinal(h));
    match m {
        0 => format!("{hour} Uhr"),
        m => format!("{hour} Uhr {}", cardinal(m)),
    }
}

const UNITS_OF_MEASURE: [Unit; 15] = [
    ("km/h", "Kilometer pro Stunde", "Kilometer pro Stunde"),
    ("m/s", "Meter pro Sekunde", "Meter pro Sekunde"),
    ("km²", "Quadratkilometer", "Quadratkilometer"),
    ("m²", "Quadratmeter", "Quadratmeter"),
    ("m³", "Kubikmeter", "Kubikmeter"),
    ("km", "Kilometer", "Kilometer"),
    ("m", "Meter", "Meter"),
    ("cm", "Zentimeter", "Zentimeter"),
    ("mm", "Millimeter", "Millimeter"),
    ("kg", "Kilo", "Kilo"),
    ("g", "Gramm", "Gramm"),
    ("l", "Liter", "Liter"),
    ("h", "Stunde", "Stunden"),
    ("min", "Minute", "Minuten"),
    ("s", "Sekunde", "Sekunden"),
];

pub(super) static GERMAN: Tongue = Tongue {
    cardinal,
    year,
    day,
    date: plain_date,
    time,
    ordinal: None,
    counted,
    of: "",
    male: &[
        "Euro",
        "Dollar",
        "Pfund",
        "Cent",
        "Prozent",
        "Grad",
        "Uhr",
        "Tag",
        "Monat",
        "Jahr",
        "Meter",
        "Kilometer",
        "Kilo",
        "Kilogramm",
        "Quadratkilometer",
        "Quadratmeter",
        "Kubikmeter",
        "Zentimeter",
        "Millimeter",
        "Gramm",
        "Liter",
    ],
    female: &[
        "Million",
        "Milliarde",
        "Billion",
        "Stunde",
        "Minute",
        "Sekunde",
        "Woche",
        "Tonne",
    ],
    pound_female: false,
    decimal: "Komma",
    percent: "Prozent",
    minus: "minus",
    range: "bis",
    degree: ("Grad", "Grad"),
    euro: ("Euro", "Euro"),
    dollar: ("Dollar", "Dollar"),
    real: ("Real", "Reais"),
    pound: ("Pfund", "Pfund"),
    yen: ("Yen", "Yen"),
    plus: "plus",
    equals: "gleich",
    per: "pro",
    cents: "",
    fractions: [
        [
            "ein halb",
            "ein Viertel",
            "drei Viertel",
            "ein Drittel",
            "zwei Drittel",
        ],
        [
            "einhalb",
            "ein Viertel",
            "drei Viertel",
            "ein Drittel",
            "zwei Drittel",
        ],
    ],
    half_female: ["eine halbe", "einhalb"],
    units: &UNITS_OF_MEASURE,
    address: ("Punkt", "at"),
    months: [
        "Januar",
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
    ],
};

/// Abréviations que la voix lit de travers.
static WORDS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        (r"\bz\.~B\.", "zum Beispiel"),
        (r"\bd\.~h\.", "das heißt"),
        (r"\busw\b", "und so weiter"),
        (r"\bbzw\.", "beziehungsweise"),
    ]
    .map(|(p, said)| (rules::pattern(p, ""), said))
});

/// Noms devant lesquels « 3. » est un ordinal, avec les mois : ceux dont le
/// point ne finit pas la phrase (`voxbridge_core::text`), masculins à part.
const COUNTED: [&str; 11] = [
    "Jahrhunderts",
    "Jahrhundert",
    "Weltkriegs",
    "Etage",
    "Klasse",
    "Kapitel",
    "Runde",
    "Minute",
    "Mal",
    "Geburtstags",
    "Jahrestags",
];
const COUNTED_MALE: [&str; 6] = [
    "Platz",
    "Stock",
    "Tag",
    "Geburtstag",
    "Jahrestag",
    "Weltkrieg",
];

/// « der 3. Platz », « im 19. Jahrhundert », « am 24. und 25. Dezember » : un
/// article, un premier ordinal et ce qui le lie au second, puis le second et
/// son nom.
static ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
    let nouns = [&COUNTED[..], &COUNTED_MALE[..]].concat().join("|");
    let months = GERMAN.months.join("|");
    let p = format!(
        r"\b(?:([Dd](?:er|ie|as)) )?(?:(\d{{1,2}})\.~(und|oder|bis(?: zum)?|[-–])~)?(\d{{1,2}})\.~(?:({nouns})|((?i:{months})))\b"
    );
    rules::pattern(&p, "")
});

/// « 25.12. », « 25.12.24 », « 25.12.2024 » ; aussi un chapitre (« 3.2. ») ou
/// une version (« 3.12.10 »).
static SHORT_DATE: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})\.(\d{1,2})\.(\d{4}\b|\d\d\b)?", ""));

/// Mots devant une date qui finit la phrase ; un autre nom (« Python 3.12. »)
/// y porte un numéro.
const BEFORE_A_DATE: [&str; 28] = [
    "ab",
    "abgabe",
    "am",
    "beginn",
    "bis",
    "datum",
    "dem",
    "den",
    "der",
    "dienstag",
    "donnerstag",
    "ende",
    "freitag",
    "frist",
    "heute",
    "mittwoch",
    "montag",
    "morgen",
    "nach",
    "samstag",
    "seit",
    "sonnabend",
    "sonntag",
    "stand",
    "start",
    "termin",
    "vom",
    "zum",
];

/// Mots après lesquels vient toujours un numéro, un renvoi ou une heure.
const BEFORE_A_NUMBER: [&str; 26] = [
    "abb.",
    "abbildung",
    "abs.",
    "absatz",
    "abschnitt",
    "anhang",
    "art.",
    "artikel",
    "auf",
    "aufgabe",
    "gegen",
    "gemäß",
    "in",
    "kap.",
    "kapitel",
    "laut",
    "nr.",
    "nummer",
    "punkt",
    "s.",
    "siehe",
    "tabelle",
    "um",
    "unter",
    "version",
    "vgl.",
];

/// Le premier de deux jours : « vierundzwanzigsten und ».
fn first_day(day: Option<Match>, link: Option<Match>) -> String {
    let (Some(first), Some(link)) = (day, link) else {
        return String::new();
    };
    let link = match link.as_str() {
        "-" | "–" => "bis",
        word => word,
    };
    format!("{} {link} ", ordinal(first.as_str()))
}

fn ordinal(digits: &str) -> String {
    day(digits.parse().unwrap_or(0))
}

/// Ordinaux, dates sans année et abréviations.
pub(super) fn in_full(text: &str) -> String {
    let mut s = replace(&ORDINAL, &short_dates(text), |c, after| {
        let article = c.get(1).map(|m| m.as_str());
        let (noun, month) = match (c.get(5), c.get(6)) {
            (Some(noun), _) => (noun.as_str(), false),
            (None, month) => (month.map_or("", |m| m.as_str()), true),
        };
        // « Seite 12. Kapitel 3 beginnt » : le nom a son propre numéro.
        let numbered = after.trim_start().starts_with(|c: char| c.is_ascii_digit());
        if !month && article.is_none() && numbered {
            return c[0].to_owned();
        }
        let mut second = ordinal(&c[4]);
        // « der dritte Platz », « die zweite Runde » ; « im dritten ».
        let male = !COUNTED.contains(&noun);
        let nominative = match article {
            Some("der" | "Der") => male,
            Some(_) => true,
            None => false,
        };
        if nominative && c.get(2).is_none() {
            second.pop();
        }
        let article = article.map_or_else(String::new, |a| format!("{a} "));
        let first = first_day(c.get(2), c.get(3));
        format!("{article}{first}{second} {noun}")
    });
    for (re, said) in &*WORDS {
        s = re.replace_all(&s, *said).into_owned();
    }
    s
}

/// « 25.12. » → « 25. Dezember », que la règle des ordinaux lit ; le point
/// d'un chapitre au milieu d'une phrase (« Kapitel 3.1. und 3.2. ») s'en va.
fn short_dates(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    // Ce qu'était le précédent, dont suit le sort celui que « und » lui lie.
    let mut last = None;
    for c in SHORT_DATE.captures_iter(text) {
        let whole = c.get(0).map_or(0..0, |m| m.range());
        let (before, after) = (&text[..whole.start], &text[whole.end..]);
        let between = &text[at..whole.start];
        let year = c.get(3).map(|m| m.as_str());
        let is_date = match year {
            Some(year) if year.len() == 4 => true,
            // « 25.12.24 », pas « 3.12.10 ».
            Some(_) if c[1].len() < 2 || c[2].len() < 2 => false,
            _ => match last {
                Some(before) if linked(between) => before,
                _ => reads_as_a_date(before, &c[1], after),
            },
        };
        // « 192.10.12.24 » : une adresse.
        let digit = |s: &str| s.starts_with(|c: char| c.is_ascii_digit());
        let inside_a_number = before.ends_with('.')
            || digit(after)
            || year.is_some() && after.strip_prefix('.').is_some_and(digit);
        let date =
            rules::day_month(&c[1], &c[2], &GERMAN.months).filter(|_| is_date && !inside_a_number);
        let range = last == Some(true) && date.is_some() && matches!(between.trim(), "-" | "–");
        out.push_str(if range { " bis " } else { between });
        at = whole.end;
        last = Some(date.is_some());
        let Some((d, month)) = date else {
            let inside = after.starts_with(',')
                || after
                    .trim_start_matches([')', ' '])
                    .starts_with(char::is_lowercase);
            out.push_str(if inside {
                c[0].trim_end_matches('.')
            } else {
                &c[0]
            });
            continue;
        };
        out.push_str(&format!("{d}. {month}"));
        match year {
            Some(year) => out.push_str(&format!(" {year}")),
            None if ends_sentence(after, Language::German) => out.push('.'),
            None => {}
        }
    }
    out.push_str(&text[at..]);
    out
}

/// Ce qui sépare deux nombres d'une même liste (« 3.1. und 3.2. », « § 3.1.a
/// und 3.2. »).
fn linked(between: &str) -> bool {
    let words: Vec<&str> = between.split_whitespace().collect();
    words.len() <= 2
        && words
            .last()
            .is_some_and(|w| ["und", "oder", "bis", "zum", ",", "-", "–"].contains(w))
}

/// « 3.2. » après `before` est un jour et un mois, non un chapitre, un renvoi
/// ou une version.
fn reads_as_a_date(before: &str, day: &str, after: &str) -> bool {
    let next = after.trim_start();
    if before.trim().is_empty() {
        // « 3.2. Methoden » : un titre ; « 24.12. Heiligabend » : une date.
        return !next.starts_with(char::is_uppercase) || day.parse().is_ok_and(|day: u8| day > 12);
    }
    let word = before.trim_end().rsplit([' ', '\u{a0}', '(']).next();
    let word = word.unwrap_or_default();
    let lower = word.to_lowercase();
    // « iOS 17.2. », « USB 3.2. ».
    let name = word.chars().skip(1).any(char::is_uppercase);
    if name || word.starts_with('§') || BEFORE_A_NUMBER.contains(&&*lower) {
        return false;
    }
    // Au milieu d'une phrase, le point est celui d'une date.
    let ends = next.is_empty() || next.starts_with(char::is_uppercase);
    !ends
        || BEFORE_A_DATE.contains(&&*lower)
        || word.ends_with([',', ':', ';', '.', '-', '–'])
        || !word.starts_with(char::is_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_numbers() {
        for (n, s) in [
            (0, "null"),
            (1, "eins"),
            (16, "sechzehn"),
            (21, "einundzwanzig"),
            (30, "dreißig"),
            (101, "einhunderteins"),
            (100, "einhundert"),
            (999, "neunhundertneunundneunzig"),
            (1000, "eintausend"),
            (2016, "zweitausendsechzehn"),
            (21_000, "einundzwanzigtausend"),
            (1_000_000, "eine Million"),
            (2_500_000, "zwei Millionen fünfhunderttausend"),
            (3_000_000_000, "drei Milliarden"),
        ] {
            assert_eq!(cardinal(n), s, "{n}");
        }
        assert_eq!(year(1990), "neunzehnhundertneunzig");
        assert_eq!(year(1905), "neunzehnhundertfünf");
        assert_eq!(day(31), "einunddreißigsten");
        assert_eq!(day(3), "dritten");
    }
}
