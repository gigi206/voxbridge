//! Allemand : nombres, dates et heures en toutes lettres.

use std::sync::LazyLock;

use regex::{Captures, Match, Regex};

use super::{Tongue, Unit, plain_date};
use crate::Language;
use crate::rules::{self, ends_sentence, replace};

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

const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "Kilometer pro Stunde", "Kilometer pro Stunde"),
    ("m/s", "Meter pro Sekunde", "Meter pro Sekunde"),
    ("km²", "Quadratkilometer", "Quadratkilometer"),
    ("m²", "Quadratmeter", "Quadratmeter"),
    ("m³", "Kubikmeter", "Kubikmeter"),
    ("cm²", "Quadratzentimeter", "Quadratzentimeter"),
    ("mm²", "Quadratmillimeter", "Quadratmillimeter"),
    ("km³", "Kubikkilometer", "Kubikkilometer"),
    ("cm³", "Kubikzentimeter", "Kubikzentimeter"),
    ("mm³", "Kubikmillimeter", "Kubikmillimeter"),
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
    ("ha", "Hektar", "Hektar"),
    ("ml", "Milliliter", "Milliliter"),
    ("mg", "Milligramm", "Milligramm"),
    ("kW", "Kilowatt", "Kilowatt"),
    ("kWh", "Kilowattstunde", "Kilowattstunden"),
    ("MB", "Megabyte", "Megabyte"),
    ("GB", "Gigabyte", "Gigabyte"),
    ("TB", "Terabyte", "Terabyte"),
    ("MHz", "Megahertz", "Megahertz"),
    ("GHz", "Gigahertz", "Gigahertz"),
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
        "Kilogramm",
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
        "Kilowattstunde",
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
    elides: false,
    parts: [
        "Fünftel", "Sechstel", "Siebtel", "Achtel", "Neuntel", "Zehntel",
    ],
    several_parts: str::to_owned,
    da_means_of: false,
    units: UNITS_OF_MEASURE,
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

/// Cas d'un souverain, que son nombre suit.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Case {
    Nominative,
    Accusative,
    Dative,
    Genitive,
}

/// Le cas que demande la fin de `before`, ses prénoms (`names`, séparés par
/// « | ») et son titre passés : « unter König », « von Papst Johannes ».
pub(super) fn case_after(before: &str, names: &str) -> Case {
    const TITLES: [&str; 12] = [
        "Herzog", "Herzogs", "Kaiser", "Kaiserin", "Kaisers", "König", "Königin", "Königs",
        "Papst", "Papstes", "Zar", "Zaren",
    ];
    let mut title = "";
    let mut words = before.split_whitespace().rev();
    let word = words.find(|w| {
        if TITLES.contains(w) {
            title = w;
            return false;
        }
        !names.split('|').any(|name| name == *w)
    });
    match &*word.unwrap_or_default().to_lowercase() {
        // « mit dem König Ludwig XIV. », « des Kaisers Karl V. ».
        "dem" if !title.is_empty() => Case::Dative,
        "den" if !title.is_empty() => Case::Accusative,
        "des" if !title.is_empty() => Case::Genitive,
        "der" if title.ends_with("in") => Case::Dative,
        "aus" | "bei" | "mit" | "nach" | "neben" | "seit" | "unter" | "von" | "vor" | "zu"
        | "zwischen" => Case::Dative,
        "durch" | "für" | "gegen" | "ohne" | "um" | "über" => Case::Accusative,
        _ => Case::Nominative,
    }
}

/// « Ludwig XIV. » : « der Vierzehnte » ; « unter Ludwig XIV. » : « dem
/// Vierzehnten ».
pub(super) fn reign(n: u64, female: bool, case: Case) -> String {
    let article = match (case, female) {
        (Case::Nominative, false) | (Case::Dative | Case::Genitive, true) => "der",
        (Case::Nominative | Case::Accusative, true) => "die",
        (Case::Accusative, false) => "den",
        (Case::Dative, false) => "dem",
        (Case::Genitive, false) => "des",
    };
    let mut ordinal = day(n);
    if case == Case::Nominative || case == Case::Accusative && female {
        ordinal.pop();
    }
    let mut letters = ordinal.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    let name: String = first.chain(letters).collect();
    format!("{article} {name}")
}

