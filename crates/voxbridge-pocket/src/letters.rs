//! Nombres, heures, dates, prix, unités et abréviations → toutes lettres :
//! un chiffre laissé au modèle devient du charabia. L'ordre des règles compte
//! (une date est reconnue avant une fraction, un prix avant un nombre).

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::rules;

const UNITS: [&str; 20] = [
    "zéro", "un", "deux", "trois", "quatre", "cinq", "six", "sept", "huit", "neuf", "dix", "onze",
    "douze", "treize", "quatorze", "quinze", "seize", "dix-sept", "dix-huit", "dix-neuf",
];
const TENS: [&str; 10] = [
    "",
    "dix",
    "vingt",
    "trente",
    "quarante",
    "cinquante",
    "soixante",
    "soixante",
    "quatre-vingt",
    "quatre-vingt",
];

/// Moins de 100 ; `last` : rien ne suit (« quatre-vingts »).
fn below_100(n: u64, last: bool) -> String {
    if n < 20 {
        return UNITS[n as usize].into();
    }
    let (t, u) = ((n / 10) as usize, n % 10);
    let rest = if t == 7 || t == 9 { u + 10 } else { u };
    match (t, rest) {
        (8, 0) if last => "quatre-vingts".into(),
        (_, 0) => TENS[t].into(),
        (2..=6, 1) => format!("{} et un", TENS[t]),
        (7, 11) => "soixante et onze".into(),
        _ => format!("{}-{}", TENS[t], UNITS[rest as usize]),
    }
}
fn below_1000(n: u64, last: bool) -> String {
    let (h, r) = (n / 100, n % 100);
    match (h, r) {
        (0, _) => below_100(r, last),
        (1, 0) => "cent".into(),
        (1, _) => format!("cent {}", below_100(r, last)),
        (_, 0) => format!("{} cent{}", UNITS[h as usize], if last { "s" } else { "" }),
        _ => format!("{} cent {}", UNITS[h as usize], below_100(r, last)),
    }
}
fn cardinal(n: u64) -> String {
    let mut parts = vec![];
    let mut rest = n;
    for (size, name) in [
        (1_000_000_000_000, "billion"),
        (1_000_000_000, "milliard"),
        (1_000_000, "million"),
    ] {
        let q = rest / size;
        if q > 0 {
            parts.push(format!(
                "{} {name}{}",
                cardinal(q),
                if q > 1 { "s" } else { "" }
            ));
        }
        rest %= size;
    }
    match rest / 1000 {
        0 => {}
        1 => parts.push("mille".into()),
        q => parts.push(format!("{} mille", below_1000(q, false))),
    }
    if n == 0 || !rest.is_multiple_of(1000) {
        parts.push(below_1000(rest % 1000, true));
    }
    parts.join(" ")
}
fn digits_one_by_one(s: &str) -> String {
    s.bytes()
        .map(|b| UNITS[(b - b'0') as usize])
        .collect::<Vec<_>>()
        .join(" ")
}
/// Suite de chiffres : zéros de tête dits (« 007 »), trop long chiffre à chiffre.
fn integer(s: &str) -> String {
    if s.len() > 15 {
        return digits_one_by_one(s);
    }
    let zeros = s.len() - s.trim_start_matches('0').len();
    if zeros == s.len() {
        return vec!["zéro"; zeros].join(" ");
    }
    let n = cardinal(s.parse().unwrap());
    if zeros == 0 {
        n
    } else {
        format!("{} {n}", vec!["zéro"; zeros].join(" "))
    }
}
/// « 3,5 », « 1 248 », « 12 ».
fn number(s: &str) -> String {
    match s.split_once(',') {
        Some((a, b)) => format!("{} virgule {}", integer(a), integer(b)),
        None => integer(s),
    }
}
fn is_one(s: &str) -> bool {
    s.split(',').next().is_some_and(|a| a == "0" || a == "1")
}
fn ordinal(n: u64) -> String {
    if n == 1 {
        return "premier".into();
    }
    let c = cardinal(n);
    let c = c
        .strip_suffix('s')
        .filter(|_| {
            c.ends_with("vingts")
                || c.ends_with("cents")
                || c.ends_with("lions")
                || c.ends_with("liards")
        })
        .unwrap_or(&c)
        .to_owned();
    if let Some(x) = c.strip_suffix("cinq") {
        format!("{x}cinquième")
    } else if let Some(x) = c.strip_suffix("neuf") {
        format!("{x}neuvième")
    } else if let Some(x) = c.strip_suffix('e') {
        format!("{x}ième")
    } else {
        format!("{c}ième")
    }
}
fn roman(s: &str) -> Option<u64> {
    let v: Vec<u64> = s
        .chars()
        .map(|c| match c {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            'L' => 50,
            'C' => 100,
            _ => 0,
        })
        .collect();
    if v.contains(&0) {
        return None;
    }
    let total = v
        .iter()
        .enumerate()
        .map(|(i, &x)| {
            if v.get(i + 1).is_some_and(|&y| y > x) {
                -(x as i64)
            } else {
                x as i64
            }
        })
        .sum::<i64>();
    u64::try_from(total).ok()
}
const MONTHS: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];

