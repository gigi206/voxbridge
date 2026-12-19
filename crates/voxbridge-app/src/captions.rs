//! Texte d'un flux traduit, rangé en répliques : ce qui a été entendu et sa
//! traduction, côte à côte. Sert à la superposition (les dernières
//! répliques, qui défilent) et à la liste « En direct » de la page.
//!
//! Deux façons d'arriver :
//! - par fragments (Gemini) : quelques mots à la fois, l'entendu un peu
//!   avant sa traduction ; une réplique se ferme quand sa traduction finit
//!   une phrase et que la suivante commence, ou après un silence ;
//! - par phrases (chaîne locale) : chaque traduction arrive entière avec
//!   son original, au même instant ; une paire, une réplique.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use voxbridge_core::config::OnScreen;
use voxbridge_core::engine::{EngineEvent, TranscriptKind};

use crate::i18n::unspaced;
use crate::overlay::{self, Line, Order, OverlayError, SharedOverlay};

/// Sans texte nouveau pendant ce temps (s), la réplique suivante repart de
/// zéro, à l'écran aussi.
pub const PAUSE: f64 = 3.0;
/// Traduction sans fin de phrase au-delà de ce nombre de caractères : la
/// réplique se ferme au fragment suivant.
const LONG: usize = 280;
/// Répliques gardées pour la page.
const KEPT: usize = 200;
/// Répliques au plus réunies à l'écran (celles qui suivent le dernier
/// silence) : la superposition n'en montre que la fin.
const ON_SCREEN: usize = 3;

/// Comment le moteur envoie son texte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    Fragments,
    Sentences,
}

/// Une réplique : l'entendu et sa traduction.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub heard: String,
    pub translated: String,
    /// Arrivée du premier texte (s depuis le départ du flux).
    pub at: f64,
    /// Après un silence : l'écran repart d'elle.
    pub fresh: bool,
}

#[derive(Debug, Clone)]
pub struct Captions {
    arrival: Arrival,
    entries: VecDeque<Entry>,
    /// La dernière réplique reçoit encore du texte.
    open: bool,
    /// Sa traduction a fini une phrase (ou est trop longue).
    done: bool,
    /// Entendu de la réplique suivante, arrivé avant que la traduction de
    /// la précédente ne soit finie.
    next: String,
    last: Option<f64>,
}

impl Default for Captions {
    fn default() -> Self {
        Self::new(Arrival::Fragments)
    }
}

impl Captions {
    pub fn new(arrival: Arrival) -> Self {
        Self {
            arrival,
            entries: VecDeque::new(),
            open: false,
            done: false,
            next: String::new(),
            last: None,
        }
    }

    /// Le moteur change (flux redémarré) : la réplique en cours se ferme.
    pub fn set_arrival(&mut self, arrival: Arrival) {
        if arrival != self.arrival {
            self.arrival = arrival;
            self.open = false;
            self.next.clear();
        }
    }

    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    /// Texte reçu à `now` (s depuis le départ du flux).
    pub fn push(&mut self, kind: TranscriptKind, text: &str, now: f64) {
        if text.trim().is_empty() {
            return;
        }
        let pause = self.last.is_some_and(|t| now - t > PAUSE);
        self.last = Some(now);
        if pause {
            self.open = false;
        }
        match self.arrival {
            Arrival::Fragments => self.fragment(kind, text, now, pause),
            Arrival::Sentences => self.sentence(kind, text, now, pause),
        }
        while self.entries.len() > KEPT {
            self.entries.pop_front();
        }
    }

    fn fragment(&mut self, kind: TranscriptKind, text: &str, now: f64, pause: bool) {
        match kind {
            TranscriptKind::Translation => {
                if self.open && self.done {
                    self.open = false;
                }
                let entry = self.current(now, pause);
                append(&mut entry.translated, text, Arrival::Fragments);
                let t = &entry.translated;
                self.done = ends_sentence(t) || t.chars().count() > LONG;
            }
            TranscriptKind::Source => {
                // L'entendu a fini sa phrase et sa traduction a commencé :
                // ce qui suit va à la réplique suivante.
                let moved_on = self.open
                    && self
                        .entries
                        .back()
                        .is_some_and(|e| !e.translated.is_empty() && ends_sentence(&e.heard));
                if moved_on || (self.open && !self.next.is_empty()) {
                    append(&mut self.next, text, Arrival::Fragments);
                } else {
                    let entry = self.current(now, pause);
                    append(&mut entry.heard, text, Arrival::Fragments);
                }
            }
        }
    }

