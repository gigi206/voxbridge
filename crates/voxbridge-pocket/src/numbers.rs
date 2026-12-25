//! Nombres en toutes lettres pour l'allemand, l'espagnol, l'italien, le
//! portugais et le néerlandais : leurs voix lisent les chiffres comme du
//! charabia (« 8% » → « Gasmarkt » ; essai du 2026-12-18, retranscrit par
//! Nemotron). L'anglais lit les siens ; seuls « € » et « £ », absents de son
//! vocabulaire, y deviennent des mots. Le français a [`crate::letters`].
//!
//! Ce qui revient dans une traduction parlée : nombres, décimales, pour cent,
//! monnaies, heures, dates, années, signes « - » et « – » entre nombres.
//! L'ordre des règles compte (une date avant un nombre, une heure avant une
//! décimale).

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::Language;
use crate::rules::{self, apart};

/// Signes monétaires ; « US$ » et « R$ » avant le « $ » qu'ils contiennent.
const SIGN: &str = r"\bUS\$|\bR\$|[€$£¥]";
/// Mots d'échelle que la monnaie suit (« $5 Millionen » se dit « fünf
/// Millionen Dollar »), toutes langues confondues.
const SCALE: &str = "Billionen|Billion|billones|billón|Milliarden|Milliarde|miliardi|miliardo|\
                     miljard|Millionen|Million|millones|millón|milioni|milione|milhões|milhão|\
                     bilhões|bilhão|miljoen|Tausend|tausend|duizend|mille|mila|mil";

/// Mots d'une langue.
struct Tongue {
    /// Nombre entier (au plus 15 chiffres).
    cardinal: fn(u64) -> String,
    /// Année (allemand et néerlandais : « neunzehnhundertneunzig »).
    year: fn(u64) -> String,
    /// Jour d'une date (allemand : « am einunddreißigsten »).
    day: fn(u64) -> String,
    /// Date : jour, mois, année déjà en lettres.
    date: fn(&str, &str, &str) -> String,
    /// Heure (heures, minutes) ; `word` : « Uhr » ou « uur » suivait.
    time: fn(u64, u64) -> String,
    /// Ordinal (« 1º », « 2ª ») ; `None` : cardinal.
    ordinal: Option<fn(u64, bool) -> String>,
    /// Nombre devant un nom, du féminin ou non, s'il ne s'y dit pas comme
    /// seul (« ein Euro », « doscientas libras »).
    counted: fn(u64, bool) -> Option<String>,
    /// Entre des millions ronds et ce qu'ils comptent (« un millón de euros »).
    of: &'static str,
    /// Noms écrits en toutes lettres devant lesquels le nombre s'accorde :
    /// masculins ou neutres, puis féminins.
    male: &'static [&'static str],
    female: &'static [&'static str],
    decimal: &'static str,
    percent: &'static str,
    minus: &'static str,
    /// « 10-20 ».
    range: &'static str,
    /// Degrés (un, plusieurs).
    degree: (&'static str, &'static str),
    /// €, $, R$, £ : (un, plusieurs).
    euro: (&'static str, &'static str),
    dollar: (&'static str, &'static str),
    real: (&'static str, &'static str),
    pound: (&'static str, &'static str),
    /// « libra », « sterlina » : féminin.
    pound_female: bool,
    yen: (&'static str, &'static str),
    /// « 5+ », « = », et « / » après un montant (« 30 €/Monat »).
    plus: &'static str,
    equals: &'static str,
    per: &'static str,
    /// ½, ¼, ¾ : seuls, puis après un nombre (« zwei einhalb »).
    fractions: [(&'static str, &'static str, &'static str); 2],
    /// « . » et « @ » d'une adresse.
    address: (&'static str, &'static str),
    months: [&'static str; 12],
}

fn tongue(language: Language) -> &'static Tongue {
    match language {
        Language::German => &GERMAN,
        Language::Spanish => &SPANISH,
        Language::Italian => &ITALIAN,
        Language::Portuguese => &PORTUGUESE,
        Language::Dutch => &DUTCH,
        Language::English | Language::French => unreachable!("pas de règles ici"),
    }
}

// ---------------------------------------------------------------- allemand

const DE_UNITS: [&str; 20] = [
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
const DE_TENS: [&str; 10] = [
    "", "", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig",
];

/// Moins de 100 ; `prefix` : devant un autre mot (« ein » et non « eins »).
fn de_99(n: u64, prefix: bool) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        1 if prefix => "ein".into(),
        0..20 => DE_UNITS[n as usize].into(),
        _ if u == 0 => DE_TENS[t].into(),
        _ => format!(
            "{}und{}",
            if u == 1 { "ein" } else { DE_UNITS[u] },
            DE_TENS[t]
        ),
    }
}
fn de_999(n: u64, prefix: bool) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = if h > 0 {
        format!("{}hundert", de_99(h, true))
    } else {
        String::new()
    };
    match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", de_99(r, prefix)),
    }
}
fn de_cardinal(n: u64) -> String {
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
            q => parts.push(format!("{} {many}", de_cardinal(q))),
        }
    }
    let (t, r) = (rest / 1000, rest % 1000);
    let mut low = String::new();
    if t > 0 {
        low.push_str(&format!("{}tausend", de_999(t, true)));
    }
    if r > 0 {
        low.push_str(&de_999(r, false));
    }
    if !low.is_empty() {
        parts.push(low);
    }
    parts.join(" ")
}
fn de_year(n: u64) -> String {
    match n {
        1100..2000 => {
            let r = n % 100;
            let tail = if r > 0 {
                de_99(r, false)
            } else {
                String::new()
            };
            format!("{}hundert{tail}", de_99(n / 100, true))
        }
        _ => de_cardinal(n),
    }
}
/// Ordinal au datif, après « am » (« am einunddreißigsten Januar »).
fn de_day(n: u64) -> String {
    match n {
        1 => "ersten".into(),
        3 => "dritten".into(),
        7 => "siebten".into(),
        8 => "achten".into(),
        2..20 => format!("{}ten", de_cardinal(n)),
        _ => format!("{}sten", de_cardinal(n)),
    }
}
fn de_date(day: &str, month: &str, year: &str) -> String {
    format!("{day} {month} {year}").trim_end().to_owned()
}
fn de_counted(n: u64, female: bool) -> Option<String> {
    (n == 1).then(|| if female { "eine" } else { "ein" }.to_owned())
}
fn de_time(h: u64, m: u64) -> String {
    let hour = de_counted(h, false).unwrap_or_else(|| de_cardinal(h));
    match m {
        0 => format!("{hour} Uhr"),
        m => format!("{hour} Uhr {}", de_cardinal(m)),
    }
}

