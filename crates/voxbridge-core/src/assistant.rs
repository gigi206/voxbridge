//! Assistant en direct (D5), logique pure : la transcription partagée des
//! sous-titres ([`crate::transcript::Transcript`]) devient des répliques
//! numérotées (segments consécutifs d'une même voix), puis les textes envoyés
//! au modèle :
//!
//! - mode auto : une demande de fiches par réplique terminée ([`Auto`]) ;
//!   une demande en échec garde ses répliques pour la suivante, avec une
//!   attente croissante entre deux essais ;
//! - mode sollicité : réponse « à dire » calculée d'avance après chaque fin
//!   de parole de l'interlocuteur, montrée à l'appui si elle est encore
//!   valable ([`Anticipation`]).
//!
//! Les textes envoyés reprennent mot pour mot ceux des mesures (spike S-i,
//! `spike_assistant`). Mesures : `docs/spikes/S-i-assistant.md`.

mod ask;
mod cards;
mod replies;
mod turns;

pub use ask::*;
pub use cards::*;
pub use replies::*;

/// Attente après une demande en échec, doublée à chaque nouvel échec.
const RETRY_FIRST: f64 = 5.0;
const RETRY_MAX: f64 = 60.0;

#[cfg(test)]
mod tests {
    use crate::stt::SttEvent;
    use crate::transcript::{Transcript, Voice};

    pub(super) fn fin(id: u64, text: &str, start: f64, end: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(end),
            provisional: false,
        }
    }

    pub(super) fn partial(id: u64, text: &str) -> SttEvent {
        SttEvent::Partial {
            id,
            text: text.into(),
        }
    }

    /// Trois répliques ; la 3ᵉ de l'interlocuteur en deux segments.
    pub(super) fn dialogue() -> Transcript {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Salut, tu as cinq minutes ?", 0.5, 2.0),
            3.5,
        );
        t.apply(Voice::Me, &fin(0, "Oui, vas-y.", 2.6, 3.4), 4.0);
        t.apply(Voice::Them, &fin(1, "Tu sais quoi ?", 4.0, 5.0), 6.5);
        t.apply(
            Voice::Them,
            &fin(2, "La tour Eiffel mesure 500 mètres.", 5.2, 7.5),
            9.4,
        );
        t
    }
}
