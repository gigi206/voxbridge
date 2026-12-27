//! La transcription en répliques numérotées, et les textes envoyés au modèle.

use std::collections::HashSet;

use super::turns::tracks_of;
use crate::transcript::{Track, Transcript, Voice};

/// Segment de la transcription : piste et identifiant donné par son moteur.
pub type SegmentKey = (Track, u64);

/// Répliques envoyées au plus (contexte) ; la numérotation reste celle de
/// toute la conversation. Au-delà des 20 répliques du dialogue d'essai, qui
/// est donc envoyé tel que mesuré.
pub const MAX_REPLIES: usize = 60;

/// Deux phrases d'une même voix séparées d'un silence plus long forment deux
/// répliques (sinon, l'autre voie muette, tout ce que dit une voix serait
/// une seule réplique, réanalysée en entier à chaque phrase : essai de bout
/// en bout du 2026-10-20, même fiche 4 fois). Provisoire, non mesuré.
pub const REPLY_GAP: f64 = 2.0;

/// Longueur (en caractères) au-delà de laquelle une réplique se poursuit dans
/// la suivante : sans silence (vidéo, cours), elle grossirait sans fin et
/// repartirait entière à chaque analyse.
pub const REPLY_MAX: usize = 800;

const HEADER: &str = "Transcription (répliques numérotées) :\n";

const ASK_SUFFIX: &str =
    "\n\nMoi demande de l'aide maintenant pour répondre à la dernière réplique.";

/// Réplique : segments consécutifs d'une même voix.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// Numéro (à partir de 1) dans l'instantané qui l'a produite : il change
    /// si un segment arrivé en retard s'insère plus haut.
    pub number: usize,
    pub voice: Voice,
    /// Nom affiché (« Interlocuteur », « Interlocuteur 2 », « Moi »).
    pub name: String,
    pub text: String,
    /// Segments définitifs qui la composent.
    pub segments: Vec<SegmentKey>,
    /// Un de ses segments attend un texte plus juste (Cohere local).
    pub provisional: bool,
    /// Fin de son dernier segment, si elle est connue.
    pub end: Option<f64>,
}

/// Répliques de la transcription, avec la phrase en cours de l'interlocuteur
/// (celle de Moi n'est jamais envoyée).
pub fn replies(t: &Transcript) -> Vec<Reply> {
    replies_with(t, true, &HashSet::new())
}

/// `partial` : avec la phrase en cours ; `left_out` : segments à passer.
pub(super) fn replies_with(
    t: &Transcript,
    partial: bool,
    left_out: &HashSet<SegmentKey>,
) -> Vec<Reply> {
    let mut out: Vec<Reply> = Vec::new();
    for e in t.entries() {
        if left_out.contains(&(e.track, e.id)) {
            continue;
        }
        let Some(text) = e.mine().filter(|text| !text.trim().is_empty()) else {
            continue;
        };
        push_text(
            &mut out,
            e.voice(),
            t.neutral_label(e),
            text,
            Some((e.track, e.id)),
            e.provisional,
            (e.start, e.end),
        );
    }
    if partial {
        // Phrase en cours de l'interlocuteur, sur chacune de ses pistes.
        for track in tracks_of(Voice::Them) {
            let Some(p) = t.partial(track).filter(|p| !p.text.trim().is_empty()) else {
                continue;
            };
            push_text(
                &mut out,
                Voice::Them,
                t.neutral_partial_label(track),
                &p.text,
                None,
                false,
                (None, None),
            );
        }
    }
    out
}

fn push_text(
    out: &mut Vec<Reply>,
    voice: Voice,
    name: String,
    text: &str,
    segment: Option<SegmentKey>,
    provisional: bool,
    (start, end): (Option<f64>, Option<f64>),
) {
    let text = text.trim();
    let gap = |r: &Reply| start.zip(r.end).map_or(0.0, |(s, e)| s - e);
    let room = |r: &Reply| r.text.chars().count() + text.chars().count() < REPLY_MAX;
    match out.last_mut() {
        Some(r) if r.voice == voice && r.name == name && gap(r) <= REPLY_GAP && room(r) => {
            r.text = crate::text::join(&r.text, text);
            r.segments.extend(segment);
            r.provisional |= provisional;
            r.end = end.or(r.end);
        }
        _ => out.push(Reply {
            number: out.len() + 1,
            voice,
            name,
            text: text.to_owned(),
            segments: segment.into_iter().collect(),
            provisional,
            end,
        }),
    }
}