    fn sentence(&mut self, kind: TranscriptKind, text: &str, now: f64, pause: bool) {
        // Une paire par réplique, dans un ordre ou l'autre.
        let has = |e: &Entry| match kind {
            TranscriptKind::Translation => !e.translated.is_empty(),
            TranscriptKind::Source => !e.heard.is_empty(),
        };
        if self.open && self.entries.back().is_some_and(has) {
            self.open = false;
        }
        let entry = self.current(now, pause);
        let field = match kind {
            TranscriptKind::Translation => &mut entry.translated,
            TranscriptKind::Source => &mut entry.heard,
        };
        append(field, text, Arrival::Sentences);
    }

    /// Réplique ouverte, créée au besoin (avec l'entendu déjà arrivé pour
    /// elle).
    fn current(&mut self, now: f64, pause: bool) -> &mut Entry {
        if !self.open || self.entries.is_empty() {
            self.open = true;
            self.done = false;
            let heard = std::mem::take(&mut self.next);
            let fresh = pause || self.entries.is_empty();
            self.entries.push_back(Entry {
                heard: heard.trim_start().to_owned(),
                translated: String::new(),
                at: now,
                fresh,
            });
        }
        self.entries.back_mut().expect("réplique ouverte")
    }

    /// Ce que montre l'écran : les répliques depuis le dernier silence (les
    /// dernières seulement), entendu et traduction mis bout à bout.
    pub fn screen(&self) -> (String, String) {
        let from = self
            .entries
            .iter()
            .rposition(|e| e.fresh)
            .unwrap_or(0)
            .max(self.entries.len().saturating_sub(ON_SCREEN));
        let mut heard = String::new();
        let mut translated = String::new();
        for e in self.entries.iter().skip(from) {
            append(&mut heard, &e.heard, Arrival::Sentences);
            append(&mut translated, &e.translated, Arrival::Sentences);
        }
        append(&mut heard, &self.next, Arrival::Sentences);
        (heard, translated)
    }
}

/// Sous-titres d'un flux à l'écran : réglés dans la fenêtre, lus par le
/// fil du flux (sans redémarrer la traduction).
#[derive(Clone)]
pub struct ScreenSwitch(Arc<AtomicU8>);

impl ScreenSwitch {
    pub fn new(value: OnScreen) -> Self {
        let switch = Self(Arc::new(AtomicU8::new(0)));
        switch.set(value);
        switch
    }

