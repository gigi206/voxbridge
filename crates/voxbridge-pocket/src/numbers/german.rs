//! Allemand : nombres, dates et heures en toutes lettres.

use std::sync::LazyLock;

use regex::{Captures, Match, Regex};

use super::abbreviated::ends_sentence;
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
    let nouns = [&COUNTED[..], &COUNTED_MALE[..], &GERMAN.months[..]]
        .concat()
        .join("|");
    let p = format!(
        r"\b(?:([Dd](?:er|ie|as)) )?(?:(\d{{1,2}})\.~(und|oder|bis(?: zum)?|[-–])~)?(\d{{1,2}})\.~({nouns})\b"
    );
    rules::pattern(&p, "")
});

/// « am 25.12. », « 24. und 25.12. » : l'allemand écrit une date sans son
/// année avec deux points.
static SHORT_DATE: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"(?:\b(\d{1,2})\.~(und|oder|bis(?: zum)?|[-–])~)?\b(\d{1,2})\.(\d{1,2})\.",
        "",
    )
});

/// Ce qui annonce une date de cette forme, sans quoi « 3.12. » est une version
/// ou un chapitre : une préposition, un jour, ou une date déjà lue.
static ANNOUNCED: LazyLock<Regex> = LazyLock::new(|| {
    let p = format!(
        r"(?i)(?:(?:^|[^\p{{L}}])(?:(?:am|vom|zum|ab|seit|den|dem)|(?:montag|dienstag|mittwoch|donnerstag|freitag|samstag|sonnabend|sonntag),?)\s+|(?:^|\p{{L}},?\s+)bis\s+|(?:{})\s*(?:und|oder|bis|bis\s+zum|[,–-])\s*)$",
        GERMAN.months.join("|")
    );
    Regex::new(&p).expect("expression valide")
});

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
    let mut s = short_dates(text);
    s = ORDINAL
        .replace_all(&s, |c: &Captures| {
            let mut second = ordinal(&c[4]);
            let article = c.get(1).map(|m| m.as_str());
            // « der dritte Platz », « die zweite Runde » ; « im dritten ».
            let male = !COUNTED.contains(&&c[5]);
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
            format!("{article}{first}{second} {}", &c[5])
        })
        .into_owned();
    for (re, said) in &*WORDS {
        s = re.replace_all(&s, *said).into_owned();
    }
    s
}

fn short_dates(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for c in SHORT_DATE.captures_iter(text) {
        let whole = c.get(0).map_or(0..0, |m| m.range());
        let after = &text[whole.end..];
        out.push_str(&text[at..whole.start]);
        at = whole.end;
        let date = rules::day_month(&c[3], &c[4], &GERMAN.months)
            .filter(|_| !after.starts_with(|c: char| c.is_ascii_digit()))
            .filter(|_| ANNOUNCED.is_match(&out));
        let Some((d, month)) = date else {
            // « Kapitel 3.1. und 3.2. » : ce point ne finit pas la phrase.
            let inside = after
                .trim_start_matches([')', ' '])
                .starts_with(char::is_lowercase);
            out.push_str(if inside {
                c[0].trim_end_matches('.')
            } else {
                &c[0]
            });
            continue;
        };
        out.push_str(&first_day(c.get(1), c.get(2)));
        out.push_str(&plain_date(&day(d), month, ""));
        if ends_sentence(after, Language::German) {
            out.push('.');
        }
    }
    out.push_str(&text[at..]);
    out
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
