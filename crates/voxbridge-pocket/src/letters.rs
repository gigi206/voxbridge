//! Nombres, heures, dates, prix, unités et abréviations → toutes lettres :
//! un chiffre laissé au modèle devient du charabia. L'ordre des règles compte
//! (une date est reconnue avant une fraction, un prix avant un nombre).

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::{
    Language,
    rules::{self, SIGN, apart, roman},
    text,
};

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
/// Un mot d'un nombre écrit en toutes lettres.
pub(crate) fn counts(word: &str) -> bool {
    const LARGE: [&str; 10] = [
        "point",
        "une",
        "cent",
        "cents",
        "mille",
        "million",
        "millions",
        "milliard",
        "milliards",
        "virgule",
    ];
    UNITS.contains(&word) || TENS.contains(&word) || LARGE.contains(&word)
}
/// Ce qui, devant « M. », en fait autre chose qu'un titre : une initiale ou un
/// sigle (« J. M. Keynes », « I.R.M. »), « H&M. », un nombre.
const NOT_A_TITLE: &str = r"\b\p{Lu}\.[ \u{a0}-]?|&|\d~";
/// Un prénom au milieu d'une phrase (« on soupçonne Karim M. la veille ») ; au
/// début, la majuscule n'en dit rien (« Cher M. le maire »).
const FIRST_NAME: &str = r"[\p{L}\d][^\S\r\n]+\p{Lu}[\p{L}'’-]*\p{L}[^\S\r\n]+";
/// « M. » après `before` : « Merci M. », « Julie M. ».
fn after_a_name(before: &str) -> &'static str {
    let word = before.split_whitespace().last().unwrap_or_default();
    if rules::GREETINGS.contains(&word) {
        "Monsieur"
    } else {
        "emme"
    }
}
/// « M. » devant ce qu'il annonce, sauf après `unless`.
fn monsieur(unless: &str, announced: &str) -> Rule {
    rule(
        &format!(r"({unless})?\bM\.([^\S\r\n]+{announced})"),
        |c| match c.get(1) {
            Some(_) => c[0].into(),
            None => format!("Monsieur{}", &c[2]),
        },
    )
}
/// « Louis XIV », « François Ier » écrit « François I ».
fn reign(c: &Captures) -> String {
    match roman(&c[2]) {
        Some(1) => format!("{} premier", &c[1]),
        Some(n) => format!("{} {}", &c[1], cardinal(n)),
        None => c[0].into(),
    }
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

/// Noms féminins qui se comptent, sans se numéroter (« exercices 1 à 3
/// page 42 »).
const COUNTED: &str = "fois|personnes?|cuillères?|cuillerées?|pincées?|gousses?|gouttes?|tranches?|tasses?|boîtes?|bouteilles?|feuilles?|branches?|bottes?|noix|carottes?|pommes?|tomates?|courgettes?|aubergines?|échalotes?|oranges?|étoiles?";

/// Les mêmes, souvent numérotés : seulement au pluriel, et après « ou ».
const NUMBERED: &str = "pages|places|voix|femmes|filles|chaises|tables|lignes|photos|questions|réponses|chambres|voitures|villes|langues|phrases";

const DAYS: &str = "années?|journées?|nuits?|semaines?";
const HOURS: &str = "heures?|h|minutes?|min|secondes?";

type Rule = (Regex, Box<dyn Fn(&Captures, &str) -> String + Send + Sync>);
fn rule(p: &str, f: impl Fn(&Captures) -> String + Send + Sync + 'static) -> Rule {
    rule_before(p, move |c, _| f(c))
}
/// Une règle qui dépend de ce qui suit l'expression trouvée.
fn rule_before(p: &str, f: impl Fn(&Captures, &str) -> String + Send + Sync + 'static) -> Rule {
    // <N> : décimales à la virgule.
    (rules::pattern(p, r"(\d+(?:,\d+)?)"), Box::new(f))
}
/// `after` commence une phrase, ou il n'y a plus rien : un point le précède.
fn stop(after: &str) -> &'static str {
    let ends = after.is_empty() || rules::a_sentence_opens(after, Language::French);
    if ends { "." } else { "" }
}
fn date(d: &str, m: &str, y: &str) -> Option<String> {
    Some(format!("{} {}", day(d, m)?, integer(y)))
}
/// Jour et mois.
fn day(d: &str, m: &str) -> Option<String> {
    let (d, month) = rules::day_month(d, m, &MONTHS)?;
    let day = if d == 1 {
        "premier".into()
    } else {
        cardinal(d)
    };
    Some(format!("{day} {month}"))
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
        "k" | "K" => return "mille".into(),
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

/// Unités abrégées : motif, une, plusieurs. Les plus longues d'abord.
const ABBREVIATED: [(&str, &str, &str); 41] = [
    ("°~C\\b", "degré", "degrés"),
    ("°~F\\b", "degré Fahrenheit", "degrés Fahrenheit"),
    ("km²", "kilomètre carré", "kilomètres carrés"),
    ("km³", "kilomètre cube", "kilomètres cubes"),
    ("cm²", "centimètre carré", "centimètres carrés"),
    ("cm³", "centimètre cube", "centimètres cubes"),
    ("mm²", "millimètre carré", "millimètres carrés"),
    ("mm³", "millimètre cube", "millimètres cubes"),
    ("m²", "mètre carré", "mètres carrés"),
    ("m³", "mètre cube", "mètres cubes"),
    ("km\\b", "kilomètre", "kilomètres"),
    ("cm\\b", "centimètre", "centimètres"),
    ("mm\\b", "millimètre", "millimètres"),
    ("m\\b", "mètre", "mètres"),
    ("ha\\b", "hectare", "hectares"),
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
    ("MWh\\b", "mégawattheure", "mégawattheures"),
    ("MW\\b", "mégawatt", "mégawatts"),
    ("kWh\\b", "kilowattheure", "kilowattheures"),
    ("kW\\b", "kilowatt", "kilowatts"),
    ("W\\b", "watt", "watts"),
    ("V\\b", "volt", "volts"),
    ("dB\\b", "décibel", "décibels"),
    ("GHz\\b", "gigahertz", "gigahertz"),
    ("MHz\\b", "mégahertz", "mégahertz"),
    ("kHz\\b", "kilohertz", "kilohertz"),
    ("Hz\\b", "hertz", "hertz"),
];

/// Ce qui peut suivre « / » après un montant ou une unité.
const WHAT: &str = r"[kM]Wh\b|m[²³]|s²|\p{Ll}{2,}|[shjtlLg]\b";

/// Ce qui suit « par » (« 3 500 €/m² », « 5 m/s »).
fn per(what: &str) -> &str {
    match what {
        "s" => "seconde",
        "s²" => "seconde au carré",
        "min" => "minute",
        "h" => "heure",
        "j" => "jour",
        "m²" => "mètre carré",
        "m³" => "mètre cube",
        "km" => "kilomètre",
        "l" | "L" => "litre",
        "g" => "gramme",
        "kg" => "kilo",
        "t" => "tonne",
        "ha" => "hectare",
        "kWh" => "kilowattheure",
        "MWh" => "mégawattheure",
        word => word,
    }
}

fn integer_of(digits: &str) -> u64 {
    digits.parse().unwrap_or(0)
}

/// Numéro de version : « deux point un ».
fn version(number: &str) -> String {
    let parts: Vec<String> = number.split('.').map(integer).collect();
    parts.join(" point ")
}

/// Adresse : chaque point se dit, et une fin de deux lettres s'épelle.
fn address(name: &str) -> String {
    let Some((head, end)) = name.rsplit_once('.') else {
        return name.to_owned();
    };
    let end = if end.len() == 2 {
        spell(end)
    } else {
        end.to_owned()
    };
    format!("{} point {end}", head.replace('.', " point "))
}

/// « le 1/3 » : « le tiers » ; « au 3/4 » : « aux trois quarts ».
fn the_part(article: &str, part: char) -> String {
    let (name, several) = match part {
        '½' => ("demi", false),
        '⅓' => ("tiers", false),
        '¼' => ("quart", false),
        '⅔' => ("deux tiers", true),
        _ => ("trois quarts", true),
    };
    let article = match (article, several) {
        ("le", true) => "les",
        ("Le", true) => "Les",
        ("du", true) => "des",
        ("Du", true) => "Des",
        ("au", true) => "aux",
        ("Au", true) => "Aux",
        (one, _) => one,
    };
    format!("{article} {name}")
}

/// « ½ », seul ou après un nombre (« et demi »).
fn part_in_words(part: &str, after_a_number: bool) -> &'static str {
    match (part, after_a_number) {
        ("½", false) => "un demi",
        ("½", true) => "et demi",
        ("¼", false) => "un quart",
        ("¼", true) => "et quart",
        ("⅓", false) => "un tiers",
        ("⅓", true) => "et un tiers",
        ("⅔", false) => "deux tiers",
        ("⅔", true) => "et deux tiers",
        _ => "trois quarts",
    }
}

