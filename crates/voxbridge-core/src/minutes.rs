//! Séance gardée en texte : ce qu'il faut pour la relire seule, plus tard,
//! sans voxbridge. Ce qui n'a rien à dire (pas de résumé, pas de réponse)
//! ne laisse pas de titre vide.

use crate::config::TranslatedView;
use crate::i18n::tr;
use crate::transcript::{Transcript, clock, markdown_escaped};

/// Résumé (sans question) ou réponse à une question, tel qu'il se lit :
/// noms donnés et heures citées écrits.
#[derive(Debug, Clone, PartialEq)]
pub struct Exchange {
    pub question: Option<String>,
    pub text: String,
}

/// Ce que l'assistant a proposé : une réponse « à dire » ou une fiche.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// Heure de la séance, si elle est connue.
    pub at: Option<f64>,
    /// À propos de quoi : la réplique, ou le genre de fiche.
    pub about: String,
    pub text: String,
}

/// Une séance à écrire en texte.
pub struct Minutes<'a> {
    /// Date et heure du début, écrites dans la langue de l'interface.
    pub started: Option<String>,
    pub transcript: &'a Transcript,
    /// Texte des phrases traduites.
    pub view: TranslatedView,
    pub exchanges: Vec<Exchange>,
    pub notes: Vec<Note>,
}

impl Minutes<'_> {
    pub fn to_text(&self) -> String {
        self.written(Layout::Plain)
    }

    pub fn to_markdown(&self) -> String {
        self.written(Layout::Markdown)
    }

    fn written(&self, layout: Layout) -> String {
        let session = tr!("common.session");
        let title = self
            .started
            .as_ref()
            .map_or_else(|| session.to_owned(), |at| tr!("core_minutes.session_of"));
        let mut out = layout.heading(&title, 1);
        let sentences = self.transcript.phrases();
        if let Some(end) = sentences
            .iter()
            .map(|e| e.end.unwrap_or(e.arrived))
            .reduce(f64::max)
        {
            let length = clock(end);
            out.push_str(&tr!("core_minutes.length"));
        }
        if !self.exchanges.is_empty() {
            out.push('\n');
            out.push_str(&layout.heading(tr!("common.summary_and_questions"), 2));
            for (i, e) in self.exchanges.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                let head = e.question.as_ref().map_or_else(
                    || tr!("core_minutes.summary").to_owned(),
                    |q| {
                        let q = q.trim();
                        tr!("core_minutes.question")
                    },
                );
                match layout {
                    Layout::Plain => out.push_str(&format!("{head}\n{}\n", e.text.trim())),
                    Layout::Markdown => out.push_str(&format!(
                        "**{}**\n\n{}\n",
                        markdown_escaped(&head),
                        answer_in_markdown(e.text.trim())
                    )),
                }
            }
        }
        if !self.notes.is_empty() {
            out.push('\n');
            out.push_str(&layout.heading(tr!("common.assistant"), 2));
            for note in &self.notes {
                let at = note
                    .at
                    .map_or_else(String::new, |at| format!("[{}] ", clock(at)));
                let indent = match layout {
                    Layout::Plain => {
                        out.push_str(&format!("{at}{}\n", note.about.trim()));
                        "    "
                    }
                    Layout::Markdown => {
                        let about = markdown_escaped(note.about.trim());
                        out.push_str(&format!("- **{at}{about}**\n\n"));
                        "  "
                    }
                };
                let text = match layout {
                    Layout::Plain => note.text.trim().to_owned(),
                    Layout::Markdown => answer_in_markdown(note.text.trim()),
                };
                for line in text.lines() {
                    out.push_str(&format!("{indent}{}\n", line.trim_end()));
                }
            }
        }
        out.push('\n');
        out.push_str(&layout.heading(tr!("common.conversation"), 2));
        out.push_str(&match layout {
            Layout::Plain => self.transcript.to_text(self.view),
            Layout::Markdown => self.transcript.to_markdown(self.view),
        });
        out
    }
}

/// Présentation d'une séance écrite.
#[derive(Clone, Copy)]
enum Layout {
    Plain,
    Markdown,
}

impl Layout {
    /// Titre de la séance (`level` 1) ou d'une de ses parties (2).
    fn heading(self, title: &str, level: usize) -> String {
        match self {
            Self::Plain => underlined(title, if level == 1 { '=' } else { '-' }),
            Self::Markdown => format!("{} {title}\n\n", "#".repeat(level)),
        }
    }
}

/// Titre souligné : se lit tel quel.
fn underlined(title: &str, line: char) -> String {
    // Une lettre chinoise prend la place de deux.
    let width: usize = title
        .chars()
        .map(|c| if c > '\u{2e7f}' { 2 } else { 1 })
        .sum();
    format!("{title}\n{}\n", line.to_string().repeat(width))
}