static GERMAN: Tongue = Tongue {
    cardinal: de_cardinal,
    year: de_year,
    day: de_day,
    date: de_date,
    time: de_time,
    ordinal: None,
    counted: de_counted,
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

/// Accorde les mots qui suivent le dernier des `scales` (des noms masculins,
/// devant lesquels le nombre ne change pas).
fn agree_after(words: &str, scales: &[&str], agree: impl Fn(&str) -> String) -> String {
    let words: Vec<&str> = words.split(' ').collect();
    let start = words
        .iter()
        .rposition(|w| scales.contains(w))
        .map_or(0, |i| i + 1);
    let said: Vec<String> = words
        .iter()
        .enumerate()
        .map(|(i, w)| if i < start { (*w).to_owned() } else { agree(w) })
        .collect();
    said.join(" ")
}

// ---------------------------------------------------------------- espagnol

const ES_UNITS: [&str; 30] = [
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
const ES_TENS: [&str; 10] = [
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
const ES_HUNDREDS: [&str; 10] = [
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

fn es_99(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..30 => ES_UNITS[n as usize].into(),
        _ if u == 0 => ES_TENS[t].into(),
        _ => format!("{} y {}", ES_TENS[t], ES_UNITS[u]),
    }
}
fn es_999(n: u64) -> String {
    let (h, r) = ((n / 100) as usize, n % 100);
    match (h, r) {
        (0, _) => es_99(r),
        (1, 0) => "cien".into(),
        (_, 0) => ES_HUNDREDS[h].into(),
        _ => format!("{} {}", ES_HUNDREDS[h], es_99(r)),
    }
}
/// Devant « mil », « millones » : « uno » → « un », « veintiuno » → « veintiún ».
fn es_apocope(s: String) -> String {
    if let Some(x) = s.strip_suffix("veintiuno") {
        format!("{x}veintiún")
    } else if let Some(x) = s.strip_suffix("uno") {
        format!("{x}un")
    } else {
        s
    }
}
fn es_below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => String::new(),
        1 => "mil".into(),
        t => format!("{} mil", es_apocope(es_999(t))),
    };
    match (t, r) {
        (0, _) => es_999(r),
        (_, 0) => head,
        _ => format!("{head} {}", es_999(r)),
    }
}
fn es_cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let (b, rest) = (n / 1_000_000_000_000, n % 1_000_000_000_000);
    match b {
        0 => {}
        1 => parts.push("un billón".into()),
        b => parts.push(format!("{} billones", es_apocope(es_below_million(b)))),
    }
    // « mil millones » pour un milliard.
    let (m, rest) = (rest / 1_000_000, rest % 1_000_000);
    match m {
        0 => {}
        1 => parts.push("un millón".into()),
        m => parts.push(format!("{} millones", es_apocope(es_below_million(m)))),
    }
    if rest > 0 || parts.is_empty() {
        parts.push(es_below_million(rest));
    }
    parts.join(" ")
}
fn es_ordinal(n: u64, female: bool) -> String {
    const M: [&str; 10] = [
        "primero", "segundo", "tercero", "cuarto", "quinto", "sexto", "séptimo", "octavo",
        "noveno", "décimo",
    ];
    match n {
        1..=10 => {
            let m = M[(n - 1) as usize];
            if female {
                format!("{}a", &m[..m.len() - 1])
            } else {
                m.into()
            }
        }
        _ => es_cardinal(n),
    }
}
fn es_date(day: &str, month: &str, year: &str) -> String {
    match year {
        "" => format!("{day} de {month}"),
        y => format!("{day} de {month} de {y}"),
    }
}
/// « uno » → « una », « doscientos » → « doscientas ».
fn es_female(words: &str) -> String {
    let scales = ["millón", "millones", "billón", "billones"];
    agree_after(words, &scales, |w| match w {
        "uno" => "una".into(),
        "veintiuno" => "veintiuna".into(),
        w => w
            .strip_suffix("ientos")
            .map_or_else(|| w.into(), |stem| format!("{stem}ientas")),
    })
}
fn es_counted(n: u64, female: bool) -> Option<String> {
    let words = es_cardinal(n);
    Some(if female {
        es_female(&words)
    } else {
        es_apocope(words)
    })
}
fn es_time(h: u64, m: u64) -> String {
    // « la hora » : féminin.
    let hour = es_female(&es_cardinal(h));
    match m {
        0 => format!("{hour} en punto"),
        m => format!("{hour} y {}", es_cardinal(m)),
    }
}

static SPANISH: Tongue = Tongue {
    cardinal: es_cardinal,
    year: es_cardinal,
    day: es_cardinal,
    date: es_date,
    time: es_time,
    ordinal: Some(es_ordinal),
    counted: es_counted,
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
    fractions: [
        ("medio", "un cuarto", "tres cuartos"),
        ("y medio", "y cuarto", "y tres cuartos"),
    ],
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

// ----------------------------------------------------------------- italien

const IT_UNITS: [&str; 20] = [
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
const IT_TENS: [&str; 10] = [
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
fn it_accent(s: String, n: u64) -> String {
    if n > 3 && n % 10 == 3 && n % 100 != 13 {
        match s.strip_suffix("tre") {
            Some(x) => format!("{x}tré"),
            None => s,
        }
    } else {
        s
    }
}
fn it_99(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => IT_UNITS[n as usize].into(),
        _ if u == 0 => IT_TENS[t].into(),
        // Élision devant « uno » et « otto » : « ventuno », « trentotto ».
        _ if u == 1 || u == 8 => {
            let tens = IT_TENS[t];
            format!("{}{}", &tens[..tens.len() - 1], IT_UNITS[u])
        }
        _ => format!("{}{}", IT_TENS[t], IT_UNITS[u]),
    }
}
fn it_999(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = match h {
        0 => String::new(),
        1 => "cento".into(),
        h => format!("{}cento", IT_UNITS[h as usize]),
    };
    let s = match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", it_99(r)),
    };
    it_accent(s, n)
}
fn it_below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => String::new(),
        1 => "mille".into(),
        t => format!("{}mila", it_999(t)),
    };
    match (t, r) {
        (_, 0) if t > 0 => head,
        _ => format!("{head}{}", it_999(r)),
    }
}
fn it_cardinal(n: u64) -> String {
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
            q => parts.push(format!("{} {many}", it_cardinal(q))),
        }
    }
    if rest > 0 || parts.is_empty() {
        parts.push(it_below_million(rest));
    }
    parts.join(" ")
}
fn it_ordinal(n: u64, female: bool) -> String {
    const M: [&str; 10] = [
        "primo", "secondo", "terzo", "quarto", "quinto", "sesto", "settimo", "ottavo", "nono",
        "decimo",
    ];
    match n {
        1..=10 => {
            let m = M[(n - 1) as usize];
            if female {
                format!("{}a", &m[..m.len() - 1])
            } else {
                m.into()
            }
        }
        _ => it_cardinal(n),
    }
}
fn it_day(n: u64) -> String {
    if n == 1 {
        "primo".into()
    } else {
        it_cardinal(n)
    }
}
fn it_date(day: &str, month: &str, year: &str) -> String {
    format!("{day} {month} {year}").trim_end().to_owned()
}
fn it_counted(n: u64, female: bool) -> Option<String> {
    (n == 1).then(|| if female { "una" } else { "un" }.to_owned())
}
fn it_time(h: u64, m: u64) -> String {
    // « l'una » ; « le ventuno ».
    let hour = if h == 1 { "una".into() } else { it_cardinal(h) };
    match m {
        0 => hour,
        m => format!("{hour} e {}", it_cardinal(m)),
    }
}

