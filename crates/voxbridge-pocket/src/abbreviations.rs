//! Abréviations courantes, remises en mots : les voix les lisent de travers
//! (« S. 12 » → « es », « 3 bd. Foch » → « trois beds », « 45 min » → « 45
//! minute » ; essais du 2026-12-25, retranscrits par Cohere), et leur point y
//! passe pour une fin de phrase.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::Language;
use crate::rules::{self, ends_sentence, first_word, opens_a_sentence, replace, then_a_capital};

/// Abréviations d'une langue : (motif, mot).
struct Table {
    /// Devant un nombre seulement (« art. 3 », « chap. IV ») : ailleurs,
    /// « art. » peut finir une phrase.
    numbered: &'static [(&'static str, &'static str)],
    /// Devant un nom (« Sr. García », « av. de la Gare » ; pas « av. J.-C. »).
    named: &'static [(&'static str, &'static str)],
    /// Partout, jamais en fin de phrase : la majuscule qui suit n'en commence
    /// pas une autre (« p. ex. Paris », « vs. Lyon »).
    midway: &'static [(&'static str, &'static str)],
    /// Partout : une majuscule qui suit commence une phrase.
    anywhere: &'static [(&'static str, &'static str)],
    /// De même, sauf en tête de ce qu'elles précisent (« 20 min env. Servez »,
    /// mais « le soir, env. Mitte Mai »).
    either: &'static [(&'static str, &'static str)],
}

