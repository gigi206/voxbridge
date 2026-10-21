//! Réponse de l'assistant à l'écran (superposition, onglet) : ce que montre
//! chaque événement de l'assistant, et quand la réponse se cache. Logique
//! pure, horloge de la session (secondes).
//!
//! - Un appui qui ramène la réponse déjà à l'écran (rien de nouveau dit
//!   depuis) la cache ; s'il en amène une autre, elle la remplace.
//! - Une mise à jour (texte devenu définitif) garde l'ancienne réponse
//!   jusqu'à son premier morceau, pour ne jamais laisser l'écran vide.
//! - Une réponse finie se cache [`ANSWER_HIDE_AFTER`] après sa fin ;
//!   « pas encore transcrite », après [`NOTICE_HIDE_AFTER`].
//! - Fiches du mode auto (si elles vont à l'écran) : montrées quand aucune
//!   réponse n'y est (une réponse demandée passe avant), celles d'une même
//!   demande réunies, cachées comme une réponse.

use std::collections::BTreeMap;

use voxbridge_core::assistant::{Card, CardKind};

use super::AssistantEvent;
use crate::overlay::{Answer, AnswerState};

/// Réponse finie (ou en échec) : cachée après ce délai. Provisoire.
pub const ANSWER_HIDE_AFTER: f64 = 20.0;
/// Message « pas encore transcrite » : caché après ce délai.
pub const NOTICE_HIDE_AFTER: f64 = 6.0;
/// Fiches arrivées à moins de tant de la première à l'écran : même demande,
/// réunies.
const CARD_BATCH: f64 = 1.0;

pub fn kind_label(kind: CardKind) -> &'static str {
    match kind {
        CardKind::Question => "question",
        CardKind::Verification => "vérification",
        CardKind::Term => "terme",
    }
}

/// Texte reçu pour une demande.
#[derive(Debug, Default)]
struct Received {
    text: String,
    done: bool,
    failed: Option<String>,
}

#[derive(Debug, Default)]
pub struct AnswerScreen {
    answers: BTreeMap<u64, Received>,
    /// Demande dont la réponse est à l'écran, et si c'est une mise à jour.
    shown: Option<(u64, bool)>,
    /// Mise à jour en route : remplace la réponse à son premier morceau.
    update: Option<u64>,
    view: Option<Answer>,
    /// Instant à partir duquel la réponse à l'écran se cache, et le délai.
    hide: Option<(f64, f64)>,
    /// Fiches du mode auto à l'écran.
    cards: bool,
    /// Arrivée de la première fiche à l'écran.
    card_at: Option<f64>,
}

impl AnswerScreen {
    pub fn new(cards_on_screen: bool) -> Self {
        Self {
            cards: cards_on_screen,
            ..Self::default()
        }
    }

    /// Ce qui est à l'écran (`None` : rien).
    pub fn view(&self) -> Option<&Answer> {
        self.view.as_ref()
    }

    /// Événement de l'assistant ; vrai si l'écran change.
    pub fn on_event(&mut self, event: &AssistantEvent) -> bool {
        let before = self.view.clone();
        match event {
            AssistantEvent::Waiting { .. } => {
                self.show_state(AnswerState::Waiting);
            }
            AssistantEvent::TextPending { .. } => {
                if self.view.as_ref().map(|v| v.state) == Some(AnswerState::Waiting) {
                    self.show_state(AnswerState::TextPending);
                }
            }
            AssistantEvent::NoText { at } => {
                self.show_state(AnswerState::NoText);
                self.hide = Some((*at, NOTICE_HIDE_AFTER));
            }
            AssistantEvent::Show { id, at } => {
                if self.view.is_some() && self.shown.map(|(s, _)| s) == Some(*id) {
                    // Rien de nouveau depuis : l'appui cache la réponse.
                    self.clear();
                } else {
                    self.shown = Some((*id, false));
                    self.update = None;
                    self.refresh(*at);
                }
            }
            AssistantEvent::Asked {
                id,
                wanted,
                update,
                at,
            } => {
                self.answers.entry(*id).or_default();
                if *update {
                    // Réponse cachée entre-temps : la mise à jour ne la ramène pas.
                    if self.shown.is_some() {
                        self.update = Some(*id);
                    }
                } else if *wanted {
                    self.shown = Some((*id, false));
                    self.update = None;
                    self.refresh(*at);
                }
            }
            AssistantEvent::Piece { id, piece, at } => {
                self.answers.entry(*id).or_default().text.push_str(piece);
                self.take_update(*id);
                self.refresh_if_shown(*id, *at);
            }
            AssistantEvent::Answered { id, text, at } => {
                let r = self.answers.entry(*id).or_default();
                r.text = text.clone();
                r.done = true;
                self.take_update(*id);
                self.refresh_if_shown(*id, *at);
            }
            AssistantEvent::AnswerFailed { id, message, at } => {
                self.answers.entry(*id).or_default().failed = Some(message.clone());
                if self.update == Some(*id) {
                    // Mise à jour ratée : l'ancienne réponse reste.
                    self.update = None;
                }
                self.refresh_if_shown(*id, *at);
            }
            AssistantEvent::Card { card, at } => self.show_card(card, *at),
            AssistantEvent::CardsFailed { .. } | AssistantEvent::Calls { .. } => {}
        }
        self.view != before
    }