static ITALIAN: Tongue = Tongue {
    cardinal: it_cardinal,
    year: it_cardinal,
    day: it_day,
    date: it_date,
    time: it_time,
    ordinal: Some(it_ordinal),
    counted: it_counted,
    of: " di",
    male: &[
        "euro",
        "dollaro",
        "grado",
        "milione",
        "miliardo",
        "minuto",
        "secondo",
        "giorno",
        "mese",
        "anno",
        "metro",
        "chilometro",
        "chilo",
    ],
    female: &["sterlina", "ora", "settimana", "tonnellata"],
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
    per: "al",
    fractions: [
        ("mezzo", "un quarto", "tre quarti"),
        ("e mezzo", "e un quarto", "e tre quarti"),
    ],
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

// --------------------------------------------------------------- portugais

const PT_UNITS: [&str; 20] = [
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
const PT_TENS: [&str; 10] = [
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
const PT_HUNDREDS: [&str; 10] = [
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

fn pt_99(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => PT_UNITS[n as usize].into(),
        _ if u == 0 => PT_TENS[t].into(),
        _ => format!("{} e {}", PT_TENS[t], PT_UNITS[u]),
    }
}
fn pt_999(n: u64) -> String {
    let (h, r) = ((n / 100) as usize, n % 100);
    match (h, r) {
        (0, _) => pt_99(r),
        (1, 0) => "cem".into(),
        (_, 0) => PT_HUNDREDS[h].into(),
        _ => format!("{} e {}", PT_HUNDREDS[h], pt_99(r)),
    }
}
/// « e » entre deux groupes quand le second est court ou rond (« mil e
/// vinte », « mil e quinhentos », mais « mil quinhentos e vinte »).
fn pt_join(head: String, rest: u64) -> String {
    if rest < 100 || rest.is_multiple_of(100) {
        format!("{head} e {}", pt_999(rest))
    } else {
        format!("{head} {}", pt_999(rest))
    }
}
fn pt_below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => return pt_999(r),
        1 => "mil".to_owned(),
        t => format!("{} mil", pt_999(t)),
    };
    if r == 0 { head } else { pt_join(head, r) }
}
fn pt_cardinal(n: u64) -> String {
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
            q => parts.push(format!("{} {many}", pt_cardinal(q))),
        }
    }
    match (parts.is_empty(), rest) {
        (true, _) => pt_below_million(rest),
        (false, 0) => parts.join(" "),
        (false, r) if r < 1000 => pt_join(parts.join(" "), r),
        (false, r) => format!("{} {}", parts.join(" "), pt_below_million(r)),
    }
}
fn pt_ordinal(n: u64, female: bool) -> String {
    const M: [&str; 10] = [
        "primeiro", "segundo", "terceiro", "quarto", "quinto", "sexto", "sétimo", "oitavo", "nono",
        "décimo",
    ];
    match n {
        1..=10 => {
            let m = M[(n - 1) as usize];
            if female {
                format!("{}a", &m[..m.len() - 1])
            } else {
                m.into()
            }
        }
        _ => pt_cardinal(n),
    }
}
fn pt_day(n: u64) -> String {
    if n == 1 {
        "primeiro".into()
    } else {
        pt_cardinal(n)
    }
}
/// « um » → « uma », « dois » → « duas », « duzentos » → « duzentas ».
fn pt_female(words: &str) -> String {
    let scales = ["milhão", "milhões", "bilhão", "bilhões"];
    agree_after(words, &scales, |w| match w {
        "um" => "uma".into(),
        "dois" => "duas".into(),
        w => w
            .strip_suffix("entos")
            .map_or_else(|| w.into(), |stem| format!("{stem}entas")),
    })
}
fn pt_counted(n: u64, female: bool) -> Option<String> {
    let words = pt_cardinal(n);
    Some(if female { pt_female(&words) } else { words })
}
fn pt_time(h: u64, m: u64) -> String {
    // « a hora » : féminin.
    let hour = pt_female(&pt_cardinal(h));
    match m {
        0 if h == 1 => format!("{hour} hora"),
        0 => format!("{hour} horas"),
        m => format!("{hour} e {}", pt_cardinal(m)),
    }
}

