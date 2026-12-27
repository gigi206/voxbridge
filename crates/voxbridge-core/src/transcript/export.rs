//! Écrire une séance dans un fichier : sous-titres SubRip et WebVTT, texte
//! brut, Markdown.

use super::{Entry, Transcript, Voice, display_label, label_separator};
use crate::config::TranslatedView;
use crate::text::sentence_ends;

/// Durée d'un sous-titre (secondes) : au-delà, il se coupe entre ses phrases ;
/// une phrase plus brève que la seconde ne reste pas seule, elle ne se lirait
/// pas.
const CUE_MAX: f64 = 6.0;
const CUE_MIN: f64 = 1.0;

impl Transcript {
    /// Nom d'un segment dans un fichier exporté, dans la langue de
    /// l'interface ; avec son activité si une autre a écrit la même voix
    /// (`shared`, de [`Self::shared_voices`]).
    fn exported_label(&self, e: &Entry, shared: [bool; 2]) -> String {
        let label = display_label(&self.label(e), false);
        if shared[e.voice().index()] {
            format!("{label} ({})", e.track.activity().title())
        } else {
            label
        }
    }

    /// Par voix : plusieurs pistes l'ont écrite.
    pub(crate) fn shared_voices(&self) -> [bool; 2] {
        Voice::ALL.map(|voice| {
            let mut tracks = self
                .entries
                .iter()
                .filter(|e| e.voice() == voice)
                .map(|e| e.track);
            tracks
                .next()
                .is_some_and(|first| tracks.any(|s| s != first))
        })
    }

    /// Les répliques à écrire dans un fichier, parmi `entries` : ce qui se lit
    /// (`view`), chaque texte sur une ligne ; rien à lire, pas de réplique.
    fn said<'a>(
        &'a self,
        entries: impl IntoIterator<Item = &'a Entry> + 'a,
        view: TranslatedView,
    ) -> impl Iterator<Item = Said<'a>> + 'a {
        let shared = self.shared_voices();
        entries.into_iter().filter_map(move |entry| {
            let (text, below) = entry.reading(view)?;
            let text = one_line(text);
            let below = below.map(one_line).filter(|t| !t.is_empty());
            (!text.is_empty() || below.is_some()).then(|| Said {
                entry,
                who: self.exported_label(entry, shared),
                text,
                below,
            })
        })
    }

    /// Les sous-titres d'un fichier, dans l'ordre de leur début : un par
    /// segment, ou plusieurs s'il est long.
    fn cues(&self, view: TranslatedView) -> Vec<Cue> {
        let said = self.said(&self.entries, view);
        let mut cues: Vec<Cue> = said.flat_map(|said| said.cues()).collect();
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        cues
    }

    /// Sous-titres au format SubRip ; « Les deux » : la traduction sur une
    /// seconde ligne.
    pub fn to_srt(&self, view: TranslatedView) -> String {
        let cues = self.cues(view).into_iter().enumerate();
        cues.map(|(n, cue)| {
            format!(
                "{}\n{} --> {}\n{}{}{}\n\n",
                n + 1,
                srt_time(cue.start),
                srt_time(cue.end),
                cue.who,
                label_separator(),
                cue.lines
            )
        })
        .collect()
    }

    /// Les mêmes sous-titres au format WebVTT : le nom passe par la balise de
    /// voix.
    pub fn to_vtt(&self, view: TranslatedView) -> String {
        let mut out = String::from("WEBVTT\n\n");
        for cue in self.cues(view) {
            out.push_str(&format!(
                "{} --> {}\n<v {}>{}\n\n",
                vtt_time(cue.start),
                vtt_time(cue.end),
                vtt_escaped(&cue.who),
                vtt_escaped(&cue.lines)
            ));
        }
        out
    }

    /// Texte brut : une ligne par phrase, heure de la session en tête ;
    /// « Les deux » : la traduction dessous, en retrait.
    pub fn to_text(&self, view: TranslatedView) -> String {
        let phrases = self.phrases();
        self.said(phrases.iter(), view)
            .map(|said| {
                let head = format!(
                    "[{}] {}{}{}",
                    clock(said.entry.at()),
                    said.who,
                    label_separator(),
                    said.text
                );
                let below = said
                    .below
                    .map_or_else(String::new, |t| format!("    {t}\n"));
                format!("{}\n{below}", head.trim_end())
            })
            .collect()
    }

    /// Comme [`Self::to_text`], en liste Markdown.
    pub fn to_markdown(&self, view: TranslatedView) -> String {
        let phrases = self.phrases();
        self.said(phrases.iter(), view)
            .map(|said| {
                let head = format!(
                    "- **[{}] {}**{}{}",
                    clock(said.entry.at()),
                    markdown_escaped(&said.who),
                    label_separator(),
                    markdown_escaped(&said.text)
                );
                // En italique : la ligne ne peut pas être lue comme un titre
                // ou une liste.
                let below = said.below.map_or_else(String::new, |t| {
                    format!("    - *{}*\n", markdown_escaped(&t))
                });
                format!("{}\n{below}", head.trim_end())
            })
            .collect()
    }
}