/// Lettres entre deux chiffres (« 3min20s », « R2D2 ») : à part, sans quoi le
/// second nombre se colle à elles.
fn between_digits() -> Rule {
    rule(r"(\d)(\p{L}+)(\d)", |c| {
        format!("{} {} {}", &c[1], &c[2], &c[3])
    })
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let units: Vec<&str> = ABBREVIATED.iter().map(|(p, ..)| *p).collect();
    let units = units.join("|");
    let greetings = rules::GREETINGS.join("|");
    let mut r = vec![
        // Adresses.
        rule(r"https?://(?:www\.)?", |_| String::new()),
        rule(r"\bwww\.", |_| String::new()),
        rule(r"([\w-]+(?:\.[\w-]+)*)@([\w-]+(?:\.[\w-]+)*)", |c| {
            let name = c[1].replace('.', " point ");
            format!("{name} arobase {}", address(&c[2]))
        }),
        rule(
            r"\b((?:[\w-]+\.)*\p{L}[\w-]*\.(?:fr|com|org|net|eu|io|ai|dev|be|ch|ca))\b",
            |c| address(&c[1]),
        ),
        // Écritures ramenées à une seule : « 50 m2 », « 50 EUR ».
        rule(r"(\d~|/)([kcm]?m)([23])\b", |c| {
            let power = if &c[3] == "2" { "²" } else { "³" };
            format!("{}{}{power}", &c[1], &c[2])
        }),
        rule(r"(\d~)EUR\b", |c| format!("{}€", &c[1])),
        // « 5 mn € », « 5 M. d'euros » : des millions ; « 15 mn » : des minutes.
        rule(r"(\d~)(?:[mM]n\b|M\.)(~€|[^\S\r\n]d['’]euros\b)", |c| {
            format!("{}millions{}", &c[1], &c[2])
        }),
        rule(r"(\d~)mn\b", |c| format!("{}min", &c[1])),
        // « 2 c. à soupe », « 1/2 c. à c. », « 3 càs ».
        rule_before(
            r"(/)?<N>~(?:c\.?~à~(?:(soupe|café|thé)\b|([sc])\b(\.)?)|cà([sc])\b)",
            |c, after| {
                let slash = c.get(1).map_or("", |m| m.as_str());
                let what = match (c.get(3), c.get(4).or(c.get(6)).map(|m| m.as_str())) {
                    (Some(written), _) => written.as_str(),
                    (_, Some("s")) => "soupe",
                    _ => "café",
                };
                let plural = if slash.is_empty() && !is_one(&c[2]) {
                    "s"
                } else {
                    ""
                };
                // Le point de l'abrégé finit aussi la phrase.
                let ends = c.get(5).is_some() && rules::then_a_capital(after);
                let end = if ends { "." } else { "" };
                format!("{slash}{} cuillère{plural} à {what}{end}", &c[2])
            },
        ),
        // Un prix, son nom écrit : « 12,50 euros » se lit comme « 12,50 € ».
        rule(
            r"(\d,\d\d~)(euro|dollar)s?\b(~(?:am[ée]ricain|australien|canadien|néo-zélandais)s?\b)?",
            |c| match (c.get(3), &c[2]) {
                // « 3,25 dollars américains » : la monnaie ne se dit pas au
                // milieu.
                (Some(_), _) => c[0].into(),
                (None, "euro") => format!("{}€", &c[1]),
                (None, _) => format!("{}$", &c[1]),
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
        rule(r"\b(\d{1,2})/(\d{1,2})/(\d\d)\b", |c| {
            // « 14/07/89 » : le siècle n'est pas écrit, il ne se dit pas.
            let recent = c[3].parse().is_ok_and(|year: u8| year < 30);
            let year = format!("{}{}", if recent { "20" } else { "" }, &c[3]);
            date(&c[1], &c[2], &year).unwrap_or_else(|| c[0].into())
        }),
        // Sans année, un jour s'annonce (« 12/20 » est une note).
        rule(
            r"\b([dD]u) (\d{1,2})/(\d{1,2}) au (\d{1,2})/(\d{1,2})\b",
            |c| match (day(&c[2], &c[3]), day(&c[4], &c[5])) {
                (Some(from), Some(to)) => format!("{} {from} au {to}", &c[1]),
                _ => c[0].into(),
            },
        ),
        // « c'est du 10/10 » : une note.
        rule(
            r"\b([cCnN]['’](?:est|était)(?: (?:pas|plus|vraiment|toujours|encore|presque|bien))? du|[sS]ur du|(?:eu|fait|mis) du) (\d{1,2})/(5|10|20)\b",
            |c| {
                let note: Option<(u8, u8)> = c[2].parse().ok().zip(c[3].parse().ok());
                match note {
                    Some((points, out_of)) if points <= out_of => {
                        format!("{} {points} sur {out_of}", &c[1])
                    }
                    _ => c[0].into(),
                }
            },
        ),
        // « le 1/2 litre ».
        rule(
            r"\b([lL]e|[dD]u|[aA]u) 1/2( (?:litre|kilo|mètre|verre|citron|sachet|paquet|tour)\b)",
            |c| format!("{} demi{}", &c[1], &c[2]),
        ),
        // « jeudi 12/11 », « 03/2027 » ; « n° 03/2027 » est un numéro.
        rule(
            r"\b((?:[lL]un|[mM]ar|[mM]ercre|[jJ]eu|[vV]endre|[sS]ame)di|[dD]imanche)[ \u{a0}](\d{1,2})/(\d{1,2})\b(~(?:(?:de )?finales?|journée|tarif|d['’]heure|heures?|h|des)\b)?",
            |c| {
                // « Samedi 1/4 de finale », « fermé lundi 1/2 journée ».
                let part = c.get(4).and_then(|_| rules::fraction(&c[2], &c[3]));
                match day(&c[2], &c[3]).filter(|_| part.is_none()) {
                    Some(day) => format!("{} {day}{}", &c[1], c.get(4).map_or("", |m| m.as_str())),
                    None => c[0].into(),
                }
            },
        ),
        rule(
            r"([nN][°º]~|/)?\b(0[1-9]|1[0-2])/((?:19|20)\d\d)\b",
            |c| match c.get(1) {
                Some(_) => c[0].into(),
                None => format!("{} {}", MONTHS[integer_of(&c[2]) as usize - 1], &c[3]),
            },
        ),
        rule(
            r"\b([lL]e|[dD]u|[aA]u)[ \u{a0}](\d{1,2})/(\d{1,2})\b(~(?:de(~\d{1,2}~(?:h\b|h\d|heures?\b|:\d))|d['’]|(?:de|des|du|plein|vide)\b))?",
            |c| {
                let tail = c.get(4).map(|m| m.as_str());
                // « le 1/3 des voix », mais « le 1/3 de 10h à 18h ».
                let part = tail
                    .filter(|_| c.get(5).is_none())
                    .and_then(|_| rules::fraction(&c[2], &c[3]));
                if let Some(part) = part {
                    return format!("{}{}", the_part(&c[1], part), tail.unwrap_or_default());
                }
                day(&c[2], &c[3]).map_or_else(
                    || c[0].into(),
                    |day| format!("{} {day}{}", &c[1], tail.unwrap_or_default()),
                )
            },
        ),
        // « 3/5 des voix », mais « 8/10 de la presse » : une note.
        rule(
            &format!(
                r"(^|[^\d/\p{{L}}])([1-9])/([5-9])\b({})( (?:(?:lun|mar|mercre|jeu|vendre|same)di|dimanche|matin|midi|soir)\b)?",
                rules::OF_THE
            ),
            |c| {
                let (part, whole): (u64, u64) = (integer_of(&c[2]), integer_of(&c[3]));
                // « Ouvert 5/7 du lundi au vendredi ».
                if part >= whole || c.get(5).is_some() {
                    return c[0].into();
                }
                let several = if part > 1 { "s" } else { "" };
                format!("{}{} {}{several}{}", &c[1], &c[2], ordinal(whole), &c[4])
            },
        ),
        // « UTC-5 », « UTC−05:00 » ; pas « de 10:00 UTC–12:00 ».
        rule(rules::OFFSET, |c| rules::offset(c, "moins")),
        rule(r"\b(\d{1,2}):(\d\d)(?::(\d\d))?\b", |c| {
            match c.get(3).map_or("00", |s| s.as_str()) {
                "00" => format!("{} h {}", &c[1], &c[2]),
                seconds => {
                    let seconds = seconds.trim_start_matches('0');
                    format!("{} h {} min {seconds} s", &c[1], &c[2])
                }
            }
        }),
        // « 0800 123 456 », « 0 800 123 456 ».
        rule(
            r"\b0~(\d{3})[ .\u{a0}\u{202f}](\d{3})[ .\u{a0}\u{202f}](\d{3})\b",
            |c| {
                format!(
                    "zéro {}, {}, {}",
                    integer(&c[1]),
                    integer(&c[2]),
                    integer(&c[3])
                )
            },
        ),
        rule(r"(^|[\s(])[-−–]([€$£¥]?\d)", |c| {
            format!("{}moins {}", &c[1], &c[2])
        }),
        // « J-7 », « par rapport à N-1 ».
        rule(r"\b([JHN])-(\d)", |c| format!("{} moins {}", &c[1], &c[2])),
        // « Page 1/3 », « épisode 1/2 » : un rang et un total ; pas « un épisode
        // 1/2 ».
        rule(
            r"(\b(?:[uU]ne?|1)~)?\b([pP]age|[pP]artie|[éÉeE]tape|[éÉ]pisode)~(\d{1,3})/(\d{1,3})\b",
            |c| match c.get(1) {
                None if !rules::a_part(&c[2], &c[3], &c[4]) => {
                    format!("{} {} sur {}", &c[2], &c[3], &c[4])
                }
                _ => c[0].into(),
            },
        ),
        // « 2 1/2 tasses » : « 2½ ».
        rule(r"\b(\d+) ([1-3])/([234])\b", |c| {
            rules::fraction(&c[2], &c[3])
                .map_or_else(|| c[0].into(), |sign| format!("{}{sign}", &c[1]))
        }),
        rule(r"<N>~½~h(?:eures?)?\b", |c| {
            format!("{} et demie", amount(&c[1], "heure", "heures"))
        }),
        // « 3/4 l », « 2½ kg ».
        rule(r"\b([1-3])/([234])\b", |c| {
            rules::fraction(&c[1], &c[2]).map_or_else(|| c[0].into(), String::from)
        }),
        rule(
            r"(?:\b(\d+)~)?([½¼¾⅓⅔])~(km|kg|ha|[ghlLt])\b(['’‐-]\p{L})?",
            |c| {
                if c.get(4).is_some() {
                    return c[0].into();
                }
                let unit = per(&c[3]);
                let e = if ["heure", "tonne"].contains(&unit) {
                    "e"
                } else {
                    ""
                };
                let Some(whole) = c.get(1) else {
                    let of = if unit.starts_with('h') { "d'" } else { "de " };
                    return match &c[2] {
                        "½" => format!("un{e} demi {unit}"),
                        part => format!("{} {of}{unit}", part_in_words(part, false)),
                    };
                };
                let whole = amount(whole.as_str(), unit, &format!("{unit}s"));
                match &c[2] {
                    "½" => format!("{whole} et demi{e}"),
                    part => format!("{whole} {}", part_in_words(part, true)),
                }
            },
        ),
        rule(&format!("(\\d)?(~)({})", rules::RARE_FRACTION), |c| {
            let (part, whole) = rules::rare_fraction(&c[3]);
            let several = if part == "1" { "" } else { "s" };
            let said = format!("{part} {}{several}", ordinal(integer_of(whole)));
            match c.get(1) {
                Some(whole) => format!("{} et {said}", whole.as_str()),
                None => format!("{}{said}", &c[2]),
            }
        }),
        rule("(\\d)?(~)([½¼¾⅓⅔])", |c| match c.get(1) {
            Some(whole) => format!("{} {}", whole.as_str(), part_in_words(&c[3], true)),
            // « d'1/3 » : rien entre les deux.
            None => format!("{}{}", &c[2], part_in_words(&c[3], false)),
        }),
        // « un 1/2 litre », « 1/2 journée ».
        rule(r"\b([uU]ne?)  ?une? demi\b", |c| format!("{} demi", &c[1])),
        rule(
            r"\b([uU]ne?) demi ((?:heure|journée|finale|tasse|cuillère|cuillerée|douzaine|bouteille|dose|page|part|pomme|gousse|baguette|livre)\b)",
            |c| {
                format!(
                    "{} demi-{}",
                    if c[1].starts_with('U') { "Une" } else { "une" },
                    &c[2]
                )
            },
        ),
        // Milliers : « 1 248 ».
        rule(r"\b[1-9]\d{0,2}(?:[ \u{a0}\u{202f}]\d{3})+\b", |c| {
            c[0].chars().filter(char::is_ascii_digit).collect()
        }),
        // « né v. 1450 », « (v. 1450 – 1516) » ; « la mise à jour v. 1903 » est
        // une version.
        rule(
            r"(\b(?:[nN]ée?s?|[mM]orte?s?|[dD]écédée?s?) |\()v\.~(1\d{3})\b(~[-–]~1\d{3}\b)?",
            |c| {
                let years = c.get(3).map_or("", |m| m.as_str());
                if &c[1] == "(" && years.is_empty() {
                    return c[0].into();
                }
                format!("{}vers {}{years}", &c[1], &c[2])
            },
        ),
        // « 230 V 50 Hz », « 5 V 9 V » : des volts, laissés à leur unité ; pas
        // « 2024 V 3 » ni « ISO 9001 V 2015 ».
        rule(
            r"\b\d+~V\.?\s\d+(?:[.,]\d+)?~(?:[kMG]?Hz|m?Ah?|[km]?V|[kM]?W)\b|\b[vV]\.?~(\d+(?:\.\d+)*)\b",
            |c| match c.get(1) {
                Some(number) => format!("version {}", version(number.as_str())),
                None => c[0].into(),
            },
        ),
        // Milliers et décimales au point : « 1.500 € », « 3.5 km ».
        rule(r"\b\d+(?:\.\d+)+", |c| {
            if rules::dotted_thousands(&c[0]) {
                c[0].replace('.', "")
            } else {
                c[0].into()
            }
        }),
        rule(
            &format!(
                r"\b(\d+)\.(\d{{1,2}})(~(?:{SIGN}|(?:[kKMG]|Mds?)\.?~(?:{SIGN})|(?:Mds?|millions?|milliards?|mille)\b|{units}|[°%‰]))(['’‐-]\p{{L}})?"
            ),
            |c| match c.get(4) {
                // « Claude 3.5 s'améliore ».
                Some(_) => c[0].into(),
                None => format!("{},{}{}", &c[1], &c[2], &c[3]),
            },
        ),
        // « Noté 4.5/5 ».
        rule(r"(^|[^\d.])(\d{1,2})\.(\d)~/~((?:5|10|20)\b)", |c| {
            format!("{}{},{}/{}", &c[1], &c[2], &c[3], &c[4])
        }),
        // « 1,80 m » ; pas une surface, un volume ni une vitesse.
        rule(r"\b(\d+),([1-9]\d)~m\b([²³/])?", |c| match c.get(3) {
            Some(_) => c[0].into(),
            None => format!("{} {}", amount(&c[1], "mètre", "mètres"), integer(&c[2])),
        }),
        // Versions : « 1.100.1 » ; puis décimale à l'anglaise.
        rule(r"\b\d+(?:\.\d+)+\b", |c| version(&c[0])),
        rule(rules::SERIES, rules::series),
        // « Du 50-50 » ; « 50/50 » est aussi une note.
        rule(rules::HALVES, |c| match c.get(1).or(c.get(2)) {
            Some(_) => c[0].into(),
            None => "cinquante-cinquante".into(),
        }),
        // Intervalles, avant que les heures, unités et monnaies n'écrivent
        // le second nombre en mots (« 10-20 km »).
        rule(r"(\d)~[-–](\d)", |c| format!("{} à {}", &c[1], &c[2])),
        rule(r"\b4[x×]4\b", |_| "quatre quatre".into()),
        // « 1920×1080 ».
        rule(r"(\d{3})[×x](\d{3})", |c| {
            format!("{} par {}", &c[1], &c[2])
        }),
        // « 160 x 200 cm », « 15 x 8 x 3 cm » ; « 3 x 50 cm » en compte trois.
        rule(
            r"\b(\d{2,}~[×x]~\d{2,}|\d+(?:,\d+)?(?:~[×x]~\d+(?:,\d+)?){2,})(~(?:cm|mm|px|pixels?)\b)",
            |c| c[1].replace(['×', 'x'], " par ") + &c[2],
        ),
        rule(r"(\d)~[×x*]~(\d)", |c| format!("{} fois {}", &c[1], &c[2])),
        rule(r"~×~", |_| " fois ".into()),
        // « 1 à 2 fois », « 1 ou 2 heures » ; pas « 0,1 à 2 fois », ni « le lot
        // 1 ou 2 tonnes ».
        rule(
            &format!(
                r"(\d[,.]|\d~à~|[nN][°º]~|\b(?:[eé]tage|[éÉ]tape|[gG]roupe|[hH]all|[lL]igne|[lL]ot|[nN]iveau|[pP]orte|[qQ]uai|[tT]erminal|[zZ]one) )?\b1 ((?:à|ou) \d+~(?:{COUNTED}|parts|tonnes?)|ou \d+~(?:{DAYS}|{HOURS}|{NUMBERED}))\b"
            ),
            |c| match c.get(1) {
                Some(_) => c[0].into(),
                None => format!("une {}", &c[2]),
            },
        ),
        // « De 1 à 2 heures », « cuire 1 à 2 min » : après un mot qui ne se
        // numérote pas ; « Ligue 1 à 21 heures » est un rendez-vous, « 4,1 à
        // 6 minutes » une décimale.
        rule(
            &format!(
                r"(^|[,;:!?…]\s|[(«]~|\b(?i:de|dans|en|sous|après|avant|pendant|durant|environ|puis|encore|fois|faut|dure|prend|compte[rz]|attendre|attendez|cuire|bouillir|mariner|mijoter|patienter|reposer|infuser|revenir|agir|dorer|chauffer|tremper|il y a|au moins|toutes les|reste|prévoir|prévoyez) |\b[dD]['’])1 à (\d+~(?:{DAYS}|{HOURS})\b)"
            ),
            |c| format!("{}une à {}", &c[1], &c[2]),
        ),
        // « 1h5m30s » : des minutes, pas des mètres.
        rule(r"\b(\d+)~h~(\d{1,2})~m(\d|\b)", |c| {
            let head = format!("{} h", &c[1]);
            match (c[2].trim_start_matches('0'), &c[3]) {
                ("", seconds) => format!("{head} {seconds}"),
                (minutes, "") => format!("{head} {minutes} min"),
                (minutes, seconds) => format!("{head} {minutes} min {seconds}"),
            }
        }),
        // « 1m80 » ; pas « 3 m 50 cm ».
        rule(r"\b(\d+)~m~([1-9]\d)\b(~(?:cm|mm|min|s|h|kg|km)\b)?", |c| {
            if c.get(3).is_some() {
                return c[0].into();
            }
            format!("{} {}", amount(&c[1], "mètre", "mètres"), integer(&c[2]))
        }),
        between_digits(),
        // Un chiffre seul entre deux lettres (« A1B2C3 ») a servi à la
        // première : la seconde fois, il sert à celles qui le suivent.
        between_digits(),
        // « 35 h/semaine », « 3 fois/jour » ; pas « 1 jour/semaine/mois », un
        // choix.
        rule(
            r"(\d~\p{L}+)/(jour|nuit|heure|semaine|mois|an|personne|habitant|km²)($|[^/\p{L}])",
            |c| {
                // « le 5 mai/jour de fête ».
                let month = c[1]
                    .split_whitespace()
                    .last()
                    .is_some_and(|m| MONTHS.contains(&m));
                let link = if month { "," } else { " par" };
                format!("{}{link} {}{}", &c[1], &c[2], &c[3])
            },
        ),
        // Heures (féminin, zéro de tête muet).
        rule(r"\b24~[hH](?:eures?)?~/~24(?:~[hH](?:eures?)?)?\b", |_| {
            "vingt-quatre heures sur vingt-quatre".into()
        }),
        // « 6j/7 », « 7 j/7 j », pas « à 6 j/7 j ».
        rule_before(
            r"\b([5-7])~[jJ](ours?)?~/~7(~jours?|~j|J)?\b",
            |c, after| {
                let said = format!("{} jours sur sept", &c[1]);
                let Some(last) = c.get(3) else {
                    return said;
                };
                let last = last.as_str().trim_start();
                let whole = last.len() > 1;
                // « 7j/7 jours fériés compris », « 7 jours/7 jour et nuit »,
                // « 7j/7 j'ouvre » : la suite de la phrase.
                let after = after.trim_start();
                let next = if whole {
                    ["féri", "ouvr", "et nuit", "& nuit", "comme nuit"]
                        .iter()
                        .any(|word| after.starts_with(word))
                } else {
                    after.starts_with(['\'', '’'])
                };
                // « 5 jours/7 jours », « 6 j/7 j » : deux durées.
                let alike = c.get(2).is_some() == whole;
                match &c[1] {
                    _ if next => format!("{said} {last}"),
                    "5" | "6" if alike => c[0].into(),
                    _ => said,
                }
            },
        ),
        rule(
            r"\b<N>~[hH](?:~([0-5]\d)(?:~min(~\d{1,2}~s\b)?)?)?\b",
            |c| {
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
                // « 1 h 30 min 20 s » : les minutes gardent leur nom.
                if let (Some(minutes), Some(seconds)) = (c.get(2), c.get(3)) {
                    return match minutes.as_str().trim_start_matches('0') {
                        "" => format!("{head} {}", seconds.as_str().trim_start()),
                        minutes => format!("{head} {minutes} min{}", seconds.as_str()),
                    };
                }
                match c.get(2).map(|m| m.as_str()) {
                    None | Some("00") => head,
                    Some(m) => format!("{head} {}", gender(m.trim_start_matches('0'), true)),
                }
            },
        ),
        rule(r"~Mbits?/s\b", |_| " mégabits par seconde".into()),
        rule(r"~Gbits?/s\b", |_| " gigabits par seconde".into()),
        // « 10 €/mois », « 5 m/s ».
        rule(r"(\d)?~\bkm/h\b|(\d)km/h\b", |c| {
            let digit = c.get(1).or(c.get(2)).map_or("", |d| d.as_str());
            format!("{digit} kilomètres-heure")
        }),
        rule(r"(\d~(?:[lL]|kWh))~/~100~km\b", |c| {
            format!("{} aux cent kilomètres", &c[1])
        }),
        rule(
            &format!(r"([€$£¥]|\d~(?:km|m|kg|mg|g|t|[lL]|Mo|Go|kWh))/({WHAT})(?:/({WHAT}))?"),
            |c| {
                let then = c
                    .get(3)
                    .map_or_else(String::new, |m| format!(" par {}", per(m.as_str())));
                format!("{} par {}{then}", &c[1], per(&c[2]))
            },
        ),
        // Monnaies.
        // Échelles abrégées (« 5 k€ », « $3 Md ») : écrites en mots, la
        // monnaie suit. « k », « M » et « G » seuls disent autre chose (« 5G »).
        rule(&format!(r"\b<N>~([kKMG]|Mds?)\.?~({SIGN})"), |c| {
            format!("{} {} {}", &c[1], scale_word(&c[2], &c[1]), &c[3])
        }),
        // Un chiffre avant le signe : il est le sien (« 20 € 5G illimitée »).
        rule(&format!(r"(\d~)?({SIGN})~<N>~([kKMG]|Mds?)\b"), |c| {
            if c.get(1).is_some() {
                c[0].to_owned()
            } else {
                format!("{}{} {}", &c[2], &c[3], scale_word(&c[4], &c[3]))
            }
        }),
        rule(r"\b<N>~(Mds?)\b", |c| {
            format!("{} {}", &c[1], scale_word(&c[2], &c[1]))
        }),
        // Signe devant : remis derrière, après l'échelle. Un chiffre juste
        // avant (« 12€50 ») : le signe est le sien, la règle suivante le lit.
        rule(
            &format!(r"(\d~)?({SIGN})~<N>\b((?:~(?:millions?|milliards?|mille)\b)?)"),
            |c| {
                if c.get(1).is_some() {
                    c[0].to_owned()
                } else {
                    format!("{}{} {}", &c[3], &c[4], &c[2])
                }
            },
        ),
        rule(
            &format!(
                r"\b<N>(~(?:millions?|milliards?|mille)(?:~d(?:e\b|['’]))?)?~({SIGN})(\p{{L}})?"
            ),
            |c| {
                let after = apart(c.get(4));
                let (one, many) = match &c[3] {
                    "€" => ("euro", "euros"),
                    "$" | "US$" => ("dollar", "dollars"),
                    "R$" => ("réal", "réaux"),
                    "¥" => ("yen", "yens"),
                    _ => ("livre", "livres"),
                };
                let female = one == "livre";
                // « 5 millions d'€ » : l'échelle est le premier mot.
                let scale = c.get(2).and_then(|m| m.as_str().split_whitespace().next());
                if let Some(scale) = scale {
                    let of = match (scale, one) {
                        ("mille", _) => "",
                        (_, "euro") => "d'",
                        _ => "de ",
                    };
                    return format!("{} {scale} {of}{many}{after}", number(&c[1]));
                }
                let (whole, cents) = c[1].split_once(',').unwrap_or((&c[1], ""));
                // « 2 000 000 € » : « deux millions d'euros ».
                let round = whole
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
                let said = match cents.len() {
                    1 => format!("{head} {}", integer(&format!("{cents}0"))),
                    2 if cents != "00" => {
                        format!("{head} {}", integer(cents.trim_start_matches('0')))
                    }
                    0 | 2 => head,
                    _ => format!("{} {many}", number(&c[1])),
                };
                format!("{said}{after}")
            },
        ),
        rule(rules::LONE_SIGN, |c| {
            let (one, many) = if &c[2] == "€" {
                ("euro", "euros")
            } else {
                ("livre", "livres")
            };
            rules::lone_sign(c, one, many)
        }),
        rule(r"~%(\p{L})?", |c| format!(" pour cent{}", apart(c.get(1)))),
        rule(r"~‰", |_| " pour mille".into()),
    ];
    for (p, one, many) in ABBREVIATED {
        r.push(symbol(p, one, many));
    }
    // Ce qui suit le signe commence un mot (« 45°N »).
    r.push(rule(r"<N>~°(\p{L})?", |c| {
        format!("{}{}", amount(&c[1], "degré", "degrés"), apart(c.get(2)))
    }));
    for (p, one, many) in [
        ("heures?\\b", "heure", "heures"),
        ("minutes?\\b", "minute", "minutes"),
        ("secondes?\\b", "seconde", "secondes"),
        ("tonnes?\\b", "tonne", "tonnes"),
    ] {
        r.push(unit(p, one, many));
    }
    r.extend([
        // « le prix au m² » : l'unité seule.
        rule(r"\b(m[²³]|km²)", |c| match &c[1] {
            "km²" => "kilomètre carré".into(),
            unit => per(unit).into(),
        }),
        // Ordinaux, siècles, souverains.
        rule(r"\b1(?:re|ère|ere)(s?)\b", |c| format!("première{}", &c[1])),
        rule(r"\b1er(s?)\b", |c| format!("premier{}", &c[1])),
        rule(r"\b2nd(e?)(s?)\b", |c| format!("second{}{}", &c[1], &c[2])),
        rule(r"\b2de(s?)\b", |c| format!("seconde{}", &c[1])),
        rule(r"\bI(er|re)\b", |c| {
            if &c[1] == "er" { "premier" } else { "première" }.into()
        }),
        rule(r"\b(\d+)(?:e|è|ème|eme|ième|ieme)(s?)\b", |c| {
            format!("{}{}", ordinal(c[1].parse().unwrap_or(0)), &c[2])
        }),
        rule(r"\b([IVX]+)(?:e|è|ème|eme)(s?)\b", |c| {
            roman(&c[1]).map_or(c[0].into(), |n| format!("{}{}", ordinal(n), &c[2]))
        }),
        rule(
            r"\b(Louis|Henri|Charles|François|Philippe|Napoléon|Jean-Paul|Benoît|Léon|Pie|Élisabeth|Elisabeth|Elizabeth|Vatican) ([IVX]+)\b",
            reign,
        ),
        // Prénoms courants : une lettre seule y est une initiale.
        rule(
            r"\b(Jean|Paul|Guillaume|Frédéric|Alexandre|Nicolas) ([IVX]{2,})\b",
            reign,
        ),
        // Abréviations.
        // « av. J.-C. », avant les titres : « C. » n'y est pas une initiale. Son
        // dernier point finit aussi la phrase, à la fin ou devant une majuscule ;
        // « arrivé avant J.-C. Dupont » : un nom.
        rule_before(
            r"((?:siècles?|millénaires?|ans|\d)~)?\b(?:(av|apr)\.~(?:J\.~-~C\.|JC\b|ji-cé\b|Jésus-Christ\b)|([aA]vant|[aA]près)~J\.~-~C\.)",
            |c, after| {
                let capital = rules::then_a_capital(after);
                let next = rules::first_word(after);
                let name = capital
                    && !next.is_empty()
                    && !rules::opens_a_sentence(next, Language::French);
                let when = match (c.get(3), c.get(2)) {
                    (Some(_), _) if c.get(1).is_none() && name => {
                        return c[0].into();
                    }
                    (Some(when), _) => when.as_str(),
                    (_, Some(av)) if av.as_str() == "av" => "avant",
                    _ => "après",
                };
                let era = c.get(1).map_or("", |m| m.as_str());
                format!("{era}{when} Jésus-Christ{}", if capital { "." } else { "" })
            },
        ),
        // « Karim M. Il est jugé », « Merci M. Bonne journée » : une phrase finie.
        rule_before(&format!(r"({FIRST_NAME}|\b(?:{greetings})~)M\."), |c, after| {
            let said = after_a_name(&c[1]);
            // « À Paris M. L'Hermitte » : un nom.
            let name = said == "emme"
                && after.trim_start().starts_with('L')
                && after.chars().filter(|c| c.is_alphabetic()).nth(1).is_some_and(char::is_uppercase);
            if name || after.is_empty() || stop(after).is_empty() {
                c[0].into()
            } else {
                format!("{}{said}.", &c[1])
            }
        }),
        // « la C.G.T. M. Martinez », « le plan B. M. le maire » : la phrase d'avant
        // finit par une lettre.
        rule(
            r"(\p{Lu}\.\p{Lu}\. |\b(?:annexe|bâtiment|catégorie|classe|groupe|lot|plan|point|porte|section|terminal|vitamine|zone) \p{Lu}\. )M\.([^\S\r\n]+(?:\p{Lu}|l[ea]\b|et\b))",
            |c| format!("{}Monsieur{}", &c[1], &c[2]),
        ),
        // « M. et Mme Dupont », « M. le maire », « M. de Villepin » ; « Karim M.
        // de meurtre », « Karim M. le 12 mars » : une initiale, mais « À Paris M.
        // le maire ».
        monsieur(NOT_A_TITLE, r"(?:et|ou)[^\S\r\n]+M(?:me|lle|\.)"),
        monsieur(
            NOT_A_TITLE,
            r"(?:l[ea][^\S\r\n]+|l['’])(?i:ambassadeur|bâtonnier|commissaire|consul|curé|député|directeur|gouverneur|juge|maire|ministre|premier ministre|préfet|président|procureur|professeur|proviseur|recteur|secrétaire|sénateur|sous-préfet)\b",
        ),
        monsieur(
            &format!("{NOT_A_TITLE}|{FIRST_NAME}"),
            r"(?:(?:l['’]|l[ea][^\S\r\n]+)\p{L}|(?:d['’]|d(?:e|u|es|e[^\S\r\n]+la)[^\S\r\n]+|de[^\S\r\n]+l['’])\p{Lu})",
        ),
        monsieur(NOT_A_TITLE, r"\p{Lu}"),
        // La voix lit « Monsieur » tout « M. » qui reste (essayé le 2026-12-27) :
        // un sigle perd ses points, une initiale s'épelle.
        rule_before(r"\b(?:\p{Lu}\.){3,}", |c, after| {
            if c[0].contains("M.") {
                let word = c[0].replace('.', "");
                text::capital_word(&word, false, Language::French) + stop(after)
            } else {
                c[0].into()
            }
        }),
        rule_before(
            r"(\b\p{Lu}(?:\.[ \u{a0}-]?|[\p{L}'’-]*\p{L}[^\S\r\n]+)|&)M\.",
            |c, after| {
                let ends = &c[1] == "&" || after.is_empty();
                let said = after_a_name(&c[1]);
                format!("{}{said}{}", &c[1], if ends { "." } else { "" })
            },
        ),
        // « Mr Dupont », « Mme. Dupont » : deux fautes répandues ; « Merci Mme.
        // Bonne journée » finit une phrase, qui ne commence pas par ce titre
        // (« Mme. Bon arrive »).
        rule_before(r"(^|[.!?…]~)?\b(?:(Mr)|(Mme)|Mlle)\b(\.)?", |c, after| {
            let next = rules::first_word(after);
            let name = after.starts_with(char::is_whitespace) && next.starts_with(char::is_uppercase);
            let title = match (c.get(2), c.get(3)) {
                (Some(_), _) if !name && next != "et" => return c[0].into(),
                (Some(_), _) => "Monsieur",
                (_, Some(_)) => "Madame",
                _ => "Mademoiselle",
            };
            let dot = match c.get(4) {
                Some(_) if name && c.get(1).is_some() => "",
                Some(_) if name => stop(after),
                Some(_) if next != "et" => ".",
                _ => "",
            };
            format!("{}{title}{dot}", c.get(1).map_or("", |m| m.as_str()))
        }),
        rule(r"\bMM\.", |_| "Messieurs".into()),
        rule(r"\bMmes\b", |_| "Mesdames".into()),
        rule(r"\bSt(e?)-(\p{Lu})", |c| format!("Saint{}-{}", &c[1], &c[2])),
        rule(r"\b(?:Dr|Pr)\b\.?", |c| if c[0].starts_with('D') { "Docteur".into() } else { "Professeur".into() }),
        rule(r"\b[nN][°º]~", |_| "numéro ".into()),
        // « phases I, II et III », avant qu'un chapitre n'en lise que le premier.
        rule(&rules::romans(), |c| rules::all_romans(c, |one| roman(one).map(cardinal))),
        // Une lettre seule n'est un nombre qu'en I, V ou X (« partie C »).
        rule(r"\b([cC]hapitre|[tT]ome|[pP]artie|[vV]olume|[aA]cte|[pP]hase|[tT]itre|[lL]ivre) ([IVXLC]{2,}|[IVX])\b", |c| {
            roman(&c[2]).map_or(c[0].into(), |n| format!("{} {}", &c[1], cardinal(n)))
        }),
        // « Rocky II », « acte III ».
        rule(r"((?:\S+\s+)?\b)(\p{L}+)([.,]?[^\S\r\n])([IVX]{2,})\b", |c| {
            // « Un film XXX », « une perfusion IV » : des lettres.
            let letters = &c[4] == "XXX" && c[2].starts_with(char::is_lowercase)
                || &c[4] == "XX" && c[2].starts_with("chromosome")
                || rules::unproven_four(&format!("{}{}", &c[1], &c[2]), &c[4]);
            roman(&c[4])
                .filter(|_| !letters)
                .map_or(c[0].into(), |n| format!("{}{}{}{}", &c[1], &c[2], &c[3], cardinal(n)))
        }),
        // Signes entre nombres. « La saison 2023/2024 » : deux années.
        rule(r"\b((?:19|20)\d\d)/((?:19|20)?\d\d)\b", |c| {
            format!("{} {}", &c[1], &c[2])
        }),
        rule(r"(\d)~/~(\d)", |c| format!("{} sur {}", &c[1], &c[2])),
        rule(r"~\+~", |_| " plus ".into()), rule(r"~=~", |_| " égale ".into()), rule(r"~&~", |_| " et ".into()),
        // « 81 tables » : féminin des noms les plus courants. Pas celui d'une
        // décimale (« 2,1 fois ») ; au singulier, « 21 place Bellecour » est une
        // adresse.
        rule(&format!(r"\b(\d+,)?(\d*1)~({COUNTED}|{DAYS}|pages?|places?|voix|femmes?|filles?|chaises?|tables?|lignes?|photos?|questions?|réponses?|chambres?|voitures?|villes?|langues?|phrases?|parts)\b"),
            |c| match c.get(1) {
                None if &c[2] == "1" || c[3].ends_with(['s', 'x']) => format!("{} {}", gender(&c[2], true), &c[3]),
                _ => c[0].into(),
            }),
        // « 1 part de tarte », « dans le verre 1 part de rhum » ; « le bus 1 part »
        // est un verbe, « 2,1 part » une décimale, « le 2-1 part » un score.
        rule(
            r"(\d(?:,|~à~)|\b(?:[lL]e|avion|bateau|[bB]us|coureur|[éÉ]quipe|[gG]roupe|métro|navette|numéro|[tT]rain|tram|vol)~)?\b1 part\b",
            |c| c.get(1).map_or("une part", |_| &c[0]).to_owned(),
        ),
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
    let numbered = rules::numbered(text);
    let said = rules::apply(text.to_owned(), &RULES, |f, c, after| f(c, after));
    rules::lone_romans(said, &numbered, |one, _| roman(one).map(cardinal))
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
            // Point décimal ou de milliers.
            ("12.50 €", "douze euros cinquante"),
            ("38.5°C", "trente-huit virgule cinq degrés"),
            ("3.5 km", "trois virgule cinq kilomètres"),
            ("3.5km", "trois virgule cinq kilomètres"),
            ("3.5M€", "trois virgule cinq millions d'euros"),
            ("3.5 millions €", "trois virgule cinq millions d'euros"),
            ("10.000 manifestants", "dix mille manifestants"),
            ("10.000km.", "dix mille kilomètres."),
            ("1.500 €", "mille cinq cents euros"),
            ("1.500,50 €", "mille cinq cents euros cinquante"),
            ("la 1.100.1", "la un point cent point un"),
            ("0.125", "zéro point cent vingt-cinq"),
            (
                "Claude 3.5 s'améliore",
                "Claude trois point cinq s'améliore",
            ),
            // Lettres entre deux nombres.
            ("Il mesure 1m80", "Il mesure un mètre quatre-vingts"),
            ("2 m 05", "deux mètres zéro cinq"),
            ("4x100 m", "quatre fois cent mètres"),
            ("3min20s", "trois minutes vingt secondes"),
            ("R2D2", "R deux D deux"),
            ("H1N1", "H un N un"),
            ("14h30", "quatorze heures trente"),
            ("un 4x4", "un quatre quatre"),
            // Surfaces et volumes.
            ("45,30 m²", "quarante-cinq virgule trente mètres carrés"),
            ("1,20 m³", "un virgule vingt mètre cube"),
            ("5 cm²", "cinq centimètres carrés"),
            ("125 cm³", "cent vingt-cinq centimètres cubes"),
            ("50 m2", "cinquante mètres carrés"),
            ("50m2", "cinquante mètres carrés"),
            // Par.
            ("3 500 €/m²", "trois mille cinq cents euros par mètre carré"),
            ("1,80 €/L", "un euro quatre-vingts par litre"),
            ("2,50 €/kg", "deux euros cinquante par kilo"),
            ("130km/h", "cent trente kilomètres-heure"),
            ("5 M€/an", "cinq millions d'euros par an"),
            ("2,1 fois plus", "deux virgule un fois plus"),
            ("12,1 années", "douze virgule un années"),
            // Ordinaux et souverains.
            ("la 1ere fois", "la première fois"),
            ("le 2eme étage", "le deuxième étage"),
            ("3ieme", "troisième"),
            ("en 2de", "en seconde"),
            ("François Ier", "François premier"),
            ("Élisabeth Ire", "Élisabeth première"),
            ("Jean XXIII", "Jean vingt-trois"),
            ("Vatican II", "Vatican deux"),
            ("Jean C. et Louis C.", "Jean C. et Louis C."),
            ("chapitre I", "chapitre un"),
            // Dates.
            (
                "le 25/12/25",
                "le vingt-cinq décembre deux mille vingt-cinq",
            ),
            ("le 24/12", "le vingt-quatre décembre"),
            ("Du 1/3 au 3/4", "Du premier mars au trois avril"),
            ("12/20", "douze sur vingt"),
            // Monnaies et signes collés.
            (
                "Forfait 20 € 5G illimitée",
                "Forfait vingt euros cinq G illimitée",
            ),
            ("45 K€", "quarante-cinq mille euros"),
            ("¥500", "cinq cents yens"),
            ("50 EUR", "cinquante euros"),
            ("-$5", "moins cinq dollars"),
            ("99€HT", "quatre-vingt-dix-neuf euros HT"),
            ("45°N", "quarante-cinq degrés N"),
            ("¾ d'heure", "trois quarts d'heure"),
            ("2½ heures", "deux heures et demie"),
            ("2½ tasses", "deux et demi tasses"),
            ("52 av. J.-C.", "cinquante-deux avant Jésus-Christ."),
            // Adresses.
            ("impots.gouv.fr", "impots point gouv point effe-erre"),
            (
                "jean.dupont@gmail.com",
                "jean point dupont arobase gmail point com",
            ),
            // Abréviations.
            ("J-10", "J moins dix"),
            ("Mmes Roy", "Mesdames Roy"),
            ("St-Malo et Ste-Anne", "Saint-Malo et Sainte-Anne"),
            (
                "12 ha, 60 dB, 5 MW",
                "douze hectares, soixante décibels, cinq mégawatts",
            ),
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