fn table(language: Language) -> Table {
    match language {
        Language::French => Table {
            numbered: &[
                (r"[pP]\.", "page"),
                (r"[pP]p\.", "pages"),
                (r"[aA]rt\.", "article"),
                (r"[aA]l\.", "alinéa"),
                (r"[cC]hap\.", "chapitre"),
                (r"[fF]ig\.", "figure"),
                (r"[vV]ol\.", "volume"),
                // « Avec Max. » : un prénom.
                (r"Max\.", "maximum"),
            ],
            named: &[
                (r"[aA]v\.", "avenue"),
                (r"(?:[bB]d|[bB]oul)\.", "boulevard"),
                (r"[pP]l\.", "place"),
                (r"St\.", "Saint"),
                (r"Ste\.", "Sainte"),
            ],
            midway: &[
                (r"\b(?:[pP]\.~ex|[pP]ar ex)\.", "par exemple"),
                (r"\([eE]x\.", "(exemple,"),
                (r"\b[cC]\.?-à-d\.", "c'est-à-dire"),
                (r"\b[cC]f\.", "confer"),
                // « Rien vu de tel. »
                (r"\b[tT]el\.~(:|\+|0\d)", "téléphone ${1}"),
            ],
            anywhere: &[
                // Sans point, après un numéro ou au masculin : « la bd
                // Astérix » est autre chose.
                (
                    r"(\d,? (?:(?:bis|ter),? )?|\b(?:[lL]e|[dD]u|[aA]u) )[bB]d (\p{Lu}\p{L})",
                    "${1}boulevard ${2}",
                ),
                (r"\bmax\.", "maximum"),
                (r"\b[rR][ée]f\.", "référence"),
                (r"\b[tT]él\.", "téléphone"),
                (r"\bCie\b", "Compagnie"),
                // Sans point, après une virgule : « /etc/hosts » est un dossier.
                // Avec ses accents, la voix ne s'y trompe pas (écouté le
                // 2026-12-27).
                (r"\b[eE]tc\.", "et cétéra"),
                (r"\b[eE]tc…", "et cétéra…"),
                (r"(,~)etc\b", "${1}et cétéra"),
                (r"(\d~)(?:min|mn)\.", "${1}min"),
                (r"(\d~)pers\.", "${1}personnes"),
                (r"/pers\b\.?", "/personne"),
                (r"/hab\b\.?", "/habitant"),
                (r"(\b1~)hab\b\.?", "${1}habitant"),
                (r"(\d~)hab\b\.?", "${1}habitants"),
                // Entre un jour et une année, ou devant une année seule.
                (r"(\d~)janv\.", "${1}janvier"),
                (r"\b[jJ]anv\.~((?:19|20)\d\d)\b", "janvier ${1}"),
                (r"(\d~)f[ée]vr?\.", "${1}février"),
                (r"\b[fF][ée]vr?\.~((?:19|20)\d\d)\b", "février ${1}"),
                (r"(\d~)avr\.", "${1}avril"),
                (r"\b[aA]vr\.~((?:19|20)\d\d)\b", "avril ${1}"),
                (r"(\d~)juil\.", "${1}juillet"),
                (r"\b[jJ]uil\.~((?:19|20)\d\d)\b", "juillet ${1}"),
                (r"(\d~)sept\.", "${1}septembre"),
                (r"\b[sS]ept\.~((?:19|20)\d\d)\b", "septembre ${1}"),
                (r"(\d~)oct\.", "${1}octobre"),
                (r"\b[oO]ct\.~((?:19|20)\d\d)\b", "octobre ${1}"),
                (r"(\d~)nov\.", "${1}novembre"),
                (r"\b[nN]ov\.~((?:19|20)\d\d)\b", "novembre ${1}"),
                (r"(\d~)déc\.", "${1}décembre"),
                (r"\b[dD]éc\.~((?:19|20)\d\d)\b", "décembre ${1}"),
            ],
            either: &[(r"\b[eE]nv\.", "environ")],
        },
        Language::English => Table {
            numbered: &[
                (r"[pP]\.", "page"),
                (r"[pP]p\.", "pages"),
                (r"[cC]h\.", "chapter"),
                (r"[fF]ig\.", "figure"),
                (r"[nN]o\.", "number"),
                (r"[sS]ec\.", "section"),
                (r"[vV]ol\.", "volume"),
            ],
            named: &[],
            midway: &[
                (r"\b[eE]\.~g\.", "for example"),
                (r"\b[iI]\.~e\.", "that is"),
                (r"\bvs\b\.?", "versus"),
                // « (c. 1450 – c. 1516) », « born c. 1450 » ; pas « a, b or c. 2000 people ».
                (
                    r"(\(|[;–—] |\b(?:[aA]round|[bB]orn|[bB]uilt|[bB]y|[dD]ated|[dD]ied|[fF]rom|[iI]n|of|[sS]ince|to|[uU]ntil) )c\.~(\d{3,4})\b",
                    "${1}circa ${2}",
                ),
                (r"\bca\.~(\d)", "circa ${1}"),
            ],
            anywhere: &[
                (r"(\d~)min\.", "${1}min"),
                // Devant un jour ou une année ; « Mar. » est aussi un nom.
                (r"\bJan\.~(\d)", "January ${1}"),
                (r"\bFeb\.~(\d)", "February ${1}"),
                (r"\bApr\.~(\d)", "April ${1}"),
                (r"\bAug\.~(\d)", "August ${1}"),
                (r"\bSept?\.~(\d)", "September ${1}"),
                (r"\bOct\.~(\d)", "October ${1}"),
                (r"\bNov\.~(\d)", "November ${1}"),
                (r"\bDec\.~(\d)", "December ${1}"),
            ],
            either: &[(r"\b[aA]pprox\.", "approximately")],
        },
        Language::German => Table {
            numbered: &[
                (r"S\.", "Seite"),
                (r"[nN]r\.", "Nummer"),
                (r"[aA]bb\.", "Abbildung"),
                (r"[aA]bs\.", "Absatz"),
                (r"[aA]rt\.", "Artikel"),
                (r"Bd\.", "Band"),
                (r"[kK]ap\.", "Kapitel"),
                (r"[tT]el\.", "Telefon"),
                (r"[zZ]iff\.", "Ziffer"),
                (r"Max\.", "maximal"),
            ],
            named: &[],
            midway: &[
                (r"\b[bB]spw\.", "beispielsweise"),
                (r"\b[bB]zw\.", "beziehungsweise"),
                (r"\b[dD]\.~h\.", "das heißt"),
                (r"\b[gG]gf\.", "gegebenenfalls"),
                (r"\b[iI]\.~d\.~R\.", "in der Regel"),
                (r"\b[mM]ind\.", "mindestens"),
                (r"\b[vV]gl\.", "vergleiche"),
                (r"\b[zZ]\.~B\.", "zum Beispiel"),
                (r"\b[zZ]\.~Hd\.", "zu Händen"),
            ],
            anywhere: &[
                (r"\b[uU]sw\b\.?", "und so weiter"),
                (r"\b[vV]\.~Chr\.", "vor Christus"),
                (r"\b[nN]\.~Chr\.", "nach Christus"),
                (r"(\p{Ll})str\.~(\d)", "${1}straße ${2}"),
                (r"(\d\.~)Jan\.", "${1}Januar"),
                (r"(\d\.~)Feb\.", "${1}Februar"),
                (r"(\d\.~)Aug\.", "${1}August"),
                (r"(\d\.~)Sept?\.", "${1}September"),
                (r"(\d\.~)Okt\.", "${1}Oktober"),
                (r"(\d\.~)Nov\.", "${1}November"),
                (r"(\d\.~)Dez\.", "${1}Dezember"),
            ],
            either: &[
                (r"\b[cC]a\.", "circa"),
                (r"\b[eE]vtl\.", "eventuell"),
                (r"\b[iI]nkl\.", "inklusive"),
                (r"\bmax\.", "maximal"),
                (r"\b[uU]\.~a\.", "unter anderem"),
            ],
        },
        Language::Spanish => Table {
            numbered: &[
                // Pas « no 2 veces ».
                (r"(?:[nN](?:\.?[º°]|\.o)|[nN]úm\.)", "número"),
                (r"[pP](?:ág)?\.", "página"),
                (r"[pP]ágs\.", "páginas"),
                (r"[aA]rt\.", "artículo"),
                (r"[cC]ap\.", "capítulo"),
                (r"[fF]ig\.", "figura"),
                (r"[tT]el\.", "teléfono"),
                (r"[vV]ol\.", "volumen"),
            ],
            named: &[
                (r"Sr\.", "señor"),
                (r"Sra\.", "señora"),
                (r"Sres\.", "señores"),
                (r"Srta\.", "señorita"),
                (r"Dr\.", "doctor"),
                (r"Dra\.", "doctora"),
                (r"[aA]vda\.", "avenida"),
            ],
            midway: &[(r"\b[pP]\.~ej\.", "por ejemplo")],
            anywhere: &[
                (r"\b[mM]áx\.", "máximo"),
                (r"\bEE\.~UU\b\.?", "Estados Unidos"),
                (r"\ba\.~C\.", "antes de Cristo"),
                (r"\bd\.~C\.", "después de Cristo"),
                (r"\b[eE]tc\.", "etcétera"),
                (r"(\d~)min\.", "${1}min"),
            ],
            either: &[(r"\b[aA]prox\.", "aproximadamente")],
        },
        Language::Italian => Table {
            numbered: &[
                (r"[nN](?:\.|[°º])", "numero"),
                (r"[pP](?:ag)?\.", "pagina"),
                (r"[pP]agg\.", "pagine"),
                (r"[aA]rt\.", "articolo"),
                (r"[cC]ap\.", "capitolo"),
                (r"[fF]ig\.", "figura"),
                (r"[tT]el\.", "telefono"),
                (r"[vV]ol\.", "volume"),
            ],
            named: &[
                (r"[sS]ig\.", "signor"),
                (r"[sS]ig\.ra", "signora"),
                (r"[dD]ott\.", "dottor"),
                (r"[dD]ott\.ssa", "dottoressa"),
                (r"[pP]rof\.ssa", "professoressa"),
                (r"[pP]rof\.", "professor"),
                (r"[aA]vv\.", "avvocato"),
                (r"[iI]ng\.", "ingegner"),
            ],
            midway: &[
                (r"\b([aA]d|[pP]er) es\.", "${1} esempio"),
                (r"\b[pP]\.~es\.", "per esempio"),
            ],
            anywhere: &[
                (r"\b[eE]cc\.", "eccetera"),
                (r"\ba\.~C\.", "avanti Cristo"),
                (r"\bd\.~C\.", "dopo Cristo"),
                (r"(\d~)min\.", "${1}min"),
            ],
            either: &[(r"\b[cC]a\.", "circa")],
        },
        Language::Portuguese => Table {
            numbered: &[
                // Pas « no 1º semestre ».
                (r"[nN](?:\.?[º°]|\.o)", "número"),
                (r"[pP](?:ág)?\.", "página"),
                (r"[pP]ágs\.", "páginas"),
                (r"[aA]rt\.", "artigo"),
                (r"[cC]ap\.", "capítulo"),
                (r"[fF]ig\.", "figura"),
                (r"[tT]el\.", "telefone"),
                (r"[vV]ol\.", "volume"),
            ],
            named: &[
                (r"Sr\.", "senhor"),
                (r"Sra\.", "senhora"),
                (r"Srs\.", "senhores"),
                (r"Dr\.", "doutor"),
                (r"Dra\.", "doutora"),
                (r"Prof\.", "professor"),
                (r"Profa\.", "professora"),
                (r"[aA]v\.", "avenida"),
            ],
            midway: &[(r"\b[pP]\.~ex\.", "por exemplo")],
            anywhere: &[
                (r"\b[mM]áx\.", "máximo"),
                (r"\ba\.~C\.", "antes de Cristo"),
                (r"\bd\.~C\.", "depois de Cristo"),
                (r"\b[eE]tc\.", "et cetera"),
                (r"(\d~)min\.", "${1}min"),
            ],
            either: &[(r"\b[aA]prox\.", "aproximadamente")],
        },
        Language::Dutch => Table {
            numbered: &[
                (r"[nN]r\.", "nummer"),
                (r"[bB]lz\.", "bladzijde"),
                (r"[pP]\.", "pagina"),
                (r"[aA]rt\.", "artikel"),
                (r"[hH]fst\.", "hoofdstuk"),
                (r"[tT]el\.", "telefoon"),
                (r"Max\.", "maximaal"),
            ],
            named: &[
                (r"[dD]hr\.", "de heer"),
                (r"(?:[mM]evr|[mM]w)\.", "mevrouw"),
            ],
            midway: &[
                // « Geachte heer », sans article.
                (
                    r"\b([gG]eachte|[bB]este|[wW]aarde)~[dD]hr\./(?:[mM]evr|[mM]w)\.",
                    "${1} heer of mevrouw",
                ),
                (r"\b([gG]eachte|[bB]este|[wW]aarde)~[dD]hr\.", "${1} heer"),
                (r"\b[dD]hr\./(?:[mM]evr|[mM]w)\.", "de heer of mevrouw"),
                (r"\b[bB](?:ij)?v\.", "bijvoorbeeld"),
                (r"\b[dD]\.~w\.~z\.", "dat wil zeggen"),
                (r"\b[mM]\.~a\.~w\.", "met andere woorden"),
            ],
            anywhere: &[
                (r"\b[eE]nz\.", "enzovoort"),
                (r"\bt/m\b", "tot en met"),
                (r"\b[vV]\.~Chr\.", "voor Christus"),
                (r"\b[nN]\.~Chr\.", "na Christus"),
                (r"(\d~)min\.", "${1}min"),
            ],
            either: &[
                (r"\b[cC]a\.", "circa"),
                (r"\b[eE]xcl\.", "exclusief"),
                (r"\b[iI]ncl\.", "inclusief"),
                (r"\bmax\.", "maximaal"),
                (r"\b[oO]\.~a\.", "onder andere"),
            ],
        },
    }
}

