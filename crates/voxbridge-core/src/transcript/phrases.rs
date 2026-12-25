//! Réunir les segments d'un moteur en phrases à lire.

use super::{Entry, Speaker};
use crate::text::{bare_end, ends_sentence, join, sentence_ends};

/// Une phrase coupée par une pause continue si la même personne reprend dans
/// ce délai, jusqu'à cette longueur (caractères).
const RESUME_GAP: f64 = 2.0;
const PHRASE_MAX: usize = 400;

/// Phrase finie : point, point d'exclamation ou d'interrogation, mais pas des
/// points de suspension (hésitation, ou phrase coupée).
fn finished(text: &str) -> bool {
    // Des points de suspension : la phrase continue.
    let bare = bare_end(text);
    ends_sentence(bare) && !bare.ends_with("..") && !bare.ends_with('…')
}

/// Deux morceaux d'une parole coupée sans pause se touchent à ce délai près.
const CUT_GAP: f64 = 0.15;
/// Mots répétés cherchés de part et d'autre d'une coupe.
const REPEATED_WORDS: usize = 4;

/// Longueur de `last` sans les mots par lesquels `next` recommence ; rien s'il
/// n'y en a pas, ou si `last` n'a que ceux-là.
fn repeated(last: &str, next: &str) -> Option<usize> {
    let word = |w: &str| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let words = |text: &str| -> Vec<(usize, String)> {
        text.split_whitespace()
            .map(|w| (w.as_ptr() as usize - text.as_ptr() as usize, word(w)))
            .filter(|(_, w)| !w.is_empty())
            .collect()
    };
    let (last_words, next_words) = (words(last), words(next));
    let most = REPEATED_WORDS
        .min(last_words.len().saturating_sub(1))
        .min(next_words.len());
    (1..=most)
        .rev()
        .find(|&n| {
            last_words[last_words.len() - n..]
                .iter()
                .map(|(_, w)| w)
                .eq(next_words[..n].iter().map(|(_, w)| w))
        })
        .map(|n| last[..last_words[last_words.len() - n].0].trim_end().len())
}

/// Fin de la dernière phrase finie du texte, s'il continue après.
fn sentence_end(text: &str) -> Option<usize> {
    let whole = text.trim_end().len();
    sentence_ends(text)
        .into_iter()
        .rev()
        .find(|&end| end < whole && finished(&text[..end]))
}

/// Phrases finies d'un texte.
fn sentences(text: &str) -> usize {
    sentence_ends(text)
        .into_iter()
        .filter(|&end| finished(&text[..end]))
        .count()
}

/// Où couper un segment trop long, avant sa phrase commencée : dans son texte
/// et, de même, dans son original. Rien si les deux ne vont pas phrase à
/// phrase : la coupe les décalerait.
fn breaks(e: &Entry) -> Option<(usize, Option<usize>)> {
    let at = sentence_end(&e.text)?;
    let Some(original) = e.original.as_deref().filter(|o| !o.is_empty()) else {
        return Some((at, None));
    };
    let original_at = sentence_end(original)?;
    (sentences(&original[..original_at]) == sentences(&e.text[..at]))
        .then_some((at, Some(original_at)))
}

/// Segments à lire : voir [`Transcript::phrases`](super::Transcript::phrases).
/// `speaker` : la voix d'un segment.
pub(super) fn joined(entries: &[Entry], speaker: impl Fn(&Entry) -> Option<Speaker>) -> Vec<Entry> {
    let mut out: Vec<(Entry, Option<Speaker>)> = Vec::new();
    for e in entries.iter().filter(|e| !e.text.trim().is_empty()) {
        let speaker = speaker(e);
        if let Some((last, voice)) = out.last_mut()
            && last.track == e.track
            && *voice == speaker
            && speaker != Some(Speaker::Unknown)
            && !last.provisional
            && !e.provisional
            && !finished(&last.text)
            && let (Some(end), Some(start)) = (last.end, e.start)
            && start - end <= RESUME_GAP
        {
            if last.text.chars().count() + e.text.chars().count() < PHRASE_MAX {
                last.original = joined_original(last, e);
                last.text = join(&last.text, &e.text);
                last.end = e.end;
                last.arrived = last.arrived.max(e.arrived);
                continue;
            }
            // Trop long : la phrase commencée passe entière à la ligne,
            // avec son original.
            if let Some((at, original_at)) = breaks(last) {
                // Heure de la coupe : au prorata du texte.
                let part = at as f64 / last.text.len() as f64;
                let from = last.start.unwrap_or(end);
                let cut = from + (end - from) * part;
                let mut next = e.clone();
                let begun = Entry {
                    text: last.text.split_off(at),
                    original: match (original_at, &mut last.original) {
                        (Some(o), Some(original)) => Some(original.split_off(o)),
                        // Couvert par la phrase d'avant : rien à emporter.
                        (_, original) => original.as_ref().map(|_| String::new()),
                    },
                    ..next.clone()
                };
                last.end = Some(cut);
                next.start = Some(cut);
                next.original = joined_original(&begun, e);
                next.text = join(&begun.text, &e.text);
                out.push((next, speaker));
                continue;
            }
        }
        out.push((e.clone(), speaker));
    }
    out.into_iter().map(|(e, _)| e).collect()
}