/// Le rang d'un nom, accordé avec son article : « das dritte Reich », « im
/// zweiten Weltkrieg », « der zweiten Liga ».
pub(super) fn rank(article: &str, n: u64, noun: &str) -> String {
    let mut ordinal = day(n);
    let feminine = [
        "ung", "heit", "keit", "schaft", "ion", "iga", "sse", "ode", "ik", "ie", "tät", "ale",
        "kammer", "runde", "stunde", "stufe", "reihe",
    ];
    let noun = noun.to_lowercase();
    let nominative = match &*article.to_lowercase() {
        "der" => !feminine.iter().any(|end| noun.ends_with(end)),
        article => ["das", "die", "ins", "ans"].contains(&article),
    };
    if nominative {
        ordinal.pop();
    }
    ordinal
}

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

/// « 25.12. », « 25.12.24 », « 25.12.2024 » ; aussi un chapitre (« 3.2. »),
/// une note (« 2.3. ») ou une version (« 3.12.10 »).
static SHORT_DATE: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b(\d{1,2})\.(\d{1,2})\.(\d{4}\b|\d\d\b)?", ""));

/// Mots qui annoncent une date.
const BEFORE_A_DATE: [&str; 59] = [
    "ab",
    "abgabe",
    "abreise",
    "am",
    "anreise",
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
    "geburtstag",
    "geschlossen",
    "gestern",
    "geöffnet",
    "gültig",
    "heiligabend",
    "heute",
    "mittwoch",
    "montag",
    "morgen",
    "neujahr",
    "ostern",
    "pfingsten",
    "samstag",
    "seit",
    "silvester",
    "sonnabend",
    "sonntag",
    "stand",
    "start",
    "stichtag",
    "termin",
    "tag",
    "vom",
    "weihnachten",
    "treffen",
    "ankunft",
    "konzert",
    "hochzeit",
    "premiere",
    "prüfung",
    "sitzung",
    "feier",
    "eröffnung",
    "rückkehr",
    "zeitraum",
    "zum",
    "übermorgen",
    "beginnt",
    "endet",
    "frühestens",
    "spätestens",
    "startet",
];

/// Majuscules de début de phrase, qui ne sont pas des noms : « Zu 3.2. wird
/// nichts beschlossen ».
const OPENING: [&str; 12] = [
    "Aus", "Bei", "Da", "Die", "Es", "Für", "In", "Mit", "Nach", "Und", "Wie", "Zu",
];

/// « Mo., 24.12. » ; sans ponctuation, « so » et « do » sont d'autres mots.
const DAYS: [&str; 7] = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];

/// Mots après lesquels vient un numéro, un renvoi ou une heure, même au-delà
/// du douze (« Kapitel 13.2. », « um 15.10. »).
const BEFORE_A_NUMBER: [&str; 30] = [
    "abbildung",
    "absatz",
    "abschnitt",
    "anhang",
    "anlage",
    "artikel",
    "auf",
    "aufgabe",
    "gegen",
    "gemäß",
    "in",
    "kapitel",
    "laut",
    "note",
    "nummer",
    "paragraf",
    "punkt",
    "punkte",
    "seite",
    "satz",
    "siehe",
    "tabelle",
    "teil",
    "um",
    "unter",
    "vergleiche",
    "version",
    "vertrag",
    "ziffer",
    "ziffern",
];

/// Le premier de deux jours juste avant (« am 3. und »).
static FIRST_DAY: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b\d{1,2}\.~(?:und|oder|bis(?: zum)?|[-–])~$", ""));

/// Une heure juste après (« 3.2. um 10 Uhr », « 3.2., 19:30 Uhr »).
static THEN_AN_HOUR: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"^,?~(?:um|ab|gegen) \d|^,?~\d{1,2}(?:[.:]\d\d)?~Uhr\b", ""));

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

