//! Néerlandais : nombres, dates et heures en toutes lettres.

use super::{Tongue, Unit, plain_date};

const UNITS: [&str; 20] = [
    "nul",
    "een",
    "twee",
    "drie",
    "vier",
    "vijf",
    "zes",
    "zeven",
    "acht",
    "negen",
    "tien",
    "elf",
    "twaalf",
    "dertien",
    "veertien",
    "vijftien",
    "zestien",
    "zeventien",
    "achttien",
    "negentien",
];
const TENS: [&str; 10] = [
    "", "", "twintig", "dertig", "veertig", "vijftig", "zestig", "zeventig", "tachtig", "negentig",
];

fn below_100(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => UNITS[n as usize].into(),
        _ if u == 0 => TENS[t].into(),
        // « tweeëntwintig », « drieëntwintig » ; « eenentwintig ».
        _ => {
            let unit = UNITS[u];
            let and = if unit.ends_with("ee") || unit.ends_with("ie") {
                "ën"
            } else {
                "en"
            };
            format!("{unit}{and}{}", TENS[t])
        }
    }
}
fn below_1000(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = match h {
        0 => String::new(),
        1 => "honderd".into(),
        h => format!("{}honderd", UNITS[h as usize]),
    };
    match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", below_100(r)),
    }
}
fn below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => return below_1000(r),
        1 => "duizend".to_owned(),
        t => format!("{}duizend", below_1000(t)),
    };
    if r == 0 {
        head
    } else {
        format!("{head} {}", below_1000(r))
    }
}
fn cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let mut rest = n;
    for (size, name) in [(1_000_000_000, "miljard"), (1_000_000, "miljoen")] {
        let q = rest / size;
        rest %= size;
        if q > 0 {
            parts.push(format!("{} {name}", cardinal(q)));
        }
    }
    if rest > 0 || parts.is_empty() {
        parts.push(below_million(rest));
    }
    parts.join(" ")
}
fn year(n: u64) -> String {
    match n {
        1100..2000 => {
            let r = n % 100;
            let tail = if r > 0 { below_100(r) } else { String::new() };
            format!("{}honderd{tail}", below_100(n / 100))
        }
        _ => cardinal(n),
    }
}
/// « eerste », « twaalfde », « eenentwintigste ».
fn ordinal(n: u64, _female: bool) -> String {
    let words = cardinal(n);
    let unit = match n % 100 {
        unit @ 1..20 => UNITS[unit as usize],
        _ => return format!("{words}ste"),
    };
    let head = words.strip_suffix(unit).unwrap_or_default();
    match unit {
        "een" => format!("{head}eerste"),
        "drie" => format!("{head}derde"),
        "acht" => format!("{head}achtste"),
        unit => format!("{head}{unit}de"),
    }
}
/// « Lodewijk XIV » : « de Veertiende ».
pub(super) fn reign(n: u64) -> String {
    format!("de {}", ordinal(n, false))
}
fn time(h: u64, m: u64) -> String {
    match m {
        0 => format!("{} uur", cardinal(h)),
        m => format!("{} uur {}", cardinal(h), cardinal(m)),
    }
}

const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "kilometer per uur", "kilometer per uur"),
    ("km/u", "kilometer per uur", "kilometer per uur"),
    ("m/s", "meter per seconde", "meter per seconde"),
    ("km²", "vierkante kilometer", "vierkante kilometer"),
    ("m²", "vierkante meter", "vierkante meter"),
    ("m³", "kubieke meter", "kubieke meter"),
    ("cm²", "vierkante centimeter", "vierkante centimeter"),
    ("mm²", "vierkante millimeter", "vierkante millimeter"),
    ("km³", "kubieke kilometer", "kubieke kilometer"),
    ("cm³", "kubieke centimeter", "kubieke centimeter"),
    ("mm³", "kubieke millimeter", "kubieke millimeter"),
    ("km", "kilometer", "kilometer"),
    ("m", "meter", "meter"),
    ("cm", "centimeter", "centimeter"),
    ("mm", "millimeter", "millimeter"),
    ("kg", "kilo", "kilo"),
    ("g", "gram", "gram"),
    ("l", "liter", "liter"),
    ("h", "uur", "uur"),
    ("u", "uur", "uur"),
    ("min", "minuut", "minuten"),
    ("s", "seconde", "seconden"),
    ("ha", "hectare", "hectare"),
    ("ml", "milliliter", "milliliter"),
    ("mg", "milligram", "milligram"),
    ("kW", "kilowatt", "kilowatt"),
    ("kWh", "kilowattuur", "kilowattuur"),
    ("MB", "megabyte", "megabyte"),
    ("GB", "gigabyte", "gigabyte"),
    ("TB", "terabyte", "terabyte"),
    ("MHz", "megahertz", "megahertz"),
    ("GHz", "gigahertz", "gigahertz"),
];

pub(super) static DUTCH: Tongue = Tongue {
    cardinal,
    year,
    day: cardinal,
    date: plain_date,
    time,
    ordinal: Some(ordinal),
    counted: |_, _| None,
    of: "",
    male: &[],
    female: &[],
    pound_female: false,
    decimal: "komma",
    percent: "procent",
    minus: "min",
    range: "tot",
    degree: ("graad", "graden"),
    euro: ("euro", "euro"),
    dollar: ("dollar", "dollar"),
    real: ("real", "reais"),
    pound: ("pond", "pond"),
    yen: ("yen", "yen"),
    plus: "plus",
    equals: "is gelijk aan",
    per: "per",
    cents: "",
    fractions: [
        [
            "een half",
            "een kwart",
            "drie kwart",
            "een derde",
            "twee derde",
        ],
        [
            "en een half",
            "en een kwart",
            "en drie kwart",
            "en een derde",
            "en twee derde",
        ],
    ],
    half_female: ["een half", "en een half"],
    elides: false,
    parts: ["vijfde", "zesde", "zevende", "achtste", "negende", "tiende"],
    several_parts: str::to_owned,
    da_means_of: false,
    units: UNITS_OF_MEASURE,
    address: ("punt", "apenstaartje"),
    months: [
        "januari",
        "februari",
        "maart",
        "april",
        "mei",
        "juni",
        "juli",
        "augustus",
        "september",
        "oktober",
        "november",
        "december",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dutch_numbers() {
        for (n, s) in [
            (1, "een"),
            (21, "eenentwintig"),
            (22, "tweeëntwintig"),
            (23, "drieëntwintig"),
            (100, "honderd"),
            (101, "honderdeen"),
            (1000, "duizend"),
            (2016, "tweeduizend zestien"),
            (1_000_000, "een miljoen"),
        ] {
            assert_eq!(cardinal(n), s, "{n}");
        }
        assert_eq!(year(1990), "negentienhonderdnegentig");
        for (n, s) in [
            (1, "eerste"),
            (2, "tweede"),
            (3, "derde"),
            (8, "achtste"),
            (12, "twaalfde"),
            (19, "negentiende"),
            (20, "twintigste"),
            (21, "eenentwintigste"),
            (100, "honderdste"),
            (103, "honderdderde"),
        ] {
            assert_eq!(ordinal(n, false), s, "{n}");
        }
    }
}
