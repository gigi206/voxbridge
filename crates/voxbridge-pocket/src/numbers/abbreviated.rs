//! Écritures abrégées, remises en mots avant les règles communes : échelles
//! (« 5 Mio. »), unités (« 50 m² »), heures (« 14h30 »), jours et mois.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::{Tongue, is_one, time, tongue};
use crate::Language;
use crate::rules::{self, SIGN, ends_sentence, first_word, replace, then_a_capital};

/// Unité : son abrégé, une, plusieurs.
pub(super) type Unit = (&'static str, &'static str, &'static str);

/// Échelles abrégées de la presse, et durées qu'un point abrège de même :
/// (langue, abrégé, un, plusieurs).
const SCALES: [(Language, &str, &str, &str); 10] = [
    (Language::German, "Mio", "Million", "Millionen"),
    (Language::German, "Mrd", "Milliarde", "Milliarden"),
    (Language::German, "Tsd", "Tausend", "Tausend"),
    (Language::German, "Std", "Stunde", "Stunden"),
    (Language::German, "Min", "Minute", "Minuten"),
    (Language::German, "Sek", "Sekunde", "Sekunden"),
    (Language::Italian, "mln", "milione", "milioni"),
    (Language::Italian, "mld", "miliardo", "miliardi"),
    (Language::Dutch, "mln", "miljoen", "miljoen"),
    (Language::Dutch, "mld", "miljard", "miljard"),
];

/// Durées allemandes de [`SCALES`].
const DURATIONS: [&str; 3] = ["Std", "Min", "Sek"];

/// Un nom allemand qu'une durée mesure, à ses dernières lettres.
fn lasts(noun: &str) -> bool {
    const ENDS: [&str; 10] = [
        "arbeit",
        "fahrt",
        "flug",
        "pause",
        "ruhe",
        "training",
        "ung",
        "unterricht",
        "weg",
        "zeit",
    ];
    let noun = noun.to_lowercase();
    ENDS.iter().any(|end| noun.ends_with(end))
}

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
    for ((_, short, one, many), re) in SCALES
        .iter()
        .zip(SCALE_PATTERNS.iter())
        .filter(|((l, ..), _)| *l == language)
    {
        s = replace(re, &s, |c, after| {
            let word = if is_one(&c[1]) { one } else { many };
            // « 20 Min. Verspätung », mais « 20 Min. Anschließend abkühlen ».
            let ends = match DURATIONS.contains(short) {
                true => then_a_capital(after) && !lasts(first_word(after)),
                false => ends_sentence(after, language),
            };
            let dot = if c.get(2).is_some() && ends { "." } else { "" };
            format!("{} {word}{dot}", &c[1])
        });
    }
    s
}

/// « 14h30 », « 14 h 30 » et, au néerlandais, « 14u30 » ; « 2 h 30 min » est
/// une durée.
static HOURS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})~([hu])~([0-5]\d)(\b|min)", ""));

/// « all'1 » : une heure. « Dall'1 al 5 maggio » : non.
static ONE_O_CLOCK: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"\b([aA]ll)['’]1\b", ""));

/// Ce qui suit « all'1 » quand ce n'est pas une heure : « all'1% »,
/// « all'1,5 », « all'1-0 », « all'1:30 » (sa règle la lit).
static NOT_AN_HOUR: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"^(?:~[%°]|[.,:/–-]\d|~per (?:cento|mille)\b)", ""));

/// « l'1 maggio » : « il primo maggio » ; l'article et la préposition qu'il
/// a, puis le mois.
static FIRST_OF_THE_MONTH: LazyLock<Regex> = LazyLock::new(|| {
    let months = tongue(Language::Italian).months.join("|");
    rules::pattern(
        &format!(r"\b(?:([lL])|([dD]e|[aA]|[dD]a|[nN]e|[sS]u)ll)['’]1[º°]? ({months})\b"),
        "",
    )
});

