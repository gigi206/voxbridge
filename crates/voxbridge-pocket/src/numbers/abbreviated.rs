//! Écritures abrégées, remises en mots avant les règles communes : échelles
//! (« 5 Mio. »), unités (« 50 m² »), heures (« 14h30 »), jours et mois.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::{Tongue, is_one, time, tongue};
use crate::Language;
use crate::rules::{self, SIGN};

/// Unité : son abrégé, une, plusieurs.
pub(super) type Unit = (&'static str, &'static str, &'static str);

/// Ce qui remplace chaque expression trouvée, d'après ce qui la suit.
fn replace(re: &Regex, text: &str, write: impl Fn(&Captures, &str) -> String) -> String {
    re.replace_all(text, |c: &Captures| {
        let end = c.get(0).map_or(0, |m| m.end());
        write(c, &text[end..])
    })
    .into_owned()
}

/// Mots par lesquels une phrase allemande commence souvent ; tous les noms y
/// ont une majuscule, qui ne prouve donc rien.
const GERMAN_OPENERS: [&str; 34] = [
    "Aber", "Als", "Am", "Auch", "Auf", "Bei", "Da", "Danach", "Dann", "Das", "Der", "Deshalb",
    "Die", "Dies", "Diese", "Dort", "Ein", "Eine", "Er", "Es", "Heute", "Hier", "Ich", "Im", "In",
    "Jetzt", "Mit", "Nach", "Sie", "So", "Und", "Was", "Wenn", "Wir",
];

/// Le point d'un abrégé, suivi de `after`, finit aussi la phrase.
pub(super) fn ends_sentence(after: &str, language: Language) -> bool {
    let next = after.trim_start();
    if next.is_empty() {
        return true;
    }
    if next.len() == after.len() || next.starts_with("US$") || next.starts_with("R$") {
        return false;
    }
    if language == Language::German {
        let word = next.split(|c: char| !c.is_alphabetic()).next();
        word.is_some_and(|w| GERMAN_OPENERS.contains(&w))
    } else {
        next.starts_with(char::is_uppercase)
    }
}

/// Échelles abrégées de la presse : (langue, abrégé, un, plusieurs).
const SCALES: [(Language, &str, &str, &str); 6] = [
    (Language::German, "Mio", "Million", "Millionen"),
    (Language::German, "Mrd", "Milliarde", "Milliarden"),
    (Language::Italian, "mln", "milione", "milioni"),
    (Language::Italian, "mld", "miliardo", "miliardi"),
    (Language::Dutch, "mln", "miljoen", "miljoen"),
    (Language::Dutch, "mld", "miljard", "miljard"),
];

static SCALE_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    SCALES
        .iter()
        .map(|(_, short, ..)| rules::pattern(&format!(r"\b<N>~{short}\b(\.)?"), NUMBER))
        .collect()
});

const NUMBER: &str = r"(\d+(?:[.,]\d+)?)";

/// « 5 Mio. € » : l'échelle écrite, les règles de monnaie la suivent.
fn scales(text: String, language: Language) -> String {
    let mut s = text;
    for ((_, _, one, many), re) in SCALES
        .iter()
        .zip(SCALE_PATTERNS.iter())
        .filter(|((l, ..), _)| *l == language)
    {
        s = replace(re, &s, |c, after| {
            let word = if is_one(&c[1]) { one } else { many };
            let dot = if c.get(2).is_some() && ends_sentence(after, language) {
                "."
            } else {
                ""
            };
            format!("{} {word}{dot}", &c[1])
        });
    }
    s
}

/// « 14h30 », « 14 h 30 » et, au néerlandais, « 14u30 ».
static HOURS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})~[hu]~([0-5]\d)\b", ""));

/// « 50 m2 » : écrit « 50 m² ».
static POWERS: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(\d~|/)(k?m)([23])\b", ""));

/// Expressions des unités d'une langue : après un montant (« 12 €/m² »), puis
/// après un nombre, seule ou suivie d'une autre (« 5 km/Tag »).
pub(super) struct Units {
    units: &'static [Unit],
    price: Regex,
    measure: Regex,
}

impl Units {
    pub(super) fn new(units: &'static [Unit]) -> Self {
        // Les plus longues d'abord : « km/h » avant « km ».
        let mut names: Vec<&str> = units.iter().map(|(short, ..)| *short).collect();
        names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        let names = names.join("|");
        Self {
            units,
            price: rules::pattern(
                &format!(r"((?:{SIGN})~\d[\d.,]*|\d~(?:{SIGN}))/({names})"),
                "",
            ),
            measure: rules::pattern(
                &format!(r"\b(\d(?:[\d.,]*\d)?)~({names})(?:/(\p{{L}}{{2,}}|{names}))?"),
                "",
            ),
        }
    }

    fn name(&self, short: &str, one: bool) -> Option<&'static str> {
        let (_, single, many) = self.units.iter().find(|(s, ..)| *s == short)?;
        Some(if one { single } else { many })
    }

    /// « 50 m² » → « 50 Quadratmeter », « 12 €/m² » → « 12 € pro
    /// Quadratmeter » (`per`).
    pub(super) fn in_full(&self, text: &str, per: &str) -> String {
        let s = replace(&POWERS, text, |c, _| {
            let power = if &c[3] == "2" { "²" } else { "³" };
            format!("{}{}{power}", &c[1], &c[2])
        });
        let s = replace(&self.price, &s, |c, after| {
            match self
                .name(&c[2], true)
                .filter(|_| stands_alone(&c[2], after))
            {
                Some(unit) => format!("{} {per} {unit}", &c[1]),
                None => c[0].to_owned(),
            }
        });
        self.measure
            .replace_all(&s, |c: &Captures| {
                let whole = c.get(0).map_or(0..0, |m| m.range());
                // « 15:30 h » est une heure.
                let clock = s[..whole.start].ends_with(':');
                let Some(unit) = self
                    .name(&c[2], is_one(&c[1]))
                    .filter(|_| !clock && stands_alone(&c[2], &s[whole.end..]))
                else {
                    return c[0].to_owned();
                };
                let by = c.get(3).map_or_else(String::new, |m| {
                    let other = self.name(m.as_str(), true).unwrap_or(m.as_str());
                    format!(" {per} {other}")
                });
                format!("{} {unit}{by}", &c[1])
            })
            .into_owned()
    }
}

