//! Espagnol : nombres, dates et heures en toutes lettres.

use super::{Tongue, Unit, agree_after, date_with_de, ordinal_up_to_ten};

const UNITS: [&str; 30] = [
    "cero",
    "uno",
    "dos",
    "tres",
    "cuatro",
    "cinco",
    "seis",
    "siete",
    "ocho",
    "nueve",
    "diez",
    "once",
    "doce",
    "trece",
    "catorce",
    "quince",
    "dieciséis",
    "diecisiete",
    "dieciocho",
    "diecinueve",
    "veinte",
    "veintiuno",
    "veintidós",
    "veintitrés",
    "veinticuatro",
    "veinticinco",
    "veintiséis",
    "veintisiete",
    "veintiocho",
    "veintinueve",
];
const TENS: [&str; 10] = [
    "",
    "",
    "",
    "treinta",
    "cuarenta",
    "cincuenta",
    "sesenta",
    "setenta",
    "ochenta",
    "noventa",
];
const HUNDREDS: [&str; 10] = [
    "",
    "ciento",
    "doscientos",
    "trescientos",
    "cuatrocientos",
    "quinientos",
    "seiscientos",
    "setecientos",
    "ochocientos",
    "novecientos",
];

fn below_100(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..30 => UNITS[n as usize].into(),
        _ if u == 0 => TENS[t].into(),
        _ => format!("{} y {}", TENS[t], UNITS[u]),
    }
}
fn below_1000(n: u64) -> String {
    let (h, r) = ((n / 100) as usize, n % 100);
    match (h, r) {
        (0, _) => below_100(r),
        (1, 0) => "cien".into(),
        (_, 0) => HUNDREDS[h].into(),
        _ => format!("{} {}", HUNDREDS[h], below_100(r)),
    }
}
/// Devant « mil », « millones » : « uno » → « un », « veintiuno » → « veintiún ».
fn apocope(s: String) -> String {
    if let Some(x) = s.strip_suffix("veintiuno") {
        format!("{x}veintiún")
    } else if let Some(x) = s.strip_suffix("uno") {
        format!("{x}un")
    } else {
        s
    }
}
fn below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => String::new(),
        1 => "mil".into(),
        t => format!("{} mil", apocope(below_1000(t))),
    };
    match (t, r) {
        (0, _) => below_1000(r),
        (_, 0) => head,
        _ => format!("{head} {}", below_1000(r)),
    }
}
fn cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let (b, rest) = (n / 1_000_000_000_000, n % 1_000_000_000_000);
    match b {
        0 => {}
        1 => parts.push("un billón".into()),
        b => parts.push(format!("{} billones", apocope(below_million(b)))),
    }
    // « mil millones » pour un milliard.
    let (m, rest) = (rest / 1_000_000, rest % 1_000_000);
    match m {
        0 => {}
        1 => parts.push("un millón".into()),
        m => parts.push(format!("{} millones", apocope(below_million(m)))),
    }
    if rest > 0 || parts.is_empty() {
        parts.push(below_million(rest));
    }
    parts.join(" ")
}
const ORDINALS: [&str; 10] = [
    "primero", "segundo", "tercero", "cuarto", "quinto", "sexto", "séptimo", "octavo", "noveno",
    "décimo",
];
fn ordinal(n: u64, female: bool) -> String {
    ordinal_up_to_ten(&ORDINALS, n, female).unwrap_or_else(|| cardinal(n))
}
/// « uno » → « una », « doscientos » → « doscientas ».
fn in_the_feminine(words: &str) -> String {
    let scales = ["millón", "millones", "billón", "billones"];
    agree_after(words, &scales, |w| match w {
        "uno" => "una".into(),
        "veintiuno" => "veintiuna".into(),
        w => w
            .strip_suffix("ientos")
            .map_or_else(|| w.into(), |stem| format!("{stem}ientas")),
    })
}
fn counted(n: u64, female: bool) -> Option<String> {
    let words = cardinal(n);
    Some(if female {
        in_the_feminine(&words)
    } else {
        apocope(words)
    })
}
fn time(h: u64, m: u64) -> String {
    // « la hora » : féminin.
    let hour = in_the_feminine(&cardinal(h));
    match m {
        0 => format!("{hour} en punto"),
        m => format!("{hour} y {}", cardinal(m)),
    }
}

