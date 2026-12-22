//! Séance gardée en texte : ce qu'il faut pour la relire seule, plus tard,
//! sans voxbridge. Ce qui n'a rien à dire (pas de résumé, pas de réponse)
//! ne laisse pas de titre vide.

use crate::config::TranslatedView;
use crate::i18n::tr;
use crate::transcript::{Transcript, clock};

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
        let session = tr!("Séance", "Session", "会话");
        let title = self.started.as_ref().map_or_else(
            || session.to_owned(),
            |at| {
                tr!(
                    format!("Séance du {at}"),
                    format!("Session of {at}"),
                    format!("{at} 的会话"),
                )
            },
        );
        let mut out = heading(&title, '=');
        let sentences = self.transcript.phrases();
        if let Some(end) = sentences
            .iter()
            .map(|e| e.end.unwrap_or(e.arrived))
            .reduce(f64::max)
        {
            let length = clock(end);
            out.push_str(&tr!(
                format!("Durée : {length}\n"),
                format!("Length: {length}\n"),
                format!("时长：{length}\n"),
            ));
        }
        if !self.exchanges.is_empty() {
            out.push('\n');
            out.push_str(&heading(
                tr!("Résumé et questions", "Summary and questions", "摘要与提问"),
                '-',
            ));
            for (i, e) in self.exchanges.iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                let head = e.question.as_ref().map_or_else(
                    || tr!("Résumé :", "Summary:", "摘要：").to_owned(),
                    |q| {
                        let q = q.trim();
                        tr!(
                            format!("Question : {q}"),
                            format!("Question: {q}"),
                            format!("提问：{q}"),
                        )
                    },
                );
                out.push_str(&head);
                out.push('\n');
                out.push_str(e.text.trim());
                out.push('\n');
            }
        }
        if !self.notes.is_empty() {
            out.push('\n');
            out.push_str(&heading(tr!("Assistant", "Assistant", "助手"), '-'));
            for note in &self.notes {
                if let Some(at) = note.at {
                    out.push_str(&format!("[{}] ", clock(at)));
                }
                out.push_str(&format!("{}\n", note.about.trim()));
                for line in note.text.trim().lines() {
                    out.push_str(&format!("    {}\n", line.trim_end()));
                }
            }
        }
        out.push('\n');
        out.push_str(&heading(tr!("Conversation", "Conversation", "对话"), '-'));
        out.push_str(&self.transcript.to_text(self.view));
        out
    }
}

/// Titre souligné : se lit tel quel, et reste un titre en Markdown.
fn heading(title: &str, line: char) -> String {
    // Une lettre chinoise prend la place de deux.
    let width: usize = title
        .chars()
        .map(|c| if c > '\u{2e7f}' { 2 } else { 1 })
        .sum();
    format!("{title}\n{}\n", line.to_string().repeat(width))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::SttEvent;
    use crate::transcript::{Track, Voice};

    fn session() -> Transcript {
        let mut t = Transcript::new();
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
}