/// « 50 m2 » : écrit « 50 m² ».
static POWERS: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(\d~|/)([kcm]?m)([23])\b", ""));

/// « el precio por m² » : l'unité seule, pas la fin de « cm² ».
static ALONE: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(^|[^\p{L}])([kcm]?m[²³])", ""));

/// « ha », entre `number` et `after`, compte des hectares ; sinon, le verbe
/// avoir (« El artículo 5 ha cambiado », « Nel 2024 ha vinto »). `before` : ce
/// qui précède le nombre.
fn counts_hectares(before: &str, number: &str, after: &str) -> bool {
    /// Ce qui annonce une mesure (« un terreno di 5 ha in collina »).
    const MEASURED: [&str; 21] = [
        "casi", "circa", "con", "da", "de", "di", "hasta", "mide", "misura", "más", "ogni",
        "oltre", "per", "più", "quasi", "sobre", "son", "sono", "su", "tiene", "unas",
    ];
    let next = after.trim_start();
    if next.is_empty() || next.starts_with(['.', ')']) {
        return true;
    }
    // « Nel 2024 ha in programma un tour ».
    if number.len() == 4 && ["19", "20"].iter().any(|c| number.starts_with(c)) {
        return false;
    }
    let mut words = after.split_whitespace();
    let next = words.next().unwrap_or_default();
    let then = words.next().unwrap_or_default();
    // « 5 ha y 10 ha ».
    let counted = then.starts_with(|c: char| c.is_ascii_digit());
    let then = then.trim_end_matches(|c: char| !c.is_alphabetic());
    let announced = before.split_whitespace().next_back().unwrap_or_default();
    match next {
        // « ha de cambiar », mais « 5 ha de olivar ».
        "de" => {
            let verb = ["ar", "er", "ir", "se"]
                .iter()
                .any(|end| then.ends_with(end));
            !verb || ["olivar", "palmar", "pinar"].contains(&then)
        }
        // « ha di nuovo vinto ».
        "di" => ![
            "certo", "fatto", "meglio", "nuovo", "più", "recente", "solito",
        ]
        .contains(&then),
        "aprox." | "totales" | "totali" => true,
        "e" | "o" | "y" if counted => true,
        next if next.starts_with("cultivad") || next.starts_with("coltivat") => true,
        // « L'articolo 5 ha per oggetto », « 5 ha, tutti in collina ».
        "circa" | "con" | "e" | "en" | "in" | "o" | "para" | "per" | "y" => {
            MEASURED.contains(&&*announced.to_lowercase())
        }
        next => {
            !next.starts_with(char::is_alphanumeric)
                && MEASURED.contains(&&*announced.to_lowercase())
        }
    }
}

/// « 100 km/hora » : écrit « 100 km/h ».
static SPEEDS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d~km)/(?:Stunde|Std|hora|hour|ora|uur)\b", ""));

/// « 6 l/100 km ».
static CONSUMPTIONS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d~(?:l|kWh))/(100~km)\b", ""));

/// Expressions des unités d'une langue : après un montant (« 12 €/m² »), puis
/// après un nombre, seule ou suivie d'une autre (« 5 km/Tag »).
pub(super) struct Units {
    units: &'static [Unit],
    price: Regex,
    measure: Regex,
    /// « ha » y est aussi un verbe (espagnol, italien).
    has: bool,
}

