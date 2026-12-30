//! Le pied de page : ce qui part en ligne d'après les moteurs choisis et les
//! clés trouvées.

use std::collections::HashMap;

use eframe::egui;
use voxbridge_core::catalog::Activity;
use voxbridge_core::config::Side;
use voxbridge_core::usages::{self, LocalPart, Online, Reach, Sink};

use super::VoxApp;
use super::local_models::LocalModel;
use super::shell::Page;
use crate::i18n::tr;
use crate::secrets::KeyId;
use crate::{icons, kit, theme};

/// Usages de la conversation, pour dire ce qui part en ligne.
pub(super) const CONVERSATION_USAGES: &[&str] = &[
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
pub(super) const ASSISTANT_USAGES: &[&str] = &[
    usages::ASSISTANT_TEXT,
    usages::ASSISTANT_ASK,
    usages::ASSISTANT_CARDS,
    usages::ASSISTANT_TRIAGE,
];

impl VoxApp {
    /// Pied de page : sur une page d'activité, ce qui sort de l'ordinateur,
    /// d'après les moteurs choisis et les clés trouvées, prête ou non à
    /// démarrer.
    ///
    /// Ce qui tourne y compte tel qu'à son départ : un moteur choisi depuis
    /// n'arrête pas les envois.
    pub(super) fn footer(&mut self) -> Option<Footer> {
        let sent = |(reach, text)| Some(Footer::Privacy(reach, text));
        match self.page {
            Page::Voice => sent(self.translation_privacy(Activity::MyVoice, Side::Outgoing)),
            Page::App => sent(self.translation_privacy(Activity::AppAudio, Side::Incoming)),
            // Avant même « Activer » : ce qui partira en dictant.
            Page::Dictation => {
                let mut list = usages::usages_once_dictating(&self.cfg, &self.chains);
                // Et ce qu'un profil d'application envoie de son côté.
                let added = self.app_profile_usages(&list);
                list.extend(added.into_iter().map(|(_, u)| u));
                sent(self.online_sentence(list, DICTATION_USAGES))
            }
            Page::Reading => {
                let online = self.online(&[usages::READING]);
                let running = self.reading.online().cloned().unwrap_or_default();
                sent(online_sentence(&online.and(&running)))
            }
            // Deux chaînes sur la page (ou la séance en cours) : une seule
            // phrase pour les deux.
            // L'assistant compte avant le départ (il part avec elle) ou s'il
            // tourne ; le résumé toujours (« Résumer » reste à portée).
            Page::Conversation => {
                let assistant = self.assistant.online().cloned();
                let running = self.subtitles.online().cloned().unwrap_or_default();
                let idle = self.subtitles.phase() == super::subtitles::Phase::Idle;
                let mut names = [CONVERSATION_USAGES, &[usages::RECAP]].concat();
                if idle && assistant.is_none() {
                    names.extend(ASSISTANT_USAGES);
                }
                let online = self.online(&names).and(&running);
                sent(online_sentence(&online.and(&assistant.unwrap_or_default())))
            }
            // Avec un texte sous les yeux, « Résumer » aussi.
            Page::Files => {
                let names = [usages::ANALYSIS, usages::RECAP];
                let shown = if self.seance.holds_file() { 2 } else { 1 };
                let online = self.online(&names[..shown]);
                let running = self.analysis.online().cloned().unwrap_or_default();
                sent(online_sentence(&online.and(&running)))
            }
            // Ce que le workflow montré enverrait, et ce qu'envoie celui qui
            // tourne.
            Page::Workflows => {
                let selected = self.workflows.selected().map(std::slice::from_ref);
                let list = usages::of_workflows(selected.unwrap_or_default(), &self.cfg.services);
                let online = self.online_of(list, &[usages::WORKFLOWS]);
                let running = self.workflows.online().cloned().unwrap_or_default();
                sent(online_sentence(&online.and(&running)))
            }
            // Le haut de la page dit pourquoi rien ne s'enregistre.
            Page::Settings if self.stored.frozen() || self.save_error.is_some() => None,
            Page::Settings => Some(Footer::Note(tr!("window.settings_are_saved_automatically"))),
            // « Modèles et services » le dit en tête des services.
            Page::Models | Page::Welcome => None,
        }
    }

    /// Ce qu'envoie la page d'une traduction : elle, et l'assistant quand il
    /// lit ce qu'elle écrit.
    fn translation_privacy(&self, activity: Activity, side: Side) -> (Reach, String) {
        let (reach, text) = self.flow_privacy(activity, side);
        let reads = self.flow_ui(side).running() && self.flow_engine(side).caps().text;
        let Some(online) = self.assistant.online().filter(|_| reads) else {
            return (reach, text);
        };
        match (reach, assistant_phrase(online)) {
            (_, None) => (reach, text),
            // « Rien ne quitte cet ordinateur » serait faux.
            (Reach::Local, Some(assistant)) => (online.reach(), assistant),
            (_, Some(assistant)) => (reach, format!("{text} {assistant}")),
        }
    }

    /// Où partent ces usages, clés et relais compris.
    pub(super) fn online(&mut self, names: &[&str]) -> Online {
        let list = usages::usages(&self.cfg, &self.chains);
        self.online_of(list, names)
    }

    /// [`Self::online`] sur des usages déjà établis (ceux d'un enchaînement).
    pub(super) fn online_of(&mut self, list: Vec<usages::Usage>, names: &[&str]) -> Online {
        let ready = self.engine_ready();
        usages::online_among(list, &self.cfg.services, names, ready)
    }

    /// Jusqu'où partent ces usages, et la phrase qui le dit.
    pub(super) fn online_sentence(
        &mut self,
        list: Vec<usages::Usage>,
        names: &[&str],
    ) -> (Reach, String) {
        online_sentence(&self.online_of(list, names))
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

/// Jusqu'où va ce qui est traité, et la phrase qui le dit.
fn online_sentence(online: &Online) -> (Reach, String) {
    (online.reach(), online_phrase(online))
}

/// La phrase de ce qui part en ligne. Chaque secours relaie son propre choix,
/// pas forcément le premier nommé : dit sans le nommer.
fn online_phrase(online: &Online) -> String {
    let comma = tr!("common.list_comma");
    let (main, backup) = (online.main.join(comma), online.backup.join(comma));
    match online.reach() {
        Reach::Local => tr!("common.nothing_leaves_this_computer").to_owned(),
        Reach::Backup => tr!("window.sent_online_as_a_backup_only"),
        Reach::Sent if backup.is_empty() => tr!("window.sent_online"),
        Reach::Sent => tr!("window.sent_online_only_as_a_backup"),
    }
}

/// La phrase de ce que l'assistant envoie, s'il envoie quelque chose.
fn assistant_phrase(online: &Online) -> Option<String> {
    let comma = tr!("common.list_comma");
    let (to, backup) = (online.main.join(comma), online.backup.join(comma));
    Some(match online.reach() {
        Reach::Local => return None,
        Reach::Backup => tr!("window.the_assistant_sends_the_text_as_a_backup"),
        Reach::Sent if backup.is_empty() => tr!("window.the_assistant_sends_the_text"),
        Reach::Sent => tr!("window.the_assistant_sends_the_text_and_a_backup"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chaque phrase nomme toutes les destinations, seulement celles-là.
    #[test]
    fn every_destination_is_named() {
        let some = |on: bool, name: &str| on.then(|| name.to_owned()).into_iter().collect();
        for (main, backup) in [(true, false), (false, true), (true, true)] {
            let online = Online {
                main: some(main, "Google"),
                backup: some(backup, "Mistral"),
            };
            for text in [online_phrase(&online), assistant_phrase(&online).unwrap()] {
                assert_eq!(text.contains("Google"), main, "{text}");
                assert_eq!(text.contains("Mistral"), backup, "{text}");
            }
        }
        assert_eq!(assistant_phrase(&Online::default()), None);
    }
}
