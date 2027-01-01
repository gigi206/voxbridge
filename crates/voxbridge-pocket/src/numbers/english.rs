//! Anglais : nombres, dates et heures en toutes lettres. Sa voix lit les
//! chiffres, mais s'y trompe : « page 208 » dit « twenty-eight », « 10000 »
//! « one thousand », « 7:00 » « seven thousand » (retranscrits par deux moteurs
//! le 2026-12-26 ; les mêmes en lettres sont justes).
//!
//! Ce qui n'est qu'à lui est écrit ici ; le reste suit les règles communes, une
//! fois ses séparateurs mis à leur façon ([`separators`]).

use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::abbreviated::Units;
use super::{Tongue, Unit, currency, date, digits_one_by_one, part_of_a_whole};
use crate::Language;
use crate::rules::{self, SIGN, apart, first_word, replace};

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];
const SCALES: [(u64, &str); 5] = [
    (1_000_000_000_000, " trillion"),
    (1_000_000_000, " billion"),
    (1_000_000, " million"),
    (1_000, " thousand"),
    (1, ""),
];

/// Un mot d'un nombre écrit en toutes lettres.
pub(crate) fn counts(word: &str) -> bool {
    ONES.contains(&word)
        || TENS.contains(&word)
        || ["hundred", "point"].contains(&word)
        || SCALES.iter().any(|(_, scale)| scale.trim_start() == word)
}

fn below_1000(n: u64) -> String {
    let (h, r) = ((n / 100) as usize, (n % 100) as usize);
    let rest = match (r / 10, r % 10) {
        (0 | 1, _) => ONES[r].to_owned(),
        (ten, 0) => TENS[ten].to_owned(),
        (ten, one) => format!("{}-{}", TENS[ten], ONES[one]),
    };
    match (h, r) {
        (0, _) => rest,
        (_, 0) => format!("{} hundred", ONES[h]),
        _ => format!("{} hundred {rest}", ONES[h]),
    }
}

fn cardinal(n: u64) -> String {
    let said: Vec<String> = SCALES
        .iter()
        .map(|&(size, name)| (n / size % 1000, name))
        .filter(|&(count, _)| count > 0)
        .map(|(count, name)| format!("{}{name}", below_1000(count)))
        .collect();
    match said.is_empty() {
        true => ONES[0].to_owned(),
        false => said.join(" "),
    }
}

/// « nineteen oh five », « twenty sixteen », mais « two thousand eight ».
fn year(n: u64) -> String {
    let (century, rest) = (n / 100, n % 100);
    match (n, rest) {
        (1010..2000 | 2010..2100, 0) => format!("{} hundred", cardinal(century)),
        (1010..2000 | 2010..2100, _) => format!("{} {}", cardinal(century), after_a_number(rest)),
        _ => cardinal(n),
    }
}

/// Deux chiffres après un autre nombre : « oh five », « thirty ».
fn after_a_number(n: u64) -> String {
    let oh = if n < 10 { "oh " } else { "" };
    format!("{oh}{}", cardinal(n))
}

/// Le dernier mot d'un nombre, changé par `change` (« twenty-first »,
/// « nineteen nineties »).
fn last_word(words: &str, change: impl Fn(&str) -> String) -> String {
    let start = words.rfind([' ', '-']).map_or(0, |i| i + 1);
    format!("{}{}", &words[..start], change(&words[start..]))
}

fn ordinal(n: u64, _female: bool) -> String {
    last_word(&cardinal(n), |last| match last {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        _ => match last.strip_suffix('y') {
            Some(ten) => format!("{ten}ieth"),
            None => format!("{last}th"),
        },
    })
}

/// « 1990s », « 747s ».
fn plural(n: u64) -> String {
    last_word(&year(n), |last| match last.strip_suffix('y') {
        Some(ten) => format!("{ten}ies"),
        None if last == "six" => "sixes".into(),
        None => format!("{last}s"),
    })
}

fn time(h: u64, m: u64) -> String {
    match (h, m) {
        (0, 0) => "midnight".into(),
        (1..=12, 0) => format!("{} o'clock", cardinal(h)),
        (_, 0) => format!("{} hundred", cardinal(h)),
        _ => format!("{} {}", cardinal(h), after_a_number(m)),
    }
}

/// Unités : « ² » et « / » se perdraient. Les lettres seules (« 5 m ») disent
/// aussi autre chose.
const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "kilometer per hour", "kilometers per hour"),
    ("m/s", "meter per second", "meters per second"),
    ("km²", "square kilometer", "square kilometers"),
    ("m²", "square meter", "square meters"),
    ("m³", "cubic meter", "cubic meters"),
    ("cm²", "square centimeter", "square centimeters"),
    ("mm²", "square millimeter", "square millimeters"),
    ("km³", "cubic kilometer", "cubic kilometers"),
    ("cm³", "cubic centimeter", "cubic centimeters"),
    ("mm³", "cubic millimeter", "cubic millimeters"),
    ("km", "kilometer", "kilometers"),
    ("cm", "centimeter", "centimeters"),
    ("mm", "millimeter", "millimeters"),
    ("kg", "kilogram", "kilograms"),
    ("ml", "milliliter", "milliliters"),
    ("min", "minute", "minutes"),
];
static UNITS: LazyLock<Units> = LazyLock::new(|| Units::new(UNITS_OF_MEASURE, Language::English));

pub(super) static ENGLISH: Tongue = Tongue {
    cardinal,
    year,
    day: |n| ordinal(n, false),
    date: |day, month, year| format!("{month} {day}, {year}"),
    time,
    ordinal: Some(ordinal),
    counted: |_, _| None,
    of: "",
    male: &[],
    female: &[],
    pound_female: false,
    decimal: "point",
    percent: "percent",
    minus: "minus",
    range: "to",
    degree: ("degree", "degrees"),
    euro: ("euro", "euros"),
    dollar: ("dollar", "dollars"),
    real: ("real", "reais"),
    pound: ("pound", "pounds"),
    yen: ("yen", "yen"),
    plus: "plus",
    equals: "equals",
    per: "per",
    cents: "",
    fractions: [
        [
            "one half",
            "one quarter",
            "three quarters",
            "one third",
            "two thirds",
        ],
        [
            "and a half",
            "and a quarter",
            "and three quarters",
            "and a third",
            "and two thirds",
        ],
    ],
    half_female: ["one half", "and a half"],
    elides: false,
    parts: ["fifth", "sixth", "seventh", "eighth", "ninth", "tenth"],
    several_parts: |part| format!("{part}s"),
    da_means_of: false,
    units: UNITS_OF_MEASURE,
    address: ("dot", "at"),
    months: [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
};

/// « +1 415 555 0132 », « (415) 555-0132 », « 1 800 555 0199 »,
/// « 555-0132 » ; le code postal « 02111-1307 » se lit pareil.
static PHONES: LazyLock<[Regex; 4]> = LazyLock::new(|| {
    [
        r"\+\d[\d() .-]{6,}\d",
        r"(?:\b\d{1,2}[-. ])?(?:\(\d{3}\)~|\b\d{3}[-. ])\d{3}[-. ]\d{4}\b",
        r"\b\d{3}-\d{4}\b",
        r"\b\d{5}-\d{4}\b",
    ]
    .map(|p| rules::pattern(p, ""))
});

/// « The Song dynasty (960-1279) » : deux années ; « call Ann (415-1200) », un
/// numéro.
static YEARS: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"\b((?i:dynasty|empire|period|era|kingdom|caliphate|republic) \(\d{3})-(\d{4}\))",
        "",
    )
});