/// Où une abréviation finit une phrase ([`Table`]).
#[derive(Clone, Copy, PartialEq)]
enum Ends {
    Never,
    BeforeACapital,
    /// De même, sauf en tête de ce qu'elle précise.
    UnlessItOpens,
}

/// Une abréviation et ce qui la remplace.
struct Rule {
    short: Regex,
    word: String,
    ends: Ends,
}

static RULES: LazyLock<HashMap<Language, Vec<Rule>>> = LazyLock::new(|| {
    let of = |language| {
        let table = table(language);
        let before = |next: &'static str| {
            move |(short, word): &(&str, &str)| Rule {
                short: rules::pattern(&format!(r"\b{short}{next}"), ""),
                word: format!("{word} ${{1}}${{2}}"),
                ends: Ends::BeforeACapital,
            }
        };
        let alone = |ends| {
            move |(short, word): &(&str, &str)| Rule {
                short: rules::pattern(short, ""),
                word: (*word).into(),
                ends,
            }
        };
        (table.midway.iter().map(alone(Ends::Never)))
            .chain((table.numbered.iter()).map(before(r"~(?:(\d)|([IVXL]+)\b)")))
            // Collé, un nom a sa majuscule : « Sig.ra » est un autre abrégé.
            .chain((table.named.iter()).map(before(r"(?:[^\S\r\n](\p{L}{2})|(\p{Lu}\p{L}))")))
            .chain(table.anywhere.iter().map(alone(Ends::BeforeACapital)))
            .chain(table.either.iter().map(alone(Ends::UnlessItOpens)))
            .collect()
    };
    Language::ALL.map(|l| (l, of(l))).into()
});