    /// À `now` : la réponse se cache à son heure ; vrai si l'écran change.
    pub fn tick(&mut self, now: f64) -> bool {
        match self.hide {
            Some((from, after)) if now - from >= after => {
                self.clear();
                true
            }
            _ => false,
        }
    }

    /// Fiche : à l'écran si rien d'autre n'y est.
    fn show_card(&mut self, card: &Card, at: f64) {
        if !self.cards {
            return;
        }
        let title = format!("{} ({})", kind_label(card.kind), card.name);
        match &mut self.view {
            Some(v)
                if v.state == AnswerState::Card
                    && self.card_at.is_some_and(|first| at - first <= CARD_BATCH) =>
            {
                v.title = format!("{} · {title}", v.title);
                v.text = format!("{}  ·  {}", v.text, card.text);
            }
            Some(v) if v.state != AnswerState::Card => return,
            _ => {
                self.card_at = Some(at);
                self.view = Some(Answer {
                    state: AnswerState::Card,
                    update: false,
                    title,
                    text: card.text.clone(),
                });
            }
        }
        self.shown = None;
        self.update = None;
        self.hide = Some((at, ANSWER_HIDE_AFTER));
    }

    fn clear(&mut self) {
        self.view = None;
        self.shown = None;
        self.update = None;
        self.hide = None;
    }

    fn show_state(&mut self, state: AnswerState) {
        self.shown = None;
        self.update = None;
        self.hide = None;
        self.view = Some(Answer {
            state,
            update: false,
            title: String::new(),
            text: String::new(),
        });
    }

    fn take_update(&mut self, id: u64) {
        if self.update == Some(id) {
            self.update = None;
            self.shown = Some((id, true));
        }
    }

    fn refresh_if_shown(&mut self, id: u64, at: f64) {
        if self.shown.map(|(s, _)| s) == Some(id) {
            self.refresh(at);
        }
    }

    /// Met à l'écran la réponse montrée, dans son état du moment.
    fn refresh(&mut self, at: f64) {
        let Some((id, update)) = self.shown else {
            return;
        };
        let r = self.answers.entry(id).or_default();
        let (state, text) = match &r.failed {
            Some(message) if r.text.trim().is_empty() => (AnswerState::Failed, message.clone()),
            Some(_) => (AnswerState::Incomplete, r.text.clone()),
            None if r.done => (AnswerState::Done, r.text.clone()),
            None if r.text.is_empty() => (AnswerState::Waiting, String::new()),
            None => (AnswerState::Streaming, r.text.clone()),
        };
        let finished = matches!(
            state,
            AnswerState::Done | AnswerState::Incomplete | AnswerState::Failed
        );
        self.hide = finished.then_some((at, ANSWER_HIDE_AFTER));
        self.view = Some(Answer {
            state,
            update,
            title: String::new(),
            text,
        });
    }
}

#[cfg(test)]
mod tests {
    use voxbridge_core::transcript::Voice;

    use super::*;

    fn piece(id: u64, piece: &str, at: f64) -> AssistantEvent {
        AssistantEvent::Piece {
            id,
            piece: piece.into(),
            at,
        }
    }

    fn answered(id: u64, text: &str, at: f64) -> AssistantEvent {
        AssistantEvent::Answered {
            id,
            text: text.into(),
            at,
        }
    }

    fn asked(id: u64, wanted: bool, update: bool, at: f64) -> AssistantEvent {
        AssistantEvent::Asked {
            id,
            wanted,
            update,
            at,
        }
    }

    fn state(s: &AnswerScreen) -> Option<(AnswerState, bool, &str)> {
        s.view().map(|v| (v.state, v.update, v.text.as_str()))
    }