/// Un numéro, chiffre à chiffre, une virgule entre ses groupes ; « 500-1000
/// words » est un intervalle.
fn phone(c: &Captures, _: &str) -> String {
    let groups: Vec<&str> = c[0]
        .split(|c: char| !c.is_ascii_digit())
        .filter(|g| !g.is_empty())
        .collect();
    let digits: usize = groups.iter().map(|g| g.len()).sum();
    let round = |g: &&str| g.ends_with('0') && !g.starts_with('0');
    if c[0].starts_with('+') && digits < 8 || groups.len() == 2 && groups.iter().all(round) {
        return c[0].to_owned();
    }
    let said: Vec<String> = groups
        .iter()
        .map(|g| digits_one_by_one(&ENGLISH, g))
        .collect();
    said.join(", ")
}

/// « 0800 123 4567 », « 01632 960983 » ; pas la fin de « 1 000 000 » ni de
/// « 2,000 100-gram bags ».
static NATIONAL: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d[ .,])?\b0\d{2,4}(?: \d{3,6}){1,2}\b", ""));

/// « our 1-800 number », « 1-800-FLOWERS ».
static TOLL_FREE: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"\b1-(8\d\d)(?:-(\p{L})|( (?:number|line|hotline)s?\b))",
        "",
    )
});

/// « call 911 », « a 911 operator » ; seul, « 911 » est aussi un nombre.
static EMERGENCY: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"\b((?:[cC]all|[dD]ial)(?:ed|ing|s)? )?(911|112|999)( (?:call|operator|dispatcher)s?\b)?\b",
        "",
    )
});

fn emergency(c: &Captures, _: &str) -> String {
    let around = |i| c.get(i).map_or("", |m| m.as_str());
    match (around(1), around(3)) {
        ("", "") => c[0].to_owned(),
        (before, after) => format!("{before}{}{after}", digits_one_by_one(&ENGLISH, &c[2])),
    }
}

/// « CVE-2015-1196 » : un nom, pas un intervalle ; « notes-2025-10-16 » porte
/// une date.
static NAMES: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(\p{L}-\d+)-(\d+)\b", ""));

/// « 12/25/2025 », « 25.12.2025 ».
static DATES: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})[./-](\d{1,2})[./-](\d{4})\b", ""));

/// Le mois est le nombre qui ne peut pas être un jour ; « 1/2/2020 », qui ne
/// dit pas lequel, est lu nombre à nombre.
fn numeric_date(c: &Captures, _: &str) -> String {
    let (first, second, year) = (&c[1], &c[2], &c[3]);
    let day = |s: &str| s.parse::<u8>().is_ok_and(|n| n > 12);
    let said = if day(second) || first == second {
        date(&ENGLISH, second, first, year)
    } else if day(first) {
        date(&ENGLISH, first, second, year)
    } else {
        None
    };
    said.unwrap_or_else(|| format!("{first} {second} {year}"))
}

/// « July 23 ».
static DAYS: LazyLock<Regex> = LazyLock::new(|| {
    let months = ENGLISH.months.join("|");
    rules::pattern(&format!(r"\b({months}) (\d{{1,2}})\b"), "")
});

/// « July twenty-third » devant une année ou à la fin d'un groupe de mots ;
/// « In May 20 people came » compte des gens.
fn day_of_a_month(c: &Captures, after: &str) -> String {
    let mut next = after.chars();
    let year = after
        .strip_prefix(' ')
        .is_some_and(|next| next.bytes().take_while(u8::is_ascii_digit).count() == 4);
    let ends = match next.next() {
        _ if year => true,
        None => true,
        Some(mark) => ",.;!?)".contains(mark) && !next.next().is_some_and(|c| c.is_ascii_digit()),
    };
    match c[2].parse() {
        Ok(day @ 1..=31) if ends => format!("{} {}", &c[1], ordinal(day, false)),
        _ => c[0].to_owned(),
    }
}

/// « 9:00 am », « 9.30pm » : « nine a.m. », « nine thirty p.m. ».
static CLOCK: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})[:.]([0-5]\d)~([aApP]\.?[mM])\b", ""));

fn clock(c: &Captures, _: &str) -> String {
    match &c[2] {
        "00" => format!("{} {}", &c[1], &c[3]),
        minutes => format!("{}:{minutes} {}", &c[1], &c[3]),
    }
}

/// « 7 am », « 7PM » : la voix dit « seven m », mais lit bien « seven a.m. ».
static HALF_DAY: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(\d)~([aApP])[mM]\b", ""));

fn half_day(c: &Captures, after: &str) -> String {
    let half = c[2].to_lowercase();
    let dot = if after.starts_with('.') { "" } else { "." };
    format!("{} {half}.m{dot}", &c[1])
}

/// « 9 a.m.-5 p.m. », « 20%-30% » : un signe sépare le nombre du tiret.
static BETWEEN: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d~(?:%|[ap]\.m\.?))(~[-–]~)(\d)", ""));

/// Le reste du second nombre, puis le même signe.
static SAME_SIGN: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"^[\d.,:]*~(?:%|[ap]\.m)", ""));

/// Entre deux espaces, le tiret peut être une ponctuation : « up 12% – 3 times
/// the average ».
fn between(c: &Captures, after: &str) -> String {
    if c[2].trim() != &c[2] && !SAME_SIGN.is_match(after) {
        return c[0].to_owned();
    }
    format!("{} to {}", &c[1], &c[3])
}

/// « 2:45:30 », une durée : les règles communes en perdraient les secondes.
static DURATION: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2}):([0-5]\d):([0-5]\d)\b", ""));

/// « 3:1 » ; « John 3:5 » n'est pas un rapport.
static RATIO: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\p{Lu}\p{L}+ )?\b(\d+):(\d|\d{3,})\b", ""));

fn ratio(c: &Captures, _: &str) -> String {
    match c.get(1) {
        // Une virgule : « Psalm 119 105 » serait un millier.
        Some(book) => format!("{}{}, {}", book.as_str(), &c[2], &c[3]),
        None => format!("{} to {}", &c[2], &c[3]),
    }
}