static PORTUGUESE: Tongue = Tongue {
    cardinal: pt_cardinal,
    year: pt_cardinal,
    day: pt_day,
    date: es_date,
    time: pt_time,
    ordinal: Some(pt_ordinal),
    counted: pt_counted,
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
    fractions: [
        ("meio", "um quarto", "três quartos"),
        ("e meio", "e um quarto", "e três quartos"),
    ],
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

// ------------------------------------------------------------- néerlandais

const NL_UNITS: [&str; 20] = [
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
const NL_TENS: [&str; 10] = [
    "", "", "twintig", "dertig", "veertig", "vijftig", "zestig", "zeventig", "tachtig", "negentig",
];

fn nl_99(n: u64) -> String {
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match n {
        0..20 => NL_UNITS[n as usize].into(),
        _ if u == 0 => NL_TENS[t].into(),
        // « tweeëntwintig », « drieëntwintig » ; « eenentwintig ».
        _ => {
            let unit = NL_UNITS[u];
            let and = if unit.ends_with("ee") || unit.ends_with("ie") {
                "ën"
            } else {
                "en"
            };
            format!("{unit}{and}{}", NL_TENS[t])
        }
    }
}
fn nl_999(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let head = match h {
        0 => String::new(),
        1 => "honderd".into(),
        h => format!("{}honderd", NL_UNITS[h as usize]),
    };
    match r {
        0 if h > 0 => head,
        _ => format!("{head}{}", nl_99(r)),
    }
}
fn nl_below_million(n: u64) -> String {
    let (t, r) = (n / 1000, n % 1000);
    let head = match t {
        0 => return nl_999(r),
        1 => "duizend".to_owned(),
        t => format!("{}duizend", nl_999(t)),
    };
    if r == 0 {
        head
    } else {
        format!("{head} {}", nl_999(r))
    }
}
fn nl_cardinal(n: u64) -> String {
    let mut parts = Vec::new();
    let mut rest = n;
    for (size, name) in [(1_000_000_000, "miljard"), (1_000_000, "miljoen")] {
        let q = rest / size;
        rest %= size;
        if q > 0 {
            parts.push(format!("{} {name}", nl_cardinal(q)));
        }
    }
    if rest > 0 || parts.is_empty() {
        parts.push(nl_below_million(rest));
    }
    parts.join(" ")
}
fn nl_year(n: u64) -> String {
    match n {
        1100..2000 => {
            let r = n % 100;
            let tail = if r > 0 { nl_99(r) } else { String::new() };
            format!("{}honderd{tail}", nl_99(n / 100))
        }
        _ => nl_cardinal(n),
    }
}
fn nl_time(h: u64, m: u64) -> String {
    match m {
        0 => format!("{} uur", nl_cardinal(h)),
        m => format!("{} uur {}", nl_cardinal(h), nl_cardinal(m)),
    }
}

static DUTCH: Tongue = Tongue {
    cardinal: nl_cardinal,
    year: nl_year,
    day: nl_cardinal,
    date: it_date,
    time: nl_time,
    ordinal: None,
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
    fractions: [
        ("een half", "een kwart", "drie kwart"),
        ("en een half", "en een kwart", "en drie kwart"),
    ],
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

// ------------------------------------------------------------------ règles

fn digits_one_by_one(t: &Tongue, s: &str) -> String {
    s.bytes()
        .map(|b| (t.cardinal)(u64::from(b - b'0')))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Suite de chiffres : zéros de tête dits (« 007 »), trop long chiffre à
/// chiffre, années à leur façon (de, nl).
fn integer(t: &Tongue, s: &str) -> String {
    if s.len() > 15 {
        return digits_one_by_one(t, s);
    }
    let zeros = s.len() - s.trim_start_matches('0').len();
    if zeros == s.len() {
        return digits_one_by_one(t, s);
    }
    let n: u64 = s.parse().unwrap_or(0);
    let words = (t.year)(n);
    if zeros == 0 {
        words
    } else {
        format!("{} {words}", digits_one_by_one(t, &s[..zeros]))
    }
}

/// « 3,5 » : entier, virgule, puis les décimales chiffre à chiffre.
fn number(t: &Tongue, s: &str) -> String {
    match s.split_once([',', '.']) {
        Some((a, b)) => format!(
            "{} {} {}",
            integer(t, a),
            t.decimal,
            digits_one_by_one(t, b)
        ),
        None => integer(t, s),
    }
}

fn is_one(s: &str) -> bool {
    s == "1"
}

type Rule = (
    Regex,
    Box<dyn Fn(&Tongue, &Captures) -> String + Send + Sync>,
);

fn rule(p: &str, f: impl Fn(&Tongue, &Captures) -> String + Send + Sync + 'static) -> Rule {
    // <N> : décimales à la virgule, ou au point suivi d'autre chose que trois
    // chiffres ; <S> : signe monétaire, <E> : mot d'échelle.
    let p = &p.replace("<S>", SIGN).replace("<E>", SCALE);
    (
        rules::pattern(p, r"(\d+(?:,\d+|\.\d{1,2}\b|\.\d{4,})?)"),
        Box::new(f),
    )
}

fn month_names(t: &Tongue) -> String {
    t.months.join("|")
}

/// Monnaie (un, plusieurs) et son genre.
fn currency(t: &Tongue, sign: &str) -> ((&'static str, &'static str), bool) {
    match sign {
        "€" => (t.euro, false),
        "$" | "US$" => (t.dollar, false),
        "R$" => (t.real, false),
        "¥" => (t.yen, false),
        _ => (t.pound, t.pound_female),
    }
}

/// Le nombre `s` devant un nom, féminin ou non.
fn before_noun(t: &Tongue, s: &str, female: bool) -> String {
    let whole = s.len() <= 15 && (s == "0" || !s.starts_with('0'));
    whole
        .then(|| s.parse().ok())
        .flatten()
        .and_then(|n| (t.counted)(n, female))
        .unwrap_or_else(|| number(t, s))
}

/// Entre un mot d'échelle et la monnaie : « millones de euros », mais « mil
/// euros ».
fn of(t: &Tongue, scale: &str) -> &'static str {
    match scale {
        "Tausend" | "tausend" | "duizend" | "mille" | "mila" | "mil" => "",
        _ => t.of,
    }
}

/// « 21 € » : le montant accordé, son échelle s'il y en a une, puis la
/// monnaie.
fn money(t: &Tongue, amount: &str, sign: &str, scale: Option<&str>) -> String {
    let ((one, many), female) = currency(t, sign);
    match scale {
        Some(scale) => format!(
            "{} {scale}{} {many}",
            before_noun(t, amount, t.female.contains(&scale)),
            of(t, scale)
        ),
        None => format!(
            "{} {}",
            before_noun(t, amount, female),
            if is_one(amount) { one } else { many }
        ),
    }
}

/// « 1.248 € » : milliers séparés, jamais lus comme une année. Monnaie écrite
/// devant ou après son échelle (`before`, `scale`), ou ce qui les suit
/// (`after` : monnaie, pour cent, nom).
fn thousands(
    t: &Tongue,
    before: Option<&str>,
    number: &str,
    decimals: Option<&str>,
    scale: Option<&str>,
    after: Option<&str>,
) -> String {
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    let sign = before.or(after.filter(|a| ["€", "$", "£", "¥", "US$", "R$"].contains(a)));
    let Some(n) = digits.parse::<u64>().ok().filter(|_| digits.len() <= 15) else {
        let tail = before.map(|s| currency(t, s).0.1).or(after);
        let head = digits_one_by_one(t, &digits);
        let words: Vec<&str> = [Some(head.as_str()), scale, tail]
            .into_iter()
            .flatten()
            .collect();
        return words.join(" ");
    };
    let female = match sign {
        Some(sign) => currency(t, sign).1,
        None => after.is_some_and(|a| t.female.contains(&a)),
    };
    let words = match decimals {
        Some(d) => format!(
            "{} {} {}",
            (t.cardinal)(n),
            t.decimal,
            digits_one_by_one(t, d)
        ),
        None => (t.counted)(n, female).unwrap_or_else(|| (t.cardinal)(n)),
    };
    match (sign, after) {
        (Some(sign), _) => {
            let many = currency(t, sign).0.1;
            if let Some(scale) = scale {
                format!("{words} {scale}{} {many}", of(t, scale))
            } else {
                let round = decimals.is_none() && n.is_multiple_of(1_000_000);
                let of = if round { t.of } else { "" };
                format!("{words}{of} {many}")
            }
        }
        (None, Some("%")) => format!("{words} {}", t.percent),
        (None, Some(noun)) => format!("{words} {noun}"),
        (None, None) => words,
    }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    vec![
        // Adresses.
        rule(
            r"\b[\w-]+(?:\.[\w-]+)*@[\w-]+(?:\.[\w-]+)+\b|\b(?:[\w-]+\.)*\p{L}[\w-]*\.(?:de|es|it|pt|br|nl|be|at|ch|eu|com|org|net|io|ai|dev)\b",
            |t, c| {
                let (dot, at) = t.address;
                c[0].replace('.', &format!(" {dot} "))
                    .replace('@', &format!(" {at} "))
            },
        ),
        // Dates « 31.01.2020 », « 31/01/2020 », « 2020-01-31 ».
        rule(r"\b(\d{1,2})[./](\d{1,2})[./](\d{4})\b", |t, c| {
            date(t, &c[1], &c[2], &c[3]).unwrap_or_else(|| c[0].into())
        }),
        rule(r"\b(\d{4})-(\d\d)-(\d\d)\b", |t, c| {
            date(t, &c[3], &c[2], &c[1]).unwrap_or_else(|| c[0].into())
        }),
        // Heures « 15:30 », « 15.30 Uhr », « 15:30 uur ».
        rule(
            r"\b(\d{1,2}):(\d\d)(?::\d\d)?(?:~(?:Uhr|uur|h)\b)?",
            |t, c| time(t, &c[1], &c[2]),
        ),
        rule(r"\b(\d{1,2})\.(\d\d)~(?:Uhr|uur)\b", |t, c| {
            time(t, &c[1], &c[2])
        }),
        // Lettres entre deux chiffres (« 3x4 », « R2D2 ») : à part, sans quoi
        // le second nombre se colle à elles.
        rule(r"(\d)([\p{L}--[ºª]]+)(\d)", |_, c| {
            format!("{} {} {}", &c[1], &c[2], &c[3])
        }),
        // Fractions et signes : perdus, ils changeraient le nombre.
        rule(r"(^|[^\d/])([13])/([24])($|[^\d/])", |_, c| {
            let part = match (&c[2], &c[3]) {
                ("1", "2") => '½',
                ("1", "4") => '¼',
                ("3", "4") => '¾',
                _ => return c[0].into(),
            };
            format!("{}{part}{}", &c[1], &c[4])
        }),
        rule("(\\d)?~([½¼¾])", |t, c| {
            let whole = c.get(1).map_or("", |m| m.as_str());
            let (half, quarter, three) = t.fractions[usize::from(!whole.is_empty())];
            let part = match &c[2] {
                "½" => half,
                "¼" => quarter,
                _ => three,
            };
            format!("{whole} {part}")
        }),
        rule(r"(\d)~\+~", |t, c| format!("{} {} ", &c[1], t.plus)),
        rule(r"(\d)~=~", |t, c| format!("{} {} ", &c[1], t.equals)),
        rule(r"((?:<S>)~\d[\d.,]*|\d~(?:<S>))/(\p{L}{2,})", |t, c| {
            format!("{} {} {}", &c[1], t.per, &c[2])
        }),
        // Négatifs : avant que la monnaie ne passe derrière.
        rule(r"(^|[\s(])[-−–]([€$£¥]?\d)", |t, c| {
            format!("{}{} {}", &c[1], t.minus, &c[2])
        }),
        // Milliers : « 1.248 », « 1 248 ». Monnaie devant : le mot qui suit
        // reste à sa place.
        rule(
            r"(<S>)~\b(\d{1,3}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?(?:~(<E>)\b)?",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, Some(&c[1]), &c[2], part(3), part(4), None)
            },
        ),
        rule(
            r"\b(\d{1,3}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?~(<E>)~(<S>)",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, Some(&c[4]), &c[1], part(2), part(3), None)
            },
        ),
        rule(
            r"\b(\d{1,3}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?(?:~(<S>|%|\p{L}+))?",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, None, &c[1], part(2), None, part(3))
            },
        ),
        // Intervalles.
        rule(r"(\d)~[-–]~(\d)", |t, c| {
            format!("{} {} {}", &c[1], t.range, &c[2])
        }),
        rule(r"<N>~%(\p{L})?", |t, c| {
            let after = apart(c.get(2));
            format!("{} {}{after}", before_noun(t, &c[1], false), t.percent)
        }),
        // « C » ou « F » seulement s'ils suivent : sans eux, l'espace
        // d'après reste.
        rule(r"<N>~°(?:~[CF]\b|(\p{L}))?", |t, c| {
            let (one, many) = t.degree;
            format!(
                "{} {}{}",
                before_noun(t, &c[1], false),
                if is_one(&c[1]) { one } else { many },
                apart(c.get(2))
            )
        }),
        // Monnaies avant ou après le nombre.
        rule(r"(<S>)~<N>(?:~(<E>)\b)?", |t, c| {
            money(t, &c[2], &c[1], c.get(3).map(|m| m.as_str()))
        }),
        rule(r"<N>~(<E>)~(<S>)(\p{L})?", |t, c| {
            money(t, &c[1], &c[3], Some(&c[2])) + &apart(c.get(4))
        }),
        rule(r"<N>~(<S>)(\p{L})?", |t, c| {
            money(t, &c[1], &c[2], None) + &apart(c.get(3))
        }),
        // Nom écrit : le nombre s'accorde avec lui.
        rule(r"\b<N>~(\p{L}+)\b", |t, c| {
            let noun = &c[2];
            let female = t.female.contains(&noun);
            if female || t.male.contains(&noun) {
                format!("{} {noun}", before_noun(t, &c[1], female))
            } else {
                c[0].to_owned()
            }
        }),
        // Ordinaux « 1º », « 2ª », « 3.º ».
        rule(r"\b(\d+)\.?([ºª])", |t, c| {
            // Trop long pour un nombre : lu comme ailleurs.
            let Ok(n @ ..=999_999_999_999_999) = c[1].parse() else {
                return integer(t, &c[1]);
            };
            match t.ordinal {
                Some(ordinal) => ordinal(n, &c[2] == "ª"),
                None => (t.cardinal)(n),
            }
        }),
        // Nombres, même collés à des lettres (« MP3 »).
        rule(r"(\p{L}-?)?<N>(\p{L})?", |t, c| {
            let before = c.get(1).map_or(String::new(), |m| {
                format!("{} ", m.as_str().trim_end_matches('-'))
            });
            let after = c
                .get(3)
                .map_or(String::new(), |m| format!(" {}", m.as_str()));
            format!("{before}{}{after}", number(t, &c[2]))
        }),
    ]
});