/// Épelle un sigle : « SNCF » → « esse-enne-cé-effe ».
pub(crate) fn spell(word: &str) -> String {
    let names: Vec<&str> = word
        .chars()
        .filter_map(|c| {
            Some(match c.to_ascii_uppercase() {
                'A' => "a",
                'B' => "bé",
                'C' => "cé",
                'D' => "dé",
                'E' => "e",
                'F' => "effe",
                'G' => "gé",
                'H' => "hache",
                'I' => "i",
                'J' => "ji",
                'K' => "ka",
                'L' => "elle",
                'M' => "emme",
                'N' => "enne",
                'O' => "o",
                'P' => "pé",
                'Q' => "ku",
                'R' => "erre",
                'S' => "esse",
                'T' => "té",
                'U' => "u",
                'V' => "vé",
                'W' => "double-vé",
                'X' => "ixe",
                'Y' => "i-grec",
                'Z' => "zède",
                _ => return None,
            })
        })
        .collect();
    names.join("-")
}

type Rule = (Regex, Box<dyn Fn(&Captures) -> String + Send + Sync>);
fn rule(p: &str, f: impl Fn(&Captures) -> String + Send + Sync + 'static) -> Rule {
    // <N> : décimales à la virgule.
    (rules::pattern(p, r"(\d+(?:,\d+)?)"), Box::new(f))
}
fn date(d: &str, m: &str, y: &str) -> Option<String> {
    let (d, month) = rules::day_month(d, m, &MONTHS)?;
    let day = if d == 1 {
        "premier".into()
    } else {
        cardinal(d)
    };
    Some(format!("{day} {month} {}", integer(y)))
}
/// Unité écrite en toutes lettres (« 3 minutes »).
fn unit(p: &'static str, one: &'static str, many: &'static str) -> Rule {
    rule(&format!(r"<N>~{p}"), move |c| amount(&c[1], one, many))
}
/// Unité écrite en abrégé : suivie d'une apostrophe ou d'un trait d'union, la
/// lettre commence un mot (« 2020 l'entreprise », « 5 t-shirts »).
fn symbol(p: &'static str, one: &'static str, many: &'static str) -> Rule {
    rule(&format!(r"<N>~(?:{p})(['’‐-]\p{{L}})?"), move |c| {
        if c.get(2).is_some() {
            c[0].to_owned()
        } else {
            amount(&c[1], one, many)
        }
    })
}
fn amount(n: &str, one: &str, many: &str) -> String {
    let female = [
        "tonne",
        "milliseconde",
        "seconde",
        "livre",
        "calorie",
        "minute",
        "heure",
    ]
    .iter()
    .any(|f| one.starts_with(f));
    format!(
        "{} {}",
        gender(n, female),
        if is_one(n) { one } else { many }
    )
}
/// « k », « M », « G », « Md » : l'échelle en mot, accordée avec `n`.
fn scale_word(abbreviation: &str, n: &str) -> String {
    let word = match abbreviation {
        "k" => return "mille".into(),
        "M" => "million",
        _ => "milliard",
    };
    let plural = if is_one(n) { "" } else { "s" };
    format!("{word}{plural}")
}
fn gender(s: &str, female: bool) -> String {
    let n = number(s);
    if female && !s.contains(',') && n.ends_with("un") {
        format!("{n}e")
    } else {
        n
    }
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let mut r = vec![
        // Adresses.
        rule(r"https?://(?:www\.)?", |_| String::new()),
        rule(r"\bwww\.", |_| String::new()),
        rule(r"([\w-])@([\w-])", |c| {
            format!("{} arobase {}", &c[1], &c[2])
        }),
        rule(
            r"(\p{L}[\w-]*)\.(fr|com|org|net|eu|io|ai|dev|be|ch|ca)\b",
            |c| {
                format!(
                    "{} point {}",
                    &c[1],
                    if c[2].len() == 2 {
                        spell(&c[2])
                    } else {
                        c[2].into()
                    }
                )
            },
        ),
        // Téléphone : groupes de deux.
        rule(
            r"(?:\+33~|\b0)([1-9])((?:[ .\u{a0}\u{202f}-]?\d\d){4})\b",
            |c| {
                let rest: String = c[2].chars().filter(char::is_ascii_digit).collect();
                let start = if c[0].starts_with('+') {
                    format!("plus trente-trois, {}", integer(&c[1]))
                } else {
                    format!("zéro {}", integer(&c[1]))
                };
                let pairs: Vec<String> = (0..4).map(|i| integer(&rest[2 * i..2 * i + 2])).collect();
                format!("{start}, {}", pairs.join(", "))
            },
        ),
        rule(r"\b(\d{1,2})[/.-](\d{1,2})[/.-](\d{4})\b", |c| {
            date(&c[1], &c[2], &c[3]).unwrap_or_else(|| c[0].into())
        }),
        rule(r"\b(\d{4})-(\d\d)-(\d\d)\b", |c| {
            date(&c[3], &c[2], &c[1]).unwrap_or_else(|| c[0].into())
        }),
        rule(r"\b(\d{1,2}):(\d\d)(?::\d\d)?\b", |c| {
            format!("{} h {}", &c[1], &c[2])
        }),
        rule(r"\b0(\d{3})[ .\u{a0}](\d{3})[ .\u{a0}](\d{3})\b", |c| {
            format!(
                "zéro {}, {}, {}",
                integer(&c[1]),
                integer(&c[2]),
                integer(&c[3])
            )
        }),
        rule(r"(^|[\s(])[-−–](\d)", |c| {
            format!("{}moins {}", &c[1], &c[2])
        }),
        rule("~½", |_| " un demi".into()),
        rule(r"\b([1-3])/([234])\b", |c| match (&c[1], &c[2]) {
            ("1", "2") => "un demi".into(),
            ("1", "3") => "un tiers".into(),
            ("2", "3") => "deux tiers".into(),
            ("1", "4") => "un quart".into(),
            ("3", "4") => "trois quarts".into(),
            _ => c[0].into(),
        }),
        rule(r"\b(\d+),([1-9]\d)~m\b", |c| {
            format!(
                "{} mètre{} {}",
                integer(&c[1]),
                if is_one(&c[1]) { "" } else { "s" },
                integer(&c[2])
            )
        }),
        // Milliers : « 1 248 ».
        rule(r"\b\d{1,3}(?:[ \u{a0}\u{202f}]\d{3})+\b", |c| {
            c[0].chars().filter(char::is_ascii_digit).collect()
        }),
        rule(r"\b[vV]\.?~(\d+(?:\.\d+)*)\b", |c| {
            format!("version {}", &c[1])
        }),
        // Versions : « 1.100.1 » ; puis décimale à l'anglaise.
        rule(r"\b\d+(?:\.\d+)+\b", |c| {
            c[0].split('.')
                .map(integer)
                .collect::<Vec<_>>()
                .join(" point ")
        }),
        // Intervalles, avant que les heures, unités et monnaies n'écrivent
        // le second nombre en mots (« 10-20 km »).
        rule(r"(\d)~[-–](\d)", |c| format!("{} à {}", &c[1], &c[2])),
        // Heures (féminin, zéro de tête muet).
        rule(r"\b24~h~/~24\b", |_| {
            "vingt-quatre heures sur vingt-quatre".into()
        }),
        rule(r"\b7~j~/~7\b", |_| "sept jours sur sept".into()),
        rule(r"\b<N>~[hH](?:~([0-5]\d)(?:~min)?)?\b", |c| {
            let h = match c[1].trim_start_matches('0') {
                "" => "0",
                decimals if decimals.starts_with(',') => &c[1],
                hour => hour,
            };
            let head = format!(
                "{} heure{}",
                gender(h, true),
                if is_one(h) || h == "0" { "" } else { "s" }
            );
            match c.get(2).map(|m| m.as_str()) {
                None | Some("00") => head,
                Some(m) => format!("{head} {}", gender(m.trim_start_matches('0'), true)),
            }
        }),
        rule(r"~Mbits?/s\b", |_| " mégabits par seconde".into()),
        rule(r"~Gbits?/s\b", |_| " gigabits par seconde".into()),
        // « 10 €/mois », « 5 m/s ».
        rule(
            r"(\d~(?:€|\$|m|g|kg|l|L|Mo|Go))/(s\b|h\b|\p{Ll}{2})",
            |c| {
                let per = match &c[2] {
                    "s" => "seconde",
                    "h" => "heure",
                    other => other,
                };
                format!("{} par {per}", &c[1])
            },
        ),
        rule(r"\bkm/h\b", |_| "kilomètres-heure".into()),
        // Monnaies.
        // Échelles abrégées (« 5 k€ », « $3 Md ») : écrites en mots, la
        // monnaie suit. « k », « M » et « G » seuls disent autre chose (« 5G »).
        rule(r"\b<N>~(k|M|G|Mds?)\.?~(US\$|R\$|[€$£])", |c| {
            format!("{} {} {}", &c[1], scale_word(&c[2], &c[1]), &c[3])
        }),
        rule(r"([$£€]|\bUS\$|\bR\$)~<N>~(k|M|G|Mds?)\b", |c| {
            format!("{}{} {}", &c[1], &c[2], scale_word(&c[3], &c[2]))
        }),
        rule(r"\b<N>~(Mds?)\b", |c| {
            format!("{} {}", &c[1], scale_word(&c[2], &c[1]))
        }),
        // Signe devant : remis derrière, après l'échelle. Un chiffre juste
        // avant (« 12€50 ») : le signe est le sien, la règle suivante le lit.
        rule(
            r"(\d~)?([$£€]|\bUS\$|\bR\$)~<N>\b((?:~(?:millions?|milliards?|mille)\b)?)",
            |c| {
                if c.get(1).is_some() {
                    c[0].to_owned()
                } else {
                    format!("{}{} {}", &c[3], &c[4], &c[2])
                }
            },
        ),
        rule(
            r"\b<N>(~(?:millions?|milliards?|mille))?~(US\$|R\$|[€$£])",
            |c| {
                let (one, many) = match &c[3] {
                    "€" => ("euro", "euros"),
                    "$" | "US$" => ("dollar", "dollars"),
                    "R$" => ("réal", "réaux"),
                    _ => ("livre", "livres"),
                };
                let female = one == "livre";
                if let Some(scale) = c.get(2) {
                    let scale = scale.as_str().trim();
                    let of = match (scale, one) {
                        ("mille", _) => "",
                        (_, "euro") => "d'",
                        _ => "de ",
                    };
                    return format!("{} {scale} {of}{many}", number(&c[1]));
                }
                let (whole, cents) = c[1].split_once(',').unwrap_or((&c[1], ""));
                // « 2 000 000 € » : « deux millions d'euros ».
                let round = cents.is_empty()
                    && whole
                        .parse::<u64>()
                        .is_ok_and(|n| n > 0 && n % 1_000_000 == 0);
                let of = match (round, one) {
                    (false, _) => "",
                    (true, "euro") => "d'",
                    (true, _) => "de ",
                };
                let head = format!(
                    "{} {of}{}",
                    gender(whole, female),
                    if is_one(whole) { one } else { many }
                );
                match cents.len() {
                    1 => format!("{head} {}", integer(&format!("{cents}0"))),
                    2 if cents != "00" => {
                        format!("{head} {}", integer(cents.trim_start_matches('0')))
                    }
                    0 | 2 => head,
                    _ => format!("{} {many}", number(&c[1])),
                }
            },
        ),
        rule(r"~%", |_| " pour cent".into()),
        rule(r"~‰", |_| " pour mille".into()),
    ];
    for (p, one, many) in [
        ("°~C\\b", "degré", "degrés"),
        ("°~F\\b", "degré Fahrenheit", "degrés Fahrenheit"),
        ("°", "degré", "degrés"),
        ("km²", "kilomètre carré", "kilomètres carrés"),
        ("m²", "mètre carré", "mètres carrés"),
        ("m³", "mètre cube", "mètres cubes"),
        ("km\\b", "kilomètre", "kilomètres"),
        ("cm\\b", "centimètre", "centimètres"),
        ("mm\\b", "millimètre", "millimètres"),
        ("m\\b", "mètre", "mètres"),
        ("kg\\b", "kilo", "kilos"),
        ("mg\\b", "milligramme", "milligrammes"),
        ("g\\b", "gramme", "grammes"),
        ("t\\b", "tonne", "tonnes"),
        ("cl\\b", "centilitre", "centilitres"),
        ("ml\\b", "millilitre", "millilitres"),
        ("[lL]\\b", "litre", "litres"),
        ("min\\b", "minute", "minutes"),
        ("ms\\b", "milliseconde", "millisecondes"),
        ("s\\b", "seconde", "secondes"),
        ("j\\b", "jour", "jours"),
        ("[kK]o\\b", "kilooctet", "kilooctets"),
        ("Mo\\b", "mégaoctet", "mégaoctets"),
        ("Go\\b", "gigaoctet", "gigaoctets"),
        ("To\\b", "téraoctet", "téraoctets"),
        ("kWh\\b", "kilowattheure", "kilowattheures"),
        ("kW\\b", "kilowatt", "kilowatts"),
        ("W\\b", "watt", "watts"),
        ("V\\b", "volt", "volts"),
        ("GHz\\b", "gigahertz", "gigahertz"),
        ("MHz\\b", "mégahertz", "mégahertz"),
        ("kHz\\b", "kilohertz", "kilohertz"),
        ("Hz\\b", "hertz", "hertz"),
    ] {
        r.push(symbol(p, one, many));
    }
    for (p, one, many) in [
        ("heures?\\b", "heure", "heures"),
        ("minutes?\\b", "minute", "minutes"),
        ("secondes?\\b", "seconde", "secondes"),
        ("tonnes?\\b", "tonne", "tonnes"),
    ] {
        r.push(unit(p, one, many));
    }
    r.extend([
        // Ordinaux, siècles, souverains.
        rule(r"\b1(?:re|ère)(s?)\b", |c| format!("première{}", &c[1])),
        rule(r"\b1er(s?)\b", |c| format!("premier{}", &c[1])),
        rule(r"\b2nd(e?)(s?)\b", |c| format!("second{}{}", &c[1], &c[2])),
        rule(r"\b(\d+)(?:e|è|ème|ième)(s?)\b", |c| {
            format!("{}{}", ordinal(c[1].parse().unwrap_or(0)), &c[2])
        }),
        rule(r"\b([IVX]+)(?:e|è|ème)(s?)\b", |c| {
            roman(&c[1]).map_or(c[0].into(), |n| format!("{}{}", ordinal(n), &c[2]))
        }),
        rule(r"\b(Louis|Henri|Charles|François|Philippe|Napoléon|Jean-Paul|Benoît|Léon|Pie|Élisabeth|chapitre|tome|partie|Chapitre|Tome|Partie) ([IVXLC]+)\b",
            |c| roman(&c[2]).map_or(c[0].into(), |n| format!("{} {}", &c[1], match n { 1 if !c[1].to_lowercase().starts_with(['c', 't', 'p']) || &c[1] == "Charles" || &c[1] == "Philippe" || &c[1] == "Pie" => "premier".into(), _ => cardinal(n) }))),
        // Abréviations.
        rule(r"\bM\.([^\S\r\n]+\p{Lu})", |c| format!("Monsieur{}", &c[1])),
        rule(r"\bMM\.", |_| "Messieurs".into()), rule(r"\bMme\b", |_| "Madame".into()), rule(r"\bMlle\b", |_| "Mademoiselle".into()),
        rule(r"\b(?:Dr|Pr)\b\.?", |c| if c[0].starts_with('D') { "Docteur".into() } else { "Professeur".into() }),
        rule(r"\b[nN][°º]~", |_| "numéro ".into()), rule(r"\betc\.", |_| "et cetera.".into()),
        // Signes entre nombres.
        rule(r"(\d)~/~(\d)", |c| format!("{} sur {}", &c[1], &c[2])),
        rule(r"(\d)~[×x*]~(\d)", |c| format!("{} fois {}", &c[1], &c[2])),
        rule(r"~\+~", |_| " plus ".into()), rule(r"~=~", |_| " égale ".into()), rule(r"~&~", |_| " et ".into()),
        // « 81 tables » : féminin des noms les plus courants.
        rule(r"\b(\d*1)~(années?|fois|pages?|personnes?|places?|semaines?|voix|femmes?|filles?|chaises?|tables?|lignes?|photos?|questions?|réponses?|chambres?|voitures?|villes?|langues?|phrases?)\b",
            |c| format!("{} {}", gender(&c[1], true), &c[2])),
        // Ce qui reste : nombres, même collés à des lettres (« MP3 », « GPT-5 »).
        rule(r"(\p{L}-?)?(\d+(?:,\d+)?)(\p{L})?", |c| {
            let before = c.get(1).map_or(String::new(), |m| format!("{} ", m.as_str().trim_end_matches('-')));
            let after = c.get(3).map_or(String::new(), |m| format!(" {}", m.as_str()));
            format!("{before}{}{after}", number(&c[2]))
        }),
    ]);
    r
});

