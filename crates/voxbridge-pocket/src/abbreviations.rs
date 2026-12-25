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
            ],
            named: &[
                (r"[aA]v\.", "avenue"),
                (r"(?:[bB]d|[bB]oul)\.", "boulevard"),
                (r"[pP]l\.", "place"),
                (r"St\.", "Saint"),
                (r"Ste\.", "Sainte"),
            ],
            anywhere: &[
                // Sans point : « une bd de Tintin » est autre chose.
                (r"\b[bB]d (\p{Lu}\p{L})", "boulevard ${1}"),
                (r"\b(?:[pP]\.~ex|[pP]ar ex)\.", "par exemple"),
                (r"\([eE]x\.", "(exemple,"),
                (r"\b[cC]\.?-à-d\.", "c'est-à-dire"),
                (r"\b[cC]f\.", "confer"),
                (r"\b[eE]nv\.", "environ"),
                (r"\b[mM]ax\.", "maximum"),
                (r"\b[rR][ée]f\.", "référence"),
                (r"\b[tT][ée]l\.", "téléphone"),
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
                (r"[sS]ec\.", "section"),
                (r"[vV]ol\.", "volume"),
            ],
            named: &[],
            anywhere: &[
                // Pas en tête de phrase : « No. 5 people came ».
                (r"([\p{L},(]~)[nN]o\.~(\d)", "${1}number ${2}"),
                (r"\b[aA]pprox\.", "approximately"),
                (r"\b[eE]\.~g\.", "for example"),
                (r"\b[iI]\.~e\.", "that is"),
                (r"\bvs\b\.?", "versus"),
                (r"(\d~)min\.", "${1}min"),
            ],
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
            ],
            named: &[],
            anywhere: &[
                (r"\b[bB]spw\.", "beispielsweise"),
                (r"\b[bB]zw\.", "beziehungsweise"),
                (r"\b[cC]a\.", "circa"),
                (r"\b[dD]\.~h\.", "das heißt"),
                (r"\b[eE]vtl\.", "eventuell"),
                (r"\b[gG]gf\.", "gegebenenfalls"),
                (r"\b[iI]\.~d\.~R\.", "in der Regel"),
                (r"\b[iI]nkl\.", "inklusive"),
                (r"\b[mM]ax\.", "maximal"),
                (r"\b[mM]ind\.", "mindestens"),
                (r"\b[uU]\.~a\.", "unter anderem"),
                (r"\b[uU]sw\b\.?", "und so weiter"),
                (r"\b[vV]gl\.", "vergleiche"),
                (r"\b[zZ]\.~B\.", "zum Beispiel"),
                (r"\b[zZ]\.~Hd\.", "zu Händen"),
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
                (r"(?:[nN]\.?[ºo°]|[nN]úm\.)", "número"),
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
            anywhere: &[
                (r"\b[aA]prox\.", "aproximadamente"),
                (r"\b[mM]áx\.", "máximo"),
                (r"\b[pP]\.~ej\.", "por ejemplo"),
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
                (r"[pP]rof\.", "professor"),
                (r"[aA]vv\.", "avvocato"),
                (r"[iI]ng\.", "ingegner"),
            ],
            anywhere: &[
                (r"\b[cC]a\.", "circa"),
                (r"\b[eE]cc\.", "eccetera"),
                (r"\b([aA]d|[pP]er) es\.", "${1} esempio"),
                (r"\b[pP]\.~es\.", "per esempio"),
                (r"\ba\.~C\.", "avanti Cristo"),
                (r"\bd\.~C\.", "dopo Cristo"),
                (r"(\d~)min\.", "${1}min"),
            ],
        },
        Language::Portuguese => Table {
            numbered: &[
                (r"[nN]\.?[ºo°]", "número"),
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
            anywhere: &[
                (r"\b[aA]prox\.", "aproximadamente"),
                (r"\b[mM]áx\.", "máximo"),
                (r"\b[pP]\.~ex\.", "por exemplo"),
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
            ],
            named: &[
                (r"[dD]hr\.", "de heer"),
                (r"(?:[mM]evr|[mM]w)\.", "mevrouw"),
            ],
            anywhere: &[
                (r"\b[bB](?:ij)?v\.", "bijvoorbeeld"),
                (r"\b[cC]a\.", "circa"),
                (r"\b[dD]\.~w\.~z\.", "dat wil zeggen"),
                (r"\b[eE]nz\.", "enzovoort"),
                (r"\b[eE]xcl\.", "exclusief"),
                (r"\b[iI]ncl\.", "inclusief"),
                (r"\b[mM]\.~a\.~w\.", "met andere woorden"),
                (r"\b[mM]ax\.", "maximaal"),
                (r"\b[oO]\.~a\.", "onder andere"),
                (r"\bt/m\b", "tot en met"),
                (r"\b[vV]\.~Chr\.", "voor Christus"),
                (r"\b[nN]\.~Chr\.", "na Christus"),
                (r"(\d~)min\.", "${1}min"),
            ],
        },
    }
}

static PATTERNS: LazyLock<HashMap<Language, Vec<(Regex, String)>>> = LazyLock::new(|| {
    let of = |language| {
        let table = table(language);
        let before = |next: &'static str| {
            move |(short, word): &(&str, &str)| {
                let pattern = rules::pattern(&format!(r"\b{short}~({next})"), "");
                (pattern, format!("{word} ${{1}}"))
            }
        };
        let anywhere = |(short, word): &(&str, &str)| (rules::pattern(short, ""), (*word).into());
        (table.numbered.iter())
            .map(before(r"\d|[IVXL]+\b"))
            .chain(table.named.iter().map(before(r"\p{L}{2}")))
            .chain(table.anywhere.iter().map(anywhere))
            .collect()
    };
    Language::ALL.map(|l| (l, of(l))).into()
});

/// Les abréviations de `text` en mots ; leur point reste s'il finit aussi la
/// phrase.
pub(crate) fn in_full(text: &str, language: Language) -> String {
    let mut s = text.to_owned();
    for (re, word) in PATTERNS.get(&language).into_iter().flatten() {
        if !re.is_match(&s) {
            continue;
        }
        s = replace(re, &s, |c, after| {
            // « die U.S. 10-Jahre-Rendite » : la fin d'un sigle.
            let start = c.get(0).map_or(0, |m| m.start());
            if s[..start].ends_with('.') && c[0].starts_with(char::is_alphabetic) {
                return c[0].to_owned();
            }
            let mut said = String::new();
            c.expand(word, &mut said);
            if c[0].ends_with('.') && ends_sentence(after, language) {
                said.push('.');
            }
            said
        });
    }
    s
}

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
