//! Anglais : sa voix lit les chiffres. Seuls les signes absents de son
//! vocabulaire (« € », « £ », « ¥ », « ° », « ½ », « + », « @ »…) y deviennent
//! des mots.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::Unit;
use super::abbreviated::Units;
use crate::Language;
use crate::rules::{self, apart, first_word, replace};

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

/// « on 2/3 » : une date, lue nombre à nombre.
static ON_A_DAY: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"\b([oO]n )(\d{1,2})/(\d{1,2})\b", ""));

/// Ce qui suit une fraction (« on 3/4 of the land », « on 1/2 inch pipes »).
const AFTER_A_PART: [&str; 8] = [
    "of", "acre", "cup", "hour", "inch", "mile", "pound", "teaspoon",
];

/// Signes absents du vocabulaire, qui changeraient le nombre s'ils se
/// perdaient ; avant les monnaies, dont le signe passe derrière.
static ENGLISH_SIGNS: LazyLock<[(Regex, &str); 17]> = LazyLock::new(|| {
    [
        (r"(^|[\s(])[-−–]([$€£¥]?[0-9])", "${1}minus ${2}"),
        (r"(^|[^\d/\p{L}])1/2($|[^\d/])", "${1}½${2}"),
        (r"(^|[^\d/\p{L}])1/3($|[^\d/])", "${1}⅓${2}"),
        (r"(^|[^\d/\p{L}])2/3($|[^\d/])", "${1}⅔${2}"),
        (r"(^|[^\d/\p{L}])1/4($|[^\d/])", "${1}¼${2}"),
        (r"(^|[^\d/\p{L}])3/4($|[^\d/])", "${1}¾${2}"),
        ("([0-9])~½", "${1} and a half"),
        ("([0-9])~¼", "${1} and a quarter"),
        ("([0-9])~¾", "${1} and three quarters"),
        ("([0-9])~⅓", "${1} and a third"),
        ("([0-9])~⅔", "${1} and two thirds"),
        (r"([\w-])@([\w-])", "${1} at ${2}"),
        (r"([0-9])~\+~", "${1} plus "),
        ("([0-9]~| )=~", "${1} equals "),
        // « £5-10 ».
        ("([€£¥])~([0-9]+)[-–]([0-9])", "${2} to ${1}${3}"),
        (
            r"([$€£¥]~[0-9][0-9.,]*(?:~(?:thousand|million|billion|trillion|[kKmM]|bn)\b)?)/(\p{L})",
            "${1} per ${2}",
        ),
        (r"([0-9]~[€£¥])/(\p{L})", "${1} per ${2}"),
    ]
    .map(|(p, said)| (rules::pattern(p, ""), said))
});

/// Unités : « ² » et « / » se perdraient. Les lettres seules (« 5 m ») disent
/// aussi autre chose.
static UNITS: LazyLock<Units> = LazyLock::new(|| {
    let units: &[Unit] = &[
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
    Units::new(units, Language::English)
});

/// « 3/5 of » : « three fifths of » ; les autres fractions ont leur signe.
static PARTS: LazyLock<Regex> =
    LazyLock::new(|| rules::pattern(r"(^|[^\d/\p{L}])([1-9])/([5-9]|10) of\b", ""));

fn part(c: &Captures) -> Option<String> {
    const NAMES: [&str; 6] = ["fifth", "sixth", "seventh", "eighth", "ninth", "tenth"];
    let (part, whole): (usize, usize) = (c[2].parse().ok()?, c[3].parse().ok()?);
    let name = NAMES.get(whole.checked_sub(5)?)?;
    (part < whole).then(|| match part {
        1 => format!("{}one {name} of", &c[1]),
        _ => format!("{}{part} {name}s of", &c[1]),
    })
}

/// « 9.58 s », « 5 l » : l'espace distingue l'unité de « the 90s ». L'article
/// d'abord, s'il y en a un : lui aussi change les unités qu'[`UNITS`] lit.
static LETTERS: LazyLock<Regex> = LazyLock::new(|| {
    const THE: &str = "[aA]n?|[tT]he|[tT]h(?:is|at)|[eE]very|[mM]y|[yY]our|[hH](?:is|er)|[oO]ur";
    rules::pattern(
        &format!(
            r"(?:\b({THE}) \b(\d[\d,.]*)[ \u{{a0}}\u{{202f}}](min|km|kg|[shl])|\b(\d[\d,.]*)[ \u{{a0}}\u{{202f}}]([shl]))\b(['’-]\p{{L}})?"
        ),
        "",
    )
});

/// Ce qui suit une durée au pluriel, même après un article ; un autre nom la
/// porte (« a 5 h drive » : « a 5 hour drive »).
const AFTER_A_LENGTH: [&str; 24] = [
    "after", "and", "are", "at", "before", "for", "from", "had", "he", "i", "in", "is", "it", "of",
    "on", "or", "she", "that", "they", "to", "was", "we", "were", "you",
];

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
    let next = first_word(after);
    let carried = c.get(1).is_some()
        && after.starts_with(' ')
        && next.starts_with(char::is_lowercase)
        && !AFTER_A_LENGTH.contains(&next);
    let article = c
        .get(1)
        .map_or_else(String::new, |m| format!("{} ", m.as_str()));
    let plural = if carried || number == "1" { "" } else { "s" };
    format!("{article}{number} {name}{plural}")
}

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
    let mut signs = replace(&LETTERS, text, letter_unit);
    signs = UNITS.in_full(&signs, "per", " of a");
    // « 6 l/100 km » : l'unité seule depuis que l'autre est lue.
    signs = replace(&LETTERS, &signs, letter_unit);
    signs = replace(&ON_A_DAY, &signs, |c, after| {
        let next = first_word(after);
        let measure = ["", "s", "es"].iter().any(|plural| {
            next.strip_suffix(plural)
                .is_some_and(|word| AFTER_A_PART.contains(&word))
        });
        let part = measure && rules::fraction(&c[2], &c[3]).is_some();
        if part || after.starts_with('/') {
            c[0].to_owned()
        } else {
            format!("{}{} {}", &c[1], &c[2], &c[3])
        }
    });
    signs = replace(&PARTS, &signs, |c, _| {
        part(c).unwrap_or_else(|| c[0].into())
    });
    for (re, said) in &*ENGLISH_SIGNS {
        signs = re.replace_all(&signs, *said).into_owned();
    }
    let signs = signs
        .replace('½', "one half")
        .replace('¼', "one quarter")
        .replace('¾', "three quarters")
        .replace('⅓', "one third")
        .replace('⅔', "two thirds");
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
}
