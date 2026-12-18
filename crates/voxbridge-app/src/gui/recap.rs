//! « Résumé et questions » de l'onglet Conversation : demandes au modèle
//! choisi ici (sinon celui de l'assistant), réponses dont les heures mènent à la phrase citée.

use eframe::egui::{self, Margin, RichText};
use voxbridge_core::offers;
use voxbridge_core::recap::{self, Line, Piece, Request};
use voxbridge_core::transcript::Transcript;
use voxbridge_core::usages::{self, Sink};

use voxbridge_gemini::models::Family;

use super::assistant::state_label;
use super::subtitles::clock;
use super::text_models::text_model_combo;
use super::{Page, VoxApp};
use crate::recap::{Answer, Recap, targets};
use crate::subtitles::lock_transcript;
use crate::theme;

/// Hauteur des réponses au plus : l'historique reste visible dessous.
const ANSWERS_MAX_HEIGHT: f32 = 200.0;

struct Exchange {
    /// Aucune question : un résumé.
    question: Option<String>,
    recap: Recap,
}

#[derive(Default)]
pub(super) struct RecapUi {
    question: String,
    exchanges: Vec<Exchange>,
}

impl RecapUi {
    fn running(&self) -> bool {
        self.exchanges.iter().any(|e| e.recap.running())
    }
}

/// Réponse affichée ; la ligne citée sur laquelle on a cliqué.
fn answer(ui: &mut egui::Ui, t: &Transcript, exchange: &Exchange, a: &Answer) -> Option<Line> {
    let mut clicked = None;
    let done = a.done.is_some();
    let text = recap::with_names(t, &a.text);
    for line in recap::pieces(&text, &exchange.recap.lines, done) {
        if line.is_empty() {
            continue;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for piece in line {
                match piece {
                    Piece::Text(text) => {
                        ui.label(RichText::new(text).size(14.0).color(theme::col::text()));
                    }
                    Piece::Cited(lines) => {
                        for (i, line) in lines.iter().enumerate() {
                            if i > 0 {
                                ui.label(theme::hint(", "));
                            }
                            let time = RichText::new(clock(line.at)).monospace().size(11.0);
                            if ui
                                .link(time)
                                .on_hover_text("Voir ce passage dans l'historique")
                                .clicked()
                            {
                                clicked = Some(*line);
                            }
                        }
                    }
                }
            }
        });
    }
    match &a.done {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(theme::hint("réponse en cours…"));
            });
        }
        Some(Err(e)) => theme::callout(ui, theme::col::error(), e),
        Some(Ok(true)) => {
            ui.label(theme::hint("réponse coupée : trop longue").color(theme::col::warning()));
        }
        Some(Ok(false)) => {}
    }
    clicked
}

impl VoxApp {
    /// Pourquoi aucune demande ne peut partir (aucun modèle avec sa clé).
    fn recap_blocked(&mut self) -> Option<String> {
        let keys = self.service_keys();
        let chain = self.cfg.assistant.recap_chain(&self.cfg.services);
        targets(&chain, self.key.is_some().then_some(""), |id| {
            keys.get(id).copied().unwrap_or(false).then(String::new)
        })
        .err()
    }

    /// Modèle des résumés et des questions : à part, ou celui de l'assistant.
    fn recap_model(&mut self, ui: &mut egui::Ui) {
        let keys = self.service_keys();
        let listed = self.models.ids(Family::Text);
        let gemini_key = self.key.is_some();
        let services = &self.cfg.services;
        let a = &mut self.cfg.assistant;
        let mut manage = false;
        ui.horizontal(|ui| {
            ui.label(theme::sub("Modèle"));
            manage = text_model_combo(
                ui,
                "conversation_modele",
                &mut a.recap_model,
                &mut a.recap_service,
                &self.models,
                services,
                Some("comme l'Assistant"),
            );
            if a.recap_model.trim().is_empty() {
                a.recap_service = None;
                let model = match a.recap_chain(services).first() {
                    Some(Ok(ep)) if ep.service.is_none() => self.models.name(&ep.model),
                    Some(Ok(ep)) => ep.label(),
                    _ => "aucun".to_owned(),
                };
                ui.label(theme::hint(format!("actuellement {model}")));
            } else {
                let key = match &a.recap_service {
                    Some(id) => keys.get(id).copied().unwrap_or(false),
                    None => gemini_key,
                };
                let offer = offers::text(
                    &a.recap_model,
                    a.recap_service.as_ref(),
                    services,
                    key,
                    listed.as_deref(),
                );
                state_label(ui, &offer.state);
            }
        });
        if manage {
            self.page = Page::Models;
        }
    }

    /// Où part en ligne le texte d'un résumé ou d'une question (rien s'il
    /// reste sur cette machine).
    pub(super) fn recap_destination(&mut self) -> Option<String> {
        let keys = self.service_keys();
        let gemini = self.key.is_some();
        let online = usages::online(&self.cfg, &[usages::RECAP], |e| match &e.service {
            Some(id) => keys.get(id).copied().unwrap_or(false),
            None => e.sink != Sink::Google || gemini,
        });
        match (online.main.join(", "), online.backup.join(" ou ")) {
            (main, _) if main.is_empty() => None,
            (main, backup) if backup.is_empty() => Some(main),
            (main, backup) => Some(format!("{main}, ou {backup} en secours")),
        }
    }