/// Une réplique telle qu'elle s'écrit dans un fichier.
struct Said<'a> {
    entry: &'a Entry,
    who: String,
    text: String,
    /// « Les deux » : ce qui s'écrit dessous.
    below: Option<String>,
}

/// Un sous-titre : ses bornes (horloge de la session), qui parle, ses lignes.
struct Cue {
    start: f64,
    end: f64,
    who: String,
    lines: String,
}

impl Said<'_> {
    /// Début et fin de la réplique : ceux de la parole, sinon estimés à
    /// l'arrivée du texte ; au moins une demi-seconde.
    fn span(&self) -> (f64, f64) {
        let e = self.entry;
        let start = e.start.unwrap_or((e.arrived - 2.0).max(0.0));
        (start, e.end.unwrap_or(e.arrived).max(start + 0.5))
    }

    /// Ses sous-titres.
    fn cues(&self) -> Vec<Cue> {
        let texts = [Some(self.text.as_str()), self.below.as_deref()];
        cut_cues(self.span(), texts.into_iter().flatten())
            .into_iter()
            .map(|(start, end, lines)| Cue {
                start,
                end,
                who: self.who.clone(),
                lines,
            })
            .collect()
    }
}

/// Les sous-titres (début, fin, lignes) de ce qui est dit de `start` à `end` :
/// un seul, sauf si c'est long ; coupé alors entre ses phrases, l'heure au
/// prorata du texte. Deux textes (« Les deux ») : seulement s'ils vont phrase à
/// phrase, sinon ils se décaleraient.
pub fn cut_cues<'a>(
    (start, end): (f64, f64),
    texts: impl IntoIterator<Item = &'a str>,
) -> Vec<(f64, f64, String)> {
    let texts: Vec<(&str, Vec<usize>)> = texts
        .into_iter()
        .filter(|t| !t.is_empty())
        .map(|t| (t, sentence_bounds(t)))
        .collect();
    let Some((timed, bounds)) = texts.first() else {
        return Vec::new();
    };
    let sentences = bounds.len() - 1;
    // Heure du début de la phrase `n` (ou de la fin de la dernière).
    let chars = |text: &str| text.chars().count() as f64;
    let at = |n: usize| start + (end - start) * chars(&timed[..bounds[n]]) / chars(timed);
    let side_by_side = texts.iter().all(|(_, b)| b.len() == bounds.len());
    let cuts = if end - start > CUE_MAX && side_by_side {
        let times: Vec<f64> = (0..=sentences).map(at).collect();
        cue_cuts(&times)
    } else {
        vec![0, sentences]
    };
    cuts.windows(2)
        .map(|cut| {
            let line = |(text, b): &(&str, Vec<usize>)| {
                // Tout le texte, même si ses phrases ne vont pas avec
                // celles de l'autre.
                let to = if cut[1] == sentences {
                    text.len()
                } else {
                    b[cut[1]]
                };
                text[b[cut[0]]..to].trim().to_owned()
            };
            let lines: Vec<String> = texts.iter().map(line).collect();
            (at(cut[0]), at(cut[1]), lines.join("\n"))
        })
        .collect()
}

/// Où commence chaque phrase du texte (octets), et sa longueur à la fin.
fn sentence_bounds(text: &str) -> Vec<usize> {
    let whole = text.trim_end().len();
    let ends = sentence_ends(text).into_iter().filter(|&end| end < whole);
    std::iter::once(0).chain(ends).chain([text.len()]).collect()
}

/// Où couper des phrases qui se suivent (`times` : le début de chacune, puis
/// la fin de la dernière) : autant de phrases par sous-titre que [`CUE_MAX`]
/// en laisse tenir.
fn cue_cuts(times: &[f64]) -> Vec<usize> {
    let last = times.len() - 1;
    let mut cuts = vec![0];
    for n in 1..last {
        let begun = times[cuts[cuts.len() - 1]];
        let (this, next) = (times[n] - begun, times[n + 1] - times[n]);
        if this + next > CUE_MAX && this >= CUE_MIN && next >= CUE_MIN {
            cuts.push(n);
        }
    }
    cuts.push(last);
    cuts
}

