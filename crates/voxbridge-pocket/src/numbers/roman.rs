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
    kings: &'static str,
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
    /// « Typ I und II » ; puis « Typ I », dans un texte où « Typ II » se lit.
    linked: Regex,
    single: Regex,
}

/// Ce qui lie deux chiffres romains, toutes langues confondues ; en italien,
/// un article peut suivre (« il I e il V secolo »).
const LINK: &str = r" (?:y|e|en|und|oder|of|o|u|ou|bis|tot|al?) (?:(?:el|il|o) )?|~[-–]~";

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
            kings,
            reign: rules::pattern(
                &format!(r"\b(?:({kings})|({queens})){genitive} ([IVX]+)\b(\.)?"),
                "",
            ),
            // « siglos XV y XVI », « XV-XVI secolo » : les deux.
            century: rules::pattern(
                &format!(r"\b({century}) ([IVX]+)(?:({LINK})([IVX]+))?\b"),
                "",
            ),
            after: rules::pattern(
                &format!(
                    r"\b(?:([IVX]+)(?:\.|e|de|ste)?({LINK}))?([IVX]+)(?:\.|e|de|ste)? ({century})\b"
                ),
                "",
            ),
            // « Teil C » : une lettre.
            part: rules::pattern(&format!(r"\b({part}) ([IVXLC]{{2,}}|[IVX])\b"), ""),
            rank: rank.map(|p| rules::pattern(&p, "")),
            any: rules::pattern(r"(\p{L}+)([.,]?[^\S\r\n])([IVX]{2,})\b", ""),
            linked: rules::pattern(&format!(r"(\p{{L}}{{2,}} )([IVX]+)({LINK})([IVX]+)\b"), ""),
            single: rules::pattern(r"\b(\p{L}{2,}) ([IVX])\b", ""),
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
    let reigns = speaks_of_a_reign(language, text);
    // « zwischen Karl V. und Franz I. » : le second a le cas du premier.
    let last = Cell::new((0, Case::Nominative));
    let mut s = replace(&p.reign, text, |c, after| {
        let Some(n) = roman(&c[4]) else {
            return c[0].to_owned();
        };
        let (dotted, single) = (c.get(5).is_some(), c[4].len() == 1);
        // « Luis V. López » : une initiale.
        let next = first_word(after);
        let surname = next.starts_with(char::is_uppercase) && !opens_a_sentence(next, language);
        if dotted && single && surname {
            return c[0].to_owned();
        }
        // « Peter V. wurde festgenommen », « Luis V., de 34 años » : quelqu'un
        // dont on tait le nom. En allemand, un souverain a aussi ce point.
        let unnamed = match language {
            Language::German => !reigns && c[3].is_empty(),
            _ => dotted && !ends_sentence(after, language),
        };
        if single && unnamed {
            return c[0].to_owned();
        }
        // « Willem II » : aussi un club, et une rue.
        if language == Language::Dutch && c[0] == *"Willem II" && !reigns {
            return "Willem twee".to_owned();
        }
        let female = c.get(2).is_some();
        let name = c.get(1).or(c.get(2)).map_or("", |m| m.as_str());
        let whole = c.get(0).map_or(0..0, |m| m.range());
        let case = match &c[3] {
            "s" => Case::Genitive,
            _ => match text[..whole.start].strip_suffix(" und ") {
                Some(first) if first.len() == last.get().0 => last.get().1,
                _ => german::case_after(&text[..whole.start], p.kings),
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
    s = replace(&p.century, &s, |c, _| {
        let second = c.get(4).map(|m| (&c[3], roman(m.as_str())));
        match (roman(&c[2]), second) {
            (Some(n), None) => format!("{} {}", &c[1], ordinal(n)),
            (Some(n), Some((link, Some(to)))) => {
                format!("{} {}{link}{}", &c[1], ordinal(n), ordinal(to))
            }
            _ => c[0].to_owned(),
        }
    });
    s = replace(&p.after, &s, |c, _| {
        let first = c.get(1).map(|m| (roman(m.as_str()), &c[2]));
        // « 19. Jahrhundert » : sa règle l'accorde.
        let said = |n| match language {
            Language::German => format!("{n}."),
            _ => ordinal(n),
        };
        match (first, roman(&c[3])) {
            // « I secoli passati » : un article.
            (None, Some(1)) if c[4].ends_with("secoli") => c[0].to_owned(),
            (None, Some(n)) => format!("{} {}", said(n), &c[4]),
            (Some((Some(n), link)), Some(to)) => format!("{}{link}{} {}", said(n), said(to), &c[4]),
            _ => c[0].to_owned(),
        }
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
    // « Typ I und II » : l'un et l'autre, ou aucun.
    s = replace(&p.linked, &s, |c, _| {
        let before = c[1].trim_end();
        let read = |s: &str| roman(s).filter(|_| !only_letters(language, before, s));
        match (read(&c[2]), read(&c[4])) {
            (Some(n), Some(to)) if c[2].len() + c[4].len() > 2 => {
                format!("{}{}{}{}", &c[1], (t.cardinal)(n), &c[3], (t.cardinal)(to))
            }
            _ => c[0].to_owned(),
        }
    });
    let mut numbered = Vec::new();
    for c in p.any.captures_iter(&s) {
        // « la II … la I » : un mot trop court pour en annoncer un autre.
        let name = c[1].starts_with(char::is_uppercase) || c[1].chars().count() > 3;
        if name && &c[2] == " " && roman(&c[3]).is_some() {
            numbered.push(c[1].to_owned());
        }
    }
    s = replace(&p.any, &s, |c, after| {
        let other =
            only_letters(language, &c[1], &c[3]) || &c[3] == "XX" && chromosome(&c[1], after);
        match roman(&c[3]).filter(|_| !other) {
            Some(n) => format!("{}{}{}", &c[1], &c[2], (t.cardinal)(n)),
            None => c[0].to_owned(),
        }
    });
    if numbered.is_empty() {
        return s;
    }
    replace(&p.single, &s, |c, after| {
        let plural = language == Language::Italian && &c[2] == "I" && article(after);
        match roman(&c[2]).filter(|_| numbered.iter().any(|word| *word == c[1]) && !plural) {
            Some(n) => format!("{} {}", &c[1], (t.cardinal)(n)),
            None => c[0].to_owned(),
        }
    })
}

/// « cromosomi XX », « zwei XX-Chromosomen ».
fn chromosome(before: &str, after: &str) -> bool {
    const STEMS: [&str; 3] = ["chromosom", "cromosom", "cromossom"];
    let named = |s: &str| STEMS.iter().any(|stem| s.to_lowercase().starts_with(stem));
    named(before) || after.strip_prefix('-').is_some_and(named)
}

/// `text` parle de souverains : un titre, un trône, ou un nom qu'un nombre
/// d'au moins deux lettres suit, ou deux noms (« Karl V. und Franz I. »).
fn speaks_of_a_reign(language: Language, text: &str) -> bool {
    static GERMAN: LazyLock<Regex> = LazyLock::new(|| {
        rules::pattern(
            r"\b(?:König(?:e|en|s|in|reich)?|Kaiser(?:s|in|reich)?|Papst(?:es|tum)?|Päpste|Herzogs?|Zar(?:en)?|Thron(?:es)?|Dynastie|gekrönt|regierte|herrschte|Jahrhunderts?)\b",
            "",
        )
    });
    static DUTCH: LazyLock<Regex> = LazyLock::new(|| {
        rules::pattern(
            r"\b(?:[kK]oning(?:in|en|s)?|[kK]eizers?|[pP]rins|[sS]tadhouder|[pP]aus|[tT]roon|regeerde|abdiceerde)\b",
            "",
        )
    });
    match language {
        Language::German => {
            let several = |p: &Patterns| {
                p.reign.find_iter(text).count() > 1
                    || (p.reign.captures_iter(text)).any(|c| c[4].len() > 1 || !c[3].is_empty())
            };
            GERMAN.is_match(text) || PATTERNS.get(&language).is_some_and(several)
        }
        Language::Dutch => DUTCH.is_match(text),
        _ => false,
    }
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
    /// Ce que « I » ou « X » comptent (« el X aniversario ») ; devant un autre
    /// nom, ce sont des lettres (« El X Factor », « el I Ching »).
    const COUNTED: [&str; 44] = [
        "anivers",
        "anniversar",
        "asamblea",
        "assemble",
        "bienal",
        "biennal",
        "campeona",
        "campiona",
        "centen",
        "certam",
        "comunión",
        "concors",
        "concurs",
        "conferen",
        "congres",
        "convegn",
        "copa",
        "cumbre",
        "dinast",
        "distrit",
        "edi",
        "encontro",
        "encuentr",
        "feria",
        "festival",
        "forum",
        "foro",
        "fórum",
        "guerra",
        "império",
        "imperio",
        "internaci",
        "jornada",
        "legislatur",
        "liga",
        "maratón",
        "municip",
        "olimpi",
        "premio",
        "prêmio",
        "república",
        "semana",
        "simp",
        "torneo",
    ];
    let (article, female) = match (c.get(1), c.get(2)) {
        (Some(male), _) => (male.as_str(), false),
        (None, female) => (female?.as_str(), true),
    };
    let noun = &c[4];
    let lower = noun.to_lowercase();
    let counted = c[3].len() > 1
        || &c[3] == "V" && lower != *noun
        || COUNTED.iter().any(|stem| lower.starts_with(stem));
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
