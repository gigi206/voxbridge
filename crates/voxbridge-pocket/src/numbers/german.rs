//! Allemand : nombres, dates et heures en toutes lettres.

use super::{Tongue, plain_date};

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
    fractions: [
        ("ein halb", "ein Viertel", "drei Viertel"),
        ("einhalb", "ein Viertel", "drei Viertel"),
    ],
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