/// Ordinaux et dates sans année.
pub(super) fn in_full(text: &str) -> String {
    let text = IN_ONE.replace_all(text, |c: &Captures| {
        let one = if c.get(2).is_some() { "einer" } else { "einem" };
        let noun = c.get(2).or(c.get(3)).map_or("", |m| m.as_str());
        format!("{} {one} {noun}", &c[1])
    });
    let text = short_dates(&text);
    replace(&ORDINAL, &text, |c, after| {
        let article = c.get(1).map(|m| m.as_str());
        let (noun, month) = match (c.get(5), c.get(6)) {
            (Some(noun), _) => (noun.as_str(), false),
            (None, month) => (month.map_or("", |m| m.as_str()), true),
        };
        // « Seite 12. Kapitel 3 beginnt » : le nom a son propre numéro ; mais
        // « Am 1. Tag 20 km ».
        let numbered = after.trim_start().starts_with(|c: char| c.is_ascii_digit());
        let before = &text[..c.get(0).map_or(0, |m| m.start())];
        if !month && article.is_none() && numbered && ends_with_a_noun(before) {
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
    })
}

/// Le dernier mot de `text`, sans ce qui l'entoure.
fn last_word(text: &str) -> &str {
    let word = text.trim_end().rsplit([' ', '\u{a0}', '(']).next();
    word.unwrap_or_default()
}

/// `text` finit sur un nom (« Seite »), non sur une préposition, même en tête
/// de phrase (« Am », « Zum »).
fn ends_with_a_noun(text: &str) -> bool {
    let word = last_word(text);
    let small = [
        "Am", "Im", "Beim", "Zum", "Vom", "Ab", "Bis", "Seit", "Nach", "In", "Mit", "Dem", "Den",
    ];
    word.starts_with(char::is_uppercase) && !small.contains(&word)
}

/// Ce que dit d'un « 3.2. » ce qui l'entoure.
#[derive(Clone, Copy, PartialEq)]
enum Reads {
    Date,
    Number,
    /// Rien : le nombre, qui se comprend aussi pour une date, quand la date
    /// n'a aucun sens pour un chapitre.
    Unsure,
}

/// « 25.12. » → « 25. Dezember », que la règle des ordinaux lit ; le point
/// d'un chapitre au milieu d'une phrase (« Kapitel 3.1. und 3.2. ») s'en va.
fn short_dates(text: &str) -> String {
    let found: Vec<Captures> = SHORT_DATE.captures_iter(text).collect();
    let span = |i: usize| found[i].get(0).map_or(0..0, |m| m.range());
    // Ceux qu'un mot lie (« 3.1. und 3.2. ») sont tous des dates, ou aucun : le
    // premier nommé (« Kapitel ») ou n'importe lequel daté le dit.
    let mut dates = Vec::with_capacity(found.len());
    while dates.len() < found.len() {
        let first = dates.len();
        let mut end = first + 1;
        while end < found.len() && linked(&text[span(end - 1).end..span(end).start]) {
            end += 1;
        }
        let of = |i: usize| reads(text, &found[i], i > first);
        let date = of(first) != Reads::Number && (first..end).any(|i| of(i) == Reads::Date);
        dates.resize(end, date);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (i, c) in found.iter().enumerate() {
        let (whole, after) = (span(i), &text[span(i).end..]);
        let between = &text[at..whole.start];
        let date = rules::day_month(&c[1], &c[2], &GERMAN.months)
            .filter(|_| dates[i] && !inside_a_number(text, c));
        let range = i > 0 && dates[i - 1] && date.is_some() && matches!(between.trim(), "-" | "–");
        out.push_str(if range { " bis " } else { between });
        at = whole.end;
        let Some((day, month)) = date else {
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
        out.push_str(&format!("{day}. {month}"));
        match c.get(3) {
            Some(year) => out.push_str(&format!(" {}", year.as_str())),
            None if ends_sentence(after, Language::German) => out.push('.'),
            None => {}
        }
    }
    out.push_str(&text[at..]);
    out
}

/// « 192.10.12.24 » : une adresse, non une date.
fn inside_a_number(text: &str, c: &Captures) -> bool {
    let whole = c.get(0).map_or(0..0, |m| m.range());
    let (before, after) = (&text[..whole.start], &text[whole.end..]);
    let digit = |s: &str| s.starts_with(|c: char| c.is_ascii_digit());
    before.ends_with('.')
        || digit(after)
        || c.get(3).is_some() && after.strip_prefix('.').is_some_and(digit)
}

/// Ce qui sépare deux nombres d'une même liste (« 3.1. und 3.2. », « § 3.1.a
/// und 3.2. »).
fn linked(between: &str) -> bool {
    let words: Vec<&str> = between.split_whitespace().collect();
    words.len() <= 2
        && words
            .last()
            .is_some_and(|w| ["und", "oder", "sowie", "bis", "dann", ",", "-", "–"].contains(w))
}

/// Ce que dit de « 3.2. » ce qui l'entoure ; `linked` : un mot de liaison le
/// précède, qui n'annonce rien.
fn reads(text: &str, c: &Captures, linked: bool) -> Reads {
    let whole = c.get(0).map_or(0..0, |m| m.range());
    let (before, after) = (&text[..whole.start], &text[whole.end..]);
    let year = c.get(3).map(|m| m.as_str().len());
    // « 3.12.10 » : une version ; « 03.12.10 » : une date.
    if inside_a_number(text, c) || year == Some(2) && (c[1].len() < 2 || c[2].len() < 2) {
        return Reads::Number;
    }
    let word = last_word(before);
    let bare = word.trim_end_matches([',', ':', ';', '.', '-', '–']);
    let lower = bare.to_lowercase();
    if !linked {
        // « iOS 17.2. », « USB 3.2. ».
        let name = bare.chars().skip(1).any(char::is_uppercase);
        if name || word.starts_with('§') || BEFORE_A_NUMBER.contains(&&*lower) {
            return Reads::Number;
        }
        // « Abgabetermin: 5.6. ».
        let announced = word.ends_with([',', ':', ';', '-', '–']);
        if announced || BEFORE_A_DATE.contains(&&*lower) || DAYS.contains(&bare) && bare != word {
            return Reads::Date;
        }
    }
    if year.is_some() || FIRST_DAY.is_match(before) || THEN_AN_HOUR.is_match(after) {
        return Reads::Date;
    }
    let day: u8 = c[1].parse().unwrap_or(0);
    let next = after.trim_start();
    // « Konzert 3.7. in Berlin », « Ankunft 5.6., Abreise 8.6. », « wurde 5.6.
    // gesehen » : au milieu d'une phrase, le point est celui d'une date.
    let inside =
        after.starts_with(',') || next.len() < after.len() && next.starts_with(char::is_lowercase);
    let announced = bare == word && !bare.is_empty() && !OPENING.contains(&bare);
    if inside && announced && !linked {
        return Reads::Date;
    }
    if day <= 12 {
        return Reads::Unsure;
    }
    let title = before.trim_end().is_empty() || word.ends_with(['.', '!', '?']);
    let date = if title && next.starts_with(char::is_uppercase) {
        // « 13.2. Haftung » : un titre ; « 24.12. Heiligabend » : une date.
        day >= 20
    } else {
        // « Wir nutzen Ubuntu 22.04. » ; au milieu d'une phrase, le point est
        // celui d'une date.
        let ends = next.is_empty() || next.starts_with(char::is_uppercase);
        linked || !ends || !bare.starts_with(char::is_uppercase)
    };
    if date { Reads::Date } else { Reads::Unsure }
}

/// « In 1 Stunde », « seit 1 Jahr » : au datif.
static IN_ONE: LazyLock<Regex> = LazyLock::new(|| {
    rules::pattern(
        r"(?i)\b(in|nach|vor|seit|mit|von|binnen|innerhalb von) 1 (?:(Stunde|Minute|Sekunde|Woche)|(Tag|Monat|Jahr))\b",
        "",
    )
});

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
