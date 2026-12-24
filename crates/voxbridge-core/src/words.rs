//! Les mots de l'utilisateur : ceux que la dictée doit écrire à sa façon,
//! ceux que la lecture doit prononcer à sa façon. Une seule règle pour les
//! deux listes.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize, Serializer};

use crate::text::runs_words_together;

/// Une ligne : les formes cherchées, et ce qui les remplace.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    /// Formes cherchées, séparées par des virgules.
    pub from: String,
    /// Ce qui les remplace.
    pub to: String,
}

impl Word {
    /// Ni forme ni remplacement : une ligne pas encore remplie.
    fn is_blank(&self) -> bool {
        self.from.trim().is_empty() && self.to.trim().is_empty()
    }
}

/// Les lignes pas encore remplies ne s'écrivent pas.
fn filled<S: Serializer>(words: &[Word], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(words.iter().filter(|w| !w.is_blank()))
}

fn all_blank(words: &[Word]) -> bool {
    words.iter().all(Word::is_blank)
}

/// `[words]` : commun à toutes les activités, hors des profils.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WordsConfig {
    /// Dictée : ce qui est reconnu de travers, puis ce qui s'écrit.
    #[serde(serialize_with = "filled", skip_serializing_if = "all_blank")]
    pub dictation: Vec<Word>,
    /// Lecture : ce qui est écrit, puis ce qui se prononce.
    #[serde(serialize_with = "filled", skip_serializing_if = "all_blank")]
    pub reading: Vec<Word>,
}

/// Séparateurs entre les formes d'une ligne, ceux du chinois, du japonais et
/// de l'arabe compris.
const SEPARATORS: [char; 6] = [',', ';', '，', '、', '；', '،'];

/// Autant de mots soufflés au moteur, au plus : au-delà, Google dit que la
/// reconnaissance y gagne moins.
const VOCABULARY_MOST: usize = 100;

/// Les mots à souffler au moteur : ce que les lignes complètes écrivent,
/// sans doublons ni signes seuls. Jamais les formes cherchées, qui sont les
/// erreurs.
pub fn vocabulary(words: &[Word]) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    for word in words {
        let to = word.to.trim();
        if !word.from.trim().is_empty()
            && to.chars().any(char::is_alphanumeric)
            && !list.iter().any(|w| w == to)
        {
            list.push(to.to_owned());
        }
    }
    list.truncate(VOCABULARY_MOST);
    list
}

/// Les formes d'une ligne. Une virgule entre deux chiffres ne sépare pas :
/// « 3,14 » est un seul nombre.
fn forms_of(from: &str) -> Vec<&str> {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut forms = Vec::new();
    let mut start = 0;
    for (at, c) in from.char_indices() {
        let next = at + c.len_utf8();
        let decimal =
            c == ',' && digit(from[..at].chars().next_back()) && digit(from[next..].chars().next());
        if SEPARATORS.contains(&c) && !decimal {
            forms.push(&from[start..at]);
            start = next;
        }
    }
    forms.push(&from[start..]);
    forms
}

