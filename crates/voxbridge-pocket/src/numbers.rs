//! Nombres en toutes lettres pour l'anglais, l'allemand, l'espagnol,
//! l'italien, le portugais et le néerlandais : leurs voix lisent les chiffres
//! de travers ou comme du charabia (« 8% » → « Gasmarkt » ; essai du
//! 2026-12-18, retranscrit par Nemotron). Le français a [`crate::letters`].
//! Chaque langue a ses mots dans son fichier ; les règles, communes, sont ici.
//!
//! Ce qui revient dans une traduction parlée : nombres, décimales, pour cent,
//! monnaies, heures, dates, années, signes « - » et « – » entre nombres.
//! L'ordre des règles compte (une date avant un nombre, une heure avant une
//! décimale).

mod abbreviated;
mod dutch;
pub(crate) mod english;
mod german;
mod italian;
mod portuguese;
mod roman;
mod spanish;

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::Language;
use crate::rules::{self, SIGN, apart};

use abbreviated::Unit;

/// Mots d'échelle que la monnaie suit (« $5 Millionen » se dit « fünf
/// Millionen Dollar »), toutes langues confondues.
const SCALE: &str = "Billionen|Billion|billones|billón|Milliarden|Milliarde|miliardi|miliardo|\
                     miljard|Millionen|Million|millones|millón|milioni|milione|milhões|milhão|\
                     bilhões|bilhão|miljoen|Tausend|tausend|duizend|mille|mila|mil|\
                     thousand|million|billion|trillion";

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
    /// Heure (heures, minutes).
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
    /// Avant les centimes (« doce euros con cincuenta »).
    cents: &'static str,
    /// ½, ¼, ¾, ⅓, ⅔ : seuls, puis après un nombre (« zwei einhalb »).
    fractions: [[&'static str; 5]; 2],
    /// ½ devant un nom féminin (« media hora », « dos y media horas »).
    half_female: [&'static str; 2],
    /// « una » s'élide devant une voyelle (« un'ora »).
    elides: bool,
    /// Un cinquième à un dixième (« 3/5 de los votos »), et ce qui les met au
    /// pluriel.
    parts: [&'static str; 6],
    several_parts: fn(&str) -> String,
    /// « 3/5 da população ».
    da_means_of: bool,
    units: &'static [Unit],
    /// « . » et « @ » d'une adresse.
    address: (&'static str, &'static str),
    months: [&'static str; 12],
}

fn tongue(language: Language) -> &'static Tongue {
    match language {
        Language::English => &english::ENGLISH,
        Language::German => &german::GERMAN,
        Language::Spanish => &spanish::SPANISH,
        Language::Italian => &italian::ITALIAN,
        Language::Portuguese => &portuguese::PORTUGUESE,
        Language::Dutch => &dutch::DUTCH,
        Language::French => unreachable!("pas de règles ici"),
    }
}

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

/// Ordinal d'une table au masculin (de un à dix) ; rien au-delà.
fn ordinal_up_to_ten(table: &[&str; 10], n: u64, female: bool) -> Option<String> {
    let index = usize::try_from(n).ok()?.checked_sub(1)?;
    let male = table.get(index)?;
    Some(if female {
        format!("{}a", &male[..male.len() - 1])
    } else {
        (*male).to_owned()
    })
}

/// « 31 januari 2020 » : jour, mois, année s'il y en a une.
fn plain_date(day: &str, month: &str, year: &str) -> String {
    format!("{day} {month} {year}").trim_end().to_owned()
}

/// « 31 de enero de 2020 » (espagnol, portugais).
fn date_with_de(day: &str, month: &str, year: &str) -> String {
    match year {
        "" => format!("{day} de {month}"),
        y => format!("{day} de {month} de {y}"),
    }
}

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

/// `noun` commence le nom d'une unité (« gigahercio », « giga-hertz ») ; les
/// féminines sont dans [`Tongue::female`].
fn is_unit(t: &Tongue, noun: &str) -> bool {
    let named = |name: &str| name.split([' ', '-']).next() == Some(noun);
    t.units
        .iter()
        .any(|(_, one, many)| named(one) || named(many))
}

type Rule = (
    Regex,
    Box<dyn Fn(&Tongue, &Captures) -> String + Send + Sync>,
);

fn rule(p: &str, f: impl Fn(&Tongue, &Captures) -> String + Send + Sync + 'static) -> Rule {
    // <N> : décimales à la virgule, ou au point suivi d'autre chose que trois
    // chiffres (« 0.125 » n'est pas un millier) ; <S> : signe monétaire,
    // <E> : mot d'échelle.
    let p = &p.replace("<S>", SIGN).replace("<E>", SCALE);
    (
        rules::pattern(p, r"(0\.\d+|\d+(?:,\d+|\.\d{1,2}\b|\.\d{4,})?)"),
        Box::new(f),
    )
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

/// « 3/5 », suivi de `of` : « tres quintos » ; rien si ce n'en est pas une
/// partie.
fn part_of_a_whole(t: &Tongue, part: &str, whole: &str, of: &str) -> Option<String> {
    // « il 3/5 da Milano », « el 3/5 da comienzo » : une date.
    if rules::first_word(of) == "da" && !t.da_means_of {
        return None;
    }
    let (part, whole): (u64, usize) = (part.parse().ok()?, whole.parse().ok()?);
    let name = t.parts.get(whole.checked_sub(5)?)?;
    match part {
        1 => Some(format!("{} {name}", before_noun(t, "1", false))),
        _ if part < whole as u64 => Some(format!(
            "{} {}",
            (t.cardinal)(part),
            (t.several_parts)(name)
        )),
        _ => None,
    }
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
        None => {
            let (whole, cents) = match amount.split_once([',', '.']) {
                Some((whole, cents)) if cents.len() == 2 => (whole, Some(cents)),
                _ => (amount, None),
            };
            format!(
                "{} {}{}",
                before_noun(t, whole, female),
                if is_one(whole) { one } else { many },
                cents.map_or_else(String::new, |c| in_cents(t, c))
            )
        }
    }
}

/// Les deux décimales d'un prix, après sa monnaie (« zwölf Euro fünfzig ») ;
/// « ,00 » ne se dit pas.
fn in_cents(t: &Tongue, cents: &str) -> String {
    match cents.parse() {
        Ok(0) | Err(_) => String::new(),
        Ok(n) => format!("{} {}", t.cents, (t.cardinal)(n)),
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
    // « 1.248,50 € » : la monnaie se dit entre les deux.
    let cents = decimals.filter(|d| d.len() == 2 && sign.is_some() && scale.is_none());
    let words = match decimals.filter(|_| cents.is_none()) {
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
                // Ses décimales, s'il en a, se disent après la monnaie.
                let whole = decimals.is_none() || cents.is_some();
                let round = whole && n.is_multiple_of(1_000_000);
                let of = if round { t.of } else { "" };
                let cents = cents.map_or_else(String::new, |c| in_cents(t, c));
                format!("{words}{of} {many}{cents}")
            }
        }
        (None, Some("%")) => format!("{words} {}", t.percent),
        (None, Some(noun)) => format!("{words} {noun}"),
        (None, None) => words,
    }
}

/// Lettres entre deux chiffres (« 3x4 », « R2D2 ») : à part, sans quoi le
/// second nombre se colle à elles.
fn between_digits() -> Rule {
    rule(r"(\d)([\p{L}--[ºª]]+)(\d)", |_, c| {
        format!("{} {} {}", &c[1], &c[2], &c[3])
    })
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
        // Dates « 31.01.2020 », « 31/01/2020 », « 31-01-2020 », « 2020-01-31 ».
        rule(r"\b(\d{1,2})[./-](\d{1,2})[./-](\d{4})\b", |t, c| {
            date(t, &c[1], &c[2], &c[3]).unwrap_or_else(|| c[0].into())
        }),
        rule(r"\b(\d{4})-(\d\d)-(\d\d)\b", |t, c| {
            date(t, &c[3], &c[2], &c[1]).unwrap_or_else(|| c[0].into())
        }),
        // Versions et adresses : « v2.0.1 », « 192.168.1.1 ».
        rule(r"\b([vV]?)(\d+(?:\.\d+){2,})", |t, c| {
            if rules::dotted_thousands(&c[2]) {
                return c[0].to_owned();
            }
            let parts: Vec<String> = c[2].split('.').map(|part| integer(t, part)).collect();
            let number = parts.join(&format!(" {} ", t.address.0));
            format!("{} {number}", &c[1]).trim_start().to_owned()
        }),
        // Signes : perdus, ils changeraient le nombre.
        rule(r"(\d)~\+~", |t, c| format!("{} {} ", &c[1], t.plus)),
        // « A+ », « C++ », « bread + butter ».
        rule(r"(\p{L})(?:(\+\+?)(-|~)| \+ )", |t, c| {
            let plus = format!(" {}", t.plus);
            let times = c.get(2).map_or(1, |signs| signs.len());
            // « gtk+-2.24 » : un trait d'union, pas un signe moins.
            let dash = c.get(3).is_some_and(|m| m.as_str() == "-");
            let end = if dash { "-" } else { " " };
            format!("{}{}{end}", &c[1], plus.repeat(times))
        }),
        rule(r"(\d~| )=~", |t, c| format!("{} {} ", &c[1], t.equals)),
        // « UTC-5 », « UTC−05:00 » ; pas « from 10:00 UTC–12:00 ».
        rule(rules::OFFSET, |t, c| rules::offset(c, t.minus)),
        // Négatifs : avant que la monnaie ne passe derrière.
        rule(r"(^|[\s(])[-−–]([€$£¥]?\d)", |t, c| {
            format!("{}{} {}", &c[1], t.minus, &c[2])
        }),
        rule(rules::SERIES, |_, c| rules::series(c)),
        // Intervalles, avant que les heures et les milliers n'écrivent un des
        // nombres en mots (« 7:30-9:30 », « 1.500-2.000 ») ; entre deux
        // espaces, seulement deux heures (« 8:30 – 12 Uhr ») ou deux milliers :
        // « at 7:30 – 30 minutes before » n'en est pas un.
        rule(
            r"(\d)[-–](\d)|(\d:\d\d)[^\S\r\n][-–]~(\d{1,2}(?::\d\d| [ap]\.m|~(?:Uhr|uur|horas?|ore|h|noon)\b))|(\d\.\d\d)~[-–]~(\d{1,2}(?:\.\d\d)?~(Uhr|uur)\b)|\b(\d{3})[^\S\r\n][-–]~([1-9]\d{0,2}[. \u{a0}\u{202f}]\d{3}\b)",
            |t, c| {
                let mut ends = c.iter().skip(1).flatten().map(|m| m.as_str());
                let mut end = || ends.next().unwrap_or_default();
                let (from, to) = (end(), end());
                // « 9.00 – 12.00 Uhr » : le premier est aussi une heure.
                let hour = end();
                let space = if hour.is_empty() { "" } else { " " };
                format!("{from}{space}{hour} {} {to}", t.range)
            },
        ),
        // Heures « 15:30 », « 15.30 Uhr », « 15:30 uur ».
        rule(
            r"\b(\d{1,2}):(\d\d)(?::(\d\d))?(?:~(?:Uhr|uur|h)\b)?",
            |t, c| {
                let said = time(t, &c[1], &c[2]);
                match c.get(3).map_or(0, |s| s.as_str().parse().unwrap_or(0)) {
                    0 => said,
                    seconds => format!("{said} {}", (t.cardinal)(seconds)),
                }
            },
        ),
        rule(r"\b(\d{1,2})\.(\d\d)~(?:Uhr|uur)\b", |t, c| {
            time(t, &c[1], &c[2])
        }),
        between_digits(),
        // Un chiffre seul entre deux lettres (« A1B2C3 ») a servi à la
        // première : la seconde fois, il sert à celles qui le suivent.
        between_digits(),
        // Fractions.
        rule(r"(^|[^\d/\p{L}])([1-3])/([234])($|[^\d/])", |_, c| {
            rules::fraction(&c[2], &c[3])
                .map_or_else(|| c[0].into(), |sign| format!("{}{sign}{}", &c[1], &c[4]))
        }),
        rule(
            &format!(r"(^|[^\d/\p{{L}}])([1-9])/([5-9]|10)\b({})", rules::OF_THE),
            |t, c| {
                part_of_a_whole(t, &c[2], &c[3], &c[4])
                    .map_or_else(|| c[0].into(), |part| format!("{}{part}{}", &c[1], &c[4]))
            },
        ),
        rule(&format!(r"(\d)?(~)({})", rules::RARE_FRACTION), |t, c| {
            let (part, whole) = rules::rare_fraction(&c[3]);
            let said = part_of_a_whole(t, part, whole, "").unwrap_or_default();
            match c.get(1) {
                Some(number) => format!("{} {said}", number.as_str()),
                None => format!("{}{said}", &c[2]),
            }
        }),
        rule(r"(\d)?(~)([½¼¾⅓⅔])(?:(~)(\p{L}+))?", |t, c| {
            let whole = c.get(1).map_or("", |m| m.as_str());
            let after = usize::from(!whole.is_empty());
            let [half, quarter, three_quarters, third, two_thirds] = t.fractions[after];
            let noun = c.get(5).map_or("", |m| m.as_str());
            let part = match &c[3] {
                "½" if t.female.contains(&noun) => t.half_female[after],
                "½" => half,
                "¼" => quarter,
                "¾" => three_quarters,
                "⅓" => third,
                _ => two_thirds,
            };
            // « dell'1/3 » : rien entre les deux.
            let before = if whole.is_empty() { &c[2] } else { " " };
            let space = c.get(4).map_or("", |m| m.as_str());
            format!("{whole}{before}{part}{space}{noun}")
        }),
        rule(r"((?:<S>)~\d[\d.,]*|\d~(?:<S>))/(\p{L}{2,})", |t, c| {
            format!("{} {} {}", &c[1], t.per, &c[2])
        }),
        // Milliers : « 1.248 », « 1 248 ». Monnaie devant : le mot qui suit
        // reste à sa place.
        rule(
            r"(<S>)~\b([1-9]\d{0,2}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?(?:~(<E>)\b)?",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, Some(&c[1]), &c[2], part(3), part(4), None)
            },
        ),
        rule(
            r"\b([1-9]\d{0,2}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?~(<E>)~(<S>)",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, Some(&c[4]), &c[1], part(2), part(3), None)
            },
        ),
        rule(
            r"\b([1-9]\d{0,2}(?:[. \u{a0}\u{202f}]\d{3})+)\b(?:,(\d{1,2})\b)?(?:~(<S>|%|\p{L}+))?",
            |t, c| {
                let part = |i| c.get(i).map(|m| m.as_str());
                thousands(t, None, &c[1], part(2), None, part(3))
            },
        ),
        // « 5 – 12 », les heures et les milliers déjà en mots.
        rule(r"(\d)~[-–]~(\d)", |t, c| {
            format!("{} {} {}", &c[1], t.range, &c[2])
        }),
        // « 100%ig », « 5%ige » : un seul mot, en allemand.
        rule(r"<N>~%(ig\p{L}*)", |t, c| {
            let percent = t.percent.to_lowercase();
            format!("{}{percent}{}", before_noun(t, &c[1], false), &c[2])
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
        // « prices in € » : la monnaie seule.
        rule(rules::LONE_SIGN, |t, c| {
            let ((one, many), _) = currency(t, &c[2]);
            rules::lone_sign(c, one, many)
        }),
        // Nom écrit : le nombre s'accorde avec lui.
        rule(r"\b<N>~(\p{L}+)\b", |t, c| {
            let noun = &c[2];
            let female = t.female.contains(&noun);
            if female || t.male.contains(&noun) || is_unit(t, noun) {
                let count = before_noun(t, &c[1], female);
                // « un'ora ».
                if count == "una" && t.elides && noun.starts_with(['a', 'e', 'i', 'o', 'u']) {
                    return format!("un'{noun}");
                }
                format!("{count} {noun}")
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

/// Écrit en toutes lettres tout ce qui contient un chiffre, sauf en français.
pub(crate) fn spell_out(text: &str, language: Language) -> String {
    let t = tongue(language);
    let own = |text: &str| abbreviated::in_full(&roman::in_full(text, language, t), language, t);
    let s = match language {
        Language::English => english::prepared(text),
        Language::German => german::in_full(&own(text)),
        _ => own(text),
    };
    rules::apply(s, &RULES, |f, c, _| f(t, c))
}

#[cfg(test)]
mod tests {
    use super::*;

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
                "mil doscientos cuarenta y ocho euros con cincuenta",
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
            (German, "beispiel.de", "beispiel Punkt de"),
            (German, "a.b@web.de", "a Punkt b at web Punkt de"),
            (German, "am 25.12.", "am fünfundzwanzigsten Dezember."),
            (
                German,
                "am 25.12. gibt",
                "am fünfundzwanzigsten Dezember gibt",
            ),
            (Spanish, "2½ horas", "dos y media horas"),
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
            (Language::German, "€ 5 Mrd.", "fünf Milliarden Euro."),
            (Language::German, "1 Mio. €", "eine Million Euro"),
            (Language::Italian, "3 mld €", "tre miliardi di euro"),
            (Language::Dutch, "2 mln €", "twee miljoen euro"),
        ] {
            assert_eq!(spell_out(written, language), said, "{written}");
        }
    }

    #[test]
    fn no_digit_is_left() {
        let alphabet: Vec<char> = "0123456789012345,.:/- hke€%°MXIVnm$+x\u{a0}²ºª£Uhrst()"
            .chars()
            .collect();
        let spelled = |l: &Language| *l != Language::French;
        for language in Language::ALL.into_iter().filter(spelled) {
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
        use Language::{Dutch, English, German, Italian, Portuguese, Spanish};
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
            (English, "€5 million", "five million euros"),
            (English, "€5bn", "five billion euros"),
            (English, "£10k", "ten thousand pounds"),
            (English, "5M€", "five million euros"),
            (English, "2 billion £", "two billion pounds"),
            (English, "€1 or 2 €", "one euro or two euros"),
            (
                English,
                "£5 minimum, €5 m",
                "five pounds minimum, five euros m",
            ),
        ] {
            assert_eq!(spell_out(written, language), said, "{written}");
        }
    }
}