/// Les abréviations de `text` en mots ; leur point reste s'il finit aussi la
/// phrase.
pub(crate) fn in_full(text: &str, language: Language) -> String {
    let mut s = text.to_owned();
    for rule in RULES.get(&language).into_iter().flatten() {
        if !rule.short.is_match(&s) {
            continue;
        }
        s = replace(&rule.short, &s, |c, after| {
            let before = &s[..c.get(0).map_or(0, |m| m.start())];
            if another_word(language, &c[0], before, after) {
                return c[0].to_owned();
            }
            let mut said = String::new();
            c.expand(&rule.word, &mut said);
            let ends = match rule.ends {
                Ends::BeforeACapital => then_a_capital(after),
                Ends::UnlessItOpens if !opens(before, &c[0]) => ends_sentence(after, language),
                Ends::Never | Ends::UnlessItOpens => after.trim_start().is_empty(),
            };
            if c[0].ends_with('.') && ends {
                said.push('.');
            }
            said
        });
    }
    s
}

/// `found` ouvre ce qui suit, au lieu de finir la phrase : « Env. 20 personnes »,
/// « (approx. Paris) », « en juin, env. Paris ».
fn opens(before: &str, found: &str) -> bool {
    let before = before.trim_end();
    before.is_empty()
        || before.ends_with([',', ';', ':', '(', '–', '—'])
        || found.starts_with(char::is_uppercase)
}