/// Jour et mois écrits : « 31. Januar » (de), « 1 gennaio » (it), « 1 de
/// enero » (es, pt), « 31 januari » (nl).
static DAY_MONTH: LazyLock<Vec<(Language, Regex)>> = LazyLock::new(|| {
    Language::ALL
        .into_iter()
        .filter_map(|language| {
            let p = match language {
                Language::German => r"\b(\d{1,2})\.~(MONTHS)\b",
                Language::Spanish | Language::Portuguese => r"\b(\d{1,2})[º°]?~de~(MONTHS)\b",
                Language::Italian | Language::Dutch => r"\b(\d{1,2})[º°]?~(MONTHS)\b",
                // Leurs règles sont à part (`rules.rs`).
                Language::English | Language::French => return None,
            };
            let p = p
                .replace("MONTHS", &month_names(tongue(language)))
                .replace('~', r"[^\S\r\n]?")
                .replace(r"\d", "[0-9]");
            let p = Regex::new(&format!("(?i){p}")).expect("expression valide");
            Some((language, p))
        })
        .collect()
});

fn date(t: &Tongue, day: &str, month: &str, year: &str) -> Option<String> {
    let (d, month) = rules::day_month(day, month, &t.months)?;
    Some((t.date)(&(t.day)(d), month, &integer(t, year)))
}

fn time(t: &Tongue, h: &str, m: &str) -> String {
    let (h, m) = (h.parse().unwrap_or(0), m.parse().unwrap_or(0));
    if h > 24 || m > 59 {
        return format!("{} {}", (t.cardinal)(h), (t.cardinal)(m));
    }
    (t.time)(h, m)
}

/// Abréviations que la voix allemande lit de travers.
static GERMAN_WORDS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        (r"\bz\.~B\.", "zum Beispiel"),
        (r"\bd\.~h\.", "das heißt"),
        (r"\busw\b", "und so weiter"),
        (r"\bbzw\.", "beziehungsweise"),
    ]
    .map(|(p, said)| (rules::pattern(p, ""), said))
});