/// « 21st », « 1,000th ».
static ORDINALS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,3}(?:,\d{3}){1,4}|\d{1,15})(?:st|nd|rd|th)\b", ""));

/// « 10s », « 0.5s » : des secondes, ou un pluriel ([`lasts`]).
static SECONDS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r#"(^|[\s(`"“])(\d{1,2}\.\d+|\d{1,3})s\b"#, ""));

/// Ce qui annonce une durée (« the timeout is 30s », « the last 40s »), si rien
/// n'y est compté ensuite (« for 90s kids »).
const BEFORE_A_DURATION: [&str; 24] = [
    "about",
    "after",
    "around",
    "at",
    "every",
    "first",
    "for",
    "in",
    "is",
    "last",
    "lasts",
    "least",
    "most",
    "next",
    "of",
    "per",
    "preceding",
    "takes",
    "than",
    "to",
    "took",
    "until",
    "wait",
    "within",
];
const AFTER_A_DURATION: [&str; 18] = [
    "ago",
    "average",
    "break",
    "countdown",
    "delay",
    "each",
    "interval",
    "intervals",
    "later",
    "latency",
    "limit",
    "long",
    "max",
    "pause",
    "timeout",
    "timer",
    "timers",
    "window",
];

/// « kids under 5s », « the over 65s ».
const BEFORE_AN_AGE: [&str; 8] = [
    "all", "among", "children", "for", "kids", "most", "our", "the",
];

/// « It took over 40s », « it ran for under 60s », « loads in under 30s » : une
/// durée ; « rare in under 40s », « the audience is over 60s », « classes run for
/// over 50s » et « the club takes over 50s », des âges.
fn a_limit(previous: &str, earlier: &str) -> bool {
    const DONE_IN: [&str; 13] = [
        "boot", "buil", "compil", "complet", "done", "finish", "launch", "load", "ran", "ready",
        "render", "respond", "run",
    ];
    match previous.to_lowercase().as_str() {
        // Les autres « for » qui disent un âge sont déjà écartés.
        "for" => !["run", "runs"].contains(&earlier),
        "just" | "well" => earlier != "not",
        "takes" | "took" => ["it", "that", "this", "which"].contains(&&*earlier.to_lowercase()),
        "in" => DONE_IN.iter().any(|verb| earlier.starts_with(verb)),
        _ => false,
    }
}

/// Rien n'est compté dans `after`, qui suit « Ns ».
fn counts_nothing(after: &str) -> bool {
    let next = first_word(after);
    !after.starts_with(' ')
        || BEFORE_A_DURATION.contains(&next)
        || ["and", "before", "if", "on", "or", "when", "which", "with"].contains(&next)
}

/// « It ran for under 5s », « offline for over 45s » : une durée, pas un âge ;
/// « down » dit les deux (« prices are down for over 60s »).
const TAKES_TIME: [&str; 15] = [
    "hold", "holds", "idle", "last", "lasted", "lasts", "offline", "ran", "run", "running", "runs",
    "stuck", "wait", "waited", "waits",
];

/// « Under 5s eat free », « the over 65s » : un âge, entre `before` et `after`.
fn an_age(before: &str, after: &str) -> bool {
    let mut words = before.split_whitespace().rev();
    let mut word = || words.next().unwrap_or_default();
    let (last, previous, earlier) = (word(), word(), word().to_lowercase());
    // « It loads in under 3s, all under 5s. », pas « closed to all under 5s. ».
    let time = previous == "for" && TAKES_TIME.contains(&&*earlier)
        || previous == "all" && earlier.ends_with([',', ';']) && !after.starts_with(' ');
    ["under", "over"].contains(&&*last.to_lowercase())
        && (last.starts_with(char::is_uppercase)
            || BEFORE_AN_AGE.contains(&&*previous.to_lowercase()) && !time)
}

/// Les deux derniers mots de `text`, le dernier d'abord ; vides s'ils manquent.
fn last_words(text: &str) -> (&str, &str) {
    let mut words = text.split_whitespace().rev();
    let mut word = || words.next().unwrap_or_default();
    (word(), word())
}

/// Un chiffre seul au pluriel : « Tesla Model 3s », « He rolled two 6s. »,
/// « kids under 5s » ; l'« iPhone 5s » s'appelle ainsi.
fn several_digits(before: &str, n: u16, after: &str) -> bool {
    let (last, previous) = last_words(before);
    let number = last.to_lowercase();
    // « Step two 8s » : une étape, puis sa durée.
    let counted = !["", "one"].contains(&&*number)
        && previous.to_lowercase() != "step"
        && counts(&number)
        && counts_nothing(after);
    before.ends_with("Model") || n < 10 && (counted || an_age(before, after))
}

/// « Ns », entre `before` et `after`, compte des secondes. Pas après un nom ou un
/// nombre (« two iPhone 15s », « Tesla Model 3s », « three 15s »), ni un âge
/// (« the over 65s »), ni un siècle (« the 800s and 900s »). Une dizaine ronde
/// est une décennie, sauf preuve du contraire.
fn lasts(before: &str, n: u16, after: &str) -> bool {
    let (last, previous) = last_words(before);
    let earlier = before.split_whitespace().rev().nth(2).unwrap_or_default();
    let lower = last.to_lowercase();
    let next = first_word(after);
    // « Tesla 3s », pas « The HTTP 15s timeout » ni « a YouTube 15s ad ».
    let capital = last.starts_with(char::is_uppercase) && last.contains(char::is_lowercase);
    let inside = !previous.is_empty() && !previous.ends_with(['.', '!', '?', ':']);
    let name = capital && inside && !CARRIES_SECONDS.contains(&next);
    let alone = counts_nothing(after);
    // « I bought three 15s. », pas « three 45s rounds ».
    let several = n >= 10 && counts(&lower) && !lower.is_empty() && alone;
    if last == "iPhone" || name || an_age(before, after) || several {
        return false;
    }
    // « 2s, 10s and 40s », « the 80s and 90s ».
    let twin = ["and", "or", "to"]
        .contains(&&*lower)
        .then(|| previous.trim_end_matches(',').strip_suffix('s'))
        .flatten()
        .and_then(|n| n.parse::<u16>().ok());
    let round = |n: u16| n.is_multiple_of(10) && n >= 20;
    let proven = AFTER_A_DURATION.contains(&next)
        || alone && BEFORE_A_DURATION.contains(&&*lower)
        || alone && ["under", "over"].contains(&&*lower) && a_limit(previous, earlier)
        // « A 30s ad », « two 30s ads », mais « an 80s ad » et « vintage 20s ads ».
        || n < 40
            && ["ad", "ads", "clip", "clips"].contains(&next)
            && (["a", "this"].contains(&&*lower) || !lower.is_empty() && counts(&lower))
        // « 5min 20s ».
        || last.starts_with(|c: char| c.is_ascii_digit()) && last.ends_with(['m', 'n', 'h'])
        || twin.is_some_and(|n| !round(n));
    let century = ["early", "high", "late", "low", "mid"].contains(&&*lower)
        || lower == "the" && previous.eq_ignore_ascii_case("in");
    match n {
        10 | 100 if next == "of" => false,
        0 | 1 | 20..100 if n < 2 || round(n) => proven && n > 0,
        _ if n < 10 => !century,
        _ if n.is_multiple_of(100) => !century && twin.is_none_or(|n| !n.is_multiple_of(100)),
        _ => n < 100 || n.is_multiple_of(10),
    }
}