/// Écrit en toutes lettres tout ce qui contient un chiffre, et les
/// abréviations courantes.
pub(crate) fn spell_out(text: &str) -> String {
    rules::apply(text.to_owned(), &RULES, |f, c| f(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn written_forms_are_read_as_they_are_said() {
        for (written, said) in [
            // Prix : le signe entre les euros et les centimes.
            ("12€50", "douze euros cinquante"),
            ("5€ 10€", "cinq euros dix euros"),
            ("€50", "cinquante euros"),
            ("les 1ers", "les premiers"),
            ("les 1ères fois", "les premières fois"),
            ("les 3es et 4èmes", "les troisièmes et quatrièmes"),
            ("la 2nde Guerre", "la seconde Guerre"),
            ("À 00:15", "À zéro heure quinze"),
            ("10-20 km", "dix à vingt kilomètres"),
            ("5–10 €", "cinq à dix euros"),
            ("1 000 000 €", "un million d'euros"),
            ("2 000 000 $", "deux millions de dollars"),
            ("3 Md€", "trois milliards d'euros"),
            ("1 Md €", "un milliard d'euros"),
            ("$3 Mds", "trois milliards de dollars"),
            ("5 k€", "cinq mille euros"),
            ("2 M€", "deux millions d'euros"),
            ("la 5G", "la cinq G"),
        ] {
            assert_eq!(spell_out(written), said, "{written}");
        }
    }

    #[test]
    fn a_millisecond_is_feminine() {
        assert_eq!(spell_out("1 ms"), "une milliseconde");
        assert_eq!(spell_out("21 ms"), "vingt et une millisecondes");
    }

    #[test]
    fn numbers() {
        for (n, s) in [
            (0, "zéro"),
            (21, "vingt et un"),
            (71, "soixante et onze"),
            (80, "quatre-vingts"),
            (81, "quatre-vingt-un"),
            (91, "quatre-vingt-onze"),
            (99, "quatre-vingt-dix-neuf"),
            (100, "cent"),
            (200, "deux cents"),
            (201, "deux cent un"),
            (1000, "mille"),
            (1999, "mille neuf cent quatre-vingt-dix-neuf"),
            (80_000, "quatre-vingt mille"),
            (200_000, "deux cent mille"),
            (2_000_000, "deux millions"),
            (1_248, "mille deux cent quarante-huit"),
        ] {
            assert_eq!(cardinal(n), s);
        }
        for (n, s) in [
            (1, "premier"),
            (2, "deuxième"),
            (4, "quatrième"),
            (5, "cinquième"),
            (9, "neuvième"),
            (20, "vingtième"),
            (21, "vingt et unième"),
            (80, "quatre-vingtième"),
            (100, "centième"),
        ] {
            assert_eq!(ordinal(n), s);
        }
    }
    #[test]
    fn words_are_kept() {
        for s in [
            "Le",
            "Ce",
            "De",
            "Les",
            "Il vit là-bas.",
            "La vie, c'est-à-dire tout.",
            "MM",
            "Xavier",
            "mix",
        ] {
            assert_eq!(spell_out(s), s);
        }
        assert_eq!(spell_out("-5 °C"), "moins cinq degrés");
        assert_eq!(
            spell_out("81 tables et 11 pages"),
            "quatre-vingt-une tables et onze pages"
        );
        assert_eq!(
            spell_out("10 €/mois, 300 Mbit/s, 5 m/s, 130 km/h"),
            "dix euros par mois, trois cents mégabits par seconde, cinq mètres par seconde, cent trente kilomètres-heure"
        );
        assert_eq!(
            spell_out("la v2.1 et la V3"),
            "la version deux point un et la version trois"
        );
        assert_eq!(
            spell_out("a@exemple.fr"),
            "a arobase exemple point effe-erre"
        );
        assert_eq!(
            spell_out("au Ve, XIXe et XXIe siècle"),
            "au cinquième, dix-neuvième et vingt et unième siècle"
        );
    }
    /// Une apostrophe ou un trait d'union après une unité abrégée : la lettre
    /// commence un mot, ce n'est pas une mesure.
    #[test]
    fn a_letter_starting_a_word_is_not_a_unit() {
        for (text, read) in [
            ("En 2020 l'entreprise", "En deux mille vingt l'entreprise"),
            ("En 2020 L'Oréal", "En deux mille vingt L'Oréal"),
            (
                "En 1998 j’étais là",
                "En mille neuf cent quatre-vingt-dix-huit j’étais là",
            ),
            ("en 2019 m'attendre", "en deux mille dix-neuf m'attendre"),
            ("les 90 s'achèvent", "les quatre-vingt-dix s'achèvent"),
            ("3 t'attend, 5 t-shirts", "trois t'attend, cinq t-shirts"),
            (
                "3 l d'eau, 2 m de haut",
                "trois litres d'eau, deux mètres de haut",
            ),
            ("1 minute-là", "une minute-là"),
        ] {
            assert_eq!(spell_out(text), read, "{text}");
        }
    }
    #[test]
    fn no_digit_is_left() {
        // Mélanges pseudo-aléatoires de chiffres, signes et lettres.
        let alphabet: Vec<char> = "0123456789012345,.:/- hke€%°MXIVnm$+x\u{a0}²"
            .chars()
            .collect();
        let mut x = 12345u64;
        for _ in 0..20_000 {
            let s: String = (0..14)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    alphabet[(x % alphabet.len() as u64) as usize]
                })
                .collect();
            let t = spell_out(&s);
            assert!(!t.contains(|c: char| c.is_ascii_digit()), "{s:?} → {t:?}");
        }
    }

    #[test]
    fn a_currency_written_first_follows_the_scale_word() {
        for (written, said) in [
            ("$5 millions", "cinq millions de dollars"),
            ("€ 2 milliards", "deux milliards d'euros"),
            ("$5 mille", "cinq mille dollars"),
            ("US$ 5", "cinq dollars"),
            ("R$ 5", "cinq réaux"),
            ("£21", "vingt et une livres"),
        ] {
            assert_eq!(spell_out(written), said, "{written}");
        }
    }
}
