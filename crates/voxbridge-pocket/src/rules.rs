//! Ce que partagent les règles de mise en toutes lettres : l'écriture des
//! motifs, leur application et la lecture d'un jour et d'un mois.

use std::sync::LazyLock;

use regex::{Captures, Match, Regex};

use crate::{Language, letters, numbers};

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
    write: impl Fn(&F, &Captures, &str) -> String,
) -> String {
    let mut s = text;
    for (re, f) in rules {
        if re.is_match(&s) {
            s = replace(re, &s, |c, after| write(f, c, after));
        }
    }
    if let Some((last, f)) = rules.last() {
        while last.is_match(&s) {
            s = replace(last, &s, |c, after| write(f, c, after));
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

/// Ce qui suit une partie d'un tout (« 3/5 des voix », « 1/8 der Stimmen »),
/// toutes langues confondues ; pas « de cada año », qui suit une date.
pub(crate) const OF_THE: &str = r" (?:d(?:es|u|er|el|e (?:la|los|las|sus?|leurs?|ses|nos))\b|de l['’]|dell(?:[aoe]\b|['’])|dei\b|degli\b|do\b|d[oa]s \p{L}|da\b|aller\b|vom\b|von den\b|van (?:de|het|alle|onze?)\b)";

/// « 4-3-3 », « 9-1-1 » : trois nombres courts ou plus, pas un intervalle.
pub(crate) const SERIES: &str = r"(?:^|[^\d–-])\d{1,3}(?:[-–]\d{1,4}){2,}";

/// La suite que [`SERIES`] a trouvée, nombre à nombre ; une virgule, pour ne
/// pas former un millier.
pub(crate) fn series(c: &Captures) -> String {
    c[0].replace(['-', '–'], ", ")
}

/// « UTC-5 », « GMT−05:00 » : un décalage (« GMT » peut-être déjà épelé), entre
/// ce qui ferait de lui la fin d'un intervalle.
pub(crate) const OFFSET: &str = r"(\d~(?:(?:[aApP]\.?[mM]\.?|h|heures?|hours?|horas?|ore|Uhr|uur)~)?)?\b(UTC|GMT|gé-emme-té)([-−–])(\d{1,2})(:[0-5]\d)?\b(~(?:(UTC|GMT|gé-emme-té|[aApP]\.?[mM]\b)|(?:h|heures?|hours?|horas?|ore|Uhr|uur)\b))?";

/// Le décalage que [`OFFSET`] a trouvé, son signe en mot ; pas un intervalle
/// (« 10:00 UTC–12:00 », « 9 AM GMT-5 PM GMT »), ni plus de douze heures.
pub(crate) fn offset(c: &Captures, minus: &str) -> String {
    // « 9 h UTC-12 h », « 10:00 UTC-12:00 » ; pas « UTC-5 heures », ni
    // « 9 h UTC−05:00 », au vrai signe moins.
    let goes_on = &c[3] == "–" || c.get(6).is_some() || &c[3] == "-" && c.get(5).is_some();
    let interval = c.get(7).is_some() || c.get(1).is_some() && goes_on;
    if interval || !matches!(c[4].parse(), Ok(0..=12)) {
        return c[0].to_owned();
    }
    let part = |i| c.get(i).map_or("", |m| m.as_str());
    let (before, minutes, unit) = (part(1), part(5), part(6));
    format!("{before}{} {minus} {}{minutes}{unit}", &c[2], &c[4])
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

/// Les autres fractions d'un seul signe, que [`rare_fraction`] ouvre.
pub(crate) const RARE_FRACTION: &str = "[⅐⅑⅒⅕⅖⅗⅘⅙⅚⅛⅜⅝⅞]";

/// « ⅜ » : trois et huit.
pub(crate) fn rare_fraction(sign: &str) -> (&'static str, &'static str) {
    match sign {
        "⅐" => ("1", "7"),
        "⅑" => ("1", "9"),
        "⅒" => ("1", "10"),
        "⅕" => ("1", "5"),
        "⅖" => ("2", "5"),
        "⅗" => ("3", "5"),
        "⅘" => ("4", "5"),
        "⅙" => ("1", "6"),
        "⅚" => ("5", "6"),
        "⅛" => ("1", "8"),
        "⅜" => ("3", "8"),
        "⅝" => ("5", "8"),
        _ => ("7", "8"),
    }
}

/// Chiffres romains bien formés, jusqu'à 399 (pas « IIX »).
static ROMAN: LazyLock<Regex> =
    LazyLock::new(|| pattern("^C{0,3}(?:XC|XL|L?X{0,3})(?:IX|IV|V?I{0,3})$", ""));

/// « XIV » → 14.
pub(crate) fn roman(s: &str) -> Option<u64> {
    if s.is_empty() || !ROMAN.is_match(s) {
        return None;
    }
    let mut total = 0;
    let mut largest = 0;
    // De droite à gauche, un chiffre plus petit qu'un autre à sa droite se
    // retranche.
    for c in s.chars().rev() {
        let value = match c {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            'L' => 50,
            _ => 100,
        };
        if value < largest {
            total -= value;
        } else {
            total += value;
            largest = value;
        }
    }
    Some(total)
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

/// « 50-50 », moitié-moitié. Devant (groupe 1) ou derrière (groupe 2), ce qui en
/// fait un intervalle : un autre nombre (« 40-50, 50-50 »), une mesure (« 50-50
/// kg »).
pub(crate) const HALVES: &str =
    r"(\d[.,/–-]~)?\b50[-–]50\b([.,/–-]\d|~(?:(?:[ckmd]?[glm]|min|[hs])\b|[€$£%°]))?";

/// « For the most part 1/2 asleep », « une page 1/2 » : une fraction derrière une
/// page ou une partie en minuscules ; « Page 1/2 » et « épisode 1/2 » sont des
/// rangs.
pub(crate) fn a_part(noun: &str, n: &str, of: &str) -> bool {
    noun.starts_with('p') && fraction(n, of).is_some()
}

/// Une monnaie sans montant (« indiqué en € », « le cours de l'€ », « the € fell ») ;
/// « $ » n'en est pas toujours une (« $ cargo build »).
pub(crate) const LONE_SIGN: &str = r#"(^|\b(?:[tT]he|[pP]er|[lL]e|[dD]u|[pP]ar|[sS]igne?|[sS]ymbole?) |[dDlL]['’]|[\s("«/])([€£])($|[\s).,;:?!"»/])"#;

/// Le nom d'une monnaie que [`LONE_SIGN`] a trouvée ; au singulier derrière un
/// article, pas derrière « d' » (« des milliers d'€ »).
pub(crate) fn lone_sign(c: &Captures, one: &str, many: &str) -> String {
    let some = c[1].starts_with(['d', 'D']) && c[1].ends_with(['\'', '’']);
    let single = c[1].starts_with(char::is_alphabetic) && !some;
    format!("{}{}{}", &c[1], if single { one } else { many }, &c[3])
}

/// Ce qui remplace chaque expression trouvée, d'après ce qui la suit.
pub(crate) fn replace(re: &Regex, text: &str, write: impl Fn(&Captures, &str) -> String) -> String {
    re.replace_all(text, |c: &Captures| {
        let end = c.get(0).map_or(0, |m| m.end());
        write(c, &text[end..])
    })
    .into_owned()
}

/// Ce qui lie deux chiffres romains, toutes langues confondues ; en italien,
/// un article peut suivre (« il I e il V secolo »).
pub(crate) const LINK: &str =
    r" (?:y|e|en|et|und|oder|of|o|u|ou|bis|tot|al?|à) (?:(?:el|il|o) )?|~[-–]~";

/// Une suite de chiffres romains, après le mot qui l'annonce : « phases I, II
/// et III ».
pub(crate) fn romans() -> String {
    format!(r"(\p{{L}}{{2,}}) ([IVX]+(?:(?:, |{LINK})[IVX]+)+)\b")
}

/// La suite que [`romans`] a trouvée, lue en entier par `read`, ou laissée en
/// entier ; seules, « I », « V » et « X » sont aussi des lettres.
pub(crate) fn all_romans(c: &Captures, read: impl Fn(&str) -> Option<String>) -> String {
    static EACH: LazyLock<Regex> = LazyLock::new(|| pattern("[IVX]+", ""));
    let each = || EACH.find_iter(&c[2]).map(|m| m.as_str());
    let said: Option<Vec<String>> = each().map(read).collect();
    match said.filter(|_| each().any(|one| one.len() > 1)) {
        Some(said) => {
            let mut said = said.into_iter();
            let list = EACH.replace_all(&c[2], |_: &Captures| said.next().unwrap_or_default());
            format!("{} {list}", &c[1])
        }
        None => c[0].to_owned(),
    }
}

/// « IV », après le mot que finit `before`, n'est pas un nombre : un vecteur
/// d'initialisation, une perfusion (« le IV », « Generar IV »). Un nom propre
/// au milieu d'une phrase en fait un (« dans Rocky IV »).
pub(crate) fn unproven_four(before: &str, numeral: &str) -> bool {
    let mut words = before.split_whitespace().rev();
    let name = words
        .next()
        .is_some_and(|w| w.starts_with(char::is_uppercase));
    let inside = words
        .next()
        .is_some_and(|w| !w.ends_with(['.', '!', '?', ':']));
    numeral == "IV" && !(name && inside)
}

/// Les mots de `text` qu'un nombre romain sûr suit : l'« annexe » d'« annexe
/// II », qu'« annexe I » accompagne souvent.
pub(crate) fn numbered(text: &str) -> Vec<String> {
    static SURE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(\p{L}+) ([IVX]{2,})\b", ""));
    SURE.captures_iter(text)
        // « la II … la I » : un mot trop court pour en annoncer un autre.
        .filter(|c| c[1].starts_with(char::is_uppercase) || c[1].chars().count() > 3)
        .filter(|c| roman(&c[2]).is_some())
        .map(|c| c[1].to_owned())
        .collect()
}

/// « annexe I », dans un texte où l'annexe est [`numbered`] : lu par `read`,
/// qui reçoit aussi la suite du texte.
pub(crate) fn lone_romans(
    text: String,
    numbered: &[String],
    read: impl Fn(&str, &str) -> Option<String>,
) -> String {
    static LONE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b(\p{L}{2,}) ([IVX])\b", ""));
    if numbered.is_empty() {
        return text;
    }
    replace(&LONE, &text, |c, after| {
        let known = numbered.iter().any(|word| *word == c[1]);
        match known.then(|| read(&c[2], after)).flatten() {
            Some(said) => format!("{} {said}", &c[1]),
            None => c[0].to_owned(),
        }
    })
}

/// Le mot par lequel `text` commence, espaces passées ; vide s'il n'y en a pas.
pub(crate) fn first_word(text: &str) -> &str {
    let text = text.trim_start();
    text.split(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or_default()
}

/// Mots par lesquels une phrase allemande commence souvent ; tous les noms y
/// ont une majuscule, qui ne prouve donc rien.
const GERMAN_OPENERS: [&str; 58] = [
    "Aber",
    "Alle",
    "Als",
    "Am",
    "Anschließend",
    "Auch",
    "Auf",
    "Außerdem",
    "Bei",
    "Bis",
    "Bitte",
    "Da",
    "Damit",
    "Danach",
    "Dann",
    "Das",
    "Davon",
    "Dem",
    "Den",
    "Der",
    "Deshalb",
    "Die",
    "Dies",
    "Diese",
    "Doch",
    "Dort",
    "Ein",
    "Eine",
    "Er",
    "Es",
    "Für",
    "Heute",
    "Hier",
    "Ich",
    "Im",
    "In",
    "Insgesamt",
    "Jetzt",
    "Man",
    "Mit",
    "Nach",
    "Noch",
    "Nun",
    "Nur",
    "Seit",
    "Sie",
    "So",
    "Trotzdem",
    "Und",
    "Von",
    "Vor",
    "Was",
    "Wenn",
    "Wir",
    "Zu",
    "Zum",
    "Zur",
    "Zuvor",
];

/// Les mêmes en néerlandais, où les peuples ont une majuscule (« 17 mln.
/// Nederlanders »).
const DUTCH_OPENERS: [&str; 53] = [
    "Aan", "Als", "Bij", "Daar", "Daarna", "Dan", "Dat", "De", "Deze", "Die", "Dit", "Door", "Een",
    "En", "Er", "Het", "Hier", "Hij", "Ik", "In", "Maar", "Met", "Na", "Nu", "Om", "Ook", "Op",
    "Toen", "Van", "Voor", "Wat", "We", "Wij", "Ze", "Alle", "Daarom", "Dus", "Niet", "Omdat",
    "Ondanks", "Sinds", "Tijdens", "Toch", "Vandaag", "Volgens", "Waar", "Wie", "Zij", "Zo",
    "Daarvan", "Eerst", "Laat", "Morgen",
];

/// Les mêmes en espagnol, en italien et en portugais, où un nom propre a aussi
/// sa majuscule (« Luis V. López », « reinó Carlos V. Después… »).
const SPANISH_OPENERS: [&str; 36] = [
    "Al", "Ante", "Aunque", "Como", "Con", "Cuando", "De", "Del", "Desde", "Después", "Durante",
    "El", "Ella", "En", "Entonces", "Era", "Este", "Esta", "Fue", "Hoy", "La", "Las", "Los",
    "Luego", "Más", "No", "Para", "Pero", "Por", "Se", "Su", "Sus", "Tras", "Un", "Una", "Y",
];
const ITALIAN_OPENERS: [&str; 36] = [
    "Al", "Alla", "Anche", "Che", "Come", "Con", "Da", "Di", "Dopo", "Durante", "E", "Era", "Fu",
    "Gli", "I", "Il", "In", "La", "Le", "Lo", "Ma", "Nel", "Nella", "Non", "Oggi", "Per", "Poi",
    "Quando", "Questa", "Questo", "Si", "Sua", "Suo", "Tra", "Un", "Una",
];
const PORTUGUESE_OPENERS: [&str; 36] = [
    "A", "Ao", "Após", "As", "Com", "Como", "Da", "De", "Depois", "Desde", "Do", "Durante", "E",
    "Ela", "Ele", "Em", "Então", "Era", "Esta", "Este", "Foi", "Hoje", "Mas", "Na", "No", "Não",
    "O", "Os", "Para", "Por", "Quando", "Se", "Seu", "Sua", "Um", "Uma",
];

/// Les mêmes en français et en anglais : après « la vitamine C. », « World War
/// I. », ils disent que la phrase est finie.
const FRENCH_OPENERS: [&str; 77] = [
    "Alors", "Après", "Au", "Aucun", "Aucune", "Aujourd", "Aussi", "Aux", "Avant", "Avec", "Bon",
    "Bonne", "Ce", "Cela", "Celui", "Ces", "Cet", "Cette", "Chaque", "Comme", "Comment", "Dans",
    "De", "Depuis", "Des", "Du", "Elle", "Elles", "En", "Ensuite", "Est", "Et", "Il", "Ils", "Je",
    "La", "Le", "Les", "Leur", "Leurs", "Lors", "Ma", "Mais", "Merci", "Mes", "Mon", "Nos",
    "Notre", "Nous", "On", "Or", "Ou", "Par", "Pour", "Pourquoi", "Pourriez", "Pouvez", "Puis",
    "Quand", "Que", "Qui", "Sa", "Sans", "Selon", "Ses", "Si", "Son", "Sur", "Tous", "Un", "Une",
    "Veuillez", "Voici", "Vos", "Votre", "Vous", "À",
];
const ENGLISH_OPENERS: [&str; 54] = [
    "After", "All", "Also", "Although", "An", "And", "As", "At", "Because", "Before", "But", "By",
    "Do", "Does", "During", "For", "From", "He", "Her", "His", "How", "However", "If", "In", "Is",
    "It", "Its", "Many", "Most", "My", "No", "Not", "Now", "On", "Our", "She", "Since", "So",
    "Some", "That", "The", "Their", "Then", "There", "These", "They", "This", "Those", "To", "We",
    "What", "When", "While", "You",
];

/// Mots qui saluent celui qu'ils nomment : « Bonjour M. », pas « Julie M. ».
pub(crate) const GREETINGS: [&str; 8] = [
    "Bonjour", "Bonsoir", "Cher", "Merci", "Non", "Oui", "Salut", "revoir",
];

/// Mots devant lesquels une longue phrase se coupe sans se défaire. Ni « de »
/// ni « à », qu'un nombre précède ou suit (« deux millions de », « dix à »).
const FRENCH_LINKS: [&str; 25] = [
    "afin", "avant", "avec", "car", "comme", "contre", "dans", "depuis", "dont", "en", "et",
    "lorsque", "mais", "ou", "où", "par", "parce", "pendant", "pour", "quand", "que", "qui",
    "sans", "si", "sur",
];
const ENGLISH_LINKS: [&str; 25] = [
    "after", "and", "as", "at", "because", "before", "but", "by", "during", "for", "from", "if",
    "in", "on", "or", "since", "that", "when", "where", "which", "while", "who", "with", "without",
    "whose",
];

/// `word` est un nombre, ou en fait partie (« vingt-trois », « thousand »).
pub(crate) fn counts(word: &str, language: Language) -> bool {
    let first = word.split('-').next().unwrap_or_default();
    match language {
        Language::French => letters::counts(first),
        Language::English => numbers::english::counts(first),
        _ => false,
    }
}

/// `text` commence par une liaison ; pas celle d'un nombre (« vingt | et un »,
/// « two | and a half », « dix | pour cent »).
pub(crate) fn links(text: &str, language: Language) -> bool {
    let mut words = text.split(' ');
    let (first, second) = (words.next().unwrap_or_default(), words.next());
    let known: &[&str] = match language {
        Language::French => &FRENCH_LINKS,
        Language::English => &ENGLISH_LINKS,
        _ => &[],
    };
    let numbered = second.is_some_and(|word| match first {
        "et" => counts(word, language) || ["demi", "demie", "quart"].contains(&word),
        "and" => counts(word, language) || word == "a",
        "pour" => ["cent", "mille"].contains(&word),
        _ => false,
    });
    known.contains(&first) && !numbered
}

/// `word` fait corps avec la liaison par laquelle `after` commence (« plutôt |
/// que », « even | if »).
pub(crate) fn holds(word: &str, after: &str, language: Language) -> bool {
    let known: &[&str] = match language {
        Language::French => &[
            "ainsi", "alors", "bien", "même", "moins", "plutôt", "sauf", "tandis", "tel", "telle",
            "telles", "tels",
        ],
        Language::English => &["even", "rather", "such"],
        _ => &[],
    };
    known.contains(&word) && links(after, language)
}

/// `word` annonce ce qui le suit, sans s'arrêter là (« cette | année »).
pub(crate) fn announces(word: &str, language: Language) -> bool {
    let known: &[&str] = match language {
        Language::French => &[
            "cette",
            "chaque",
            "chez",
            "entre",
            "leur",
            "leurs",
            "notre",
            "quelques",
            "plusieurs",
            "sous",
            "vers",
            "votre",
        ],
        Language::English => &[
            "about", "between", "each", "every", "into", "more", "most", "over", "their", "these",
            "this", "those", "under", "very", "your",
        ],
        _ => &[],
    };
    known.contains(&word) || links(word, language)
}

/// `text` finit par un article ou une préposition : la phrase continue.
pub(crate) fn unfinished(text: &str, language: Language) -> bool {
    let known: &[&str] = match language {
        Language::French => &["au", "aux", "de", "des", "du", "la", "le", "les"],
        Language::English => &["an", "of", "the"],
        Language::German => &["am", "dem", "den", "der", "des", "im", "vom", "zum", "zur"],
        _ => &[],
    };
    text.rsplit(' ')
        .next()
        .is_some_and(|word| known.contains(&word))
}

/// `text` commence une phrase : « Elle est », « L'équipe » ; pas « Le Goff ».
pub(crate) fn a_sentence_opens(text: &str, language: Language) -> bool {
    let mut words = text.split_whitespace();
    let (first, second) = (words.next().unwrap_or_default(), words.next());
    let mut letters = first.chars().skip(1);
    // « L'équipe », « L'Europe », « D'abord », pas « J. D'Ormesson ».
    let elided = letters.next().is_some_and(|c| "'’".contains(c))
        && (first.starts_with('L') || letters.next().is_some_and(char::is_lowercase));
    let capital = first.starts_with(char::is_uppercase);
    language == Language::French && capital && elided
        || opens_a_sentence(first_word(first), language)
            && second.is_none_or(|word| !word.starts_with(char::is_uppercase))
}

/// `word`, une majuscule en tête, commence souvent une phrase : ce n'est pas
/// un nom propre.
pub(crate) fn opens_a_sentence(word: &str, language: Language) -> bool {
    let openers: &[&str] = match language {
        Language::German => &GERMAN_OPENERS,
        Language::Dutch => &DUTCH_OPENERS,
        Language::Spanish => &SPANISH_OPENERS,
        Language::Italian => &ITALIAN_OPENERS,
        Language::Portuguese => &PORTUGUESE_OPENERS,
        Language::French => &FRENCH_OPENERS,
        Language::English => &ENGLISH_OPENERS,
    };
    openers.contains(&word)
}

/// `after` commence par une majuscule, ou il n'y a plus rien : le point qui le
/// précède peut finir une phrase, même entre parenthèses (« etc.) La »).
/// « 5 mln. Euro » n'en commence pas une.
pub(crate) fn then_a_capital(after: &str) -> bool {
    let after = after.trim_start_matches([')', ']', '»', '”', '"']);
    let next = after.trim_start();
    let word = first_word(next);
    next.is_empty()
        || next.len() < after.len()
            && word.starts_with(char::is_uppercase)
            && !["Euro", "Dollari"].contains(&word)
            && !next.starts_with("US$")
            && !next.starts_with("R$")
}

/// Le point d'un abrégé, suivi de `after`, finit aussi la phrase, là où un nom
/// peut le suivre (« 5 Mio. Menschen »).
pub(crate) fn ends_sentence(after: &str, language: Language) -> bool {
    let nouns = matches!(language, Language::German | Language::Dutch);
    then_a_capital(after)
        && (!nouns || after.trim().is_empty() || opens_a_sentence(first_word(after), language))
}