/// « 10s of », « 1000s of ».
static MANY: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"\b(10{1,3})s of\b", ""));

/// « the 1990s », « the 1990 s », « in his 30s », « two 747s », « SHA-1s ».
static PLURALS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\p{L}-)?\b(?:(1\d\d0|20\d0) s|(\d+)s)\b", ""));

fn plurals(c: &Captures, _: &str) -> String {
    let prefix = c.get(1).map_or("", |m| m.as_str());
    // « within 1s » : un chiffre seul ne dit pas ce qu'il compte.
    let written = c.get(3).filter(|n| n.len() > 1 || !prefix.is_empty());
    match c.get(2).or(written).and_then(|n| n.as_str().parse().ok()) {
        Some(n) => format!("{prefix}{}", plural(n)),
        None => c[0].to_owned(),
    }
}

/// `write` sur le nombre trouvé, ses milliers rapprochés.
fn counted(c: &Captures, write: impl Fn(u64) -> String) -> String {
    let number = c[1].replace(',', "").parse();
    number.map_or_else(|_| c[0].to_owned(), write)
}

/// « 2.0.1 », « 192.168.1.1 » : jamais des milliers, que l'anglais sépare
/// d'une virgule.
static VERSIONS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b([vV]?)(\d+(?:\.\d+){2,})\b", ""));

/// « on 2/3 » : une date, lue nombre à nombre.
static ON_A_DAY: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b([oO]n )(\d{1,2})/(\d{1,2})\b", ""));

/// Ce qui suit une fraction (« on 3/4 of the land », « on 1/2 inch pipes »,
/// « a 3/8-inch bolt »).
fn after_a_part(after: &str) -> bool {
    const MEASURES: [&str; 9] = [
        "of",
        "acre",
        "cup",
        "hour",
        "inch",
        "mile",
        "pound",
        "tablespoon",
        "teaspoon",
    ];
    let next = first_word(after.strip_prefix('-').unwrap_or(after));
    ["", "s", "es"].iter().any(|plural| {
        next.strip_suffix(plural)
            .is_some_and(|word| MEASURES.contains(&word))
    })
}

fn on_a_day(c: &Captures, after: &str) -> String {
    let part = after_a_part(after) && rules::fraction(&c[2], &c[3]).is_some();
    if part || after.starts_with('/') {
        c[0].to_owned()
    } else {
        format!("{}{} {}", &c[1], &c[2], &c[3])
    }
}

/// « 1-1/2 cups » : un et demi, pas « de 1 à 1/2 » ; « 1/2-3/4 cup » est un
/// intervalle.
static WHOLE_AND_A_PART: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(/)?\b(\d{1,2})-([1-9]/(?:2|3|4|8|16))\b", ""));

/// « 3/5 of », « 3/16 inch », « 2 5/8 inches » : « three fifths of », « three
/// sixteenths inch », « 2 and five eighths inches » ; les autres fractions ont
/// leur signe.
static PARTS: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"(^|[^\d/\p{L}])(?:(\d{1,2}) )?(1[1-5]|[1-9])/([5-9]|10|16)\b",
        "",
    )
});

fn part(c: &Captures, after: &str) -> String {
    let said = match &c[4] {
        _ if !after_a_part(after) => None,
        "16" if &c[3] == "1" => Some("one sixteenth".to_owned()),
        "16" => c[3]
            .parse()
            .ok()
            .map(|n| format!("{} sixteenths", cardinal(n))),
        whole => part_of_a_whole(&ENGLISH, &c[3], whole, ""),
    };
    let Some(said) = said else {
        return c[0].to_owned();
    };
    match c.get(2) {
        Some(whole) => format!("{}{} and {said}", &c[1], whole.as_str()),
        None => format!("{}{said}", &c[1]),
    }
}

/// « 2⅜ inches ».
static AND_A_PART: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(&format!(r"(\d)~({})", rules::RARE_FRACTION), ""));

/// « 4.5/5 », « 4/5 stars », une note ; « 8/10 » est aussi une date, et un
/// « 4/5 star hotel » en a quatre ou cinq.
static SCORE: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"\b(?:(\d\.\d)/(5|10)\b|(\d)/(5|10)(~stars\b|~star (?:rating|review|score)s?\b))",
        "",
    )
});

/// « UTC−05:00 », puis « UTC+02:00 » : un décalage, pas une heure (« two
/// o'clock »).
static OFFSET: LazyLock<Regex> = LazyLock::new(|| rules::pattern(rules::OFFSET, ""));
static WHOLE_OFFSET: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b((?:UTC|GMT)(?:\+| minus ))0?(\d{1,2}):00\b", ""));

/// « 3h », « 1h 45m » : collés, [`LETTERS`] ne les voit pas.
static HOURS: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r#"(^|[\s(`"“])(\d+(?:\.\d+)?)h(?:~(\d{1,2})m(?:in)?)?\b"#,
        "",
    )
});

/// Ce qui se numérote « 3h », au singulier.
const LETTERED: [&str; 13] = [
    "appendix",
    "article",
    "chapter",
    "clause",
    "fig",
    "figure",
    "item",
    "panel",
    "paragraph",
    "rule",
    "section",
    "step",
    "table",
];

/// Le numéro qui suit `before` désigne une figure, une section… : « Figure
/// 3h », « Figs. 2d to 3h » ; pas « Step 1: 2.5h », « cut each step to 2h ».
fn lettered(before: &str) -> bool {
    let numbered = |w: &str| w.starts_with(|c: char| c.is_ascii_digit());
    let mut words = before.split_whitespace().rev().peekable();
    while let Some(word) = words.next() {
        let name = word.trim_matches(|c: char| !c.is_alphanumeric());
        let name = name.to_lowercase();
        if LETTERED.contains(&name.trim_end_matches('s')) {
            return !word.ends_with([':', ',']);
        }
        let goes_on = if ["and", "or", "to"].contains(&&*name) || word == "&" {
            words.peek().is_some_and(|w| numbered(w))
        } else {
            // « Figs. 1h, 2h » ; pas « Chapter 3, 1.5h of audio ».
            let whole = name.ends_with(|c: char| c.is_ascii_digit());
            numbered(word) && !word.ends_with(':') && !(whole && word.ends_with(','))
        };
        if !goes_on {
            return false;
        }
    }
    false
}