/// Remplace dans `text` chaque forme par le mot de sa ligne : sans tenir
/// compte de la casse, par mots entiers, la forme la plus longue d'abord, en
/// une seule passe (ce qui vient d'être écrit n'est pas remplacé à son tour).
/// Une ligne incomplète ne fait rien.
pub fn replace(text: &str, words: &[Word]) -> String {
    let mut forms: Vec<(Vec<char>, &str)> = words
        .iter()
        .filter(|w| !w.to.trim().is_empty())
        .flat_map(|w| {
            forms_of(&w.from)
                .into_iter()
                .map(move |f| (folded(f), w.to.trim()))
        })
        .filter(|(form, _)| !form.is_empty())
        .collect();
    if forms.is_empty() {
        return text.to_owned();
    }
    // Tri stable : à longueur égale, l'ordre de la liste.
    forms.sort_by_key(|(form, _)| Reverse(form.len()));
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < chars.len() {
        let found = forms
            .iter()
            .find_map(|(form, to)| Some((matched(&chars, at, form)?, to)));
        match found {
            Some((end, to)) => {
                out.push_str(to);
                at = end;
            }
            None => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

/// Caractère tel qu'il se compare : minuscule, une seule apostrophe.
fn key(c: char) -> char {
    match c {
        '’' => '\'',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Forme cherchée : comparable, ses blancs réduits à une espace.
fn folded(form: &str) -> Vec<char> {
    let form = form.split_whitespace().collect::<Vec<_>>().join(" ");
    form.chars().map(key).collect()
}

/// Fin de `form` si elle se trouve à `at` en mots entiers. Une espace de la
/// forme vaut n'importe quelle suite de blancs.
fn matched(text: &[char], at: usize, form: &[char]) -> Option<usize> {
    let mut end = at;
    for &wanted in form {
        if wanted == ' ' {
            let start = end;
            while text.get(end).is_some_and(|c| c.is_whitespace()) {
                end += 1;
            }
            if end == start {
                return None;
            }
        } else {
            if key(*text.get(end)?) != wanted {
                return None;
            }
            end += 1;
        }
    }
    let before = |n: usize| at.checked_sub(n).map(|i| text[i]);
    let after = |n: usize| text.get(end + n - 1).copied();
    let cut =
        continues(text[at], before(1), before(2)) || continues(text[end - 1], after(1), after(2));
    (!cut).then_some(end)
}

/// Le mot qui touche le bord `edge` d'une forme continue à côté : une lettre
/// voisine, ou un trait d'union suivi d'une lettre (« Jean » ne touche pas à
/// « Jean-Michel »).
fn continues(edge: char, next: Option<char>, beyond: Option<char>) -> bool {
    part_of_word(edge)
        && match next {
            Some('-') => beyond.is_some_and(part_of_word),
            next => next.is_some_and(part_of_word),
        }
}

/// Lettre ou chiffre d'une écriture qui sépare ses mots. Dans les autres
/// ([`runs_words_together`]), une forme se cherche partout.
fn part_of_word(c: char) -> bool {
    c.is_alphanumeric() && !runs_words_together(c)
}

#[cfg(test)]
mod tests {
    use super::{Word, replace};

    fn with(text: &str, lines: &[(&str, &str)]) -> String {
        let words: Vec<Word> = lines
            .iter()
            .map(|&(from, to)| Word {
                from: from.to_owned(),
                to: to.to_owned(),
            })
            .collect();
        replace(text, &words)
    }

    #[test]
    fn several_heard_forms_give_the_right_word() {
        let lines = [
            ("Pipway, pipe weir，Pipware", "PipeWire"),
            ("Ibiki", "Hibiki"),
        ];
        assert_eq!(
            with("Vérifie Pipway, Pipe  Weir et pipware avec Ibiki.", &lines),
            "Vérifie PipeWire, PipeWire et PipeWire avec Hibiki."
        );
    }

    #[test]
    fn a_decimal_comma_does_not_split_a_form() {
        let lines = [("3,14, pi", "trois virgule quatorze")];
        assert_eq!(
            with("3, puis 3,14, 14 et pi.", &lines),
            "3, puis trois virgule quatorze, 14 et trois virgule quatorze."
        );
    }

    #[test]
    fn only_whole_words_are_replaced() {
        let lines = [("Haas", "Hars")];
        assert_eq!(with("Haase et Haas.", &lines), "Haase et Hars.");
        assert_eq!(with("l'Haas, l’Haas", &lines), "l'Hars, l’Hars");
        assert_eq!(
            with("Jean-Michel et Jean - oui", &[("Jean", "Yann")]),
            "Jean-Michel et Yann - oui"
        );
        assert_eq!(
            with("Du C++ et .NET.", &[("c++", "Rust"), (".net", "dot net")]),
            "Du Rust et dot net."
        );
    }

    #[test]
    fn the_longest_form_wins_and_nothing_chains() {
        let lines = [
            ("Vox", "Box"),
            ("Vox Bridge", "voxbridge"),
            ("voxbridge", "autre"),
        ];
        assert_eq!(with("Vox Bridge", &lines), "voxbridge");
        assert_eq!(with("A et B", &[("a", "B"), ("b", "C")]), "B et C");
    }

    #[test]
    fn apostrophes_and_case_do_not_matter() {
        assert_eq!(
            with("Aujourd’HUI", &[("aujourd'hui", "ce jour")]),
            "ce jour"
        );
    }

    #[test]
    fn unspaced_scripts_match_inside_a_sentence() {
        assert_eq!(
            with("これはHaasです。", &[("haas", "ハース")]),
            "これはハースです。"
        );
        assert_eq!(
            with("我住在东京都。", &[("东京", "Tokyo")]),
            "我住在Tokyo都。"
        );
    }

    #[test]
    fn the_replacement_is_written_as_typed() {
        assert_eq!(with("prix", &[("prix", "$1 \\ net")]), "$1 \\ net");
    }

    #[test]
    fn a_line_not_filled_in_is_not_written() {
        let started = Word {
            from: "Ibiki".into(),
            to: String::new(),
        };
        let cfg = super::WordsConfig {
            dictation: vec![started.clone(), Word::default()],
            reading: vec![Word::default()],
        };
        let text = toml::to_string(&cfg).unwrap();
        let read: super::WordsConfig = toml::from_str(&text).unwrap();
        assert_eq!(read.dictation, [started]);
        assert!(read.reading.is_empty(), "{text}");
    }

    #[test]
    fn an_incomplete_line_does_nothing() {
        let lines = [("euh", ""), ("", "rien"), (" , ", "rien")];
        assert_eq!(with("euh, oui", &lines), "euh, oui");
    }

    /// Au moteur : les bons mots des lignes complètes, une fois chacun.
    #[test]
    fn only_the_right_words_are_whispered_to_the_engine() {
        let line = |from: &str, to: &str| Word {
            from: from.into(),
            to: to.into(),
        };
        let words = [
            line("ibiki, hi biki", "Hibiki"),
            line("virgule", ","),
            line("", "Incomplet"),
            line("perdu", ""),
            line("ibikki", " Hibiki "),
            line("coeur", "Alder Creek"),
        ];
        assert_eq!(super::vocabulary(&words), ["Hibiki", "Alder Creek"]);
        let many: Vec<Word> = (0..150).map(|n| line("x", &format!("mot{n}"))).collect();
        assert_eq!(super::vocabulary(&many).len(), super::VOCABULARY_MOST);
    }
}
