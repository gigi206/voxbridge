//! Séance : tout ce qui s'est dit depuis « Nouvelle séance », sur une seule
//! horloge. Choix de l'utilisateur (2026-12-19) : elle continue d'un arrêt à
//! l'autre (changer de profil oblige à arrêter la page) et ne repart de zéro
//! qu'à sa demande. Chaque fil qui écrit y tient une piste ([`Writer`]) :
//! ses numéros suivent ceux d'avant, et rien de lui ne reste en cours à
//! l'arrêt.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use chrono::{DateTime, Local};
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::transcript::{Track, Transcript};

use crate::screen::Screen;
use crate::subtitles::listening::Listenings;

pub type SharedTranscript = Arc<Mutex<Transcript>>;

pub fn lock_transcript(t: &SharedTranscript) -> MutexGuard<'_, Transcript> {
    t.locked()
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
    /// Superposition : ce que les pages montrent à l'écran.
    screen: Screen,
    /// Son texte vient d'un fichier analysé : ses heures sont celles du
    /// fichier, le direct ne la continue pas.
    from_file: bool,
}

impl Seance {
    pub fn transcript(&self) -> SharedTranscript {
        self.transcript.clone()
    }

    /// Cette séance reçoit le texte d'un fichier.
    pub fn mark_file(&mut self) {
        self.from_file = true;
    }

    pub fn holds_file(&self) -> bool {
        self.from_file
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
            screen: self.screen.clone(),
        }
    }
}

/// Ce que reçoit un fil qui écrit dans la séance.
#[derive(Clone)]
pub struct Access {
    transcript: SharedTranscript,
    t0: Instant,
    listenings: Listenings,
    screen: Screen,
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

    /// Superposition de la séance.
    pub fn screen(&self) -> Screen {
        self.screen.clone()
    }

    /// Instant présent sur l'horloge de la séance (s).
    pub fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// La piste `track` reçoit un écrivain ; `translating` : son texte est une
    /// traduction. Il la tient jusqu'à ce qu'il soit lâché.
    pub fn writer(&self, track: impl Into<Track>, translating: bool) -> Writer {
        Writer::new(self.transcript.clone(), track, translating)
    }
}

/// Écrivain d'une piste : lâché, la piste n'a plus rien en cours.
pub struct Writer {
    transcript: SharedTranscript,
    track: Track,
}

impl Writer {
    /// Écrivain de la piste `track` de `transcript` (la séance, ou le texte
    /// à lui d'un flux).
    pub fn new(transcript: SharedTranscript, track: impl Into<Track>, translating: bool) -> Self {
        let track = track.into();
        lock_transcript(&transcript).open(track, translating);
        Self { transcript, track }
    }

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
