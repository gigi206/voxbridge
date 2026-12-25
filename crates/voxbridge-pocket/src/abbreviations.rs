//! Abréviations courantes, remises en mots : les voix les lisent de travers
//! (« S. 12 » → « es », « 3 bd. Foch » → « trois beds », « 45 min » → « 45
//! minute » ; essais du 2026-12-25, retranscrits par Cohere), et leur point y
//! passe pour une fin de phrase.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::Language;
use crate::rules::{self, ends_sentence, replace};

/// Abréviations d'une langue : (motif, mot).
struct Table {
    /// Devant un nombre seulement (« art. 3 », « chap. IV ») : ailleurs,
    /// « art. » peut finir une phrase.
    numbered: &'static [(&'static str, &'static str)],
    /// Devant un nom (« Sr. García », « av. de la Gare » ; pas « av. J.-C. »).
    named: &'static [(&'static str, &'static str)],
    /// Partout, au milieu d'une phrase : la majuscule qui suit n'en commence
    /// pas une autre (« p. ex. Paris », « vs. Lyon »).
    midway: &'static [(&'static str, &'static str)],
    /// Partout.
    anywhere: &'static [(&'static str, &'static str)],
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
                (r"\b[eE]nv\.", "environ"),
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
                (r"(\d~)min\.", "${1}min"),
                (r"(\d~)pers\.", "${1}personnes"),
                (r"(\d~)janv\.", "${1}janvier"),
                (r"(\d~)f[ée]vr?\.", "${1}février"),
                (r"(\d~)avr\.", "${1}avril"),
                (r"(\d~)juil\.", "${1}juillet"),
                (r"(\d~)sept\.", "${1}septembre"),
                (r"(\d~)oct\.", "${1}octobre"),
                (r"(\d~)nov\.", "${1}novembre"),
                (r"(\d~)déc\.", "${1}décembre"),
            ],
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
                (r"\b[aA]pprox\.", "approximately"),
                (r"\b[eE]\.~g\.", "for example"),
                (r"\b[iI]\.~e\.", "that is"),
                (r"\bvs\b\.?", "versus"),
            ],
            anywhere: &[(r"(\d~)min\.", "${1}min")],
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
                (r"\b[cC]a\.", "circa"),
                (r"\b[dD]\.~h\.", "das heißt"),
                (r"\b[eE]vtl\.", "eventuell"),
                (r"\b[gG]gf\.", "gegebenenfalls"),
                (r"\b[iI]\.~d\.~R\.", "in der Regel"),
                (r"\b[iI]nkl\.", "inklusive"),
                (r"\b[mM]ind\.", "mindestens"),
                (r"\b[vV]gl\.", "vergleiche"),
                (r"\b[zZ]\.~B\.", "zum Beispiel"),
                (r"\b[zZ]\.~Hd\.", "zu Händen"),
            ],
            anywhere: &[
                (r"\bmax\.", "maximal"),
                (r"\b[uU]\.~a\.", "unter anderem"),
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
            midway: &[
                (r"\b[aA]prox\.", "aproximadamente"),
                (r"\b[pP]\.~ej\.", "por ejemplo"),
            ],
            anywhere: &[
                (r"\b[mM]áx\.", "máximo"),
                (r"\bEE\.~UU\b\.?", "Estados Unidos"),
                (r"\ba\.~C\.", "antes de Cristo"),
                (r"\bd\.~C\.", "después de Cristo"),
                (r"\b[eE]tc\.", "etcétera"),
                (r"(\d~)min\.", "${1}min"),
            ],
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
                (r"\b[cC]a\.", "circa"),
                (r"\b([aA]d|[pP]er) es\.", "${1} esempio"),
                (r"\b[pP]\.~es\.", "per esempio"),
            ],
            anywhere: &[
                (r"\b[eE]cc\.", "eccetera"),
                (r"\ba\.~C\.", "avanti Cristo"),
                (r"\bd\.~C\.", "dopo Cristo"),
                (r"(\d~)min\.", "${1}min"),
            ],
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
            midway: &[
                (r"\b[aA]prox\.", "aproximadamente"),
                (r"\b[pP]\.~ex\.", "por exemplo"),
            ],
            anywhere: &[
                (r"\b[mM]áx\.", "máximo"),
                (r"\ba\.~C\.", "antes de Cristo"),
                (r"\bd\.~C\.", "depois de Cristo"),
                (r"\b[eE]tc\.", "et cetera"),
                (r"(\d~)min\.", "${1}min"),
            ],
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
                (r"\b[bB](?:ij)?v\.", "bijvoorbeeld"),
                (r"\b[cC]a\.", "circa"),
                (r"\b[dD]\.~w\.~z\.", "dat wil zeggen"),
                (r"\b[eE]xcl\.", "exclusief"),
                (r"\b[iI]ncl\.", "inclusief"),
                (r"\b[mM]\.~a\.~w\.", "met andere woorden"),
                (r"\b[oO]\.~a\.", "onder andere"),
            ],
            anywhere: &[
                (r"\b[eE]nz\.", "enzovoort"),
                (r"\bmax\.", "maximaal"),
                (r"\bt/m\b", "tot en met"),
                (r"\b[vV]\.~Chr\.", "voor Christus"),
                (r"\b[nN]\.~Chr\.", "na Christus"),
                (r"(\d~)min\.", "${1}min"),
            ],
        },
    }
}

