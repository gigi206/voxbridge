//! Reconnaissance vocale (dictée, sous-titres) : événements communs aux
//! moteurs (Gemini en direct, Nemotron, Cohere) et mise en forme du texte.

use crate::config::Lang;
use crate::text::{bare_end, capitalized, join, terminal};

/// Fréquence de l'audio donné aux moteurs de reconnaissance (mono).
pub const STT_RATE: u32 = 16_000;

/// Ce que produit un moteur. Chaque segment (énoncé) porte un identifiant :
/// l'interface remplace le texte d'un segment quand un nouvel événement du
/// même `id` arrive.
#[derive(Debug, Clone, PartialEq)]
pub enum SttEvent {
    /// Texte provisoire du segment en cours (Gemini révise ses partiels).
    Partial { id: u64, text: String },
    /// Texte d'un segment terminé, bornes en secondes depuis le début du
    /// flux si elles sont connues. `provisional` : un texte plus juste suivra
    /// sous le même `id` (Cohere local : Nano, puis 2B).
    Final {
        id: u64,
        text: String,
        start: Option<f64>,
        end: Option<f64>,
        provisional: bool,
    },
    /// Sous-titres traduits : texte d'origine du segment traduit `id` (vide :
    /// couvert par celui du segment précédent). Suit son `Final`.
    Original { id: u64, text: String },
    /// Sous-titres traduits : texte d'origine de la phrase en cours (vide :
    /// aucune) ; `id` : son segment, s'il est connu (texte d'origine et
    /// traduction arrivant ensemble, celui de Gemini ne l'est pas).
    OriginalPartial { id: Option<u64>, text: String },
    /// Information (reconnexion, rotation de session).
    Notice(String),
    /// Le moteur s'est arrêté sur une erreur (ou un énoncé de dictée a échoué).
    Failed(String),
}

impl SttEvent {
    /// Segment dont parle l'événement, s'il est connu.
    pub fn id(&self) -> Option<u64> {
        match self {
            Self::Partial { id, .. } | Self::Final { id, .. } | Self::Original { id, .. } => {
                Some(*id)
            }
            Self::OriginalPartial { id, .. } => *id,
            Self::Notice(_) | Self::Failed(_) => None,
        }
    }

    /// Phrase provisoire telle qu'elle vaut si aucun texte plus juste ne vient.
    pub fn confirmed(&self) -> Option<Self> {
        let Self::Final {
            id,
            text,
            start,
            end,
            provisional: true,
        } = self
        else {
            return None;
        };
        Some(Self::Final {
            id: *id,
            text: text.clone(),
            start: *start,
            end: *end,
            provisional: false,
        })
    }

    /// Texte laissé tel quel dans une voie à traduire : il est aussi son
    /// propre original, pour que la vue « L'original » le montre comme les
    /// autres et que celui de la phrase d'avant ne reste pas à l'écran.
    pub fn untranslated(self) -> Vec<Self> {
        let originals = match &self {
            Self::Partial { id, text } => vec![Self::OriginalPartial {
                id: Some(*id),
                text: text.clone(),
            }],
            Self::Final { id, text, .. } => vec![
                Self::Original {
                    id: *id,
                    text: text.clone(),
                },
                Self::OriginalPartial {
                    id: Some(*id),
                    text: String::new(),
                },
            ],
            _ => Vec::new(),
        };
        std::iter::once(self).chain(originals).collect()
    }
}

/// Texte prêt à taper ou à afficher : sauts de ligne (mode SMART de Gemini)
/// remplacés par une espace (sinon Entrée enverrait un message de chat),
/// espaces regroupées, espace remise entre deux phrases collées par Gemini
/// (« ridicule.Mais » : minuscule, `. ? !`, puis majuscule).
pub fn dictation_text(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = joined.chars().collect();
    let mut out = String::with_capacity(joined.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        out.push(c);
        let glued = matches!(c, '.' | '?' | '!')
            && i > 0
            && chars[i - 1].is_lowercase()
            && chars.get(i + 1).is_some_and(|n| n.is_uppercase());
        if glued {
            out.push(' ');
        }
    }
    out
}