/// Texte d'un sous-titre WebVTT : ce qui ouvrirait une balise, et « --> »,
/// s'écrivent en références.
fn vtt_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Texte pris tel quel dans un document Markdown.
pub(crate) fn markdown_escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Une réplique tient sur une ligne : un retour à la ligne la couperait, et
/// une ligne vide couperait le fichier de sous-titres.
pub(super) fn one_line(text: &str) -> String {
    let lines: Vec<&str> = text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join(" ")
}

/// Heure d'un fichier SubRip : 00:01:23,456.
pub fn srt_time(t: f64) -> String {
    cue_time(t, ',')
}

/// Heure d'un fichier WebVTT : 00:01:23.456.
fn vtt_time(t: f64) -> String {
    cue_time(t, '.')
}

fn cue_time(t: f64, mark: char) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}{mark}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Heure de la séance : 00:01:23.
pub fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fin, original};
    use super::*;
    use crate::stt::SttEvent;
    use crate::transcript::Track;

    #[test]
    fn exports_srt_and_text() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Salut.", 0.5, 1.25), 2.0);
        t.apply(Voice::Me, &fin(0, "", 1.5, 1.6), 2.0);
        t.apply(
            Voice::Me,
            &SttEvent::Final {
                id: 1,
                text: "Oui.".into(),
                start: None,
                end: None,
                provisional: false,
            },
            3_725.5,
        );
        assert_eq!(
            t.to_srt(TranslatedView::Translated),
            "1\n00:00:00,500 --> 00:00:01,250\nInterlocuteur : Salut.\n\n\
             2\n01:02:03,500 --> 01:02:05,500\nMoi : Oui.\n\n"
        );
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur : Salut.\n[01:02:05] Moi : Oui.\n"
        );
    }

    /// « Les deux » : ce qui est dit, sa traduction dessous ; une traduction
    /// sans texte à elle (couverte) garde sa ligne, un texte déjà dans la
    /// bonne langue ne s'écrit qu'une fois.
    #[test]
    fn both_texts_are_exported_together() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Bonjour.", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Hello."), 2.0);
        t.apply(
            Voice::Them,
            &fin(1, "Je voulais faire le point.", 5.0, 6.0),
            7.0,
        );
        t.apply(
            Voice::Them,
            &original(1, "I wanted to check in. How are you?"),
            7.0,
        );
        t.apply(Voice::Them, &fin(2, "Ça va ?", 6.0, 7.0), 8.0);
        t.apply(Voice::Them, &original(2, ""), 8.0);
        t.apply(Voice::Them, &fin(3, "Merci.", 9.0, 9.5), 10.0);
        t.apply(Voice::Them, &original(3, "merci"), 10.0);
        assert_eq!(
            t.to_text(TranslatedView::Both),
            "[00:00:00] Interlocuteur : Hello.\n    Bonjour.\n\
             [00:00:05] Interlocuteur : I wanted to check in. How are you?\n    \
             Je voulais faire le point.\n\
             [00:00:06] Interlocuteur :\n    Ça va ?\n\
             [00:00:09] Interlocuteur : Merci.\n"
        );
        let srt = t.to_srt(TranslatedView::Both);
        assert!(
            srt.contains("Interlocuteur : Hello.\nBonjour.\n\n"),
            "{srt}"
        );
        assert!(srt.contains("Interlocuteur : Ça va ?\n\n4\n"), "{srt}");
        assert!(srt.contains("Interlocuteur : Merci.\n\n"), "{srt}");
    }

    /// WebVTT : l'en-tête, l'heure à point, le nom dans la balise de voix,
    /// et rien qui ouvre une balise ou finisse une réplique.
    #[test]
    fn webvtt_names_the_voice_and_escapes_what_it_would_read() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Si a < b & b > c --> fin.", 61.5, 63.0),
            64.0,
        );
        t.apply(Voice::Them, &original(0, "If a < b."), 64.0);
        t.apply(Voice::Them, &fin(1, "Avant.", 2.0, 3.0), 65.0);
        assert_eq!(
            t.to_vtt(TranslatedView::Both),
            "WEBVTT\n\n\
             00:00:02.000 --> 00:00:03.000\n<v Interlocuteur>Avant.\n\n\
             00:01:01.500 --> 00:01:03.000\n<v Interlocuteur>If a &lt; b.\n\
             Si a &lt; b &amp; b &gt; c --&gt; fin.\n\n"
        );
    }

    /// Markdown : une phrase par puce, la traduction dessous, et le texte
    /// pris tel quel.
    #[test]
    fn markdown_keeps_each_sentence_apart_and_literal() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Le fichier a_b *ici* [1].", 5.0, 6.0),
            7.0,
        );
        t.apply(Voice::Them, &original(0, "# The file."), 7.0);
        assert_eq!(
            t.to_markdown(TranslatedView::Both),
            "- **[00:00:05] Interlocuteur** : # The file.\n    \
             - *Le fichier a\\_b \\*ici\\* \\[1\\].*\n"
        );
    }

    /// Une réplique longue fait plusieurs sous-titres qui se suivent, dans
    /// ses bornes ; courte, un seul.
    #[test]
    fn a_long_turn_makes_several_cues() {
        let text = "Une phrase de trente signes ok. Une phrase de trente signes ok. \
                    Oui. Une phrase de trente signes ok.";
        let srt = |end: f64, view, below: Option<&str>| {
            let mut t = Transcript::default();
            t.apply(Voice::Them, &fin(0, text, 10.0, 10.0 + end), 40.0);
            if let Some(below) = below {
                t.apply(Voice::Them, &original(0, below), 40.0);
            }
            t.to_srt(view)
        };
        let translated = TranslatedView::Translated;
        assert_eq!(srt(6.0, translated, None).matches("-->").count(), 1);
        // Quatre phrases en douze secondes : trois de près de quatre, et
        // « Oui. », trop bref pour rester seul.
        let cut = srt(12.0, translated, None);
        assert_eq!(
            cut,
            "1\n00:00:10,000 --> 00:00:13,720\nInterlocuteur : Une phrase de trente signes ok.\n\n\
             2\n00:00:13,720 --> 00:00:18,160\nInterlocuteur : Une phrase de trente signes ok. Oui.\n\n\
             3\n00:00:18,160 --> 00:00:22,000\nInterlocuteur : Une phrase de trente signes ok.\n\n"
        );
        // Les deux textes : coupés ensemble, ou pas du tout.
        let both = srt(
            12.0,
            TranslatedView::Both,
            Some("One. Two is longer than the first. Yes. Four is as long as two."),
        );
        assert!(
            both.contains("One. Two is longer than the first. Yes.\nUne phrase"),
            "{both}"
        );
        assert!(
            both.contains("Interlocuteur : Four is as long as two.\nUne phrase"),
            "{both}"
        );
        let apart = srt(12.0, TranslatedView::Both, Some("One. Two."));
        assert_eq!(apart.matches("-->").count(), 1, "{apart}");
        assert!(apart.contains(&format!("One. Two.\n{text}\n")), "{apart}");
    }

    /// Un texte à plusieurs lignes ne coupe ni le fichier de sous-titres ni
    /// la ligne du texte.
    #[test]
    fn line_breaks_never_split_an_exported_line() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Oui.\n\nVoilà.\r\n", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Yes.\nThere."), 2.0);
        assert_eq!(
            t.to_srt(TranslatedView::Both),
            "1\n00:00:00,500 --> 00:00:01,000\nInterlocuteur : Yes. There.\nOui. Voilà.\n\n"
        );
        assert_eq!(
            t.to_text(TranslatedView::Both),
            "[00:00:00] Interlocuteur : Yes. There.\n    Oui. Voilà.\n"
        );
    }

    #[test]
    fn session_clock_is_hours_minutes_seconds() {
        assert_eq!(clock(83.7), "00:01:23");
        assert_eq!(clock(3725.0), "01:02:05");
        assert_eq!(clock(-1.0), "00:00:00");
    }

    #[test]
    fn exports_name_the_track_only_when_two_write_the_same_voice() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Salut.", 0.5, 1.0), 2.0);
        t.apply(Track::Flow(Voice::Me), &fin(0, "Hi.", 1.5, 2.0), 3.0);
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur : Salut.\n[00:00:01] Moi : Hi.\n"
        );
        t.apply(Track::Flow(Voice::Them), &fin(0, "Hello.", 2.5, 3.0), 4.0);
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur (Conversation) : Salut.\n\
             [00:00:01] Moi : Hi.\n\
             [00:00:02] Interlocuteur (Traduire une appli) : Hello.\n"
        );
        assert!(
            t.to_srt(TranslatedView::Translated)
                .contains("Interlocuteur (Traduire une appli) : Hello.")
        );
    }
}