/// « 3h and 5h » : la seconde durée, après la première.
static ANOTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ (?:and|or) [0-9]+h\b").unwrap());

/// « Nh », entre `before` et `after`, compte des heures ; pas « the AMD 11h
/// processors », « feature 21h », « Figure 3h ».
fn lasts_hours(before: &str, after: &str) -> bool {
    let (last, previous) = last_words(before);
    // « Every 3h and 5h » ; pas « for 11h and 12h processors ».
    let after = ANOTHER.find(after).map_or(after, |m| &after[m.end()..]);
    let (lower, next) = (last.to_lowercase(), first_word(after));
    let timed = |word: &str| {
        let word = word.trim_end_matches(',');
        let number = word.trim_end_matches(['h', 'm', 's']);
        number.len() < word.len() && number.parse::<f32>().is_ok()
    };
    let announced = BEFORE_A_DURATION.contains(&&*lower)
        || lower == "open"
        // « 1d 12h » ; pas « Fig. 2d, 2h ».
        || last.strip_suffix('d').is_some_and(|days| days.parse::<u32>().is_ok())
        || timed(last)
        || ["and", "or", "then"].contains(&&*lower) && timed(previous)
        // « It took me 3h to fix. »
        || ["took", "takes"].contains(&previous);
    ["a", "an", "this"].contains(&&*lower)
        || AFTER_A_DURATION.contains(&next)
        || announced && counts_nothing(after)
}

/// « 9.58 s », « 5 l » : l'espace distingue l'unité de « the 90s ». L'article
/// d'abord, s'il y en a un : lui aussi change les unités qu'[`UNITS`] lit.
static LETTERS: LazyLock<Regex> = LazyLock::new(|| {
    const THE: &str = "[aA]n?|[tT]his";
    rules::pattern(
        &format!(
            r"(?:\b({THE}) \b(\d[\d,.]*)[ \u{{a0}}\u{{202f}}](min|km|kg|[shl])|\b(\d[\d,.]*)[ \u{{a0}}\u{{202f}}]([shl]))\b(['’-]\p{{L}})?"
        ),
        "",
    )
});

/// Ce qui suit une mesure au pluriel, même après « a » ou « this » ; un autre
/// nom la porte (« a 5 h drive » : « a 5 hour drive »). Les autres mots ne le
/// prouvent pas (« the 40 km between the towns », « every 10 km there is »).
const AFTER_A_LENGTH: [&str; 14] = [
    "after", "and", "at", "before", "for", "from", "in", "is", "of", "on", "or", "that", "to",
    "was",
];

/// Noms qu'une durée qualifie, même sans article.
const CARRIES_SECONDS: [&str; 10] = [
    "ad",
    "ads",
    "clips",
    "countdown",
    "interval",
    "intervals",
    "timeout",
    "timer",
    "timers",
    "window",
];

/// La mesure, après « a » ou « this », se rapporte au nom qui la suit : au
/// singulier.
fn carried(after: &str) -> bool {
    let next = first_word(after);
    after.starts_with([' ', '-'])
        && next.starts_with(char::is_lowercase)
        && !AFTER_A_LENGTH.contains(&next)
}

fn letter_unit(c: &Captures, after: &str) -> String {
    let (number, unit) = (c.get(2).or(c.get(4)), c.get(3).or(c.get(5)));
    let number = number.map_or("", |m| m.as_str());
    let name = match unit.map_or("", |m| m.as_str()) {
        "min" => "minute",
        "km" => "kilometer",
        "kg" => "kilogram",
        "s" => "second",
        "h" => "hour",
        _ => "liter",
    };
    // « the 1990 s », « Chapter 5 s. 3 » ; « 100 km/h », « 5 km² ».
    let year = number.len() == 4 && number.bytes().all(|b| b.is_ascii_digit());
    let numbered = after
        .strip_prefix(". ")
        .is_some_and(|next| next.starts_with(|c: char| c.is_ascii_digit()));
    let longer = after.starts_with(['/', '²', '³']);
    if c.get(6).is_some() || longer || name == "second" && (year || numbered) {
        return c[0].to_owned();
    }
    // « YouTube 15s ad ».
    let noun = name == "second" && CARRIES_SECONDS.contains(&first_word(after));
    let carried = noun || c.get(1).is_some() && carried(after);
    let article = c
        .get(1)
        .map_or_else(String::new, |m| format!("{} ", m.as_str()));
    let plural = if carried || number == "1" { "" } else { "s" };
    format!("{article}{number} {name}{plural}")
}

/// L'échelle abrégée d'un montant (« $5bn », « $28T »).
const SCALE: &str = "[kKmMbBT]|[mbt]n";

/// Montant : le nombre, puis son échelle, écrite (« million ») ou abrégée.
static AMOUNT: LazyLock<String> = LazyLock::new(|| {
    format!(r"(\d[\d,.]*\d|\d)(?:(?:~|-)(thousand|million|billion|trillion|[bt]n)\b|({SCALE})\b)?")
});

/// Signe devant le montant, puis signe derrière.
static MONEY: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    let amount = &*AMOUNT;
    [
        // Un chiffre avant le signe (« 5€50 ») : la seconde le prend.
        format!(r"(\d~)?(?:\b([aA]n?|[tT]his) )?({SIGN})(~){amount}(\p{{L}})?"),
        format!(r"{amount}~({SIGN})(\d|\p{{L}})?"),
    ]
    .map(|p| rules::pattern(&p, ""))
});

/// Ce qui se dit autour d'un montant, avant que sa monnaie ne passe derrière.
static AROUND_MONEY: LazyLock<[(Regex, &str); 6]> = LazyLock::new(|| {
    let amount = &*AMOUNT;
    [
        // « A$5 », « HK$5 ».
        (r"\b(A|AU|C|CA|HK|NZ|S)\$~(\d)".to_owned(), "${1} $$${2}"),
        // « $80k-100k », « £5-10 », puis « £5-£10 ».
        (
            format!(r"({SIGN})~(\d[\d,.]*(?:{SCALE}))[-–](\d)"),
            "${1}${2} to ${1}${3}",
        ),
        (
            format!(r"({SIGN})~(\d[\d,.]*)~[-–]~(\d)"),
            "${2} to ${1}${3}",
        ),
        (format!(r"(\d(?:{SCALE})?)~[-–]~({SIGN})"), "${1} to ${2}"),
        // « $30/month », « £5bn/year », « 30 €/h ».
        (format!(r"((?:{SIGN})~{amount})/(\p{{L}})"), "${1} per ${5}"),
        (format!(r"(\d~(?:{SIGN}))/(\p{{L}})"), "${1} per ${2}"),
    ]
    .map(|(p, said)| (rules::pattern(&p, ""), said))
});