/// `found`, entre `before` et `after`, n'est pas l'abréviation : une adresse,
/// des initiales, un mot que son point finit.
fn another_word(language: Language, found: &str, before: &str, after: &str) -> bool {
    // « max.dupont@… », « ca.wikipedia.org ».
    let glued = after.split(char::is_whitespace).next().unwrap_or_default();
    if glued.contains('@') || found.ends_with('.') && glued.starts_with(char::is_alphabetic) {
        return true;
    }
    // « die U.S. 10-Jahre-Rendite » : la fin d'un sigle ; pas « plier...etc. ».
    if before.ends_with('.') && !before.ends_with("..") && found.starts_with(char::is_alphabetic) {
        return true;
    }
    // « P. I. Tchaïkovski » : des initiales.
    let (short, next) = found.split_once('.').unwrap_or((found, ""));
    let initials = short.len() == 1 && ["I", "V", "X", "L"].contains(&next.trim_start());
    if initials && after.starts_with('.') {
        return true;
    }
    let word = before.trim_end().rsplit([' ', '\u{a0}', '(']).next();
    let word = word.unwrap_or_default();
    let lower = word.to_lowercase();
    // Une phrase vient de finir, ou rien n'est encore dit.
    let first = word.is_empty() || word.ends_with(['.', '!', '?', ':', '(']);
    match (language, &*short.to_lowercase()) {
        // « avec Max. 5 minutes plus tard » : un prénom.
        (Language::French | Language::German | Language::Dutch, "max") => short == "Max" && !first,
        // « Une galerie d'art. 5 tableaux ».
        (Language::German, "art") => ANOTHER_KIND.contains(&&*lower),
        (_, "art") => ["d'", "d’"].contains(&&*lower),
        // « Il en reste sept. 2000 ans plus tard ».
        (Language::French, "sept") => rules::first_word(after) == "ans",
        // « Martin et al. 2020 ».
        (Language::French, "al") => word == "et",
        // « Un vol. 3 personnes arrêtées. »
        (Language::French, "vol") => {
            ["ce", "de", "en", "mon", "son", "ton", "un"].contains(&&*lower)
                || then_several(after, &AFTER_A_VOLUME)
        }
        // « 52 av. JC », « 3000 av. notre ère ».
        (Language::French, "av") => {
            let next = format!("{}{after}", next.trim_start());
            ["JC", "ji-cé", "Jésus", "notre"]
                .iter()
                .any(|c| next.starts_with(c))
        }
        // « The answer is no. 5 people came. », « No. 5 people came. »
        (Language::English, "no") => {
            first
                || short == "no"
                    && (BEFORE_A_REFUSAL.contains(&&*lower) || then_several(after, &AFTER_A_NUMBER))
        }
        // « In 5 sec. 3 people left. », « Wait a sec. 3 people came. »
        (Language::English, "sec") => {
            lower == "a"
                || word.ends_with(|c: char| c.is_ascii_digit())
                || then_several(after, &AFTER_A_NUMBER)
        }
        // « Thomas S. 2019 zog er um », « Größe S. 5 Stück » ; « Siehe S. 12 ».
        (Language::German, "s") => {
            word.starts_with(char::is_uppercase)
                && !first
                && !word.ends_with(',')
                && !BEFORE_A_PAGE.contains(&word)
                && !opens_a_sentence(word, language)
        }
        // « La prof. Neri » : pas « professor ».
        (Language::Italian, "avv" | "dott" | "ing" | "prof") => {
            next.starts_with(char::is_whitespace) && FEMININE.contains(&&*lower.replace('’', "'"))
        }
        _ => false,
    }
}