/// L'unité finit là : pas une lettre de plus, ni un mot que cette lettre
/// commence (« 5 l'anno », « 5 s-Bahn »).
fn stands_alone(unit: &str, after: &str) -> bool {
    let mut next = after.chars();
    match next.next() {
        Some('\'' | '’' | '-' | '‐' | '‑') => {
            unit.len() > 1 || !next.next().is_some_and(char::is_alphabetic)
        }
        Some(c) => !c.is_alphanumeric() && !matches!(c, '²' | '³' | '/'),
        None => true,
    }
}

/// Expressions propres à une langue.
struct Patterns {
    units: Units,
    /// « 12,50 Euro » : un prix, sa monnaie écrite.
    price: Regex,
    /// « 31. Januar » (de), « 1 gennaio » (it), « 1 de enero » (es, pt),
    /// « 31 januari » (nl).
    day_month: Option<Regex>,
    /// « alle 14.30 » : l'heure au point de l'italien.
    dotted_hour: Option<Regex>,
    /// « el 3/4 » : un jour et un mois, après le mot qui les annonce.
    slashed_day: Option<Regex>,
}

/// Monnaies que chaque langue écrit aussi en toutes lettres, avec leur signe.
fn currencies(t: &Tongue) -> [(&'static str, (&'static str, &'static str)); 4] {
    [
        ("€", t.euro),
        ("$", t.dollar),
        ("R$", t.real),
        ("£", t.pound),
    ]
}

static PATTERNS: LazyLock<HashMap<Language, Patterns>> = LazyLock::new(|| {
    Language::ALL
        .into_iter()
        .filter(|l| !matches!(l, Language::English | Language::French))
        .map(|language| {
            let t = tongue(language);
            let months = t.months.join("|");
            let day_month = match language {
                Language::Spanish | Language::Portuguese => Some(r"(\d{1,2})[º°]?~de~"),
                Language::Italian | Language::Dutch => Some(r"(\d{1,2})[º°]?~"),
                // Un ordinal : dans son fichier.
                _ => None,
            };
            let announced = match language {
                Language::Spanish => Some("el|del|al|día"),
                Language::Italian => Some("il|dal|al|del|giorno"),
                Language::Portuguese => Some("dia|em|até"),
                _ => None,
            };
            let patterns = Patterns {
                units: Units::new(t.units),
                price: rules::pattern(
                    &format!(r"(\d[.,]\d\d~)({})\b", {
                        let names = currencies(t).map(|(_, (one, many))| format!("{many}|{one}"));
                        names.join("|")
                    }),
                    "",
                ),
                day_month: day_month
                    .map(|p| rules::pattern(&format!(r"(?i)\b{p}({months})\b"), "")),
                dotted_hour: (language == Language::Italian).then(|| {
                    rules::pattern(r"(?i)\b(alle|dalle|ore|le)~(\d{1,2})\.([0-5]\d)\b", "")
                }),
                slashed_day: announced.map(|words| {
                    rules::pattern(
                        &format!(r"(?i)\b({words}) (\d{{1,2}})/(\d{{1,2}})\b(~d\p{{L}}*\b)?"),
                        "",
                    )
                }),
            };
            (language, patterns)
        })
        .collect()
});

/// Toutes les écritures abrégées de `text` ; les nombres restent, sauf ceux
/// d'une heure ou d'une date.
pub(super) fn in_full(text: &str, language: Language, t: &Tongue) -> String {
    let mut s = scales(text.to_owned(), language);
    s = replace(&HOURS, &s, |c, _| time(t, &c[1], &c[2]));
    let Some(patterns) = PATTERNS.get(&language) else {
        return s;
    };
    if let Some(re) = &patterns.dotted_hour {
        s = replace(re, &s, |c, _| {
            format!("{} {}", &c[1], time(t, &c[2], &c[3]))
        });
    }
    s = patterns.units.in_full(&s, t.per);
    s = replace(&patterns.price, &s, |c, _| {
        let sign = currencies(t)
            .into_iter()
            .find(|(_, (one, many))| *one == &c[2] || *many == &c[2]);
        format!("{}{}", &c[1], sign.map_or(&c[2], |(sign, _)| sign))
    });
    if let Some(re) = &patterns.day_month {
        s = replace(re, &s, |c, _| {
            let day = (t.day)(c[1].parse().unwrap_or(0));
            (t.date)(&day, &c[2], "")
        });
    }
    if let Some(re) = &patterns.slashed_day {
        s = replace(re, &s, |c, after| {
            // « el 3/4 de la población » est une fraction, « el 3/4/2020 » a
            // sa règle.
            let fraction = c.get(4).is_some() && rules::fraction(&c[2], &c[3]).is_some();
            let date = rules::day_month(&c[2], &c[3], &t.months)
                .filter(|_| !fraction && !after.starts_with('/'));
            date.map_or_else(
                || c[0].to_owned(),
                |(day, month)| {
                    let tail = c.get(4).map_or("", |m| m.as_str());
                    format!("{} {}{tail}", &c[1], (t.date)(&(t.day)(day), month, ""))
                },
            )
        });
    }
    s
}