/// « $5bn » → « 5 billion dollars », « $4.99 » → « 4 dollars and 99 cents » ;
/// `scale` : écrite ou abrégée ; `single` : le montant se rapporte au nom qui
/// le suit (« a $5 bill », « 5 $10 bills »).
fn money(number: &str, scale: Option<&str>, sign: &str, single: bool) -> String {
    let ((one, many), _) = currency(&ENGLISH, sign);
    let named = |count: &str| if single || count == "1" { one } else { many };
    let scale = scale.map(|scale| match scale {
        "k" | "K" => "thousand",
        "m" | "M" | "mn" => "million",
        "b" | "B" | "bn" => "billion",
        "T" | "tn" => "trillion",
        written => written,
    });
    if let Some(scale) = scale {
        return format!("{number} {scale} {}", named(""));
    }
    let hundredths = match sign {
        "£" => Some(("penny", "pence")),
        "¥" | "R$" => None,
        _ => Some(("cent", "cents")),
    };
    let (Some((whole, cents)), Some((cent, several))) = (number.split_once('.'), hundredths) else {
        return format!("{number} {}", named(number));
    };
    let count = cents.trim_start_matches('0');
    let cent = if single || count == "1" {
        cent
    } else {
        several
    };
    match (whole, count) {
        _ if cents.len() != 2 => format!("{number} {many}"),
        (_, "") => format!("{whole} {}", named(whole)),
        ("0", _) => format!("{count} {cent}"),
        _ => format!("{whole} {} and {count} {cent}", named(whole)),
    }
}

fn amounts(text: &str) -> String {
    let mut s = text.to_owned();
    for (re, said) in &*AROUND_MONEY {
        s = re.replace_all(&s, *said).into_owned();
    }
    let scale = |c: &Captures, i| c.get(i).or(c.get(i + 1)).map(|m| m.as_str().to_owned());
    let [before, behind] = &*MONEY;
    s = replace(before, &s, |c, after| {
        let digit = c.get(1).map_or("", |m| m.as_str());
        // « 5 $10 bills » : le signe est collé à son montant.
        let next = digit.ends_with(char::is_whitespace) && c[4].is_empty();
        if !digit.is_empty() && !next {
            return c[0].to_owned();
        }
        let article = c.get(2).map(|m| m.as_str());
        let single = (article.is_some() || next) && carried(after);
        let said = money(&c[5], scale(c, 6).as_deref(), &c[3], single);
        let article = article.map_or_else(String::new, |a| format!("{a} "));
        // Un signe muet : « 5 100 dollar bills » serait un millier.
        let mute = if next { "\u{2060}" } else { "" };
        let stuck = rules::apart(c.get(8));
        format!("{digit}{mute}{article}{said}{stuck}")
    });
    replace(behind, &s, |c, _| {
        money(&c[1], scale(c, 2).as_deref(), &c[4], false) + &apart(c.get(5))
    })
}

/// « 68 °F » : les règles communes ne disent pas l'échelle, « C » le plus
/// souvent.
static FAHRENHEIT: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(\d~°)~F\b", ""));

/// « .5 ».
static NO_WHOLE: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(^|[\s(])\.(\d)", ""));

/// « 10 000 », « 1 000 000 » : des milliers, écrits avec leur virgule.
static SPACED: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b[1-9]\d{0,2}(?:[ \u{a0}\u{202f}]\d{3})+\b", ""));

/// « 02139 », « 0800 » : un code, chiffre à chiffre ; pas la fin de « 1,000 ».
static CODES: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"(^|[\s(])(0\d{2,})\b", ""));

fn code(c: &Captures, after: &str) -> String {
    let mut next = after.chars();
    let longer = next.next().is_some_and(|mark| ".,:".contains(mark))
        && next.next().is_some_and(|c| c.is_ascii_digit());
    if longer {
        c[0].to_owned()
    } else {
        format!("{}{}", &c[1], digits_one_by_one(&ENGLISH, &c[2]))
    }
}

/// Un nombre et ses séparateurs.
static NUMBER: LazyLock<Regex> = LazyLock::new(|| rules::pattern(r"\d[\d.,]*\d", ""));

/// « 1,234.5 » → « 1.234,5 », comme l'attendent les règles communes ;
/// « 1,2,3 » est une liste.
fn separators(text: &str) -> String {
    replace(&NUMBER, text, |c, after| {
        let (whole, decimals) = c[0].split_once('.').unwrap_or((&c[0], ""));
        let mut groups = whole.split(',');
        let first = groups.next().unwrap_or_default();
        let thousands = whole == first || first.len() <= 3 && groups.all(|g| g.len() == 3);
        if !thousands || decimals.contains([',', '.']) {
            return c[0].replace(',', ", ");
        }
        let comma = if decimals.is_empty() { "" } else { "," };
        // « 1,000us » : collé à des lettres, un point ne serait pas lu.
        let glued = after.starts_with(char::is_alphabetic);
        let mark = if glued { "" } else { "." };
        format!("{}{comma}{decimals}", whole.replace(',', mark))
    })
}

/// « the #1 song », « order number #4521 ».
static RANK: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(?:(\b(?:[nN]umber|[nN]o\.):? )|(^|[\s(]))#(\d+)\b", ""));

/// « 40 hours/week », « 3 times/day » ; pas « 1 day/week/month », un choix.
static PER: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(\d~\p{L}+)/((?:hour|day|week|month|year)\b)", ""));

/// « Part 1/2 », « page 3/10 » : un rang et un total ; pas « each part 3/16 inch
/// thick », « for the most part 1/2 asleep », ni « the result of step 5/6 »,
/// l'une ou l'autre.
static RANK_OF: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"\b([eE]pisode|[pP]age|[pP]art|Step)~(\d{1,3})/(\d{1,3})\b",
        "",
    )
});

/// « A 50-50 chance ».
static FIFTY_FIFTY: LazyLock<Regex> = LazyLock::new(|| rules::pattern(rules::HALVES, ""));