    pub fn set(&self, value: OnScreen) {
        let code = OnScreen::ALL.iter().position(|v| *v == value).unwrap_or(0);
        self.0.store(code as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> OnScreen {
        OnScreen::ALL
            .get(usize::from(self.0.load(Ordering::Relaxed)))
            .copied()
            .unwrap_or_default()
    }
}

/// Superposition d'un flux traduit, nourrie depuis le fil du flux : elle
/// suit même quand la fenêtre de voxbridge est cachée. Fermée à la fin du
/// flux.
pub struct Feed {
    captions: Captions,
    switch: ScreenSwitch,
    overlay: SharedOverlay,
    origin: Instant,
    /// Dernier ordre envoyé.
    shown: Option<Order>,
    failed: bool,
}

impl Feed {
    pub fn new(switch: ScreenSwitch, arrival: Arrival) -> Self {
        Self {
            captions: Captions::new(arrival),
            switch,
            overlay: SharedOverlay::default(),
            origin: Instant::now(),
            shown: None,
            failed: false,
        }
    }

    /// Un événement du moteur (les niveaux arrivent dix fois par seconde :
    /// un réglage coupé efface l'écran aussitôt). Rend l'échec de la
    /// superposition, une fois.
    pub fn on_event(&mut self, event: &EngineEvent) -> Option<String> {
        if let EngineEvent::Transcript { kind, text, .. } = event {
            let now = self.origin.elapsed().as_secs_f64();
            self.captions.push(*kind, text, now);
        }
        if self.failed {
            return None;
        }
        // Les sous-titres d'une conversation occupent la même place.
        let busy = overlay::conversation_shown();
        let order = match self.switch.get() {
            _ if busy => Order::Hide,
            OnScreen::Off => Order::Hide,
            mode => self.order(mode),
        };
        // Rien encore à montrer : la superposition n'est pas lancée pour rien.
        let blank = match &order {
            Order::Hide => true,
            Order::Lines(lines) => lines.is_empty(),
            Order::Pair { heard, translation } => {
                heard.text.is_empty() && translation.text.is_empty()
            }
            _ => false,
        };
        if self.shown.as_ref() == Some(&order) || self.shown.is_none() && blank {
            return None;
        }
        match self.overlay.send(&order) {
            Ok(()) => {
                self.shown = Some(order);
                None
            }
            Err(OverlayError::Closed) => None,
            Err(OverlayError::Failed(e)) => {
                self.failed = true;
                Some(e)
            }
        }
    }

    fn order(&self, mode: OnScreen) -> Order {
        let (heard, translated) = self.captions.screen();
        let line = |text: String| Line {
            label: None,
            color: crate::theme::col::overlay().text,
            text,
        };
        if mode == OnScreen::WithOriginal {
            Order::Pair {
                heard: line(heard),
                translation: line(translated),
            }
        } else {
            Order::Lines(
                Some(translated)
                    .filter(|t| !t.is_empty())
                    .map(line)
                    .into_iter()
                    .collect(),
            )
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.overlay.close();
    }
}

/// Ajoute `text` à `to` : un fragment tel quel (il porte ses espaces), une
/// phrase après une espace, sauf entre deux écritures sans espaces.
fn append(to: &mut String, text: &str, arrival: Arrival) {
    if to.is_empty() {
        to.push_str(text.trim_start());
        return;
    }
    if arrival == Arrival::Sentences {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let len = to.trim_end().len();
        to.truncate(len);
        let joined =
            to.chars().last().is_some_and(unspaced) || text.chars().next().is_some_and(unspaced);
        if !joined {
            to.push(' ');
        }
        to.push_str(text);
    } else {
        to.push_str(text);
    }
}

/// Le texte finit une phrase (guillemets et parenthèses fermantes ignorés).
fn ends_sentence(text: &str) -> bool {
    let end = text.trim_end().trim_end_matches([
        '"', '»', '”', '’', '\'', ')', '」', '』', '）', ' ', '\u{a0}',
    ]);
    end.ends_with(['.', '!', '?', '…', '。', '！', '？'])
}

#[cfg(test)]
mod tests {
    use super::*;

    use TranscriptKind::{Source as S, Translation as T};

    fn feed(c: &mut Captions, items: &[(f64, TranscriptKind, &str)]) {
        for (at, kind, text) in items {
            c.push(*kind, text, *at);
        }
    }

    fn pairs(c: &Captions) -> Vec<(&str, &str)> {
        c.entries()
            .iter()
            .map(|e| (e.heard.as_str(), e.translated.as_str()))
            .collect()
    }

    /// Extrait d'un essai réel avec Gemini (journal de `e2e_incoming.sh`).
    const GEMINI: &[(f64, TranscriptKind, &str)] = &[
        (9.891, S, "to go on the stage, but"),
        (10.030, T, "pour monter sur scène,"),
        (10.782, S, " none of his friends"),
        (11.052, T, " mais aucun de ses"),
        (11.603, S, " could inform him"),
        (11.793, T, " amis ne pouvait l'informer"),
        (12.470, S, " of the preliminary"),
        (12.774, T, " des"),
        (13.488, S, " steps"),
        (13.794, T, " étapes préliminaires"),
        (14.578, S, " necessary for getting"),
        (14.807, T, " nécessaires pour"),
        (15.490, S, " on the stage."),
        (15.809, T, " monter sur scène."),
        (16.611, S, " It is true"),
        (16.849, T, " Il est vrai"),
        (17.547, S, " that the man in the"),
        (17.781, T, " que l'homme en"),
    ];

    #[test]
    fn gemini_fragments_make_one_entry_per_sentence() {
        let mut c = Captions::new(Arrival::Fragments);
        feed(&mut c, GEMINI);
        assert_eq!(
            pairs(&c),
            [
                (
                    "to go on the stage, but none of his friends could inform him of the \
                     preliminary steps necessary for getting on the stage.",
                    "pour monter sur scène, mais aucun de ses amis ne pouvait l'informer des \
                     étapes préliminaires nécessaires pour monter sur scène."
                ),
                (
                    "It is true that the man in the",
                    "Il est vrai que l'homme en"
                ),
            ]
        );
        // Pas de silence : l'écran garde la fin de la phrase précédente.
        let (heard, translated) = c.screen();
        assert!(heard.ends_with("on the stage. It is true that the man in the"));
        assert!(translated.ends_with("monter sur scène. Il est vrai que l'homme en"));
    }

    #[test]
    fn the_next_sentence_heard_early_waits_for_its_translation() {
        let mut c = Captions::new(Arrival::Fragments);
        feed(
            &mut c,
            &[
                (0.0, S, "We start now."),
                (0.2, T, "On commence"),
                (0.4, S, " Any questions?"),
                (0.6, T, " maintenant."),
                (0.8, T, " Des questions ?"),
            ],
        );
        assert_eq!(
            pairs(&c),
            [
                ("We start now.", "On commence maintenant."),
                ("Any questions?", "Des questions ?"),
            ]
        );
    }

    /// Extrait d'un essai réel en local : traduction puis original, au même
    /// instant.
    const LOCAL: &[(f64, TranscriptKind, &str)] = &[
        (6.791, T, "Bonjour à tous. Merci d’être venus"),
        (6.791, S, "Good morning everyone. Thanks for joining"),
        (
            12.109,
            T,
            "Euh, aujourd'hui nous devons décider du budget pour l'année prochaine",
        ),
        (
            12.109,
            S,
            "Uh today we need to decide on the budget for next year",
        ),
        (
            19.066,
            T,
            "Le premier point est le budget marketing, qui a augmenté d'environ",
        ),
        (
            19.066,
            S,
            "The first point is the marketing spend, which went up by about",
        ),
        (19.528, T, "uh, vingt pour cent en basse période"),
        (19.528, S, "um twenty percent last quarter"),
    ];

    #[test]
    fn local_sentences_pair_up_one_by_one() {
        let mut c = Captions::new(Arrival::Sentences);
        feed(&mut c, LOCAL);
        let got = pairs(&c);
        assert_eq!(got.len(), 4);
        assert_eq!(
            got[3],
            (
                "um twenty percent last quarter",
                "uh, vingt pour cent en basse période"
            )
        );
        let fresh: Vec<bool> = c.entries().iter().map(|e| e.fresh).collect();
        assert_eq!(fresh, [true, true, true, false]);
        // Après un silence, l'écran repart de la réplique qui suit.
        let (heard, translated) = c.screen();
        assert_eq!(
            heard,
            "The first point is the marketing spend, which went up by about um twenty \
             percent last quarter"
        );
        assert!(translated.starts_with("Le premier point"));
    }

    #[test]
    fn the_original_first_pairs_too() {
        let mut c = Captions::new(Arrival::Sentences);
        feed(
            &mut c,
            &[(1.0, S, "Hello."), (1.0, T, "Bonjour."), (1.5, S, "Bye.")],
        );
        assert_eq!(pairs(&c), [("Hello.", "Bonjour."), ("Bye.", "")]);
    }

    #[test]
    fn a_silence_starts_the_screen_afresh() {
        let mut c = Captions::new(Arrival::Fragments);
        feed(&mut c, &[(0.0, S, "One"), (0.3, T, "Un")]);
        feed(&mut c, &[(5.0, S, "Two"), (5.2, T, "Deux")]);
        assert_eq!(pairs(&c), [("One", "Un"), ("Two", "Deux")]);
        assert_eq!(c.screen(), ("Two".to_owned(), "Deux".to_owned()));
    }

    #[test]
    fn chinese_sentences_join_without_spaces() {
        let mut c = Captions::new(Arrival::Sentences);
        feed(
            &mut c,
            &[
                (0.0, T, "大家好。"),
                (0.0, S, "Hello all."),
                (1.0, T, "我们开始吧。"),
            ],
        );
        assert_eq!(c.screen().1, "大家好。我们开始吧。");
    }

    #[test]
    fn a_translation_without_a_full_stop_still_closes() {
        let mut c = Captions::new(Arrival::Fragments);
        let long = "mot ".repeat(80);
        feed(&mut c, &[(0.0, T, long.as_str()), (0.5, T, "suite")]);
        assert_eq!(c.entries().len(), 2);
    }

    #[test]
    fn the_screen_shows_what_was_chosen() {
        let switch = ScreenSwitch::new(OnScreen::Translation);
        let mut feed = Feed::new(switch.clone(), Arrival::Fragments);
        feed.captions.push(S, "Hello", 0.0);
        let texts = |order: Order| match order {
            Order::Lines(lines) => lines.into_iter().map(|l| l.text).collect::<Vec<_>>(),
            Order::Pair { heard, translation } => vec![heard.text, translation.text],
            _ => panic!("ordre inattendu"),
        };
        // Pas encore de traduction : rien.
        assert!(texts(feed.order(switch.get())).is_empty());
        feed.captions.push(T, "Bonjour", 0.2);
        assert_eq!(texts(feed.order(switch.get())), ["Bonjour"]);
        switch.set(OnScreen::WithOriginal);
        assert_eq!(texts(feed.order(switch.get())), ["Hello", "Bonjour"]);
        for value in OnScreen::ALL {
            switch.set(value);
            assert_eq!(switch.get(), value);
        }
    }

    #[test]
    fn sentence_ends_ignore_closing_quotes() {
        assert!(ends_sentence("Il a dit « oui. »"));
        assert!(ends_sentence("他说：“好。”"));
        assert!(!ends_sentence("pour monter sur scène,"));
    }
}