impl Units {
    pub(super) fn new(units: &'static [Unit], language: Language) -> Self {
        // Les plus longues d'abord : « km/h » avant « km ».
        let mut names: Vec<&str> = units.iter().map(|(short, ..)| *short).collect();
        names.sort_by_key(|n| std::cmp::Reverse(n.len()));
        let names = names.join("|");
        Self {
            units,
            has: matches!(language, Language::Spanish | Language::Italian),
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
    /// Quadratmeter » (`per`), « 3/4 l » → « 3/4 de litro » (`of`).
    pub(super) fn in_full(&self, text: &str, per: &str, of: &str) -> String {
        let s = replace(&POWERS, text, |c, _| {
            let power = if &c[3] == "2" { "²" } else { "³" };
            format!("{}{}{power}", &c[1], &c[2])
        });
        let s = SPEEDS.replace_all(&s, "${1}/h");
        let s = CONSUMPTIONS.replace_all(&s, |c: &Captures| format!("{} {per} {}", &c[1], &c[2]));
        let s = replace(&self.price, &s, |c, after| {
            match self
                .name(&c[2], true)
                .filter(|_| stands_alone(&c[2], after))
            {
                Some(unit) => format!("{} {per} {unit}", &c[1]),
                None => c[0].to_owned(),
            }
        });
        let s = self.measure.replace_all(&s, |c: &Captures| {
            let whole = c.get(0).map_or(0..0, |m| m.range());
            let before = &s[..whole.start];
            // « 15:30 h » est une heure.
            let clock = before.ends_with(':');
            let part = part_of_one(before, &c[1]);
            let after = &s[whole.end..];
            let verb = &c[2] == "ha" && self.has && !counts_hectares(before, &c[1], after);
            let Some(unit) = self
                .name(&c[2], is_one(&c[1]) || part.is_some())
                .filter(|_| !clock && !verb && stands_alone(&c[2], after))
            else {
                return c[0].to_owned();
            };
            let by = c.get(3).map_or_else(String::new, |m| {
                let other = self.name(m.as_str(), true).unwrap_or(m.as_str());
                format!(" {per} {other}")
            });
            // « medio litro », mais « tres cuartos de litro ».
            let of = if part.is_some_and(|p| p != '½') {
                of
            } else {
                ""
            };
            format!("{}{of} {unit}{by}", &c[1])
        });
        ALONE
            .replace_all(&s, |c: &Captures| {
                format!("{}{}", &c[1], self.name(&c[2], true).unwrap_or(&c[2]))
            })
            .into_owned()
    }
}

/// « 1/2 », `before` finissant sur « 1/ » : moins d'un, donc au singulier ;
/// « 2 1/2 » reste au pluriel.
fn part_of_one(before: &str, whole: &str) -> Option<char> {
    let part = before.strip_suffix('/')?;
    let start = part.len().checked_sub(1)?;
    let alone = |s: &str| {
        !s.trim_end()
            .ends_with(|c: char| c.is_ascii_digit() || c == '/')
    };
    alone(part.get(..start)?).then(|| rules::fraction(&part[start..], whole))?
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
    /// « alle 14.30 », « a las 14.30 h » : l'heure au point.
    dotted_hour: Option<Regex>,
    slashed_day: Option<SlashedDay>,
    /// « 21e », « 1er », « 2a » : le nombre, puis sa terminaison.
    ordinal: Option<Regex>,
}

/// « el 3/4 » : un jour et un mois, après le mot qui les annonce, ou une
/// fraction (« el 3/4 de la población »).
struct SlashedDay {
    day: Regex,
    /// Ce qui ne suit qu'une date : une année, une heure.
    then_when: Regex,
    /// Ce qui suit une fraction courante (« 3/4 de litro »).
    of: Regex,
}

impl SlashedDay {
    fn new(language: Language) -> Option<Self> {
        let (announced, then_when, of) = match language {
            Language::Spanish => (
                "el|del|al|día",
                r"(?:de|del) \d{4}\b|(?:a|desde|sobre|hacia|hasta) las? \d|de(?:sde)? \d{1,2}(?:[:.]\d\d)?~(?:h\b|a \d)",
                r"del?\b",
            ),
            Language::Italian => (
                "il|dal|al|del|giorno",
                r"del? \d{4}\b|(?:alle|dalle|ore) \d|all['’]1\b",
                r"(?:di|del|dello|della|dei|degli|delle|d['’]|dell['’])",
            ),
            Language::Portuguese => (
                "dia|em|até",
                r"de \d{4}\b|às \d|das \d{1,2}(?:[:.h]\d\d|~h\b| às\b)",
                r"d(?:e|[oa]s?)\b",
            ),
            Language::Dutch => ("op|vanaf|sinds", r"om \d", r"van\b"),
            _ => return None,
        };
        Some(Self {
            day: rules::pattern(
                &format!(r"(?i)\b({announced}) (\d{{1,2}})/(\d{{1,2}})\b"),
                "",
            ),
            then_when: rules::pattern(&format!("^,?~(?:{then_when})"), ""),
            of: rules::pattern(&format!("^~{of}"), ""),
        })
    }

    /// `c`, suivi de `after`, est une fraction, non un jour et un mois.
    fn is_a_part(&self, t: &Tongue, c: &Captures, after: &str) -> bool {
        let word = c[1].to_lowercase();
        if ["día", "dia", "giorno"].contains(&&*word) || self.then_when.is_match(after) {
            return false;
        }
        if rules::fraction(&c[2], &c[3]).is_none() {
            // « em 1/5 dos casos », mais « el 1/5 de cada año ».
            return OF_THE.is_match(after)
                && super::part_of_a_whole(t, &c[2], &c[3], after).is_some();
        }
        word == "em"
            || self.of.is_match(after)
            || after.trim_start().starts_with(t.percent)
            || followed_by_a_unit(t, after)
    }
}

static OF_THE: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(&format!("^(?:{})", rules::OF_THE), ""));

/// « el 1/2 litro », « sinds 3/4 jaar » ; « il 3/4 secondo il programma » : « selon », pas une
/// seconde.
fn followed_by_a_unit(t: &Tongue, after: &str) -> bool {
    let word = first_word(after);
    let rest = after.trim_start().get(word.len()..).unwrap_or_default();
    let more = rest.trim_start().starts_with(char::is_alphabetic);
    let unit = |(short, one, many): &Unit| {
        let named = [one, many]
            .iter()
            .any(|name| name.split(' ').next() == Some(word));
        named && !(*short == "s" && more)
    };
    let period = [
        "anno", "ano", "año", "dag", "eeuw", "jaar", "maand", "mijl", "secolo", "siglo", "século",
        "week",
    ];
    !word.is_empty() && (period.contains(&word) || t.units.iter().any(unit))
}

/// Monnaies que chaque langue écrit aussi en toutes lettres, avec leur signe ;
/// la livre, seulement où elle n'est pas aussi un poids (« 2,50 libras de
/// carne »).
fn currencies(t: &Tongue) -> Vec<(&'static str, (&'static str, &'static str))> {
    let mut all = vec![("€", t.euro), ("$", t.dollar), ("R$", t.real)];
    if t.pound.0 == "sterlina" {
        all.push(("£", t.pound));
    }
    all
}

/// « 3,25 dólares canadienses » : la monnaie ne se dit pas au milieu.
const NATIONAL: [&str; 6] = [
    "american",
    "australian",
    "canad",
    "estadounid",
    "neozel",
    "statunit",
];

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
            let ordinal = match language {
                Language::Dutch => Some("ste|de|e"),
                Language::Spanish => Some("er|[rtdmvn]?[oa]"),
                Language::Italian | Language::Portuguese => Some("[oa]"),
                _ => None,
            };
            let before_an_hour = match language {
                Language::Italian => Some("alle|dalle|ore|le"),
                Language::Spanish => Some("(?:a|de|desde|hasta|sobre) las"),
                _ => None,
            };
            let patterns = Patterns {
                units: Units::new(t.units, language),
                price: rules::pattern(
                    &format!(r"(\d[.,]\d\d~)({})\b", {
                        let names: Vec<String> = currencies(t)
                            .iter()
                            .map(|(_, (one, many))| format!("{many}|{one}"))
                            .collect();
                        names.join("|")
                    }),
                    "",
                ),
                day_month: day_month
                    .map(|p| rules::pattern(&format!(r"(?i)\b{p}({months})\b"), "")),
                dotted_hour: before_an_hour.map(|words| {
                    let p = format!(r"(?i)\b({words})~(\d{{1,2}})\.([0-5]\d)(?:~h)?\b");
                    rules::pattern(&p, "")
                }),
                slashed_day: SlashedDay::new(language),
                ordinal: ordinal
                    .map(|end| rules::pattern(&format!(r"\b(\d{{1,15}})({end})\b"), "")),
            };
            (language, patterns)
        })
        .collect()
});