/// Ce qui est propre à l'anglais, mis en mots ; les nombres qui restent le
/// sont par les règles communes.
pub(super) fn prepared(text: &str) -> String {
    let mut s = replace(&RANK, text, |c, _| match c.get(1) {
        Some(said) => format!("{}{}", said.as_str(), &c[3]),
        None => format!("{}number {}", &c[2], &c[3]),
    });
    s = replace(&PER, &s, |c, after| match after.starts_with('/') {
        true => c[0].to_owned(),
        false => format!("{} per {}", &c[1], &c[2]),
    });
    s = YEARS.replace_all(&s, "${1}–${2}").into_owned();
    for re in &*PHONES {
        s = replace(re, &s, phone);
    }
    s = replace(&FIFTY_FIFTY, &s, |c, _| match c.get(1).or(c.get(2)) {
        Some(_) => c[0].to_owned(),
        None => "fifty-fifty".to_owned(),
    });
    s = replace(&RANK_OF, &s, |c, after| {
        // « Part 1/2 of the series ».
        let measured = after_a_part(after) && first_word(after) != "of";
        if measured || rules::a_part(&c[1], &c[2], &c[3]) {
            return c[0].to_owned();
        }
        format!("{} {} of {}", &c[1], &c[2], &c[3])
    });
    s = replace(&NATIONAL, &s, |c, after| match c.get(1) {
        Some(_) => c[0].to_owned(),
        None => phone(c, after),
    });
    s = replace(&TOLL_FREE, &s, |c, _| match c.get(2) {
        Some(name) => format!("one {} {}", &c[1], name.as_str()),
        None => format!("one {}{}", &c[1], &c[3]),
    });
    s = replace(&NAMES, &s, |c, after| match after.starts_with('-') {
        true => c[0].to_owned(),
        false => format!("{} {}", &c[1], &c[2]),
    });
    s = replace(&SPACED, &s, |c, _| {
        c[0].replace([' ', '\u{a0}', '\u{202f}'], ",")
    });
    s = replace(&EMERGENCY, &s, emergency);
    s = replace(&SECONDS, &s, |c, after| {
        let before = &s[..c.get(0).map_or(0, |m| m.start())];
        let number = c[2].parse::<u16>().ok();
        if let Some(n) = number.filter(|&n| several_digits(before, n, after)) {
            return format!("{}{}", &c[1], plural(n.into()));
        }
        let duration = number.is_none_or(|n| lasts(before, n, after));
        // L'espace que [`LETTERS`] attend devant l'unité.
        format!("{}{}{}s", &c[1], &c[2], if duration { " " } else { "" })
    });
    s = replace(&HOURS, &s, |c, after| {
        let before = &s[..c.get(0).map_or(0, |m| m.start())];
        // L'espace que [`LETTERS`] attend, comme plus haut.
        match c.get(3) {
            Some(minutes) => format!("{}{} h {} min", &c[1], &c[2], minutes.as_str()),
            // « Item 4 (2.5h) » : la parenthèse n'est pas un numéro.
            None if &c[1] != "(" && lettered(before) => c[0].to_owned(),
            None if c[2].contains('.') || lasts_hours(before, after) => {
                format!("{}{} h", &c[1], &c[2])
            }
            None => c[0].to_owned(),
        }
    });
    s = replace(&LETTERS, &s, letter_unit);
    s = UNITS.in_full(&s, "per", " of a");
    // « 6 l/100 km » : l'unité seule depuis que l'autre est lue.
    s = replace(&LETTERS, &s, letter_unit);
    s = replace(&DATES, &s, numeric_date);
    s = replace(&VERSIONS, &s, |c, _| {
        format!("{} {}", &c[1], c[2].replace('.', " point "))
            .trim_start()
            .to_owned()
    });
    s = replace(&WHOLE_AND_A_PART, &s, |c, _| match c.get(1) {
        Some(_) => c[0].to_owned(),
        None => format!("{} {}", &c[2], &c[3]),
    });
    s = AND_A_PART.replace_all(&s, "${1} and ${2}").into_owned();
    s = SCORE
        .replace_all(&s, "${1}${3} out of ${2}${4}${5}")
        .into_owned();
    s = replace(&PARTS, &s, part);
    s = replace(&ON_A_DAY, &s, on_a_day);
    s = replace(&DAYS, &s, day_of_a_month);
    s = replace(&OFFSET, &s, |c, _| rules::offset(c, ENGLISH.minus));
    s = WHOLE_OFFSET.replace_all(&s, "${1}${2}").into_owned();
    s = replace(&CLOCK, &s, clock);
    s = replace(&HALF_DAY, &s, half_day);
    s = replace(&BETWEEN, &s, between);
    s = replace(&DURATION, &s, |c, _| {
        format!("{} {} {}", &c[1], &c[2], &c[3])
    });
    s = replace(&RATIO, &s, ratio);
    s = replace(&ORDINALS, &s, |c, _| counted(c, |n| ordinal(n, false)));
    s = replace(&MANY, &s, |c, _| {
        let many = ["tens", "hundreds", "thousands"][c[1].len() - 2];
        format!("{many} of")
    });
    s = replace(&PLURALS, &s, plurals);
    s = amounts(&s);
    s = replace(&FAHRENHEIT, &s, |c, _| format!("{} Fahrenheit", &c[1]));
    s = replace(&CODES, &s, code);
    s = replace(&NO_WHOLE, &s, |c, _| format!("{}0.{}", &c[1], &c[2]));
    separators(&s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::numbers::spell_out;

    fn all_said(phrases: &[(&str, &str)]) {
        for (written, said) in phrases {
            assert_eq!(spell_out(written, Language::English), *said, "{written}");
        }
    }

    #[test]
    fn english_numbers() {
        for (n, said) in [
            (0, "zero"),
            (14, "fourteen"),
            (90, "ninety"),
            (208, "two hundred eight"),
            (5280, "five thousand two hundred eighty"),
            (10_000, "ten thousand"),
            (7_300_000, "seven million three hundred thousand"),
            (1_000_000_000_001, "one trillion one"),
        ] {
            assert_eq!(cardinal(n), said, "{n}");
        }
        for (n, said) in [
            (1066, "ten sixty-six"),
            (1500, "fifteen hundred"),
            (1905, "nineteen oh five"),
            (2000, "two thousand"),
            (2008, "two thousand eight"),
            (2016, "twenty sixteen"),
        ] {
            assert_eq!(year(n), said, "{n}");
        }
        for (n, said) in [
            (1, "first"),
            (12, "twelfth"),
            (20, "twentieth"),
            (23, "twenty-third"),
            (208, "two hundred eighth"),
            (1000, "one thousandth"),
        ] {
            assert_eq!(ordinal(n, false), said, "{n}");
        }
    }

    #[test]
    fn prices_name_their_currency_and_its_cents() {
        all_said(&[
            ("$1.25 million", "one point two five million dollars"),
            (
                "$3bn, $30K",
                "three billion dollars, thirty thousand dollars",
            ),
            (
                "$1,299.99",
                "one thousand two hundred ninety-nine dollars and ninety-nine cents",
            ),
            ("$1.00, $1.01", "one dollar, one dollar and one cent"),
            ("$0.99", "ninety-nine cents"),
            (
                "hit $28T, a $10mn deal, $1.2b",
                "hit twenty-eight trillion dollars, a ten million dollar deal, one point two billion dollars",
            ),
            ("$5USD", "five dollars USD"),
            ("£12.50", "twelve pounds and fifty pence"),
            ("5€50, 5€ 10€", "five euros fifty, five euros ten euros"),
            (
                "10 £ or 1,500€",
                "ten pounds or one thousand five hundred euros",
            ),
            ("US$ 5, ¥500", "five dollars, five hundred yen"),
            // Le montant porté par un nom reste au singulier.
            (
                "a $5 bill, this $20 million deal, 5 $10 bills",
                "a five dollar bill, this twenty million dollar deal, five \u{2060}ten dollar bills",
            ),
            ("a price of $5 to pay", "a price of five dollars to pay"),
            (
                "$5-10, $5M-$10M",
                "five to ten dollars, five million dollars to ten million dollars",
            ),
            (
                "£5bn/year, $30/month",
                "five billion pounds per year, thirty dollars per month",
            ),
            ("−$5, (-£5)", "minus five dollars, (minus five pounds)"),
        ]);
    }

    #[test]
    fn dates_and_hours_are_said_the_american_way() {
        all_said(&[
            ("12/25/2025", "December twenty-fifth, twenty twenty-five"),
            ("25.12.2025", "December twenty-fifth, twenty twenty-five"),
            ("2025-12-25", "December twenty-fifth, twenty twenty-five"),
            // Le jour ou le mois d'abord ? Rien ne le dit.
            ("1/2/2020", "one two twenty twenty"),
            ("July 4, 2021", "July fourth, twenty twenty-one"),
            ("July 4-7", "July four to seven"),
            ("January 1 1970", "January first nineteen seventy"),
            ("In May 20 people came", "In May twenty people came"),
            ("9:00 tomorrow, 9:00 am", "nine o'clock tomorrow, nine a.m."),
            ("9:05 p.m., 9.30pm", "nine oh five p.m., nine thirty p.m."),
            (
                "0:00, 20:00, 18:45",
                "midnight, twenty hundred, eighteen forty-five",
            ),
            ("at 7AM.", "at seven a.m."),
            ("in 2:45:30", "in two forty-five thirty"),
            (
                "7:30-9 pm, 5:30-7:30 pm",
                "seven thirty to nine p.m., five thirty to seven thirty p.m.",
            ),
            (
                "9am-5pm, 9:30–5:30",
                "nine a.m. to five p.m., nine thirty to five thirty",
            ),
            ("won 3:1, John 3:5", "won three to one, John three, five"),
        ]);
    }

    #[test]
    fn a_phone_number_is_read_digit_by_digit() {
        let said = "four one five, five five five, zero one three two";
        for written in ["415-555-0132", "(415) 555-0132", "415.555.0132"] {
            all_said(&[(written, said)]);
        }
        all_said(&[
            ("+1 415 555 0132", &format!("one, {said}")),
            ("555-0132", "five five five, zero one three two"),
            ("415 555 0132", said),
            (
                "1 800 555 0199",
                "one, eight zero zero, five five five, zero one nine nine",
            ),
            (
                "0800 123 4567",
                "zero eight zero zero, one two three, four five six seven",
            ),
            (
                "01632 960983",
                "zero one six three two, nine six zero nine eight three",
            ),
            ("our 1-800 number", "our one eight hundred number"),
            (
                "MA 02111-1307",
                "MA zero two one one one, one three zero seven",
            ),
            ("MA 02139", "MA zero two one three nine"),
            ("CVE-2015-1196", "CVE twenty fifteen eleven ninety-six"),
            ("Dial 0800.", "Dial zero eight zero zero."),
            ("500-1000 words", "five hundred to one thousand words"),
            ("867-5309", "eight six seven, five three zero nine"),
            ("867-1234", "eight six seven, one two three four"),
            ("Call 911", "Call nine one one"),
            ("911 people", "nine hundred eleven people"),
        ]);
    }

    #[test]
    fn separators_follow_the_english_way() {
        all_said(&[
            ("1,234.5", "one thousand two hundred thirty-four point five"),
            (
                "1.234 and .5",
                "one point two three four and zero point five",
            ),
            ("1,2,3", "one, two, three"),
            ("1,000us", "one thousand us"),
            (
                "10 000 people, 1\u{a0}000\u{202f}000, 1 000 000, $10 000",
                "ten thousand people, one million, one million, ten thousand dollars",
            ),
            (
                "10,000 files, 5,000,000 bytes, 0.002",
                "ten thousand files, five million bytes, zero point zero zero two",
            ),
            ("7.125%", "seven point one two five percent"),
            ("20%-30%", "twenty percent to thirty percent"),
            (
                "1,500-2,000 calories",
                "one thousand five hundred to two thousand calories",
            ),
            ("2.0.1", "two point zero point one"),
            ("3.100.200", "three point one hundred point two hundred"),
        ]);
    }

    #[test]
    fn ranks_decades_and_signs() {
        all_said(&[
            ("the 21st, 1,000th", "the twenty-first, one thousandth"),
            ("the 1990s, his 30s", "the nineteen nineties, his thirties"),
            ("the 1900s", "the nineteen hundreds"),
            ("in her 20s and 30s", "in her twenties and thirties"),
            (
                "two F-16s, two 747s",
                "two F-sixteens, two seven hundred forty-sevens",
            ),
            (
                "a 10s delay, 0.5s",
                "a ten second delay, zero point five seconds",
            ),
            (
                "in the 800s, highs in the 100s, the late 900s",
                "in the eight hundreds, highs in the one hundreds, the late nine hundreds",
            ),
            (
                "iPhone 5s, a 300s timeout, early 20s",
                "iPhone five s, a three hundred second timeout, early twenties",
            ),
            (
                "10s of files, 1000s of files",
                "tens of files, thousands of files",
            ),
            (
                "from 10-20, 2020-2021",
                "from ten to twenty, twenty twenty to twenty twenty-one",
            ),
            ("2½ hours, 1/2 cup", "two and a half hours, one half cup"),
            (
                "a 3/8 inch pipe, on 3/8-inch bolts, 1/8 teaspoon",
                "a three eighths inch pipe, on three eighths-inch bolts, one eighth teaspoon",
            ),
            (
                "rated 4.5/5, 24/7",
                "rated four point five out of five, twenty-four/seven",
            ),
            (
                "5+ years, 2+2=4",
                "five plus years, two plus two equals four",
            ),
            (
                "−1°C, 68 °F, 45°N",
                "minus one degree, sixty-eight degrees Fahrenheit, forty-five degrees N",
            ),
            ("ann@example.com", "ann at example dot com"),
        ]);
    }
}