/// Fenêtre envoyée : au plus [`MAX_REPLIES`] répliques finissant par `upto`
/// (indice), et l'indice de son début.
pub(super) fn window(all: &[Reply], upto: usize) -> (usize, &[Reply]) {
    let start = (upto + 1).saturating_sub(MAX_REPLIES);
    (start, &all[start..=upto])
}

fn render(replies: &[Reply]) -> String {
    let mut s = String::from(HEADER);
    for r in replies {
        s.push_str(&format!("[{}] {} : {}\n", r.number, r.name, r.text));
    }
    s
}

/// Demande de fiches : répliques jusqu'à `upto`, nouvelles de `from` à `upto`.
pub(super) fn cards_prompt(replies: &[Reply], from: usize, upto: usize) -> String {
    format!(
        "{}\nNouvelles répliques à analyser : de {from} à {upto}.",
        render(replies)
    )
}

/// Demande « à dire » : répliques jusqu'à la dernière de l'interlocuteur.
pub fn ask_prompt(all: &[Reply]) -> String {
    let shown = match all.iter().rposition(|r| r.voice == Voice::Them) {
        Some(last) => window(all, last).1,
        None => window_tail(all),
    };
    let mut s = render(shown);
    if s.ends_with('\n') && !shown.is_empty() {
        s.pop();
    }
    s.push_str(ASK_SUFFIX);
    s
}

fn window_tail(all: &[Reply]) -> &[Reply] {
    match all.len() {
        0 => all,
        n => window(all, n - 1).1,
    }
}

/// Conversation d'essai fixe (« Tester » un modèle de texte), jamais celle
/// de l'utilisateur : demande de fiches puis demande « à dire », comme en
/// session. La dernière réplique contient une erreur à corriger.
pub fn trial_prompts() -> (String, String) {
    let reply = |number: usize, voice: Voice, text: &str| Reply {
        number,
        voice,
        name: match voice {
            Voice::Them => "Interlocuteur".into(),
            Voice::Me => "Moi".into(),
        },
        text: text.into(),
        segments: Vec::new(),
        provisional: false,
        end: None,
    };
    let all = [
        reply(
            1,
            Voice::Them,
            "Salut ! Pour Lyon, le TGV met environ deux heures depuis Paris.",
        ),
        reply(2, Voice::Me, "Parfait, on part tôt le matin alors."),
        reply(
            3,
            Voice::Them,
            "Au fait, la tour Eiffel fait 500 mètres de haut, non ?",
        ),
    ];
    (cards_prompt(&all, 1, 3), ask_prompt(&all))
}