/// Toutes les écritures abrégées de `text` ; les nombres restent, sauf ceux
/// d'une heure ou d'une date.
pub(super) fn in_full(text: &str, language: Language, t: &Tongue) -> String {
    let mut s = scales(text.to_owned(), language);
    s = replace(&HOURS, &s, |c, after| {
        let next = first_word(after).to_lowercase();
        if &c[4] == "min" || next == "min" || next.starts_with("minu") {
            format!("{} {} {}{}", &c[1], &c[2], &c[3], &c[4])
        } else {
            time(t, &c[1], &c[3])
        }
    });
    let Some(patterns) = PATTERNS.get(&language) else {
        return s;
    };
    if let Some(re) = &patterns.dotted_hour {
        s = replace(re, &s, |c, _| {
            format!("{} {}", &c[1], time(t, &c[2], &c[3]))
        });
    }
    s = patterns.units.in_full(&s, t.per, t.of);
    if language == Language::Italian {
        s = replace(&FIRST_OF_THE_MONTH, &s, |c, _| {
            let the = match (c.get(1), c.get(2)) {
                (Some(l), _) if l.as_str() == "L" => "Il".to_owned(),
                (Some(_), _) => "il".to_owned(),
                (None, of) => format!("{}l", of.map_or("", |m| m.as_str())),
            };
            format!("{the} 1 {}", &c[3])
        });
    }
    s = replace(&patterns.price, &s, |c, after| {
        let national = NATIONAL.iter().any(|n| after.trim_start().starts_with(n));
        let sign = currencies(t)
            .into_iter()
            .find(|(_, (one, many))| *one == &c[2] || *many == &c[2])
            .filter(|_| !national);
        format!("{}{}", &c[1], sign.map_or(&c[2], |(sign, _)| sign))
    });
    if let Some(re) = &patterns.day_month {
        s = replace(re, &s, |c, _| {
            let day = (t.day)(c[1].parse().unwrap_or(0));
            (t.date)(&day, &c[2], "")
        });
    }
    if language == Language::Italian {
        s = replace(&ONE_O_CLOCK, &s, |c, after| {
            match NOT_AN_HOUR.is_match(after) {
                true => c[0].to_owned(),
                false => format!("{}'una", &c[1]),
            }
        });
    }
    if let Some(slashed) = &patterns.slashed_day {
        s = replace(&slashed.day, &s, |c, after| {
            // « el 3/4/2020 » a sa règle.
            let part = after.starts_with('/') || slashed.is_a_part(t, c, after);
            let date = rules::day_month(&c[2], &c[3], &t.months).filter(|_| !part);
            date.map_or_else(
                || c[0].to_owned(),
                |(day, month)| format!("{} {}", &c[1], (t.date)(&(t.day)(day), month, "")),
            )
        });
    }
    if let Some((re, ordinal)) = patterns.ordinal.as_ref().zip(t.ordinal) {
        s = replace(re, &s, |c, after| {
            let n = c[1].parse().unwrap_or(0);
            let end = &c[2];
            // « 12a » d'une adresse ; en néerlandais, tous. « [0-9a-z] ».
            let dutch = language == Language::Dutch;
            if n == 0 || !dutch && (n > 10 || after.starts_with('-')) {
                return c[0].to_owned();
            }
            let said = ordinal(n, end.ends_with('a'));
            // « 1er piso » : « primer ».
            match said.strip_suffix('o') {
                Some(short) if end == "er" => short.to_owned(),
                _ => said,
            }
        });
    }
    s
}
