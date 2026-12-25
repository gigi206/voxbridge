//! Ce que partagent les règles de mise en toutes lettres : l'écriture des
//! motifs, leur application et la lecture d'un jour et d'un mois.

use regex::{Captures, Match, Regex};

/// Motif d'une règle : `~` espace facultative (insécable comprise), `<N>` un
/// nombre tel que `number` le reconnaît ; `\d` reste aux chiffres 0-9, sans
/// ceux des autres écritures.
pub(crate) fn pattern(p: &str, number: &str) -> Regex {
    Regex::new(
        &p.replace('~', r"[^\S\r\n]?")
            .replace("<N>", number)
            .replace(r"\d", "[0-9]"),
    )
    .expect("expression valide")
}

/// Signes monétaires ; « US$ » et « R$ » avant le « $ » qu'ils contiennent.
pub(crate) const SIGN: &str = r"\bUS\$|\bR\$|[€$£¥]";

/// Applique chaque règle dans l'ordre, puis la dernière tant qu'elle trouve :
/// des chiffres qu'une règle aurait laissés côte à côte.
pub(crate) fn apply<F>(
    text: String,
    rules: &[(Regex, F)],
    write: impl Fn(&F, &Captures) -> String,
) -> String {
    let mut s = text;
    for (re, f) in rules {
        if re.is_match(&s) {
            s = re.replace_all(&s, |c: &Captures| write(f, c)).into_owned();
        }
    }
    if let Some((last, f)) = rules.last() {
        while last.is_match(&s) {
            s = last
                .replace_all(&s, |c: &Captures| write(f, c))
                .into_owned();
        }
    }
    s
}

/// Lettre ou chiffre collés à un signe : séparés du mot qui le remplace
/// (« 45°N », « 99€HT »).
pub(crate) fn apart(stuck: Option<Match>) -> String {
    stuck.map_or_else(String::new, |m| format!(" {}", m.as_str()))
}

/// Jour (1 à 31) et nom du mois (`months`, de janvier à décembre).
pub(crate) fn day_month<'a>(day: &str, month: &str, months: &[&'a str]) -> Option<(u64, &'a str)> {
    let (day, month): (u64, usize) = (day.parse().ok()?, month.parse().ok()?);
    (1..=31).contains(&day).then_some(())?;
    Some((day, months.get(month.checked_sub(1)?)?))
}

/// « 1/2 », « 2/3 »… : la fraction en un seul signe.
pub(crate) fn fraction(part: &str, whole: &str) -> Option<char> {
    Some(match (part, whole) {
        ("1", "2") => '½',
        ("1", "3") => '⅓',
        ("2", "3") => '⅔',
        ("1", "4") => '¼',
        ("3", "4") => '¾',
        _ => return None,
    })
}

/// « 1.500.000 » : des milliers séparés par des points ; ni une version
/// (« 6.12.100 ») ni une adresse (« 192.168.100.200 »).
pub(crate) fn dotted_thousands(number: &str) -> bool {
    let groups: Vec<&str> = number.split('.').collect();
    let [first, rest @ ..] = &groups[..] else {
        return false;
    };
    let byte = |g: &&str| (*g == "0" || !g.starts_with('0')) && g.parse::<u8>().is_ok();
    let address = groups.len() == 4 && groups.iter().all(byte);
    !address
        && !rest.is_empty()
        && first.len() <= 3
        && !first.starts_with('0')
        && rest.iter().all(|g| g.len() == 3)
}
