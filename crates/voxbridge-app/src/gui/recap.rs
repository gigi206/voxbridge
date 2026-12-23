//! « Résumé et questions » de la conversation : demandes au modèle du
//! résumé (sinon celui de « à dire »), réponses dont les heures mènent à la
//! phrase citée. Ce qu'on en voit : [`super::assistant_page`].

use eframe::egui;
use voxbridge_core::recap::{self, Request};
use voxbridge_core::transcript::{Transcript, clock};
use voxbridge_core::usages;

use super::VoxApp;
use crate::i18n::tr;
use crate::recap::{Recap, targets};
use crate::seance::lock_transcript;

pub(super) struct Exchange {
    /// Aucune question : un résumé.
    pub(super) question: Option<String>,
    pub(super) recap: Recap,
}

#[derive(Default)]
pub(super) struct RecapUi {
    pub(super) question: String,
    /// Une demande vient de partir : la liste doit montrer sa réponse.
    pub(super) show_latest: bool,
    pub(super) exchanges: Vec<Exchange>,
}

impl Exchange {
    /// La réponse telle qu'elle se lit, se copie et s'enregistre : noms
    /// donnés aux voix, heures citées.
    pub(super) fn readable(&self, t: &Transcript, text: &str) -> String {
        let text = recap::with_names(t, text);
        let pieces = recap::pieces(&text, &self.recap.lines, true);
        recap::to_text(&pieces, clock)
    }
}

impl RecapUi {
    pub(super) fn running(&self) -> bool {
        self.exchanges.iter().any(|e| e.recap.running())
    }
}

impl VoxApp {
    /// Pourquoi aucune demande ne peut partir (aucun modèle avec sa clé).
    pub(super) fn recap_blocked(&mut self) -> Option<String> {
        let keys = self.service_keys();
        let chain = self.cfg.assistant.recap_chain(&self.cfg.services);
        targets(&chain, self.gemini_source().map(|_| ""), |id| {
            keys.get(id).copied().unwrap_or(false).then(String::new)
        })
        .err()
    }

    /// Demande un résumé (`question` vide) ou pose une question sur la
    /// conversation ; la réponse s'ajoute aux échanges. Faux : rien à
    /// demander, rien n'est parti.
    pub(super) fn recap_ask(&mut self, question: Option<String>, ctx: &egui::Context) -> bool {
        let transcript = self.seance.transcript();
        let request: Option<Request> = {
            let t = lock_transcript(&transcript);
            match &question {
                Some(q) => recap::question(&t, q),
                None => recap::summary(&t),
            }
        };
        let sent = request.is_some();
        if let Some(request) = request {
            let chain = self.cfg.assistant.recap_chain(&self.cfg.services);
            let ctx = ctx.clone();
            let recap = Recap::start(request, chain, move || super::wake(&ctx));
            self.subtitles
                .recap
                .exchanges
                .push(Exchange { question, recap });
        }
        sent
    }

    /// Où part en ligne le texte d'un résumé ou d'une question, dit en une
    /// phrase (rien s'il reste sur cette machine).
    pub(super) fn recap_notice(&mut self) -> Option<String> {
        let ready = self.engine_ready();
        let online = usages::online(&self.cfg, &self.chains, &[usages::RECAP], ready);
        let main = online.main.join(tr!("common.list_comma"));
        let backup = online.backup.join(tr!("gui_recap.or"));
        let d = match online.reach() {
            usages::Reach::Local => return None,
            usages::Reach::Backup => {
                return Some(tr!("assistant_page.the_text_goes_to_only_as_a_backup"));
            }
            usages::Reach::Sent if backup.is_empty() => main,
            usages::Reach::Sent => tr!("gui_recap.or_as_a_backup"),
        };
        Some(tr!("assistant_page.the_text_goes_to_without_the"))
    }
}