    /// `ready` : la transcription est complète ou en cours (ni ouverture ni
    /// arrêt). Rend la ligne citée sur laquelle on a cliqué.
    pub(super) fn recap_panel(&mut self, ui: &mut egui::Ui, ready: bool) -> Option<Line> {
        let transcript = self.subtitles.transcript.clone();
        let written = transcript
            .as_ref()
            .is_some_and(|t| !lock_transcript(t).is_empty());
        theme::section(ui, "Résumé et questions");
        self.recap_model(ui);
        let blocked = self.recap_blocked();
        let sent = match self.recap_destination() {
            Some(d) => format!(
                "Le texte de la conversation part chez {d}. Les noms donnés aux voix n'y sont \
                 pas écrits."
            ),
            None => String::new(),
        };
        let r = &mut self.subtitles.recap;
        let running = r.running();
        let can_ask = ready && written && blocked.is_none() && !running;
        let why_not = match &blocked {
            Some(e) => e.as_str(),
            None if running => "une réponse est en cours",
            None if !written => "rien n'est encore écrit",
            None => "la conversation démarre ou s'arrête",
        };
        // Demande à envoyer : aucune question pour un résumé.
        let mut wanted: Option<Option<String>> = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(can_ask, egui::Button::new("Résumer"))
                .on_hover_text(&sent)
                .on_disabled_hover_text(why_not)
                .clicked()
            {
                wanted = Some(None);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let asked = !r.question.trim().is_empty();
                let mut send = ui
                    .add_enabled(can_ask && asked, egui::Button::new("Demander"))
                    .on_hover_text(&sent)
                    .on_disabled_hover_text(if can_ask {
                        "écrire une question"
                    } else {
                        why_not
                    })
                    .clicked();
                let field = ui.add(
                    theme::field(&mut r.question)
                        .id_salt("conversation_question")
                        .hint_text("Poser une question sur la conversation")
                        .char_limit(500)
                        .desired_width(ui.available_width()),
                );
                send |= can_ask
                    && asked
                    && field.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if send {
                    wanted = Some(Some(std::mem::take(&mut r.question)));
                }
            });
        });
        if let Some(e) = &blocked {
            ui.label(theme::hint(e).color(theme::col::warning()));
        }
        let transcript = transcript?;
        if let Some(question) = wanted {
            let request: Option<Request> = {
                let t = lock_transcript(&transcript);
                match &question {
                    Some(q) => recap::question(&t, q),
                    None => recap::summary(&t),
                }
            };
            if let Some(request) = request {
                let chain = self.cfg.assistant.recap_chain(&self.cfg.services);
                let ctx = ui.ctx().clone();
                let recap = Recap::start(request, chain, move || ctx.request_repaint());
                self.subtitles
                    .recap
                    .exchanges
                    .push(Exchange { question, recap });
            }
        }
        self.recap_answers(ui, &transcript)
    }

    fn recap_answers(
        &mut self,
        ui: &mut egui::Ui,
        transcript: &crate::subtitles::SharedTranscript,
    ) -> Option<Line> {
        let r = &mut self.subtitles.recap;
        if r.exchanges.is_empty() {
            return None;
        }
        let mut clicked = None;
        let mut closed = None;
        theme::sunken(ui, Margin::same(10), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("conversation_reponses")
                .max_height(ANSWERS_MAX_HEIGHT)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let t = lock_transcript(transcript);
                    // La dernière demande en haut.
                    for (i, e) in r.exchanges.iter().enumerate().rev() {
                        let a = e.recap.answer();
                        ui.push_id(i, |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let label = if a.done.is_some() {
                                            "Effacer"
                                        } else {
                                            "Annuler"
                                        };
                                        if ui.small_button(label).clicked() {
                                            closed = Some(i);
                                        }
                                        if matches!(a.done, Some(Ok(_)))
                                            && ui.small_button("Copier").clicked()
                                        {
                                            let text = recap::with_names(&t, &a.text);
                                            let p = recap::pieces(&text, &e.recap.lines, true);
                                            ui.ctx().copy_text(recap::to_text(&p, clock));
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                let title =
                                                    e.question.as_deref().unwrap_or("Résumé");
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(title)
                                                            .font(theme::semibold(14.0))
                                                            .color(theme::col::text()),
                                                    )
                                                    .wrap(),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                            if let Some(line) = answer(ui, &t, e, &a) {
                                clicked = Some(line);
                            }
                        });
                        if i > 0 {
                            ui.separator();
                        }
                    }
                });
        });
        ui.label(theme::hint(
            "Le modèle peut se tromper : cliquer sur une heure montre le passage.",
        ));
        if let Some(i) = closed {
            r.exchanges.remove(i);
        }
        clicked
    }
}