const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "kilómetro por hora", "kilómetros por hora"),
    ("m/s", "metro por segundo", "metros por segundo"),
    ("km²", "kilómetro cuadrado", "kilómetros cuadrados"),
    ("m²", "metro cuadrado", "metros cuadrados"),
    ("m³", "metro cúbico", "metros cúbicos"),
    ("km", "kilómetro", "kilómetros"),
    ("m", "metro", "metros"),
    ("cm", "centímetro", "centímetros"),
    ("mm", "milímetro", "milímetros"),
    ("kg", "kilo", "kilos"),
    ("g", "gramo", "gramos"),
    ("l", "litro", "litros"),
    ("h", "hora", "horas"),
    ("min", "minuto", "minutos"),
    ("s", "segundo", "segundos"),
    ("ha", "hectárea", "hectáreas"),
    ("ml", "mililitro", "mililitros"),
    ("mg", "miligramo", "miligramos"),
    ("kW", "kilovatio", "kilovatios"),
    ("kWh", "kilovatio hora", "kilovatios hora"),
    ("MB", "megabyte", "megabytes"),
    ("GB", "gigabyte", "gigabytes"),
    ("TB", "terabyte", "terabytes"),
    ("MHz", "megahercio", "megahercios"),
    ("GHz", "gigahercio", "gigahercios"),
];

pub(super) static SPANISH: Tongue = Tongue {
    cardinal,
    year: cardinal,
    day: cardinal,
    date: date_with_de,
    time,
    ordinal: Some(ordinal),
    counted,
    of: " de",
    male: &[
        "euro",
        "euros",
        "dólar",
        "dólares",
        "grado",
        "grados",
        "millón",
        "millones",
        "billón",
        "billones",
        "mil",
        "minuto",
        "minutos",
        "segundo",
        "segundos",
        "día",
        "días",
        "mes",
        "meses",
        "año",
        "años",
        "metro",
        "metros",
        "kilómetro",
        "kilómetros",
        "kilo",
        "kilos",
        "centímetro",
        "centímetros",
        "milímetro",
        "milímetros",
        "gramo",
        "gramos",
        "litro",
        "litros",
    ],
    female: &[
        "libra",
        "libras",
        "hora",
        "horas",
        "semana",
        "semanas",
        "tonelada",
        "toneladas",
        "persona",
        "personas",
        "vez",
        "veces",
        "página",
        "páginas",
        "mujer",
        "mujeres",
    ],
    pound_female: true,
    decimal: "coma",
    percent: "por ciento",
    minus: "menos",
    range: "a",
    degree: ("grado", "grados"),
    euro: ("euro", "euros"),
    dollar: ("dólar", "dólares"),
    real: ("real", "reales"),
    pound: ("libra", "libras"),
    yen: ("yen", "yenes"),
    plus: "más",
    equals: "igual a",
    per: "por",
    cents: " con",
    fractions: [
        [
            "medio",
            "un cuarto",
            "tres cuartos",
            "un tercio",
            "dos tercios",
        ],
        [
            "y medio",
            "y cuarto",
            "y tres cuartos",
            "y un tercio",
            "y dos tercios",
        ],
    ],
    half_female: ["media", "y media"],
    elides: false,
    parts: ["quinto", "sexto", "séptimo", "octavo", "noveno", "décimo"],
    several_parts: |part| format!("{part}s"),
    units: UNITS_OF_MEASURE,
    address: ("punto", "arroba"),
    months: [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanish_numbers() {
        for (n, s) in [
            (0, "cero"),
            (21, "veintiuno"),
            (31, "treinta y uno"),
            (100, "cien"),
            (101, "ciento uno"),
            (500, "quinientos"),
            (1000, "mil"),
            (2016, "dos mil dieciséis"),
            (21_000, "veintiún mil"),
            (1_000_000, "un millón"),
            (2_000_000, "dos millones"),
            (1_000_000_000, "mil millones"),
        ] {
            assert_eq!(cardinal(n), s, "{n}");
        }
    }
}
