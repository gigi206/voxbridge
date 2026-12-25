//! Portugais (du Brésil) : nombres, dates et heures en toutes lettres.

use super::{Tongue, Unit, agree_after, date_with_de, ordinal_up_to_ten};

const UNITS: [&str; 20] = [
    "zero",
    "um",
    "dois",
    "três",
    "quatro",
    "cinco",
    "seis",
    "sete",
    "oito",
    "nove",
    "dez",
    "onze",
    "doze",
    "treze",
    "catorze",
    "quinze",
    "dezesseis",
    "dezessete",
    "dezoito",
    "dezenove",
];
const TENS: [&str; 10] = [
    "",
    "",
    "vinte",
    "trinta",
    "quarenta",
    "cinquenta",
    "sessenta",
    "setenta",
    "oitenta",
    "noventa",
];
const HUNDREDS: [&str; 10] = [
    "",
    "cento",
    "duzentos",
    "trezentos",
    "quatrocentos",
    "quinhentos",
    "seiscentos",
    "setecentos",
    "oitocentos",
    "novecentos",
];

fn below_100(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => UNITS[n as usize].into(),
        _ if u == 0 => TENS[t].into(),
        _ => format!("{} e {}", TENS[t], UNITS[u]),
    }
}
fn below_1000(n: u64) -> String {
    let (h, r) = ((n / 100) as usize, n % 100);
    match (h, r) {
        (0, _) => below_100(r),
        (1, 0) => "cem".into(),
        (_, 0) => HUNDREDS[h].into(),
        _ => format!("{} e {}", HUNDREDS[h], below_100(r)),
    }
}
/// « e » entre deux groupes quand le second est court ou rond (« mil e
/// vinte », « mil e quinhentos », mais « mil quinhentos e vinte »).
fn join(head: String, rest: u64) -> String {
    if rest < 100 || rest.is_multiple_of(100) {
        format!("{head} e {}", below_1000(rest))
    } else {
        format!("{head} {}", below_1000(rest))
    }
}
fn below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => return below_1000(r),
        1 => "mil".to_owned(),
        t => format!("{} mil", below_1000(t)),
    };
    if r == 0 { head } else { join(head, r) }
}
fn cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let mut rest = n;
    for (size, one, many) in [
        (1_000_000_000, "um bilhão", "bilhões"),
        (1_000_000, "um milhão", "milhões"),
    ] {
        let q = rest / size;
        rest %= size;
        match q {
            0 => {}
            1 => parts.push(one.to_owned()),
            q => parts.push(format!("{} {many}", cardinal(q))),
        }
    }
    match (parts.is_empty(), rest) {
        (true, _) => below_million(rest),
        (false, 0) => parts.join(" "),
        (false, r) if r < 1000 => join(parts.join(" "), r),
        (false, r) => format!("{} {}", parts.join(" "), below_million(r)),
    }
}
const ORDINALS: [&str; 10] = [
    "primeiro", "segundo", "terceiro", "quarto", "quinto", "sexto", "sétimo", "oitavo", "nono",
    "décimo",
];
fn ordinal(n: u64, female: bool) -> String {
    ordinal_up_to_ten(&ORDINALS, n, female).unwrap_or_else(|| cardinal(n))
}
fn day(n: u64) -> String {
    if n == 1 {
        "primeiro".into()
    } else {
        cardinal(n)
    }
}
/// « um » → « uma », « dois » → « duas », « duzentos » → « duzentas ».
fn in_the_feminine(words: &str) -> String {
    let scales = ["milhão", "milhões", "bilhão", "bilhões"];
    agree_after(words, &scales, |w| match w {
        "um" => "uma".into(),
        "dois" => "duas".into(),
        w => w
            .strip_suffix("entos")
            .map_or_else(|| w.into(), |stem| format!("{stem}entas")),
    })
}
fn counted(n: u64, female: bool) -> Option<String> {
    let words = cardinal(n);
    Some(if female {
        in_the_feminine(&words)
    } else {
        words
    })
}
fn time(h: u64, m: u64) -> String {
    // « a hora » : féminin.
    let hour = in_the_feminine(&cardinal(h));
    match m {
        0 if h == 1 => format!("{hour} hora"),
        0 => format!("{hour} horas"),
        m => format!("{hour} e {}", cardinal(m)),
    }
}