/// Échelles abrégées de la presse : (langue, abrégé, un, plusieurs).
const ABBREVIATED_SCALES: [(Language, &str, &str, &str); 6] = [
    (Language::German, "Mio", "Million", "Millionen"),
    (Language::German, "Mrd", "Milliarde", "Milliarden"),
    (Language::Italian, "mln", "milione", "milioni"),
    (Language::Italian, "mld", "miliardo", "miliardi"),
    (Language::Dutch, "mln", "miljoen", "miljoen"),
    (Language::Dutch, "mld", "miljard", "miljard"),
];

/// « am 25.12. » : l'allemand écrit une date sans son année avec deux points.
static GERMAN_DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([0-9]{1,2})\.([0-9]{1,2})\.($|[^0-9])").expect("expression valide")
});

static ABBREVIATIONS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    ABBREVIATED_SCALES
        .iter()
        .map(|(_, short, ..)| {
            // Avec son point en allemand, ou sans.
            let p = format!(r"\b([0-9]+(?:[.,][0-9]+)?)[^\S\r\n]?{short}\b\.?");
            Regex::new(&p).expect("expression valide")
        })
        .collect()
});

/// « 5 Mio. € » : l'échelle écrite, les règles de monnaie la suivent.
fn scales_written(text: &str, language: Language) -> String {
    let mut s = text.to_owned();
    for ((_, _, one, many), re) in ABBREVIATED_SCALES
        .iter()
        .zip(ABBREVIATIONS.iter())
        .filter(|((l, ..), _)| *l == language)
    {
        s = re
            .replace_all(&s, |c: &Captures| {
                let word = if is_one(&c[1]) { one } else { many };
                format!("{} {word}", &c[1])
            })
            .into_owned();
    }
    s
}

/// Écrit en toutes lettres tout ce qui contient un chiffre (allemand,
/// espagnol, italien, portugais, néerlandais).
pub(crate) fn spell_out(text: &str, language: Language) -> String {
    let t = tongue(language);
    let mut s = scales_written(text, language);
    if let Some((_, re)) = DAY_MONTH.iter().find(|(l, _)| *l == language) {
        s = re
            .replace_all(&s, |c: &Captures| {
                let d = c[1].parse().unwrap_or(0);
                let day = (t.day)(d);
                (t.date)(&day, &c[2], "")
            })
            .into_owned();
    }
    if language == Language::German {
        for (re, said) in &*GERMAN_WORDS {
            s = re.replace_all(&s, *said).into_owned();
        }
        s = GERMAN_DAY
            .replace_all(&s, |c: &Captures| {
                rules::day_month(&c[1], &c[2], &t.months).map_or_else(
                    || c[0].to_owned(),
                    |(d, month)| format!("{}{}", (t.date)(&(t.day)(d), month, ""), &c[3]),
                )
            })
            .into_owned();
    }
    rules::apply(s, &RULES, |f, c| f(t, c))
}

/// Montant anglais : le nombre, puis son échelle écrite (« million ») ou
/// abrégée (« bn »).
const ENGLISH_AMOUNT: &str =
    r"([0-9][0-9,.]*[0-9]|[0-9])(?:[^\S\r\n]?(thousand|million|billion|trillion)\b|([kKmM]|bn)\b)?";

/// Signe devant le montant, puis signe derrière.
static ENGLISH_MONEY: LazyLock<[Regex; 2]> = LazyLock::new(|| {
    [
        // Un chiffre avant le signe (« 5€50 ») : la seconde le prend.
        format!(r"([0-9][^\S\r\n]?)?([€£¥])[^\S\r\n]?{ENGLISH_AMOUNT}"),
        format!(r"{ENGLISH_AMOUNT}[^\S\r\n]?([€£¥])([0-9]|\p{{L}})?"),
    ]
    .map(|p| Regex::new(&p).expect("valide"))
});

static ENGLISH_DEGREES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([0-9]+(?:[.,][0-9]+)?)[^\S\r\n]?°(?:[^\S\r\n]?([CF])\b|(\p{L}))?")
        .expect("valide")
});

/// Signes absents du vocabulaire, qui changeraient le nombre s'ils se
/// perdaient ; avant les monnaies, dont le signe passe derrière.
static ENGLISH_SIGNS: LazyLock<[(Regex, &str); 13]> = LazyLock::new(|| {
    const SPACE: &str = r"[^\S\r\n]?";
    [
        (r"(^|[\s(])[-−–]([$€£¥]?[0-9])", "${1}minus ${2}"),
        (r"(^|[^0-9/])1/2($|[^0-9/])", "${1}½${2}"),
        (r"(^|[^0-9/])1/4($|[^0-9/])", "${1}¼${2}"),
        (r"(^|[^0-9/])3/4($|[^0-9/])", "${1}¾${2}"),
        ("([0-9])~½", "${1} and a half"),
        ("([0-9])~¼", "${1} and a quarter"),
        ("([0-9])~¾", "${1} and three quarters"),
        (r"([\w-])@([\w-])", "${1} at ${2}"),
        (r"([0-9])~\+~", "${1} plus "),
        ("([0-9])~=~", "${1} equals "),
        // « £5-10 ».
        ("([€£¥])~([0-9]+)[-–]([0-9])", "${2} to ${1}${3}"),
        (
            r"([$€£¥]~[0-9][0-9.,]*(?:~(?:thousand|million|billion|trillion|[kKmM]|bn)\b)?)/(\p{L})",
            "${1} per ${2}",
        ),
        (r"([0-9]~[€£¥])/(\p{L})", "${1} per ${2}"),
    ]
    .map(|(p, said)| {
        let p = Regex::new(&p.replace('~', SPACE)).expect("valide");
        (p, said)
    })
});

/// « €5bn » → « 5 billion euros » ; `amount` : groupe du nombre, suivi des
/// deux de l'échelle ; `sign` : celui du signe.
fn english_money(c: &Captures, amount: usize, sign: usize) -> String {
    let scale = c.get(amount + 1).map(|m| m.as_str()).or_else(|| {
        c.get(amount + 2).map(|m| match m.as_str() {
            "k" | "K" => "thousand",
            "bn" => "billion",
            _ => "million",
        })
    });
    let number = &c[amount];
    let (one, many) = match &c[sign] {
        "€" => ("euro", "euros"),
        "¥" => ("yen", "yen"),
        _ => ("pound", "pounds"),
    };
    match scale {
        Some(scale) => format!("{number} {scale} {many}"),
        None if number == "1" => format!("{number} {one}"),
        None => format!("{number} {many}"),
    }
}