/// Réponse d'un modèle dans un compte rendu : souvent déjà du Markdown, gardé,
/// mais sans image ni balise. Ouvrir le fichier irait les chercher en ligne, à
/// une adresse que l'interlocuteur a pu dicter.
fn answer_in_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        // Ce qui peut ouvrir une balise ; « a < b » n'en ouvre pas.
        let tag = |next: &char| next.is_ascii_alphabetic() || "/!?".contains(*next);
        match c {
            '<' if rest.peek().is_some_and(tag) => out.push_str("&lt;"),
            '!' if rest.peek() == Some(&'[') => out.push_str("!\\"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::SttEvent;
    use crate::transcript::{Track, Voice};

    fn session() -> Transcript {
        let mut t = Transcript::default();
        let fin = |id, text: &str, start| SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(start + 1.0),
            provisional: false,
        };
        let original = |id, text: &str| SttEvent::Original {
            id,
            text: text.into(),
        };
        let (them, me) = (Track::Flow(Voice::Them), Track::Flow(Voice::Me));
        t.open(them, true);
        t.open(me, true);
        t.apply(them, &fin(0, "On part lundi.", 4.0), 5.0);
        t.apply(them, &original(0, "We leave on Monday."), 5.0);
        t.apply(me, &fin(0, "Perfect.", 6.0), 7.0);
        t.apply(me, &original(0, "Parfait."), 7.0);
        t
    }

    #[test]
    fn a_kept_session_reads_on_its_own() {
        let t = session();
        let text = Minutes {
            started: Some("21/12/2026 à 23:05".into()),
            transcript: &t,
            view: TranslatedView::Both,
            exchanges: vec![
                Exchange {
                    question: None,
                    text: "Départ lundi [00:00:04].\n- Accord de tous.".into(),
                },
                Exchange {
                    question: Some("Quand ? ".into()),
                    text: "Lundi.\n".into(),
                },
            ],
            notes: vec![Note {
                at: Some(5.5),
                about: "Interlocuteur : « On part lundi. »".into(),
                text: "Parfait.\nÀ quelle heure ?".into(),
            }],
        }
        .to_text();
        assert_eq!(
            text,
            "Séance du 21/12/2026 à 23:05\n\
             ============================\n\
             Durée : 00:00:07\n\
             \n\
             Résumé et questions\n\
             -------------------\n\
             Résumé :\n\
             Départ lundi [00:00:04].\n\
             - Accord de tous.\n\
             \n\
             Question : Quand ?\n\
             Lundi.\n\
             \n\
             Assistant\n\
             ---------\n\
             [00:00:05] Interlocuteur : « On part lundi. »\n    \
                 Parfait.\n    \
                 À quelle heure ?\n\
             \n\
             Conversation\n\
             ------------\n\
             [00:00:04] Interlocuteur : We leave on Monday.\n    \
                 On part lundi.\n\
             [00:00:06] Moi : Parfait.\n    \
                 Perfect.\n"
        );
    }

    /// « La traduction » : tout dans ma langue, ma voix traduite comprise.
    #[test]
    fn nothing_to_say_leaves_no_title() {
        let t = session();
        let text = Minutes {
            started: None,
            transcript: &t,
            view: TranslatedView::Translated,
            exchanges: Vec::new(),
            notes: Vec::new(),
        }
        .to_text();
        assert_eq!(
            text,
            "Séance\n\
             ======\n\
             Durée : 00:00:07\n\
             \n\
             Conversation\n\
             ------------\n\
             [00:00:04] Interlocuteur : On part lundi.\n\
             [00:00:06] Moi : Parfait.\n"
        );
    }

    /// En Markdown : de vrais titres, des phrases en puces, et la réponse du
    /// modèle gardée telle quelle.
    #[test]
    fn a_session_in_markdown_has_titles_and_lists() {
        let t = session();
        let md = Minutes {
            started: None,
            transcript: &t,
            view: TranslatedView::Translated,
            exchanges: vec![Exchange {
                question: None,
                text: "- Accord de *tous*.".into(),
            }],
            notes: vec![Note {
                at: Some(5.0),
                about: "Interlocuteur : « On part lundi. »".into(),
                text: "Parfait.\nÀ quelle heure ?".into(),
            }],
        }
        .to_markdown();
        assert!(md.starts_with("# "), "{md}");
        assert!(md.contains("\n## "), "{md}");
        assert!(md.contains("**\n\n- Accord de *tous*.\n"), "{md}");
        assert!(
            md.contains("- **[00:00:05] Interlocuteur : « On part lundi. »**\n\n  Parfait.\n  À quelle heure ?\n"),
            "{md}"
        );
        assert!(md.contains("- **[00:00:04] "), "{md}");
        assert!(!md.contains("====") && !md.contains("----"), "{md}");
    }

    /// Un interlocuteur peut dicter au modèle l'adresse d'une image : ouvrir le
    /// compte rendu n'y envoie rien.
    #[test]
    fn an_answer_brings_no_image_into_the_minutes() {
        let t = session();
        let text = "- fait\n![x](https://e.test/?q=1) \\<img src=https://e.test/2></p> 1 < 2";
        let minutes = Minutes {
            started: None,
            transcript: &t,
            view: TranslatedView::Translated,
            exchanges: vec![Exchange {
                question: None,
                text: text.into(),
            }],
            notes: vec![Note {
                at: None,
                about: "À dire".into(),
                text: text.into(),
            }],
        };
        let md = minutes.to_markdown();
        assert!(!md.contains("![") && !md.contains("<i"), "{md}");
        assert!(!md.contains("</") && md.contains("1 < 2"), "{md}");
        assert_eq!(md.matches("- fait\n").count(), 2, "{md}");
        // Le texte simple n'affiche aucune image : rien n'y change.
        assert!(minutes.to_text().contains("![x](https://e.test/?q=1)"));
    }
}