    #[test]
    fn a_ready_answer_is_shown_then_hidden_by_the_same_press_or_in_time() {
        let mut s = AnswerScreen::default();
        // Calcul d'avance : rien à l'écran tant qu'aucun appui ne le montre.
        assert!(!s.on_event(&asked(0, false, false, 1.0)));
        s.on_event(&piece(0, "En mai ", 1.5));
        assert!(!s.on_event(&answered(0, "En mai 2018.", 1.8)));
        assert_eq!(state(&s), None);
        assert!(s.on_event(&AssistantEvent::Show { id: 0, at: 3.0 }));
        assert_eq!(state(&s), Some((AnswerState::Done, false, "En mai 2018.")));
        // 2ᵉ appui, rien de nouveau dit : même réponse, donc cachée.
        assert!(s.on_event(&AssistantEvent::Show { id: 0, at: 4.0 }));
        assert_eq!(state(&s), None);
        // Remontrée, puis cachée 20 s après.
        s.on_event(&AssistantEvent::Show { id: 0, at: 5.0 });
        assert!(!s.tick(5.0 + ANSWER_HIDE_AFTER - 0.1));
        assert!(s.tick(5.0 + ANSWER_HIDE_AFTER));
        assert_eq!(state(&s), None);
    }

    #[test]
    fn a_new_answer_replaces_the_one_on_screen() {
        let mut s = AnswerScreen::default();
        s.on_event(&asked(0, true, false, 1.0));
        s.on_event(&answered(0, "Première.", 1.5));
        // L'interlocuteur a reparlé : l'appui en amène une autre.
        s.on_event(&AssistantEvent::Waiting { at: 9.0 });
        assert_eq!(state(&s), Some((AnswerState::Waiting, false, "")));
        s.on_event(&asked(1, true, false, 9.5));
        assert_eq!(state(&s), Some((AnswerState::Waiting, false, "")));
        s.on_event(&piece(1, "Deuxième", 10.0));
        assert_eq!(state(&s), Some((AnswerState::Streaming, false, "Deuxième")));
        // La réponse en cours ne se cache pas.
        assert!(!s.tick(40.0));
        s.on_event(&answered(1, "Deuxième.", 41.0));
        assert_eq!(state(&s), Some((AnswerState::Done, false, "Deuxième.")));
    }

    #[test]
    fn an_update_keeps_the_old_text_until_its_first_piece() {
        let mut s = AnswerScreen::default();
        s.on_event(&asked(3, true, false, 1.0));
        s.on_event(&answered(3, "Le budget ?", 2.0));
        s.on_event(&asked(4, true, true, 3.0));
        assert_eq!(state(&s), Some((AnswerState::Done, false, "Le budget ?")));
        s.on_event(&piece(4, "En mai 2018", 3.5));
        assert_eq!(
            state(&s),
            Some((AnswerState::Streaming, true, "En mai 2018"))
        );
        s.on_event(&answered(4, "En mai 2018.", 4.0));
        assert_eq!(state(&s), Some((AnswerState::Done, true, "En mai 2018.")));
        // Le délai repart de la fin de la mise à jour.
        assert!(!s.tick(2.0 + ANSWER_HIDE_AFTER));
        assert!(s.tick(4.0 + ANSWER_HIDE_AFTER));
        // Mise à jour d'une réponse cachée : rien ne revient.
        s.on_event(&asked(5, true, true, 30.0));
        s.on_event(&answered(5, "Autre.", 31.0));
        assert_eq!(state(&s), None);
    }

    #[test]
    fn a_failed_update_keeps_the_old_answer() {
        let mut s = AnswerScreen::default();
        s.on_event(&asked(1, true, false, 1.0));
        s.on_event(&answered(1, "Réponse.", 2.0));
        s.on_event(&asked(2, true, true, 3.0));
        s.on_event(&AssistantEvent::AnswerFailed {
            id: 2,
            message: "délai dépassé".into(),
            at: 4.0,
        });
        assert_eq!(state(&s), Some((AnswerState::Done, false, "Réponse.")));
    }

