//! Écoutes de la séance, que plusieurs pages peuvent partager.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use voxbridge_core::config::SubtitleEngine;
use voxbridge_core::sync::LockExt as _;

use super::Running;
use super::engine::Hearing;
use crate::subtitles::Source;

/// Écoutes de la séance : celles que plusieurs pages peuvent partager, et
/// les sons dont la Conversation écrit le texte en ce moment.
#[derive(Clone, Default)]
pub struct Listenings(Arc<Mutex<Registry>>);

#[derive(Default)]
pub(super) struct Registry {
    pub(super) next: u64,
    pub(super) open: Vec<Open>,
    /// Son → voies de la Conversation qui en écrivent le texte.
    conversation: HashMap<String, usize>,
}

/// Écoute partageable en cours.
pub(super) struct Open {
    pub(super) id: u64,
    pub(super) running: Weak<Running>,
    /// Abonnés qui ne sont pas partis.
    pub(super) subscribers: usize,
    /// Une voie de la Conversation l'écoute (une au plus : une voie, un son).
    pub(super) lane: bool,
}

impl Listenings {
    pub(super) fn lock(&self) -> MutexGuard<'_, Registry> {
        self.0.locked()
    }

    /// La Conversation écrit-elle le texte de `sound` ?
    pub(super) fn conversation_hears(&self, sound: &str) -> bool {
        self.lock().conversation.contains_key(sound)
    }

    /// Une voie de la Conversation commence (`true`) ou cesse d'écrire le
    /// texte de `sound`.
    pub(super) fn conversation_writes(&self, sound: &str, writes: bool) {
        let mut registry = self.lock();
        let count = registry.conversation.entry(sound.to_owned()).or_default();
        if writes {
            *count += 1;
        } else {
            *count = count.saturating_sub(1);
            if *count == 0 {
                registry.conversation.remove(sound);
            }
        }
    }

    /// Un abonné de l'écoute `id` part : vrai s'il était le dernier (elle
    /// est alors retirée, personne ne la rejoint plus).
    pub(super) fn leave(&self, id: u64) -> bool {
        let mut registry = self.lock();
        let Some(at) = registry.open.iter().position(|o| o.id == id) else {
            return true;
        };
        let open = &mut registry.open[at];
        open.subscribers -= 1;
        let last = open.subscribers == 0;
        if last {
            registry.open.remove(at);
        }
        last
    }

    /// L'écoute `id` s'est arrêtée seule (erreur) : personne ne la rejoint.
    pub(super) fn closed(&self, id: u64) {
        self.lock().open.retain(|o| o.id != id);
    }

    /// La voie de l'écoute `id` l'a quittée : une autre peut la rejoindre.
    pub(super) fn lane_left(&self, id: u64) {
        if let Some(open) = self.lock().open.iter_mut().find(|o| o.id == id) {
            open.lane = false;
        }
    }
}

/// Écoute que d'autres pages peuvent rejoindre : le son d'une appli, avec
/// Nemotron (la langue et la coupe des phrases s'accordent en marche, essai
/// `spike_bascule`) ; Gemini, Cohere et le micro écoutent pour un seul.
pub(super) fn shareable(hearing: &Hearing) -> bool {
    hearing.engine == SubtitleEngine::Nemotron && matches!(hearing.source, Source::App(_))
}
