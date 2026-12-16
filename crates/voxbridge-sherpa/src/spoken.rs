//! Écritures françaises que le phonémiseur espeak-ng lit mal, réécrites en
//! toutes lettres avant la synthèse locale : « 14 h 35 » était lu « quatorze
//! hache trente-cinq ». Relevé de sa prononciation le 2026-12-16 : il lit déjà
//! bien « 14:35 », €, %, °C, km, kg, « Mme », « Dr » et « 1er ».

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};

/// Espace facultative, insécable comprise (`\s` d'Unicode l'inclut), mais pas
/// un retour à la ligne.
const GAP: &str = r"[^\S\r\n]?";

fn regex(pattern: &str) -> Regex {
    Regex::new(&pattern.replace('~', GAP)).expect("motif valide")
}

/// « 14 h », « 14h35 », « 14 h 35 min ».
static HOURS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\b(\d[\d.,]*)~[hH](?:~([0-5]\d)(?:~min)?)?\b"));
static MINUTES: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(\d[\d.,]*)~min\b"));

/// Remplacements simples, dans l'ordre (avant les heures et les minutes).
static SIMPLE: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"\b24~[hH]~/~24\b", "24 heures sur 24"),
        (r"\b7~[jJ]~/~7\b", "7 jours sur 7"),
        (r"\bkm/h\b", "kilomètres-heure"),
        (r"\bkm²", "kilomètres carrés"),
        (r"\bm²", "mètres carrés"),
        (r"\bm³", "mètres cubes"),
        (r"\b(\d+)~[kK]o\b", "$1 kilooctets"),
        (r"\b(\d+)~Mo\b", "$1 mégaoctets"),
        (r"\b(\d+)~Go\b", "$1 gigaoctets"),
        (r"\b(\d+)~To\b", "$1 téraoctets"),
        (r"\b(\d+)e\b", "${1}ème"),
        (r"\b[nN][°º]~", "numéro "),
        // Le point de « M. » coupait aussi la phrase.
        (r"\bM\.([^\S\r\n]+\p{Lu})", "Monsieur$1"),
    ]
    .map(|(pattern, spoken)| (regex(pattern), spoken))
    .into()
});

/// `text` tel qu'il doit être prononcé.
pub(crate) fn french(text: &str) -> String {
    let mut text = text.to_owned();
    for (pattern, spoken) in SIMPLE.iter() {
        if let Cow::Owned(new) = pattern.replace_all(&text, *spoken) {
            text = new;
        }
    }
    let text = HOURS.replace_all(&text, |c: &Captures| {
        let hours = &c[1];
        let unit = if matches!(hours, "0" | "00" | "1" | "01") {
            "heure"
        } else {
            "heures"
        };
        let spoken = format!("{} {unit}", feminine(hours));
        match c.get(2).map(|m| m.as_str()) {
            None | Some("00") => spoken,
            Some(minutes) => format!("{spoken} {}", feminine(minutes)),
        }
    });
    MINUTES
        .replace_all(&text, |c: &Captures| {
            let unit = if matches!(&c[1], "0" | "1") {
                "minute"
            } else {
                "minutes"
            };
            format!("{} {unit}", feminine(&c[1]))
        })
        .into_owned()
}

/// Nombre accordé au féminin (« une heure », « vingt et une minutes »), sans
/// zéro devant (« 9 h 05 » : neuf heures cinq). Au-delà de deux chiffres ou
/// avec une virgule, le nombre est gardé tel quel.
fn feminine(number: &str) -> &str {
    match number {
        "1" | "01" => "une",
        "21" => "vingt et une",
        "31" => "trente et une",
        "41" => "quarante et une",
        "51" => "cinquante et une",
        "61" => "soixante et une",
        "81" => "quatre-vingt-une",
        "00" => "0",
        _ if number.len() == 2 => number.strip_prefix('0').unwrap_or(number),
        _ => number,
    }
}

#[cfg(test)]
mod tests {
    use super::french;

    #[test]
    fn hours_are_spoken_in_full() {
        for (written, spoken) in [
            ("Il est 14 h 35.", "Il est 14 heures 35."),
            ("14h35, 14H35", "14 heures 35, 14 heures 35"),
            ("14\u{a0}h\u{202f}35", "14 heures 35"),
            ("à 9 h 05 ou 9 h 00", "à 9 heures 5 ou 9 heures"),
            ("de 9h à 1 h", "de 9 heures à une heure"),
            ("21 h 01 min", "vingt et une heures une"),
            ("0 h 30", "0 heure 30"),
            ("1,5 h de 35 h", "1,5 heures de 35 heures"),
            (
                "ouvert 24h/24 et 7j/7",
                "ouvert 24 heures sur 24 et 7 jours sur 7",
            ),
            ("9 h 100", "9 heures 100"),
            ("21 min, 1 min", "vingt et une minutes, une minute"),
        ] {
            assert_eq!(french(written), spoken, "{written}");
        }
    }

    #[test]
    fn abbreviations_are_spoken_in_full() {
        for (written, spoken) in [
            ("M. Dupont, n° 5", "Monsieur Dupont, numéro 5"),
            ("50 km/h", "50 kilomètres-heure"),
            ("le 2e étage, 60 m²", "le 2ème étage, 60 mètres carrés"),
            ("3,5 Go et 300 Mo", "3,5 gigaoctets et 300 mégaoctets"),
        ] {
            assert_eq!(french(written), spoken, "{written}");
        }
    }

    #[test]
    fn other_texts_are_unchanged() {
        for text in [
            "14:35, 12 €, 15 %, 12 °C, 1er janvier",
            "Un homme, 2 hommes et 3 minutes.",
            "H2O, 5 kWh, 2 H2, v2h",
            "9\nh 30",
        ] {
            assert_eq!(french(text), text);
        }
    }
}