/// Réunit les textes d'origine de deux morceaux d'une même phrase ; une
/// traduction dont l'original n'est pas encore là n'en ajoute aucun.
fn joined_original(last: &Entry, next: &Entry) -> Option<String> {
    if last.original.is_none() && next.original.is_none() {
        return None;
    }
    let pending = |e: &Entry| e.translated && e.original.is_none();
    fn side(e: &Entry) -> &str {
        match &e.original {
            Some(original) => original,
            None if e.translated => "",
            None => &e.text,
        }
    }
    let original = join(side(last), side(next));
    // Rien à montrer tant qu'il est attendu, plutôt que « couvert ».
    (!original.is_empty() || !(pending(last) || pending(next))).then_some(original)
}

/// Une longue phrase peut être coupée au milieu d'un mot, que le moteur
/// devine alors des deux côtés : longueur du texte de `last` sans lui.
/// Seulement entre deux textes définitifs qui se touchent (de la même voix) ;
/// pas une traduction, dont les bornes sont souvent estimées bout à bout : le
/// mot y a été dit deux fois.
pub(super) fn cut_word(last: &Entry, next: &Entry) -> Option<usize> {
    let gap = next.start? - last.end?;
    if gap.abs() > CUT_GAP || next.translated || last.provisional || next.provisional {
        return None;
    }
    repeated(&last.text, &next.text)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fin, original};
    use super::*;
    use crate::stt::SttEvent;
    use crate::transcript::{Transcript, Voice};

    #[test]
    fn the_pieces_of_a_sentence_are_read_together() {
        let mut t = Transcript::default();
        for (id, text, start, end) in [
            (0, "Et franchement...", 0.0, 1.0),
            (1, "On n'a jamais été entraîné à ça.", 1.7, 3.0),
            // Phrase finie avant : nouvelle ligne.
            (2, "Il y a des gens", 3.5, 5.0),
            // Un autre parle.
            (3, "mais donc là", 5.1, 6.0),
            (4, "sur ton caractère", 6.1, 7.0),
            // Longue pause.
            (5, "et après", 9.5, 10.0),
        ] {
            t.apply(Voice::Them, &fin(id, text, start, end), end + 0.5);
            t.speaker_span(Voice::Them, start, end, u32::from(id == 3));
        }
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        let phrases = t.phrases();
        let texts: Vec<&str> = phrases.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Et franchement... On n'a jamais été entraîné à ça.",
                "Il y a des gens",
                "mais donc là",
                "sur ton caractère",
                "et après"
            ]
        );
        assert_eq!((phrases[0].start, phrases[0].end), (Some(0.0), Some(3.0)));
        assert_eq!(t.entries().len(), 6);
        // Suite provisoire : réunie seulement une fois définitive.
        let mut next = fin(6, "on verra", 10.3, 11.0);
        if let SttEvent::Final { provisional, .. } = &mut next {
            *provisional = true;
        }
        t.apply(Voice::Them, &next, 11.2);
        t.speaker_span(Voice::Them, 10.3, 11.0, 0);
        assert_eq!(t.phrases().len(), 6);
        t.apply(Voice::Them, &fin(6, "on verra", 10.3, 11.0), 11.5);
        assert_eq!(t.phrases()[4].text, "et après on verra");
    }

    #[test]
    fn a_long_paragraph_breaks_between_sentences() {
        let mut t = Transcript::default();
        let long = "mot ".repeat(95);
        t.apply(
            Voice::Them,
            &fin(0, &format!("{long}fini. C'est un fan de"), 0.0, 12.0),
            12.5,
        );
        t.apply(Voice::Them, &fin(1, "course automobile.", 12.0, 14.0), 14.5);
        let phrases = t.phrases();
        assert!(phrases[0].text.ends_with("fini."));
        assert_eq!(phrases[1].text, "C'est un fan de course automobile.");
        // La fin commencée avant la coupe compte dans l'heure.
        let start = phrases[1].start.expect("début");
        assert!((11.0..12.0).contains(&start), "{start}");
        assert_eq!(phrases[0].end, Some(start));
        assert_eq!(sentence_end("Et voilà... donc"), None);
    }

    /// Sans espaces entre les mots : chaque phrase finie reste une ligne, et
    /// un long paragraphe se coupe après sa dernière phrase finie, sans
    /// espace ajoutée.
    #[test]
    fn japanese_sentences_are_joined_and_cut_without_spaces() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "今日は。", 0.0, 1.0), 1.5);
        t.apply(Voice::Them, &fin(1, "明日は", 1.0, 2.0), 2.5);
        t.apply(Voice::Them, &fin(2, "晴れです。", 2.0, 3.0), 3.5);
        let phrases = t.phrases();
        let texts: Vec<&str> = phrases.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["今日は。", "明日は晴れです。"]);

        let mut t = Transcript::default();
        let long = "あ".repeat(390);
        t.apply(
            Voice::Them,
            &fin(0, &format!("{long}。それで"), 0.0, 12.0),
            12.5,
        );
        t.apply(
            Voice::Them,
            &fin(1, "終わりにしましょう。", 12.0, 14.0),
            14.5,
        );
        let phrases = t.phrases();
        assert_eq!(phrases[0].text, format!("{long}。"));
        assert_eq!(phrases[1].text, "それで終わりにしましょう。");
    }

    /// La phrase commencée passe à la ligne avec son original ; si les deux ne
    /// vont pas phrase à phrase, rien n'est coupé.
    #[test]
    fn a_long_translated_paragraph_keeps_its_original_beside_it() {
        let long = "mot ".repeat(95);
        for (heard, lines) in [
            (
                "Fini. C'est un fan de",
                ["Done.", "He is a fan of car racing."],
            ),
            (
                "Fini. Oui. C'est un fan de",
                ["Done. He is a fan of", "car racing."],
            ),
        ] {
            let mut t = Transcript::default();
            let said = format!("{long}Done. He is a fan of");
            t.apply(Voice::Them, &fin(0, &said, 0.0, 12.0), 12.5);
            t.apply(Voice::Them, &original(0, heard), 12.5);
            t.apply(Voice::Them, &fin(1, "car racing.", 12.0, 14.0), 14.5);
            t.apply(Voice::Them, &original(1, "course automobile."), 14.5);
            let p = t.phrases();
            assert_eq!(p.len(), 2, "{heard}");
            assert!(p[0].text.ends_with(lines[0]), "{}", p[0].text);
            assert_eq!(p[1].text, lines[1]);
            let originals: Vec<_> = p.iter().map(|e| e.original.as_deref()).collect();
            let expected = if lines[1].starts_with("He") {
                ["Fini.", "C'est un fan de course automobile."]
            } else {
                [heard, "course automobile."]
            };
            assert_eq!(originals, expected.map(Some), "{heard}");
        }
    }

    #[test]
    fn a_word_cut_in_two_is_written_once() {
        let mut t = Transcript::default();
        t.speaker_span(Voice::Them, 0.0, 20.0, 0);
        t.speaker_span(Voice::Them, 20.0, 30.0, 1);
        t.confirm_speaker(Voice::Them, 0);
        let pieces = [
            (0, "Il est malin. De.", 0.0, 5.0),
            (1, "De ce fait, il part. Oui", 5.07, 10.0),
            // Une pause : vraie répétition.
            (2, "oui, et c'est pas une.", 10.6, 15.0),
            (3, "C'est pas une blague très", 15.0, 20.0),
            // Une autre voix.
            (4, "très drôle", 20.0, 22.0),
        ];
        for (id, text, start, end) in pieces {
            t.apply(Voice::Them, &fin(id, text, start, end), end + 1.0);
        }
        let texts: Vec<&str> = t.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Il est malin.",
                "De ce fait, il part. Oui",
                "oui, et",
                "C'est pas une blague très",
                "très drôle"
            ]
        );
        // Une traduction : le mot est dit deux fois.
        t.open(Voice::Me, true);
        t.apply(Voice::Me, &fin(0, "Oui, c'est bon.", 0.0, 3.0), 5.0);
        t.apply(Voice::Me, &fin(1, "Bon, on y va.", 3.0, 5.0), 7.0);
        let mine: Vec<&str> = t
            .entries()
            .iter()
            .filter(|e| e.voice() == Voice::Me)
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(mine, ["Oui, c'est bon.", "Bon, on y va."]);
        // Un morceau réduit au mot répété reste.
        assert_eq!(repeated("Oui.", "oui, oui"), None);
        assert_eq!(repeated("", "oui"), None);
    }

    #[test]
    fn the_original_of_joined_pieces_is_joined() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "I wanted", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Je voulais"), 2.0);
        t.apply(Voice::Them, &fin(1, "to check in.", 1.5, 2.0), 3.0);
        t.apply(Voice::Them, &original(1, "faire le point."), 3.0);
        let p = t.phrases();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].text, "I wanted to check in.");
        assert_eq!(p[0].original.as_deref(), Some("Je voulais faire le point."));
    }
}