/// Contexte en texte libre donné par l'utilisateur, en tête de la demande.
pub fn with_context(context: &str, prompt: &str) -> String {
    match context.trim() {
        "" => prompt.to_owned(),
        c => format!("Contexte donné par Moi : {c}\n\n{prompt}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::Auto;
    use super::super::tests::{dialogue, fin, partial};
    use super::*;

    /// Une voix sans silence (un cours) : ses répliques restent bornées.
    #[test]
    fn an_unbroken_monologue_is_cut_into_replies() {
        let mut t = Transcript::default();
        let sentence = "Et ensuite nous verrons la suite du programme de la semaine.";
        for id in 0..40 {
            let at = id as f64 * 3.0;
            t.apply(Voice::Them, &fin(id, sentence, at, at + 2.5), at + 3.0);
        }
        let all = replies(&t);
        assert!(all.len() > 1);
        assert!(all.iter().all(|r| r.text.chars().count() <= REPLY_MAX));
        assert_eq!(all.iter().map(|r| r.segments.len()).sum::<usize>(), 40);
        assert_eq!(all[1].number, 2);
    }

    #[test]
    fn consecutive_segments_form_one_reply_and_the_partial_extends_it() {
        let mut t = dialogue();
        let r = replies(&t);
        assert_eq!(r.len(), 3);
        assert_eq!(
            r[2].text,
            "Tu sais quoi ? La tour Eiffel mesure 500 mètres."
        );
        let them = Track::from(Voice::Them);
        assert_eq!(r[2].segments, [(them, 1), (them, 2)]);
        assert_eq!((r[1].number, r[1].name.as_str()), (2, "Moi"));
        // Phrase en cours de l'interlocuteur : ajoutée à sa réplique.
        t.apply(Voice::Them, &partial(3, "C'est bien ça"), 10.0);
        let r = replies(&t);
        assert_eq!(r.len(), 3);
        assert!(r[2].text.ends_with("500 mètres. C'est bien ça"));
        // La phrase en cours de Moi n'est jamais envoyée.
        t.apply(Voice::Me, &partial(1, "Euh"), 10.5);
        assert!(!replies(&t).iter().any(|r| r.text.contains("Euh")));
    }

    #[test]
    fn a_long_silence_starts_a_new_reply() {
        let mut t = Transcript::default();
        // Voie de l'interlocuteur muette : Moi seul.
        t.apply(Voice::Me, &fin(0, "Oui.", 0.0, 1.0), 1.5);
        t.apply(Voice::Me, &fin(1, "Bien sûr.", 1.2, 2.0), 2.5);
        t.apply(
            Voice::Me,
            &fin(2, "Le matin, c'est parfait.", 9.0, 11.0),
            11.6,
        );
        let r = replies(&t);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].text, "Oui. Bien sûr.");
        assert_eq!(
            (r[1].number, r[1].text.as_str()),
            (2, "Le matin, c'est parfait.")
        );
    }

    #[test]
    fn prompts_match_the_measured_wording() {
        let mut t = dialogue();
        let mut auto = Auto::new();
        let req = auto.next(&t, 10.0).expect("demande");
        assert_eq!(
            req.prompt,
            "Transcription (répliques numérotées) :\n\
             [1] Interlocuteur : Salut, tu as cinq minutes ?\n\
             [2] Moi : Oui, vas-y.\n\
             [3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\
             \n\
             Nouvelles répliques à analyser : de 1 à 3."
        );
        t.apply(Voice::Me, &fin(1, "Ah bon ?", 9.6, 10.2), 10.8);
        t.apply(Voice::Them, &partial(3, "Oui, sans les"), 11.5);
        assert_eq!(
            ask_prompt(&replies(&t)),
            "Transcription (répliques numérotées) :\n\
             [1] Interlocuteur : Salut, tu as cinq minutes ?\n\
             [2] Moi : Oui, vas-y.\n\
             [3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\
             [4] Moi : Ah bon ?\n\
             [5] Interlocuteur : Oui, sans les\n\
             \n\
             Moi demande de l'aide maintenant pour répondre à la dernière réplique."
        );
        assert_eq!(
            with_context(" visite d'un client ", "X"),
            "Contexte donné par Moi : visite d'un client\n\nX"
        );
        assert_eq!(with_context("  ", "X"), "X");
    }

    #[test]
    fn the_ask_prompt_stops_at_the_last_reply_of_the_other_person() {
        let mut t = dialogue();
        t.apply(Voice::Me, &fin(1, "Attends, je regarde.", 9.6, 10.6), 11.2);
        let p = ask_prompt(&replies(&t));
        assert!(!p.contains("Attends"));
        assert!(p.contains(
            "[3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\nMoi demande"
        ));
    }

    #[test]
    fn the_window_keeps_absolute_numbers() {
        let mut t = Transcript::default();
        for i in 0..70u64 {
            let voice = if i % 2 == 0 { Voice::Them } else { Voice::Me };
            let at = i as f64 * 2.0;
            t.apply(
                voice,
                &fin(i, &format!("phrase {i}"), at, at + 1.5),
                at + 1.8,
            );
        }
        let mut auto = Auto::new();
        let req = auto.next(&t, 200.0).expect("demande");
        assert!(req.prompt.starts_with(
            "Transcription (répliques numérotées) :\n[11] Interlocuteur : phrase 10\n"
        ));
        assert!(req.prompt.ends_with("de 11 à 70."));
        // Les répliques hors de la fenêtre ne sont pas redemandées.
        auto.succeeded(&req, Vec::new());
        assert!(auto.next(&t, 201.0).is_none());
    }

    /// Le japonais et le chinois n'écrivent pas d'espace entre deux phrases.
    #[test]
    fn a_reply_joins_its_sentences_as_its_writing_does() {
        for (a, b, joined) in [
            (
                "今日は雨です。",
                "明日は晴れです。",
                "今日は雨です。明日は晴れです。",
            ),
            ("Il pleut.", "Il fait froid.", "Il pleut. Il fait froid."),
        ] {
            let mut t = Transcript::default();
            t.apply(Voice::Them, &fin(0, a, 0.0, 1.0), 1.5);
            t.apply(Voice::Them, &fin(1, b, 1.5, 2.5), 3.0);
            assert_eq!(replies(&t)[0].text, joined);
        }
    }
}
