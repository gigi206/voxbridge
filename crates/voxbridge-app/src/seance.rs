//! Séance : tout ce qui s'est dit depuis « Nouvelle séance », sur une seule
//! horloge. Choix de l'utilisateur (2026-12-19) : elle continue d'un arrêt à
//! l'autre (changer de profil oblige à arrêter la page) et ne repart de zéro
//! qu'à sa demande. Chaque fil qui écrit y tient une piste ([`Writer`]) :
//! ses numéros suivent ceux d'avant, et rien de lui ne reste en cours à
//! l'arrêt.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use chrono::{DateTime, Local};
use voxbridge_core::transcript::{Track, Transcript};

use crate::subtitles::listening::Listenings;

pub type SharedTranscript = Arc<Mutex<Transcript>>;

pub fn lock_transcript(t: &SharedTranscript) -> MutexGuard<'_, Transcript> {
    t.lock().unwrap_or_else(|e| e.into_inner())
}

/// Séance tenue par la fenêtre (ou par une commande, le temps de son
/// exécution).
#[derive(Default)]
pub struct Seance {
    transcript: SharedTranscript,
    /// Début : ouverture du premier écrivain (horloge, heure locale).
    started: Option<(Instant, DateTime<Local>)>,
    /// Écoutes en cours, que les pages partagent quand elles entendent le
    /// même son.
    listenings: Listenings,
}

impl Seance {
    pub fn transcript(&self) -> SharedTranscript {
        self.transcript.clone()
    }

    /// Heure locale du début ; `None` : rien n'a encore tourné.
    pub fn started_at(&self) -> Option<DateTime<Local>> {
        self.started.map(|(_, at)| at)
    }

    /// Accès pour un fil qui va écrire : l'horloge part du premier.
    pub fn access(&mut self) -> Access {
        let (t0, _) = *self
            .started
            .get_or_insert_with(|| (Instant::now(), Local::now()));
        Access {
            transcript: self.transcript.clone(),
            t0,
            listenings: self.listenings.clone(),
        }
    }
}

/// Ce que reçoit un fil qui écrit dans la séance.
#[derive(Clone)]
pub struct Access {
    transcript: SharedTranscript,
    t0: Instant,
    listenings: Listenings,
}

impl Access {
    pub fn transcript(&self) -> SharedTranscript {
        self.transcript.clone()
    }

    /// Origine de l'horloge de la séance.
    pub fn t0(&self) -> Instant {
        self.t0
    }

    /// Écoutes de la séance (partagées entre les pages).
    pub fn listenings(&self) -> Listenings {
        self.listenings.clone()
    }

    /// La piste `track` reçoit un écrivain ; `translating` : son texte est une
    /// traduction. Il la tient jusqu'à ce qu'il soit lâché.
    pub fn writer(&self, track: impl Into<Track>, translating: bool) -> Writer {
        let track = track.into();
        lock_transcript(&self.transcript).open(track, translating);
        Writer {
            transcript: self.transcript.clone(),
            track,
        }
    }
}

/// Écrivain d'une piste : lâché, la piste n'a plus rien en cours.
pub struct Writer {
    transcript: SharedTranscript,
    track: Track,
}

impl Writer {
    pub fn lock(&self) -> MutexGuard<'_, Transcript> {
        lock_transcript(&self.transcript)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        lock_transcript(&self.transcript).close(self.track);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::stt::SttEvent;
    use voxbridge_core::transcript::Voice;

    #[test]
    fn a_writer_leaves_nothing_in_progress_and_the_clock_starts_once() {
        let mut seance = Seance::default();
        assert!(seance.started_at().is_none());
        let access = seance.access();
        {
            let writer = access.writer(Voice::Them, false);
            let mut t = writer.lock();
            t.speech(Voice::Them, true, 1.0);
            t.apply(
                Voice::Them,
                &SttEvent::Partial {
                    id: 0,
                    text: "Bonj".into(),
                },
                1.2,
            );
        }
        let t = seance.transcript();
        assert_eq!(lock_transcript(&t).speaking(Voice::Them), None);
        assert!(lock_transcript(&t).partial(Voice::Them).is_none());
        // Un second accès garde l'horloge du premier.
        assert_eq!(seance.access().t0(), access.t0());
    }
}