/// Recolle des morceaux d'un même énoncé transcrits séparément (voir
/// [`join`]) : majuscule au début d'un morceau qui suit une fin de phrase,
/// minuscule sinon (Cohere met une majuscule en tête de chaque morceau, ou
/// parfois aucune) ; en allemand (`lang`), où les noms en ont une, les
/// majuscules restent.
pub fn join_segments<S: AsRef<str>>(parts: &[S], lang: &str) -> String {
    let mut out = String::new();
    for part in parts {
        let mut part = dictation_text(part.as_ref());
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            // La ponctuation seule : après « le plan B. » la phrase est finie,
            // et après une initiale ou « Dr. » vient un nom propre, qui garde
            // de toute façon sa majuscule.
            if bare_end(&out).ends_with(terminal) {
                part = capitalized(&part);
            } else if Lang::new(lang).primary() != "de" {
                part = lowercase_first_word(&part);
            }
        }
        out = join(&out, &part);
    }
    out
}

/// Minuscule à la première lettre d'un mot en « Majuscule initiale » ; un
/// sigle (« ONU »), un mot d'une lettre (« À ») et le « I » anglais et ses
/// contractions (« I'm ») sont laissés tels quels.
fn lowercase_first_word(text: &str) -> String {
    let word = text.split_whitespace().next().unwrap_or_default();
    let mut letters = word.chars().filter(|c| c.is_alphabetic());
    let capitalized = matches!(
        (letters.next(), letters.next()),
        (Some(a), Some(b)) if a.is_uppercase() && b.is_lowercase()
    );
    if !capitalized || word.starts_with("I'") || word.starts_with("I’") {
        return text.to_owned();
    }
    let mut chars = text.chars();
    let first = chars.next().expect("mot non vide");
    first.to_lowercase().chain(chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_text_has_no_line_breaks() {
        assert_eq!(
            dictation_text("Il est midi.\n\nL'Angélus sonne.  \n"),
            "Il est midi. L'Angélus sonne."
        );
        assert_eq!(dictation_text(" \n "), "");
        assert_eq!(
            dictation_text("rien n'est plus ridicule.Mais le père ? Oui.Non"),
            "rien n'est plus ridicule. Mais le père ? Oui. Non"
        );
        // Sigles et nombres intacts.
        assert_eq!(dictation_text("U.S.A. et 1,5.Fin"), "U.S.A. et 1,5.Fin");
    }

    #[test]
    fn segments_are_joined_with_sentence_aware_case() {
        assert_eq!(
            join_segments(
                &[
                    "Les filles, de leur côté,",
                    "Furent enveloppées.",
                    "il est midi"
                ],
                "fr"
            ),
            "Les filles, de leur côté, furent enveloppées. Il est midi"
        );
        assert_eq!(
            join_segments(&["Ça va ?", "écoute"], "fr"),
            "Ça va ? Écoute"
        );
        // Sigle et mot d'une lettre gardent leur majuscule ; morceaux vides ignorés.
        assert_eq!(
            join_segments(&["Rendez-vous à", "", "ONU demain", "À bientôt"], "fr"),
            "Rendez-vous à ONU demain À bientôt"
        );
        assert_eq!(join_segments::<&str>(&[], "fr"), "");
        // Une lettre seule peut finir la phrase ; un nom propre reste tel.
        assert_eq!(
            join_segments(&["Je choisis le plan B.", "Ensuite on verra."], "fr"),
            "Je choisis le plan B. Ensuite on verra."
        );
        assert_eq!(
            join_segments(&["J'ai vu le Dr.", "Martin"], "fr"),
            "J'ai vu le Dr. Martin"
        );
    }

    /// Ni espace ajoutée en japonais ou chinois, ni minuscule au « I » anglais
    /// ou aux noms allemands.
    #[test]
    fn segments_are_joined_as_the_language_writes() {
        assert_eq!(
            join_segments(&["こんにちは。", "今日は"], "ja"),
            "こんにちは。今日は"
        );
        assert_eq!(join_segments(&["今天天气", "很好"], "zh"), "今天天气很好");
        assert_eq!(
            join_segments(&["and then", "I'm done", "And now"], "en"),
            "and then I'm done and now"
        );
        assert_eq!(
            join_segments(&["Er nimmt den", "Zug"], "de-DE"),
            "Er nimmt den Zug"
        );
    }
}
