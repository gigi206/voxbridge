//! Chiffres romains : souverains (« Luis XIV »), siècles (« siglo XXI »),
//! chapitres et suites (« capítulo IV », « Rocky II »).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use super::{Tongue, dutch, german};
use crate::Language;
use crate::rules::{self, ends_sentence, replace, roman};

/// Ce qui annonce un chiffre romain, dans une langue.
struct Announced {
    kings: &'static str,
    queens: &'static str,
    /// Siècle devant le nombre, puis derrière.
    century: &'static str,
    /// Chapitre, tome… : un seul chiffre y suffit (« parte I »).
    part: &'static str,
}

fn announced(language: Language) -> Option<Announced> {
    Some(match language {
        Language::German => Announced {
            kings: "Ludwig|Karl|Friedrich|Wilhelm|Heinrich|Otto|Napoleon|Johannes|Paul|Benedikt|\
                    Pius|Leo|Georg|Philipp|Franz|Peter|Leopold|Maximilian|Joseph|Konrad|Eduard",
            queens: "Elisabeth|Katharina|Margarethe",
            century: "Jahrhunderts?",
            part: "Kapitel|Band|Teil|Akt|Stufe|Phase|Buch",
        },
        Language::Spanish => Announced {
            kings: "Luis|Carlos|Felipe|Fernando|Alfonso|Enrique|Pablo|Benedicto|Pío|León|\
                    Napoleón|Francisco|Jorge|Eduardo|Guillermo|Pedro|Jaime|Sancho|Ramsés|Juan",
            queens: "Isabel|Catalina|Margarita",
            century: "[sS]iglos?",
            part: "[cC]apítulo|[tT]omo|[pP]arte|[vV]olumen|[aA]cto|[fF]ase|[tT]ítulo|[lL]ibro",
        },
        Language::Italian => Announced {
            kings: "Luigi|Carlo|Filippo|Ferdinando|Alfonso|Enrico|Paolo|Benedetto|Pio|Leone|\
                    Napoleone|Francesco|Giorgio|Edoardo|Guglielmo|Pietro|Umberto|Emanuele|Giovanni",
            queens: "Elisabetta|Caterina|Margherita",
            century: "[sS]ecol[oi]",
            part: "[cC]apitolo|[tT]omo|[pP]arte|[vV]olume|[aA]tto|[fF]ase|[tT]itolo|[lL]ibro",
        },
        Language::Portuguese => Announced {
            kings: "Luís|Carlos|Filipe|Fernando|Afonso|Henrique|Paulo|Bento|Pio|Leão|Napoleão|\
                    Francisco|Jorge|Eduardo|Guilherme|Pedro|João|Manuel",
            queens: "Isabel|Elizabeth|Catarina|Maria",
            century: "[sS]éculos?",
            part: "[cC]apítulo|[tT]omo|[pP]arte|[vV]olume|[aA]to|[fF]ase|[tT]ítulo|[lL]ivro",
        },
        Language::Dutch => Announced {
            kings: "Lodewijk|Karel|Filips|Willem|Hendrik|Napoleon|Paulus|Benedictus|Pius|Leo|\
                    George|Frederik|Peter|Leopold",
            queens: "Elizabeth|Catharina|Margaretha",
            century: "eeuw",
            part: "[hH]oofdstuk|[dD]eel|[bB]and|[fF]ase|[aA]kte|[bB]oek",
        },
        Language::English | Language::French => return None,
    })
}

struct Patterns {
    /// « Luis XIV » : un souverain, sinon une souveraine.
    reign: Regex,
    /// « siglo XXI », puis « XXI secolo ».
    century: Regex,
    after: Regex,
    part: Regex,
    /// « Rocky II » : à deux lettres, plus rien d'autre qu'un nombre.
    any: Regex,
}

static PATTERNS: LazyLock<HashMap<Language, Patterns>> = LazyLock::new(|| {
    let of = |language| {
        let a = announced(language)?;
        let (kings, queens, century, part) = (a.kings, a.queens, a.century, a.part);
        let patterns = Patterns {
            reign: rules::pattern(&format!(r"\b(?:({kings})|({queens})) ([IVX]+)\b(\.)?"), ""),
            century: rules::pattern(&format!(r"\b({century}) ([IVX]+)\b"), ""),
            after: rules::pattern(&format!(r"\b([IVX]+)(?:\.|e|de|ste)? ({century})\b"), ""),
            part: rules::pattern(&format!(r"\b({part}) ([IVXLC]+)\b"), ""),
            any: rules::pattern(r"(\p{L}+)([.,]?[^\S\r\n])([IVX]{2,})\b", ""),
        };
        Some((language, patterns))
    };
    Language::ALL.into_iter().filter_map(of).collect()
});

/// Le nombre d'un souverain, tel qu'il se dit après son nom.
fn reign(t: &Tongue, language: Language, n: u64, female: bool) -> String {
    match (language, t.ordinal) {
        (Language::German, _) => german::reign(n, female),
        (Language::Dutch, _) => dutch::reign(n),
        (_, Some(ordinal)) => ordinal(n, female),
        (_, None) => (t.cardinal)(n),
    }
}

/// Les chiffres romains de `text` en mots.
pub(super) fn in_full(text: &str, language: Language, t: &Tongue) -> String {
    let Some(p) = PATTERNS.get(&language) else {
        return text.to_owned();
    };
    let mut s = replace(&p.reign, text, |c, after| {
        let Some(n) = roman(&c[3]) else {
            return c[0].to_owned();
        };
        let female = c.get(2).is_some();
        let name = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
        // En allemand, le point est celui de l'ordinal (« Ludwig XIV. war »).
        let dot = match c.get(4) {
            Some(_) if language != Language::German || ends_sentence(after, language) => ".",
            _ => "",
        };
        format!("{name} {}{dot}", reign(t, language, n, female))
    });
    let ordinal = |n| match t.ordinal {
        Some(ordinal) => ordinal(n, false),
        None => (t.cardinal)(n),
    };
    s = replace(&p.century, &s, |c, _| match roman(&c[2]) {
        Some(n) => format!("{} {}", &c[1], ordinal(n)),
        None => c[0].to_owned(),
    });
    s = replace(&p.after, &s, |c, _| match roman(&c[1]) {
        // « 19. Jahrhundert » : sa règle l'accorde.
        Some(n) if language == Language::German => format!("{n}. {}", &c[2]),
        Some(n) => format!("{} {}", ordinal(n), &c[2]),
        None => c[0].to_owned(),
    });
    s = replace(&p.part, &s, |c, _| match roman(&c[2]) {
        Some(n) => format!("{} {}", &c[1], (t.cardinal)(n)),
        None => c[0].to_owned(),
    });
    replace(&p.any, &s, |c, _| {
        // « VI aspetto » : en italien, « vi » est un mot.
        let word =
            language == Language::Italian && &c[3] == "VI" && c[1].starts_with(char::is_lowercase);
        match roman(&c[3]).filter(|_| !word) {
            Some(n) => format!("{}{}{}", &c[1], &c[2], (t.cardinal)(n)),
            None => c[0].to_owned(),
        }
    })
}
