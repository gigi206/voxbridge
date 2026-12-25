//! Chiffres romains : souverains (« Luis XIV »), siècles (« siglo XXI »),
//! chapitres et suites (« capítulo IV », « Rocky II »).

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::german::Case;
use super::{Tongue, dutch, german};
use crate::Language;
use crate::rules::{self, ends_sentence, first_word, opens_a_sentence, replace, roman};

/// Ce qui annonce un chiffre romain, dans une langue.
struct Announced {
    kings: &'static str,
    queens: &'static str,
    /// Siècle devant le nombre, puis derrière.
    century: &'static str,
    /// Chapitre, tome… : un seul chiffre y suffit (« parte I »).
    part: &'static str,
    /// Ce qui fait d'un chiffre un rang (« la II Guerra Mundial ») : devant un
    /// nom masculin, puis féminin.
    the: (&'static str, &'static str),
}

fn announced(language: Language) -> Option<Announced> {
    Some(match language {
        Language::German => Announced {
            kings: "Ludwig|Louis|Karl|Friedrich|Wilhelm|Heinrich|Otto|Napoleon|Johannes|Paul|Benedikt|\
                    Pius|Leo|Georg|Philipp|Franz|Peter|Leopold|Maximilian|Joseph|Konrad|Eduard",
            queens: "Elisabeth|Katharina|Margarethe",
            century: "Jahrhunderts?",
            part: "Kapitel|Band|Teil|Akt|Stufe|Phase|Buch",
            the: ("", ""),
        },
        Language::Spanish => Announced {
            kings: "Luis|Carlos|Felipe|Fernando|Alfonso|Enrique|Pablo|Benedicto|Pío|León|\
                    Napoleón|Francisco|Jorge|Eduardo|Guillermo|Pedro|Jaime|Sancho|Ramsés|Juan",
            queens: "Isabel|Catalina|Margarita",
            century: "[sS]iglos?",
            part: "[cC]apítulo|[tT]omo|[pP]arte|[vV]olumen|[aA]cto|[fF]ase|[tT]ítulo|[lL]ibro",
            the: ("[eE]l|[dD]el|[aA]l", "[lL]a"),
        },
        Language::Italian => Announced {
            kings: "Luigi|Carlo|Filippo|Ferdinando|Alfonso|Enrico|Paolo|Benedetto|Pio|Leone|\
                    Napoleone|Francesco|Giorgio|Edoardo|Guglielmo|Pietro|Umberto|Emanuele|Giovanni",
            queens: "Elisabetta|Caterina|Margherita",
            century: "[sS]ecol[oi]",
            part: "[cC]apitolo|[tT]omo|[pP]arte|[vV]olume|[aA]tto|[fF]ase|[tT]itolo|[lL]ibro",
            the: (
                "[iI]l|[dD]el|[aA]l|[dD]al|[nN]el|[sS]ul",
                "[lL]a|[dD]ella|[aA]lla|[dD]alla|[nN]ella|[sS]ulla",
            ),
        },
        Language::Portuguese => Announced {
            kings: "Luís|Carlos|Filipe|Fernando|Afonso|Henrique|Paulo|Bento|Pio|Leão|Napoleão|\
                    Francisco|Jorge|Eduardo|Guilherme|Pedro|João|Manuel",
            queens: "Isabel|Elizabeth|Catarina|Maria",
            century: "[sS]éculos?",
            part: "[cC]apítulo|[tT]omo|[pP]arte|[vV]olume|[aA]to|[fF]ase|[tT]ítulo|[lL]ivro",
            the: (
                "[oO]|[dD]o|[nN]o|[aA]o|[pP]elo",
                "[aA]|[dD]a|[nN]a|[àÀ]|[pP]ela",
            ),
        },
        Language::Dutch => Announced {
            kings: "Lodewijk|Karel|Filips|Willem|Hendrik|Napoleon|Paulus|Benedictus|Pius|Leo|\
                    George|Frederik|Peter|Leopold",
            queens: "Elizabeth|Catharina|Margaretha",
            century: "eeuw",
            part: "[hH]oofdstuk|[dD]eel|[bB]and|[fF]ase|[aA]kte|[bB]oek",
            the: ("", ""),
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
    /// « la II Guerra Mundial », « das III. Reich ».
    rank: Option<Regex>,
    /// « Rocky II » : à deux lettres, plus rien d'autre qu'un nombre.
    any: Regex,
}

static PATTERNS: LazyLock<HashMap<Language, Patterns>> = LazyLock::new(|| {
    let of = |language| {
        let a = announced(language)?;
        let (kings, queens, century, part) = (a.kings, a.queens, a.century, a.part);
        let german = language == Language::German;
        // « die Herrschaft Ludwigs XIV. »
        let genitive = if german { "(s?)" } else { "()" };
        let (male, female) = a.the;
        let rank = match language {
            Language::German => Some(format!(r"\b({GERMAN_THE}) ([IVX]+)\. (\p{{Lu}}\p{{Ll}}+)")),
            _ if male.is_empty() => None,
            _ => Some(format!(
                r"\b(?:({male})|({female})) ([IVX]+) (\p{{L}}\p{{Ll}}{{3,}})"
            )),
        };
        let patterns = Patterns {
            reign: rules::pattern(
                &format!(r"\b(?:({kings})|({queens})){genitive} ([IVX]+)\b(\.)?"),
                "",
            ),
            century: rules::pattern(&format!(r"\b({century}) ([IVX]+)\b"), ""),
            after: rules::pattern(&format!(r"\b([IVX]+)(?:\.|e|de|ste)? ({century})\b"), ""),
            // « Teil C » : une lettre.
            part: rules::pattern(&format!(r"\b({part}) ([IVXLC]{{2,}}|[IVX])\b"), ""),
            rank: rank.map(|p| rules::pattern(&p, "")),
            any: rules::pattern(r"(\p{L}+)([.,]?[^\S\r\n])([IVX]{2,})\b", ""),
        };
        Some((language, patterns))
    };
    Language::ALL.into_iter().filter_map(of).collect()
});

/// Articles allemands, qui accordent le rang : « das dritte », « im dritten ».
const GERMAN_THE: &str =
    "[dD](?:er|ie|as|em|en|es)|[iI]m|[aA]m|[bB]eim|[vV]om|[zZ]u[mr]|[iI]ns|[aA]ns";

/// Mots devant « vi », j'ai vu : « YO VI A JUAN ».
const BEFORE_SAW: [&str; 13] = [
    "eu", "já", "la", "lo", "me", "no", "não", "nunca", "os", "se", "te", "ya", "yo",
];

/// `roman`, après le mot `before`, n'est pas un nombre.
fn only_letters(language: Language, before: &str, roman: &str) -> bool {
    let small = before.starts_with(char::is_lowercase);
    let before = &*before.to_lowercase();
    match (roman, language) {
        // « un film XXX », mais « Super Bowl XXX ».
        ("XXX", _) => small,
        // « suero IV » : intraveineux ; « un IV » n'est pas un nombre.
        ("IV", Language::Spanish) => ["en", "suero", "terapia", "un", "vía"].contains(&before),
        ("IV", Language::Italian) => before == "un",
        ("IV", Language::Portuguese) => before == "um",
        ("VI", Language::Spanish | Language::Portuguese) => BEFORE_SAW.contains(&before),
        // « VI aspetto » : « vi » est un mot.
        ("VI", Language::Italian) => small,
        _ => false,
    }
}

/// Le nombre d'un souverain, tel qu'il se dit après son nom.
fn reign(t: &Tongue, language: Language, n: u64, female: bool, case: Case) -> String {
    match (language, t.ordinal) {
        (Language::German, _) => german::reign(n, female, case),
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
    // « zwischen Karl V. und Franz I. » : le second a le cas du premier.
    let last = Cell::new((0, Case::Nominative));
    let mut s = replace(&p.reign, text, |c, after| {
        let Some(n) = roman(&c[4]) else {
            return c[0].to_owned();
        };
        let dotted = c.get(5).is_some();
        // « Luis V. López » : une initiale.
        let next = first_word(after);
        let surname = next.starts_with(char::is_uppercase) && !opens_a_sentence(next, language);
        if dotted && c[4].len() == 1 && surname {
            return c[0].to_owned();
        }
        let female = c.get(2).is_some();
        let name = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
        let whole = c.get(0).map_or(0..0, |m| m.range());
        let case = match &c[3] {
            "s" => Case::Genitive,
            _ => match text[..whole.start].strip_suffix(" und ") {
                Some(first) if first.len() == last.get().0 => last.get().1,
                _ => german::case_after(&text[..whole.start]),
            },
        };
        last.set((whole.end, case));
        // En allemand, le point est celui de l'ordinal (« Ludwig XIV. war »).
        let dot = if dotted && (language != Language::German || ends_sentence(after, language)) {
            "."
        } else {
            ""
        };
        format!(
            "{name}{} {}{dot}",
            &c[3],
            reign(t, language, n, female, case)
        )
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
        // « I secoli passati » : un article.
        Some(_) if &c[1] == "I" && c[2].ends_with("secoli") => c[0].to_owned(),
        // « 19. Jahrhundert » : sa règle l'accorde.
        Some(n) if language == Language::German => format!("{n}. {}", &c[2]),
        Some(n) => format!("{} {}", ordinal(n), &c[2]),
        None => c[0].to_owned(),
    });
    s = replace(&p.part, &s, |c, after| match roman(&c[2]) {
        // « Nella parte I ragazzi giocano » : un article.
        Some(_) if language == Language::Italian && &c[2] == "I" && article(after) => {
            c[0].to_owned()
        }
        Some(n) => format!("{} {}", &c[1], (t.cardinal)(n)),
        None => c[0].to_owned(),
    });
    if let Some(rank) = &p.rank {
        s = replace(rank, &s, |c, _| {
            let said = match language {
                Language::German => roman(&c[2])
                    .map(|n| format!("{} {} {}", &c[1], german::rank(&c[1], n, &c[3]), &c[3])),
                _ => latin_rank(t, language, c),
            };
            said.unwrap_or_else(|| c[0].to_owned())
        });
    }
    replace(&p.any, &s, |c, _| {
        match roman(&c[3]).filter(|_| !only_letters(language, &c[1], &c[3])) {
            Some(n) => format!("{}{}{}", &c[1], &c[2], (t.cardinal)(n)),
            None => c[0].to_owned(),
        }
    })
}

/// En italien, « I » suivi de `after` est l'article des noms au pluriel, non
/// un chiffre (« parte I del libro »).
fn article(after: &str) -> bool {
    let next = first_word(after);
    after.starts_with(' ')
        && next.starts_with(char::is_lowercase)
        && ![
            "contiene", "d", "da", "del", "dell", "della", "dello", "di", "e", "ha", "è",
        ]
        .contains(&next)
}

/// « la II Guerra Mundial » : « la segunda Guerra Mundial ».
fn latin_rank(t: &Tongue, language: Language, c: &Captures) -> Option<String> {
    /// Ce qu'un seul chiffre compte sans majuscule (« el X aniversario »).
    const COUNTED: [&str; 8] = [
        "anivers",
        "anniversar",
        "campeona",
        "campiona",
        "centen",
        "congres",
        "edi",
        "legislatur",
    ];
    let (article, female) = match (c.get(1), c.get(2)) {
        (Some(male), _) => (male.as_str(), false),
        (None, female) => (female?.as_str(), true),
    };
    let noun = &c[4];
    let counted = noun.starts_with(char::is_uppercase)
        || c[3].len() > 1
        || COUNTED.iter().any(|stem| noun.starts_with(stem));
    let n = roman(&c[3]).filter(|_| counted)?;
    let said = (t.ordinal?)(n, female);
    // « el primer Congreso », « el tercer ».
    let short = language == Language::Spanish && !female && matches!(n, 1 | 3);
    let said = match short {
        true => said.trim_end_matches('o'),
        false => &said,
    };
    Some(format!("{article} {said} {noun}"))
}
