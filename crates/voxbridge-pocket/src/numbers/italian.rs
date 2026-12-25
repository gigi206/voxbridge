//! Italien : nombres, dates et heures en toutes lettres.

use super::{Tongue, Unit, ordinal_up_to_ten, plain_date};

const UNITS: [&str; 20] = [
    "zero",
    "uno",
    "due",
    "tre",
    "quattro",
    "cinque",
    "sei",
    "sette",
    "otto",
    "nove",
    "dieci",
    "undici",
    "dodici",
    "tredici",
    "quattordici",
    "quindici",
    "sedici",
    "diciassette",
    "diciotto",
    "diciannove",
];
const TENS: [&str; 10] = [
    "",
    "",
    "venti",
    "trenta",
    "quaranta",
    "cinquanta",
    "sessanta",
    "settanta",
    "ottanta",
    "novanta",
];

/// « tre » final d'un nombre composé : « ventitré ».
fn accent(s: String, n: u64) -> String {
    if n > 3 && n % 10 == 3 && n % 100 != 13 {
        match s.strip_suffix("tre") {
            Some(x) => format!("{x}tré"),
            None => s,
        }
    } else {
        s
    }
}
fn below_100(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => UNITS[n as usize].into(),
        _ if u == 0 => TENS[t].into(),
        // Élision devant « uno » et « otto » : « ventuno », « trentotto ».
        _ if u == 1 || u == 8 => {
            let tens = TENS[t];
            format!("{}{}", &tens[..tens.len() - 1], UNITS[u])
        }
        _ => format!("{}{}", TENS[t], UNITS[u]),
    }
}
fn below_1000(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = match h {
        0 => String::new(),
        1 => "cento".into(),
        h => format!("{}cento", UNITS[h as usize]),
    };
    let s = match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", below_100(r)),
    };
    accent(s, n)
}
fn below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => String::new(),
        1 => "mille".into(),
        t => format!("{}mila", below_1000(t)),
    };
    match (t, r) {
        (_, 0) if t > 0 => head,
        _ => format!("{head}{}", below_1000(r)),
    }
}
fn cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let mut rest = n;
    for (size, one, many) in [
        (1_000_000_000, "un miliardo", "miliardi"),
        (1_000_000, "un milione", "milioni"),
    ] {
        let q = rest / size;
        rest %= size;
        match q {
            0 => {}
            1 => parts.push(one.to_owned()),
            q => parts.push(format!("{} {many}", cardinal(q))),
        }
    }
    if rest > 0 || parts.is_empty() {
        parts.push(below_million(rest));
    }
    parts.join(" ")
}
const ORDINALS: [&str; 10] = [
    "primo", "secondo", "terzo", "quarto", "quinto", "sesto", "settimo", "ottavo", "nono", "decimo",
];
fn ordinal(n: u64, female: bool) -> String {
    ordinal_up_to_ten(&ORDINALS, n, female).unwrap_or_else(|| {
        let words = cardinal(n);
        // « ventitreesimo », « ventiseiesimo » : la voyelle se dit.
        let stem = if words.ends_with("tré") || words.ends_with("tre") || words.ends_with("sei") {
            words.replace("tré", "tre")
        } else {
            words[..words.len() - 1].to_owned()
        };
        format!("{stem}esim{}", if female { "a" } else { "o" })
    })
}
fn day(n: u64) -> String {
    if n == 1 { "primo".into() } else { cardinal(n) }
}
fn counted(n: u64, female: bool) -> Option<String> {
    (n == 1).then(|| if female { "una" } else { "un" }.to_owned())
}
fn time(h: u64, m: u64) -> String {
    // « l'una » ; « le ventuno ».
    let hour = if h == 1 { "una".into() } else { cardinal(h) };
    match m {
        0 => hour,
        m => format!("{hour} e {}", cardinal(m)),
    }
}

const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "chilometro orario", "chilometri orari"),
    ("m/s", "metro al secondo", "metri al secondo"),
    ("km²", "chilometro quadrato", "chilometri quadrati"),
    ("m²", "metro quadrato", "metri quadrati"),
    ("m³", "metro cubo", "metri cubi"),
    ("cm²", "centimetro quadrato", "centimetri quadrati"),
    ("mm²", "millimetro quadrato", "millimetri quadrati"),
    ("km³", "chilometro cubo", "chilometri cubi"),
    ("cm³", "centimetro cubo", "centimetri cubi"),
    ("mm³", "millimetro cubo", "millimetri cubi"),
    ("km", "chilometro", "chilometri"),
    ("m", "metro", "metri"),
    ("cm", "centimetro", "centimetri"),
    ("mm", "millimetro", "millimetri"),
    ("kg", "chilo", "chili"),
    ("g", "grammo", "grammi"),
    ("l", "litro", "litri"),
    ("h", "ora", "ore"),
    ("min", "minuto", "minuti"),
    ("s", "secondo", "secondi"),
    ("ha", "ettaro", "ettari"),
    ("ml", "millilitro", "millilitri"),
    ("mg", "milligrammo", "milligrammi"),
    ("kW", "chilowatt", "chilowatt"),
    ("kWh", "chilowattora", "chilowattora"),
    ("MB", "megabyte", "megabyte"),
    ("GB", "gigabyte", "gigabyte"),
    ("TB", "terabyte", "terabyte"),
    ("MHz", "megahertz", "megahertz"),
    ("GHz", "gigahertz", "gigahertz"),
];

pub(super) static ITALIAN: Tongue = Tongue {
    cardinal,
    year: cardinal,
    day,
    date: plain_date,
    time,
    ordinal: Some(ordinal),
    counted,
    of: " di",
    male: &[
        "euro", "dollaro", "grado", "milione", "miliardo", "giorno", "mese", "anno",
    ],
    female: &[
        "sterlina",
        "ora",
        "settimana",
        "tonnellata",
        "persona",
        "volta",
        "pagina",
    ],
    pound_female: true,
    decimal: "virgola",
    percent: "per cento",
    minus: "meno",
    range: "a",
    degree: ("grado", "gradi"),
    euro: ("euro", "euro"),
    dollar: ("dollaro", "dollari"),
    real: ("real", "reais"),
    pound: ("sterlina", "sterline"),
    yen: ("yen", "yen"),
    plus: "più",
    equals: "uguale a",
    per: "per",
    cents: " e",
    fractions: [
        ["mezzo", "un quarto", "tre quarti", "un terzo", "due terzi"],
        [
            "e mezzo",
            "e un quarto",
            "e tre quarti",
            "e un terzo",
            "e due terzi",
        ],
    ],
    half_female: ["mezza", "e mezza"],
    elides: true,
    parts: ["quinto", "sesto", "settimo", "ottavo", "nono", "decimo"],
    several_parts: |part| format!("{}i", &part[..part.len() - 1]),
    da_means_of: false,
    units: UNITS_OF_MEASURE,
    address: ("punto", "chiocciola"),
    months: [
        "gennaio",
        "febbraio",
        "marzo",
        "aprile",
        "maggio",
        "giugno",
        "luglio",
        "agosto",
        "settembre",
        "ottobre",
        "novembre",
        "dicembre",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn italian_numbers() {
        for (n, s) in [
            (1, "uno"),
            (21, "ventuno"),
            (23, "ventitré"),
            (28, "ventotto"),
            (13, "tredici"),
            (100, "cento"),
            (103, "centotré"),
            (1000, "mille"),
            (2016, "duemilasedici"),
            (1_000_000, "un milione"),
            (2_000_000, "due milioni"),
        ] {
            assert_eq!(cardinal(n), s, "{n}");
        }
    }
}
