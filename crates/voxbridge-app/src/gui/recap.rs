//! « Résumé et questions » de la conversation : demandes au modèle du
//! résumé (sinon celui de « à dire »), réponses dont les heures mènent à la
//! phrase citée. Ce qu'on en voit : [`super::assistant_page`].

use eframe::egui;
use voxbridge_core::recap::{self, Line, Request};
use voxbridge_core::transcript::{Transcript, clock};
use voxbridge_core::usages;

use super::VoxApp;
use crate::i18n::tr;
use crate::recap::{Answer, Recap, targets};
use crate::seance::lock_transcript;
use crate::secrets::KeyId;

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
    /// La réponse `a` telle qu'elle se copie et s'enregistre.
    pub(super) fn readable(&self, t: &Transcript, a: &Answer) -> String {
        readable(t, &self.recap.lines, a)
    }
}

/// Noms donnés aux voix, heures citées ; coupée, elle le dit : qui la reçoit ne
/// voit pas la page.
fn readable(t: &Transcript, lines: &[Line], a: &Answer) -> String {
    let text = recap::with_names(t, &a.text);
    let mut text = recap::to_text(&recap::pieces(&text, lines, true), clock);
    if a.done == Some(Ok(true)) {
        text = format!(
            "{}\n\n[{}]",
            text.trim_end(),
            tr!("common.answer_incomplete")
        );
    }
    text
}

impl RecapUi {
    pub(super) fn running(&self) -> bool {
        self.exchanges.iter().any(|e| e.recap.running())
    }
}

impl VoxApp {
    /// Pourquoi aucune demande ne peut partir (aucun modèle avec sa clé).
    pub(super) fn recap_blocked(&mut self) -> Option<String> {
        self.request_keys();
        let chain = self.cfg.assistant.recap_chain(&self.cfg.services);
        targets(&chain, &|id: &KeyId| self.keys.read(id)).err()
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
        let online = self.online(&[usages::RECAP]);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Copié ou enregistré, un résumé coupé ne passe pas pour entier.
    #[test]
    fn a_cut_summary_says_so_once_copied() {
        let of = |cut| Answer {
            text: "Décision : on garde".into(),
            done: Some(Ok(cut)),
        };
        let t = Transcript::default();
        assert_eq!(readable(&t, &[], &of(false)), "Décision : on garde");
        assert_eq!(
            readable(&t, &[], &of(true)),
            "Décision : on garde\n\n[Réponse incomplète\u{a0}: le modèle s'est arrêté avant la fin.]"
        );
    }
}