/// Après un nombre dont `after` donne la fin, un nom au pluriel : le nombre le
/// compte, et la phrase a commencé avec lui (« … the vote was no. 12 members
/// left »). `others` : les mots qui en ont l'air.
fn then_several(after: &str, others: &[&str]) -> bool {
    let rest = after.trim_start_matches(|c: char| c.is_ascii_digit());
    let word = first_word(rest);
    rest.starts_with(char::is_whitespace)
        && rest.trim_start().starts_with(char::is_lowercase)
        && (word.ends_with('s')
            || ["more", "people", "men", "women"].contains(&word)
            || rest.trim_start().starts_with("of them"))
        && !others.contains(&word)
}

/// « vol. 3 des œuvres », « no. 2 is » : pas un nom au pluriel.
const AFTER_A_VOLUME: [&str; 10] = [
    "dans", "des", "les", "mais", "pas", "plus", "puis", "sans", "sous", "vers",
];
const AFTER_A_NUMBER: [&str; 6] = ["as", "does", "has", "is", "this", "was"];

/// « The answer is no. »
const BEFORE_A_REFUSAL: [&str; 15] = [
    "answer", "answered", "are", "be", "is", "oh", "or", "replied", "said", "say", "says",
    "shouted", "still", "voted", "was",
];

/// « Bücher dieser Art. » : une sorte, non un article.
const ANOTHER_KIND: [&str; 12] = [
    "aller", "dieser", "eine", "einer", "ihrer", "jeder", "jener", "keiner", "seiner", "solcher",
    "unserer", "welcher",
];

/// Mots allemands qui annoncent une page, même en tête de phrase (« Siehe
/// S. 12 »), avec ceux qui en commencent une ; un autre mot en majuscule est un
/// prénom ou un nom (« Thomas S. », « Größe S. »).
const BEFORE_A_PAGE: [&str; 9] = [
    "Ab",
    "Aus",
    "Beispiel",
    "Gemäß",
    "Laut",
    "Lies",
    "Siehe",
    "Vergleiche",
    "Zwischen",
];

/// Articles italiens d'une femme.
const FEMININE: [&str; 8] = [
    "alla", "dalla", "della", "la", "nella", "sulla", "un'", "una",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_stays_only_at_the_end_of_a_sentence() {
        for (language, written, said) in [
            (Language::French, "p. 12", "page 12"),
            (Language::French, "Un art. Puis 3.", "Un art. Puis 3."),
            (Language::French, "5 min. de pause", "5 min de pause"),
            (
                Language::French,
                "une bd, 3 bd Foch",
                "une bd, 3 boulevard Foch",
            ),
            (Language::French, "52 av. J.-C.", "52 av. J.-C."),
            (Language::French, "St. Jean", "Saint Jean"),
            (
                Language::German,
                "z. B. so, usw. Dann",
                "zum Beispiel so, und so weiter. Dann",
            ),
            (Language::German, "die U.S. 10", "die U.S. 10"),
            (
                Language::English,
                "see No. 5. No. 5 won",
                "see number 5. No. 5 won",
            ),
        ] {
            assert_eq!(in_full(written, language), said);
        }
    }
}