const UNITS_OF_MEASURE: &[Unit] = &[
    ("km/h", "quilômetro por hora", "quilômetros por hora"),
    ("m/s", "metro por segundo", "metros por segundo"),
    ("km²", "quilômetro quadrado", "quilômetros quadrados"),
    ("m²", "metro quadrado", "metros quadrados"),
    ("m³", "metro cúbico", "metros cúbicos"),
    ("km", "quilômetro", "quilômetros"),
    ("m", "metro", "metros"),
    ("cm", "centímetro", "centímetros"),
    ("mm", "milímetro", "milímetros"),
    ("kg", "quilo", "quilos"),
    ("g", "grama", "gramas"),
    ("l", "litro", "litros"),
    ("h", "hora", "horas"),
    ("min", "minuto", "minutos"),
    ("s", "segundo", "segundos"),
    ("ha", "hectare", "hectares"),
    ("ml", "mililitro", "mililitros"),
    ("mg", "miligrama", "miligramas"),
    ("kW", "quilowatt", "quilowatts"),
    ("kWh", "quilowatt-hora", "quilowatts-hora"),
    ("MB", "megabyte", "megabytes"),
    ("GB", "gigabyte", "gigabytes"),
    ("TB", "terabyte", "terabytes"),
    ("MHz", "mega-hertz", "mega-hertz"),
    ("GHz", "giga-hertz", "giga-hertz"),
];

pub(super) static PORTUGUESE: Tongue = Tongue {
    cardinal,
    year: cardinal,
    day,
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
        "grau",
        "graus",
        "mil",
        "minuto",
        "minutos",
        "segundo",
        "segundos",
        "dia",
        "dias",
        "mês",
        "meses",
        "ano",
        "anos",
        "metro",
        "metros",
        "quilômetro",
        "quilômetros",
        "quilómetro",
        "quilómetros",
        "quilo",
        "quilos",
        "centímetro",
        "centímetros",
        "milímetro",
        "milímetros",
        "grama",
        "gramas",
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
        "pessoa",
        "pessoas",
        "vez",
        "vezes",
        "página",
        "páginas",
        "mulher",
        "mulheres",
    ],
    pound_female: true,
    decimal: "vírgula",
    percent: "por cento",
    minus: "menos",
    range: "a",
    degree: ("grau", "graus"),
    euro: ("euro", "euros"),
    dollar: ("dólar", "dólares"),
    real: ("real", "reais"),
    pound: ("libra", "libras"),
    yen: ("iene", "ienes"),
    plus: "mais",
    equals: "igual a",
    per: "por",
    cents: " e",
    fractions: [
        [
            "meio",
            "um quarto",
            "três quartos",
            "um terço",
            "dois terços",
        ],
        [
            "e meio",
            "e um quarto",
            "e três quartos",
            "e um terço",
            "e dois terços",
        ],
    ],
    half_female: ["meia", "e meia"],
    elides: false,
    parts: ["quinto", "sexto", "sétimo", "oitavo", "nono", "décimo"],
    several_parts: |part| format!("{part}s"),
    units: UNITS_OF_MEASURE,
    address: ("ponto", "arroba"),
    months: [
        "janeiro",
        "fevereiro",
        "março",
        "abril",
        "maio",
        "junho",
        "julho",
        "agosto",
        "setembro",
        "outubro",
        "novembro",
        "dezembro",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portuguese_numbers() {
        for (n, s) in [
            (21, "vinte e um"),
            (100, "cem"),
            (123, "cento e vinte e três"),
            (1000, "mil"),
            (1020, "mil e vinte"),
            (1500, "mil e quinhentos"),
            (1520, "mil quinhentos e vinte"),
            (2016, "dois mil e dezesseis"),
            (1_000_000, "um milhão"),
            (2_000_005, "dois milhões e cinco"),
        ] {
            assert_eq!(cardinal(n), s, "{n}");
        }
    }
}