/// Une abréviation et ce qui la remplace.
struct Rule {
    short: Regex,
    word: String,
    /// Elle ne finit pas une phrase ([`Table::midway`]).
    midway: bool,
}

static RULES: LazyLock<HashMap<Language, Vec<Rule>>> = LazyLock::new(|| {
    let of = |language| {
        let table = table(language);
        let before = |next: &'static str| {
            move |(short, word): &(&str, &str)| Rule {
                short: rules::pattern(&format!(r"\b{short}{next}"), ""),
                word: format!("{word} ${{1}}${{2}}"),
                midway: false,
            }
        };
        let alone = |midway| {
            move |(short, word): &(&str, &str)| Rule {
                short: rules::pattern(short, ""),
                word: (*word).into(),
                midway,
            }
        };
        (table.numbered.iter())
            .map(before(r"~(?:(\d)|([IVXL]+)\b)"))
            // Collé, un nom a sa majuscule : « Sig.ra » est un autre abrégé.
            .chain((table.named.iter()).map(before(r"(?:[^\S\r\n](\p{L}{2})|(\p{Lu}\p{L}))")))
            .chain(table.midway.iter().map(alone(true)))
            .chain(table.anywhere.iter().map(alone(false)))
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
            // « 30 env. Le reste », « 100 € excl. Dat » : après son nombre,
            // elle peut finir.
            let counted = |c: char| c.is_ascii_digit() || "€$£¥%".contains(c);
            let midway = rule.midway && !before.trim_end().ends_with(counted);
            let ends = match midway {
                true => after.trim_start().is_empty(),
                false => ends_sentence(after, language),
            };
            if c[0].ends_with('.') && ends {
                said.push('.');
            }
            said
        });
    }
    s
}

/// `found`, entre `before` et `after`, n'est pas l'abréviation : une adresse,
/// des initiales, un mot que son point finit.
fn another_word(language: Language, found: &str, before: &str, after: &str) -> bool {
    // « max.dupont@… », « ca.wikipedia.org ».
    let glued = after.split(char::is_whitespace).next().unwrap_or_default();
    if glued.contains('@') || found.ends_with('.') && glued.starts_with(char::is_alphabetic) {
        return true;
    }
    // « die U.S. 10-Jahre-Rendite » : la fin d'un sigle.
    if before.ends_with('.') && found.starts_with(char::is_alphabetic) {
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
    match (language, &*short.to_lowercase()) {
        // « Martin et al. 2020 ».
        (Language::French, "al") => word == "et",
        // « Un vol. 3 personnes arrêtées. »
        (Language::French, "vol") => ["un", "Un", "ce", "Ce", "en", "En", "de"].contains(&word),
        // « 52 av. JC ».
        (Language::French, "av") => {
            let next = format!("{}{after}", next.trim_start());
            ["JC", "ji-cé", "Jésus"].iter().any(|c| next.starts_with(c))
        }
        // « The answer is no. 5 people came. », « No. 5 people came. »
        (Language::English, "no") => {
            word.is_empty()
                || word.ends_with(['.', '!', '?', ':'])
                || short == "no" && BEFORE_A_REFUSAL.contains(&&*word.to_lowercase())
        }
        // « In 5 sec. 3 people left. »
        (Language::English, "sec") => word.ends_with(|c: char| c.is_ascii_digit()),
        // « Thomas S. 12 Jahre alt. »
        (Language::German, "s") => {
            let years = after.trim_start_matches(|c: char| c.is_ascii_digit());
            years.starts_with(" Jahre") && word.starts_with(char::is_uppercase)
        }
        _ => false,
    }
}

/// « The answer is no. »
const BEFORE_A_REFUSAL: [&str; 12] = [
    "answer", "answered", "are", "be", "is", "or", "replied", "said", "say", "says", "still", "was",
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
