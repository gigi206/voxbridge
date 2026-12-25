//! Le pied de page : ce qui part en ligne d'après les moteurs choisis et les
//! clés trouvées.

use std::collections::HashMap;

use eframe::egui;
use voxbridge_core::catalog::Activity;
use voxbridge_core::usages::{self, LocalPart, Reach, Sink};

use super::VoxApp;
use super::local_models::LocalModel;
use super::shell::Page;
use crate::i18n::tr;
use crate::secrets::KeyId;
use crate::{icons, kit, theme};

/// Usages de la conversation, pour dire ce qui part en ligne.
const CONVERSATION_USAGES: &[&str] = &[
    usages::SUBTITLES,
    usages::SUBTITLES_TRANSLATED,
    usages::SPEAKERS,
];
/// … pendant une dictée : sous sa chaîne.
const DICTATION_USAGES: &[&str] = &[
    usages::DICTATION,
    usages::DICTATION_FIX,
    usages::DICTATION_TRANSLATE,
];
/// … et pour l'assistant.
const ASSISTANT_USAGES: &[&str] = &[
    usages::RECAP,
    usages::ASSISTANT_TEXT,
    usages::ASSISTANT_ASK,
    usages::ASSISTANT_CARDS,
    usages::ASSISTANT_TRIAGE,
];

impl VoxApp {
    /// Pied de page : sur une page d'activité, ce qui sort de l'ordinateur,
    /// d'après les moteurs choisis et les clés trouvées, prête ou non à
    /// démarrer.
    pub(super) fn footer(&mut self) -> Option<Footer> {
        let sent = |(reach, text)| Some(Footer::Privacy(reach, text));
        // Conversation : l'assistant compte avant le départ (il part avec
        // elle) ou s'il tourne ; le résumé toujours (« Résumer » reste à
        // portée).
        let idle = self.subtitles.phase() == super::subtitles::Phase::Idle;
        let conversation = if idle || self.assistant.launched() {
            [CONVERSATION_USAGES, ASSISTANT_USAGES].concat()
        } else {
            [CONVERSATION_USAGES, &[usages::RECAP]].concat()
        };
        match self.page {
            Page::Voice => sent(self.flow_privacy(Activity::MyVoice)),
            Page::App => sent(self.flow_privacy(Activity::AppAudio)),
            // Avant même « Activer » : ce qui partira en dictant.
            Page::Dictation => {
                let mut list = usages::usages_once_dictating(&self.cfg, &self.chains);
                // Et ce qu'un profil d'application envoie de son côté.
                let added = self.app_profile_usages(&list);
                list.extend(added.into_iter().map(|(_, u)| u));
                sent(self.online_sentence(list, DICTATION_USAGES))
            }
            Page::Reading => sent(self.online_text(&[usages::READING])),
            // Deux chaînes sur la page (ou la séance en cours) : une seule
            // phrase pour les deux.
            Page::Conversation => sent(self.online_text(&conversation)),
            Page::Files => sent(self.online_text(&[usages::ANALYSIS])),
            // Ce que le workflow montré enverrait.
            Page::Workflows => {
                let selected = self.workflows.selected().map(std::slice::from_ref);
                let list = usages::of_workflows(selected.unwrap_or_default(), &self.cfg.services);
                sent(self.online_sentence(list, &[usages::WORKFLOWS]))
            }
            Page::Settings => Some(Footer::Note(tr!("window.settings_are_saved_automatically"))),
            // « Modèles et services » le dit en tête des services.
            Page::Models | Page::Welcome => None,
        }
    }

    /// Ce qui part en ligne pour ces usages ([`usages`]), clés et relais
    /// compris : jusqu'où, et la phrase qui le dit.
    pub(super) fn online_text(&mut self, names: &[&str]) -> (Reach, String) {
        let list = usages::usages(&self.cfg, &self.chains);
        self.online_sentence(list, names)
    }

    /// [`Self::online_text`] sur des usages déjà établis (ceux d'un
    /// enchaînement).
    pub(super) fn online_sentence(
        &mut self,
        list: Vec<usages::Usage>,
        names: &[&str],
    ) -> (Reach, String) {
        let ready = self.engine_ready();
        let online = usages::online_among(list, &self.cfg.services, names, ready);
        (online.reach(), online_phrase(&online))
    }

    /// Un moteur peut servir au lancement : il est réglé, sa clé est trouvée
    /// (Gemini, ou celle de son service) ; d3-mini est téléchargé (sinon il
    /// est écarté et son secours reçoit chaque réplique).
    pub(super) fn engine_ready(&mut self) -> impl Fn(&usages::Engine) -> bool + use<> {
        // Ce que ceci décrit part peut-être : une clé pas encore lue (ou
        // illisible) compte comme là.
        self.service_keys();
        let keys: HashMap<String, bool> = self
            .cfg
            .services
            .iter()
            .map(|s| {
                let id = KeyId::Service(s.id.clone());
                (s.id.clone(), s.keyless || self.keys.may_exist(&id))
            })
            .collect();
        let gemini = self.keys.may_exist(&KeyId::Gemini);
        // Celles d'un autre programme comptent : ce sont elles qui sont lancées.
        let d3_mini = LocalModel::of_part(LocalPart::D3Mini)
            .into_iter()
            .all(|m| self.local_model_present(m));
        move |e| {
            // Mal réglé (service retiré, adresse ou modèle manquant).
            if e.sink == Sink::Nowhere {
                return false;
            }
            if e.parts.contains(&LocalPart::D3Mini) && !d3_mini {
                return false;
            }
            match &e.service {
                Some(id) => keys.get(id).copied().unwrap_or(false),
                None => e.sink != Sink::Google || gemini,
            }
        }
    }
}

/// Ce que dit le pied de page.
pub(super) enum Footer {
    /// Ce qui part en ligne, et jusqu'où.
    Privacy(Reach, String),
    Note(&'static str),
}

impl Footer {
    pub(super) fn show(&self, ui: &mut egui::Ui) {
        let p = theme::pal();
        match self {
            // Le bouclier ne dit que « rien ne part ».
            Footer::Privacy(Reach::Local, text) => {
                kit::status_line(ui, icons::SHIELD_CHECK, p.local, text);
            }
            Footer::Privacy(_, text) => kit::status_line(ui, icons::CLOUD, p.cloud, text),
            Footer::Note(text) => kit::hint(ui, text),
        }
    }
}

/// La phrase de ce qui part en ligne. Chaque secours relaie son propre choix,
/// pas forcément le premier nommé : dit sans le nommer.
fn online_phrase(online: &usages::Online) -> String {
    let comma = tr!("common.list_comma");
    let (main, backup) = (online.main.join(comma), online.backup.join(comma));
    match online.reach() {
        Reach::Local => tr!("common.nothing_leaves_this_computer").to_owned(),
        Reach::Backup => tr!("window.sent_online_as_a_backup_only"),
        Reach::Sent if backup.is_empty() => tr!("window.sent_online"),
        Reach::Sent => tr!("window.sent_online_only_as_a_backup"),
    }
}