/// Anglais : chiffres laissés (la voix les lit) ; les signes absents de son
/// vocabulaire (« € », « ° », « ½ », « + »…) deviennent des mots.
pub(crate) fn english(text: &str) -> String {
    let mut signs = text.to_owned();
    for (re, said) in &*ENGLISH_SIGNS {
        signs = re.replace_all(&signs, *said).into_owned();
    }
    let signs = signs
        .replace('½', "one half")
        .replace('¼', "one quarter")
        .replace('¾', "three quarters");
    let [before, after] = &*ENGLISH_MONEY;
    let s = before.replace_all(&signs, |c: &Captures| {
        if c.get(1).is_some() {
            c[0].to_owned()
        } else {
            english_money(c, 3, 2)
        }
    });
    let s = after.replace_all(&s, |c: &Captures| {
        let money = english_money(c, 1, 4);
        money + &apart(c.get(5))
    });
    ENGLISH_DEGREES
        .replace_all(&s, |c: &Captures| {
            let unit = if &c[1] == "1" { "degree" } else { "degrees" };
            let scale = match c.get(2).map(|m| m.as_str()) {
                Some("F") => " Fahrenheit",
                _ => "",
            };
            format!("{} {unit}{scale}{}", &c[1], apart(c.get(3)))
        })
        .into_owned()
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
            assert_eq!(de_cardinal(n), s, "{n}");
        }
        assert_eq!(de_year(1990), "neunzehnhundertneunzig");
        assert_eq!(de_year(1905), "neunzehnhundertfünf");
        assert_eq!(de_day(31), "einunddreißigsten");
        assert_eq!(de_day(3), "dritten");
    }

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
            assert_eq!(es_cardinal(n), s, "{n}");
        }
    }

    /// Le nombre s'accorde avec ce qu'il compte : « ein Euro », « doscientas
    /// libras », « duas horas », « un millón de euros ».
    #[test]
    fn numbers_agree_with_what_they_count() {
        use Language::{Dutch, German, Italian, Portuguese, Spanish};
        for (language, written, said) in [
            (German, "1 Million", "eine Million"),
            (German, "1 Milliarde", "eine Milliarde"),
            (German, "1 Stunde", "eine Stunde"),
            (German, "1 €", "ein Euro"),
            (German, "1 £", "ein Pfund"),
            (German, "1 %", "ein Prozent"),
            (German, "1 °C", "ein Grad"),
            (German, "1 Uhr", "ein Uhr"),
            (German, "1:30", "ein Uhr dreißig"),
            (German, "101 €", "einhunderteins Euro"),
            (German, "21 €", "einundzwanzig Euro"),
            (German, "1,5 Millionen", "eins Komma fünf Millionen"),
            (German, "1 und 2", "eins und zwei"),
            (Spanish, "1 €", "un euro"),
            (Spanish, "21 €", "veintiún euros"),
            (Spanish, "1 £", "una libra"),
            (Spanish, "21 £", "veintiuna libras"),
            (Spanish, "200 libras", "doscientas libras"),
            (Spanish, "1.200 £", "mil doscientas libras"),
            (Spanish, "1:00", "una en punto"),
            (Spanish, "1:30", "una y treinta"),
            (Spanish, "21:00", "veintiuna en punto"),
            (Spanish, "13:21", "trece y veintiuno"),
            (Spanish, "1 %", "un por ciento"),
            (Spanish, "1 millón", "un millón"),
            (Spanish, "21 millones", "veintiún millones"),
            (Spanish, "1.248 €", "mil doscientos cuarenta y ocho euros"),
            (Spanish, "1.000.000 €", "un millón de euros"),
            (
                Spanish,
                "€1.248,50",
                "mil doscientos cuarenta y ocho coma cinco cero euros",
            ),
            (Italian, "1 €", "un euro"),
            (Italian, "1 $", "un dollaro"),
            (Italian, "1 £", "una sterlina"),
            (Italian, "1:00", "una"),
            (Italian, "1:30", "una e trenta"),
            (Italian, "21 €", "ventuno euro"),
            (Italian, "1.248 €", "milleduecentoquarantotto euro"),
            (Portuguese, "1:00", "uma hora"),
            (Portuguese, "2:00", "duas horas"),
            (Portuguese, "21:00", "vinte e uma horas"),
            (Portuguese, "1:30", "uma e trinta"),
            (Portuguese, "1 €", "um euro"),
            (Portuguese, "1 £", "uma libra"),
            (Portuguese, "2 £", "duas libras"),
            (Portuguese, "21 £", "vinte e uma libras"),
            (Portuguese, "200 £", "duzentas libras"),
            (Portuguese, "2.000 libras", "duas mil libras"),
            (Portuguese, "1.000.000 €", "um milhão de euros"),
            (Dutch, "1 €", "een euro"),
            (Dutch, "1.248 €", "duizend tweehonderdachtenveertig euro"),
            // La monnaie devant : le mot qui suit le montant reste.
            (German, "€1.000 pro Monat", "eintausend Euro pro Monat"),
            (Dutch, "€ 1.000 per maand", "duizend euro per maand"),
            (
                German,
                "€1.000 und €2.000",
                "eintausend Euro und zweitausend Euro",
            ),
        ] {
            assert_eq!(spell_out(written, language), said, "{written}");
        }
    }

    /// Un ordinal démesuré est lu chiffre à chiffre, sans plantage.
    #[test]
    fn a_huge_ordinal_is_read_digit_by_digit() {
        for language in [Language::Spanish, Language::Italian, Language::Portuguese] {
            let said = spell_out("el 1000000000000000000º", language);
            assert!(!said.contains('º') && !said.contains('1'), "{said}");
        }
    }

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
            assert_eq!(it_cardinal(n), s, "{n}");
        }
    }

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
            assert_eq!(pt_cardinal(n), s, "{n}");
        }
    }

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
            assert_eq!(nl_cardinal(n), s, "{n}");
        }
        assert_eq!(nl_year(1990), "negentienhonderdnegentig");
    }

    #[test]
    fn sentences() {
        let de = |s| spell_out(s, Language::German);
        assert_eq!(
            de("um bis zu 8% niedriger"),
            "um bis zu acht Prozent niedriger"
        );
        assert_eq!(
            de("am 31. Januar 2020 unterzeichnet"),
            "am einunddreißigsten Januar zweitausendzwanzig unterzeichnet"
        );
        assert_eq!(
            de("beginnt um 15:30 Uhr"),
            "beginnt um fünfzehn Uhr dreißig"
        );
        assert_eq!(
            de("kostet 25 € pro Person"),
            "kostet fünfundzwanzig Euro pro Person"
        );
        assert_eq!(de("3,5 Millionen"), "drei Komma fünf Millionen");
        assert_eq!(
            de("1.248 Menschen"),
            "eintausendzweihundertachtundvierzig Menschen"
        );
        assert_eq!(de("im Jahr 1990"), "im Jahr neunzehnhundertneunzig");
        // Le mot suivant reste séparé, et « degrés » n'est jamais perdu.
        assert_eq!(de("20° draußen"), "zwanzig Grad draußen");
        assert_eq!(de("Es sind 20°."), "Es sind zwanzig Grad.");
        assert_eq!(de("20°, 20 °C"), "zwanzig Grad, zwanzig Grad");
        assert_eq!(de("5 T-Shirts"), "fünf T-Shirts");
        let es = |s| spell_out(s, Language::Spanish);
        assert_eq!(
            es("el 31 de enero de 2020"),
            "el treinta y uno de enero de dos mil veinte"
        );
        assert_eq!(es("a las 15:30"), "a las quince y treinta");
        assert_eq!(es("el 1º de mayo"), "el uno de mayo");
        assert_eq!(es("la 2ª vez"), "la segunda vez");
        let it = |s| spell_out(s, Language::Italian);
        assert_eq!(it("all'8% più basso"), "all'otto per cento più basso");
        assert_eq!(it("il 1 gennaio"), "il primo gennaio");
        assert_eq!(it("costa 25 euro"), "costa venticinque euro");
        let pt = |s| spell_out(s, Language::Portuguese);
        assert_eq!(pt("às 15:30"), "às quinze e trinta");
        assert_eq!(pt("em 1 de janeiro"), "em primeiro de janeiro");
        let nl = |s| spell_out(s, Language::Dutch);
        assert_eq!(nl("om 15:30 uur"), "om vijftien uur dertig");
        assert_eq!(nl("van 10-20 procent"), "van tien tot twintig procent");
        assert_eq!(nl("-5 graden"), "min vijf graden");
    }

    #[test]
    fn english_keeps_digits_but_names_currencies() {
        assert_eq!(
            english("costs €25 and 3% more"),
            "costs 25 euros and 3% more"
        );
        assert_eq!(english("10 £ or 1,500€"), "10 pounds or 1,500 euros");
        assert_eq!(english("In 2016, $5"), "In 2016, $5");
        assert_eq!(english("It costs 5€50."), "It costs 5 euros 50.");
        assert_eq!(english("5€ 10€"), "5 euros 10 euros");
        assert_eq!(
            english("-5 degrees, −1°C"),
            "minus 5 degrees, minus 1 degree"
        );
        assert_eq!(
            english("20°C or 68 °F"),
            "20 degrees or 68 degrees Fahrenheit"
        );
        assert_eq!(english("from 10-20, 2020-2021"), "from 10-20, 2020-2021");
        for (written, said) in [
            ("2½ hours", "2 and a half hours"),
            ("1/2 cup", "one half cup"),
            ("on 1/2/2020", "on 1/2/2020"),
            ("5+ years", "5 plus years"),
            ("2+2=4", "2 plus 2 equals 4"),
            ("$30/month", "$30 per month"),
            ("£5bn/year", "5 billion pounds per year"),
            ("£5-10", "5 to 10 pounds"),
            ("£50K", "50 thousand pounds"),
            ("−$5", "minus $5"),
            ("-£5", "minus 5 pounds"),
            ("¥500", "500 yen"),
            ("45°N", "45 degrees N"),
            ("ann@example.com", "ann at example.com"),
        ] {
            assert_eq!(english(written), said, "{written}");
        }
    }

    /// Fractions, signes et mots collés : rien ne se perd.
    #[test]
    fn signs_around_numbers_are_said() {
        use Language::{Dutch, German, Italian, Portuguese, Spanish};
        for (language, written, said) in [
            (German, "1/2 Liter", "ein halb Liter"),
            (German, "2½ Stunden", "zwei einhalb Stunden"),
            (German, "5+ Jahre", "fünf plus Jahre"),
            (German, "30 €/Monat", "dreißig Euro pro Monat"),
            (German, "-$5", "minus fünf Dollar"),
            (German, "45°N", "fünfundvierzig Grad N"),
            (German, "5 Mio €", "fünf Millionen Euro"),
            (German, "¥500", "fünfhundert Yen"),
            (
                German,
                "z. B. beispiel.de",
                "zum Beispiel beispiel Punkt de",
            ),
            (German, "a.b@web.de", "a Punkt b at web Punkt de"),
            (German, "am 25.12.", "am fünfundzwanzigsten Dezember"),
            (
                German,
                "am 25.12. gibt",
                "am fünfundzwanzigsten Dezember gibt",
            ),
            (Spanish, "2½ horas", "dos y medio horas"),
            (Spanish, "2+2=4", "dos más dos igual a cuatro"),
            (Italian, "3/4 del totale", "tre quarti del totale"),
            (Portuguese, "R$30/mês", "trinta reais por mês"),
            (Dutch, "3x4", "drie x vier"),
            (Dutch, "R2D2", "R twee D twee"),
        ] {
            assert_eq!(spell_out(written, language).trim(), said, "{written}");
        }
    }

    #[test]
    fn abbreviated_scales_are_written() {
        for (language, written, said) in [
            (Language::German, "5 Mio. €", "fünf Millionen Euro"),
            (Language::German, "€ 5 Mrd.", "fünf Milliarden Euro"),
            (Language::German, "1 Mio. €", "eine Million Euro"),
            (Language::Italian, "3 mld €", "tre miliardi di euro"),
            (Language::Dutch, "2 mln €", "twee miljoen euro"),
        ] {
            assert_eq!(spell_out(written, language), said, "{written}");
        }
    }

    #[test]
    fn no_digit_is_left() {
        let alphabet: Vec<char> = "0123456789012345,.:/- hke€%°MXIVnm$+x\u{a0}²ºª£Uhr"
            .chars()
            .collect();
        for language in [
            Language::German,
            Language::Spanish,
            Language::Italian,
            Language::Portuguese,
            Language::Dutch,
        ] {
            let mut x = 12345u64;
            for _ in 0..5_000 {
                let s: String = (0..14)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        alphabet[(x % alphabet.len() as u64) as usize]
                    })
                    .collect();
                let t = spell_out(&s, language);
                assert!(
                    !t.contains(|c: char| c.is_ascii_digit()),
                    "{language:?} {s:?} → {t:?}"
                );
            }
        }
    }

    /// La monnaie se dit après l'échelle, quel que soit le côté du signe ;
    /// « US$ » et « R$ » sont lus en entier.
    #[test]
    fn a_currency_follows_the_scale_word() {
        use Language::{Dutch, German, Italian, Portuguese, Spanish};
        for (language, written, said) in [
            (German, "$5 Millionen", "fünf Millionen Dollar"),
            (German, "$1 Million", "eine Million Dollar"),
            (German, "€1.000 Millionen", "eintausend Millionen Euro"),
            (German, "5 Millionen €", "fünf Millionen Euro"),
            (German, "1.000 Millionen $", "eintausend Millionen Dollar"),
            (
                German,
                "1.000 Millionen Menschen",
                "eintausend Millionen Menschen",
            ),
            (Dutch, "€ 5 miljoen", "vijf miljoen euro"),
            (Spanish, "US$ 5", "cinco dólares"),
            (Spanish, "$5 millones", "cinco millones de dólares"),
            (Spanish, "R$ 5 mil", "cinco mil reales"),
            (Italian, "€5 miliardi", "cinque miliardi di euro"),
            (Portuguese, "R$ 1", "um real"),
            (Portuguese, "R$ 5", "cinco reais"),
            (Portuguese, "R$1.000", "mil reais"),
            (Portuguese, "US$ 5 milhões", "cinco milhões de dólares"),
        ] {
            assert_eq!(spell_out(written, language), said, "{written}");
        }
        for (written, said) in [
            ("€5 million", "5 million euros"),
            ("€5bn", "5 billion euros"),
            ("£10k", "10 thousand pounds"),
            ("5M€", "5 million euros"),
            ("2 billion £", "2 billion pounds"),
            ("€1 or 2 €", "1 euro or 2 euros"),
            ("£5 minimum, €5 m", "5 pounds minimum, 5 euros m"),
        ] {
            assert_eq!(english(written), said, "{written}");
        }
    }
}