    #[test]
    fn waiting_states_and_failures_are_shown() {
        let mut s = AnswerScreen::default();
        s.on_event(&AssistantEvent::Waiting { at: 1.0 });
        assert!(s.on_event(&AssistantEvent::TextPending { at: 4.0 }));
        assert_eq!(state(&s), Some((AnswerState::TextPending, false, "")));
        // Pas de texte au bout de l'attente : message, caché après 6 s.
        s.on_event(&AssistantEvent::NoText { at: 11.0 });
        assert_eq!(state(&s), Some((AnswerState::NoText, false, "")));
        assert!(!s.tick(11.0 + NOTICE_HIDE_AFTER - 0.1));
        assert!(s.tick(11.0 + NOTICE_HIDE_AFTER));
        // Réponse coupée en cours de route : son début, marqué incomplet.
        s.on_event(&asked(7, true, false, 20.0));
        s.on_event(&piece(7, "TCP garantit", 20.5));
        s.on_event(&AssistantEvent::AnswerFailed {
            id: 7,
            message: "coupure réseau".into(),
            at: 21.0,
        });
        assert_eq!(
            state(&s),
            Some((AnswerState::Incomplete, false, "TCP garantit"))
        );
        // Échec sans texte : le message.
        s.on_event(&asked(8, true, false, 30.0));
        s.on_event(&AssistantEvent::AnswerFailed {
            id: 8,
            message: "quota atteint".into(),
            at: 31.0,
        });
        assert_eq!(
            state(&s),
            Some((AnswerState::Failed, false, "quota atteint"))
        );
        assert!(s.tick(31.0 + ANSWER_HIDE_AFTER));
    }

    fn card(kind: CardKind, name: &str, text: &str, at: f64) -> AssistantEvent {
        AssistantEvent::Card {
            card: Card {
                kind,
                reply: 3,
                voice: Voice::Them,
                name: name.into(),
                text: text.into(),
            },
            at,
        }
    }

    fn titled(s: &AnswerScreen) -> Option<(AnswerState, &str, &str)> {
        s.view()
            .map(|v| (v.state, v.title.as_str(), v.text.as_str()))
    }

    #[test]
    fn cards_go_on_screen_only_if_asked_and_never_over_an_answer() {
        let mut off = AnswerScreen::new(false);
        assert!(!off.on_event(&card(CardKind::Question, "Interlocuteur", "52 min.", 1.0)));
        assert_eq!(off.view(), None);

        let mut s = AnswerScreen::new(true);
        s.on_event(&card(
            CardKind::Verification,
            "Interlocuteur",
            "330 m.",
            1.0,
        ));
        // Même demande : réunies.
        s.on_event(&card(CardKind::Term, "Moi", "Serverless : …", 1.3));
        assert_eq!(
            titled(&s),
            Some((
                AnswerState::Card,
                "vérification (Interlocuteur) · terme (Moi)",
                "330 m.  ·  Serverless : …"
            ))
        );
        // Demande suivante : remplace.
        s.on_event(&card(CardKind::Question, "Interlocuteur", "52 min.", 9.0));
        assert_eq!(
            titled(&s),
            Some((AnswerState::Card, "question (Interlocuteur)", "52 min."))
        );
        // Une réponse demandée passe avant, et n'est pas remplacée par une fiche.
        s.on_event(&AssistantEvent::Waiting { at: 10.0 });
        s.on_event(&asked(1, true, false, 10.5));
        s.on_event(&answered(1, "En mai 2018.", 11.0));
        s.on_event(&card(CardKind::Question, "Interlocuteur", "autre", 12.0));
        assert_eq!(state(&s), Some((AnswerState::Done, false, "En mai 2018.")));
        // Réponse cachée : la fiche suivante revient, puis se cache à son heure.
        s.on_event(&AssistantEvent::Show { id: 1, at: 13.0 });
        assert_eq!(state(&s), None);
        s.on_event(&card(CardKind::Term, "Moi", "TCP : …", 14.0));
        assert_eq!(titled(&s).map(|t| t.0), Some(AnswerState::Card));
        assert!(!s.tick(14.0 + ANSWER_HIDE_AFTER - 0.1));
        assert!(s.tick(14.0 + ANSWER_HIDE_AFTER));
    }

    #[test]
    fn a_shown_answer_still_in_progress_fills_in() {
        let mut s = AnswerScreen::default();
        s.on_event(&asked(2, false, false, 1.0));
        // Appui pendant le calcul d'avance : à l'écran, en attente de texte.
        s.on_event(&AssistantEvent::Show { id: 2, at: 1.2 });
        assert_eq!(state(&s), Some((AnswerState::Waiting, false, "")));
        s.on_event(&piece(2, "Oui", 1.5));
        assert_eq!(state(&s), Some((AnswerState::Streaming, false, "Oui")));
    }
}
