//! Mode auto : une demande de fiches par réplique terminée ([`Auto`]), et le tri
//! qui écarte celles qui ne la valent pas.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::Deserialize;

use super::replies::*;
use super::turns::*;
use super::{RETRY_FIRST, RETRY_MAX};
use crate::transcript::Transcript;

/// Mode auto : une réplique encore en cours est analysée quand même si son
/// plus vieux texte non analysé attend depuis ce délai (monologue). Provisoire.
pub const AUTO_MAX_WAIT: f64 = 8.0;

/// Nature d'une fiche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardKind {
    /// Question de connaissance ou de calcul : réponse que Moi peut dire.
    Question,
    /// Affirmation fausse ou douteuse : correction.
    Verification,
    /// Terme technique ou sigle : définition.
    Term,
}

impl CardKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "question" => Some(Self::Question),
            "verification" => Some(Self::Verification),
            "terme" => Some(Self::Term),
            _ => None,
        }
    }
}

/// Fiche telle que le modèle la renvoie (JSON imposé).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawCard {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "replique")]
    pub reply: i64,
    #[serde(rename = "texte")]
    pub text: String,
}

/// Fiche retenue.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub kind: CardKind,
    /// Réplique visée, dans l'instantané envoyé.
    pub reply: usize,
    pub name: String,
    pub text: String,
}

/// Demande de fiches à envoyer.
#[derive(Debug, Clone, Default)]
pub struct CardsRequest {
    pub prompt: String,
    pub from: usize,
    pub upto: usize,
    /// Répliques envoyées : les numéros des fiches s'y rapportent, pas à la
    /// transcription du moment (sa numérotation peut changer).
    sent: Vec<Reply>,
    /// Segments couverts : analysés si la demande aboutit.
    segments: Vec<SegmentKey>,
}

/// Tri du mode auto par un modèle de décision (API System One, E5b-E7) :
/// une question oui/non par réplique, avec les 2 précédentes en contexte. La
/// seule des questions essayées qui garde toutes les erreurs du dialogue
/// d'essai tout en écartant l'échange courant (`samples/assistant/`).
pub const TRIAGE_QUESTION: &str = "monde_en";

pub const TRIAGE_INSTRUCTIONS: &str = "Does the new line say something about the world in general, \
     not only about the speakers' own lives, that someone could look up?";

const TRIAGE_CONTEXT: usize = 2;

/// Réplique à faire juger par le modèle de décision.
#[derive(Debug, Clone, PartialEq)]
pub struct TriageItem {
    /// À rendre avec le verdict ([`Auto::verdict`]).
    pub key: String,
    /// Texte envoyé (`state` de System One), tel que mesuré.
    pub state: String,
}

/// Ce que le mode auto demande à `now`.
#[derive(Debug)]
pub enum AutoStep {
    Wait,
    /// Répliques à juger avant de décider.
    Triage(Vec<TriageItem>),
    Send(CardsRequest),
}

#[derive(Debug, Default)]
struct Verdicts {
    /// Réplique (segments et texte) → gardée.
    given: HashMap<String, bool>,
    asked: HashSet<String>,
}

/// Mode auto : quand demander des fiches, et lesquelles garder.
#[derive(Debug, Default)]
pub struct Auto {
    analysed: HashSet<SegmentKey>,
    in_flight: bool,
    failures: u32,
    retry_at: f64,
    /// Segments de la dernière demande, refusée par le modèle.
    declined: HashSet<SegmentKey>,
    /// Segments refusés deux fois de suite : plus jamais envoyés.
    left_out: HashSet<SegmentKey>,
    /// Segments d'avant le démarrage ([`Auto::seen`]) qu'aucune demande
    /// réussie n'a portés : l'un d'eux peut être ce que le modèle refuse.
    unproven: HashSet<SegmentKey>,
    given: Vec<Card>,
    /// Tri actif : une réplique écartée ne déclenche jamais de demande, elle
    /// part avec la suivante gardée.
    triage: Option<Verdicts>,
    /// Ce qui est écrit, à la version de la transcription.
    written: Option<(u64, Arc<Written>)>,
}

/// Répliques terminées et heures d'arrivée de leurs segments.
#[derive(Debug)]
struct Written {
    replies: Vec<Reply>,
    arrived: HashMap<SegmentKey, f64>,
}

/// Ce qui est jugé : les segments d'une réplique et son texte, sans son nom
/// (une 2ᵉ voix confirmée change « Interlocuteur » en « Interlocuteur 1 »,
/// répliques passées comprises).
fn triage_key(r: &Reply) -> String {
    format!("{:?}\u{1f}{}", r.segments, r.text)
}

/// Texte jugé pour la réplique `i` : les 2 précédentes, puis elle.
fn triage_state(all: &[Reply], i: usize) -> String {
    let context: Vec<(&str, &str)> = all[i.saturating_sub(TRIAGE_CONTEXT)..i]
        .iter()
        .map(|r| (r.name.as_str(), r.text.as_str()))
        .collect();
    triage_text(&context, &all[i].name, &all[i].text)
}

/// Place des répliques jugées, en octets : d3-mini refuse une demande de plus
/// de 512 jetons ([`crate::local_decision`]), dont 150 environ de consigne. En
/// octets, un caractère chinois ou japonais, qui vaut souvent un jeton, compte
/// pour trois. Les textes mesurés en font moins de 500.
const TRIAGE_ROOM: usize = 1_000;

/// La fin de `text` qui tient dans `room` octets, sans mot coupé là où
/// l'écriture les sépare ; rien plutôt que quelques lettres.
fn ending(text: &str, room: usize) -> &str {
    const SCRAP: usize = 40;
    if text.len() <= room {
        return text;
    }
    if room < SCRAP {
        return "";
    }
    let end = &text[text.ceil_char_boundary(text.len() - room)..];
    match end.find(char::is_whitespace) {
        Some(at) if at < SCRAP => end[at..].trim_start(),
        _ => end,
    }
}

/// Texte jugé par le tri (et par le réglage du seuil) : les répliques
/// précédentes (voix, texte), puis la nouvelle, tel que mesuré ; trop longues,
/// la fin de la nouvelle d'abord, puis celle des précédentes.
pub fn triage_text(context: &[(&str, &str)], name: &str, text: &str) -> String {
    let text = ending(text, TRIAGE_ROOM);
    let mut left = TRIAGE_ROOM - text.len();
    let mut lines = Vec::new();
    for (n, t) in context.iter().rev() {
        let t = ending(t, left);
        left -= t.len();
        if !t.is_empty() {
            lines.insert(0, format!("{n} : {t}"));
        }
    }
    let head = if lines.is_empty() {
        String::new()
    } else {
        format!(
            "Conversation en cours (transcription automatique) :\n{}\n\n",
            lines.join("\n")
        )
    };
    format!("{head}Nouvelle réplique, de {name} : « {text} »")
}

impl Auto {
    pub fn new() -> Self {
        Self::default()
    }

    /// Avec tri : à piloter par [`Auto::step`].
    pub fn with_triage() -> Self {
        Self {
            triage: Some(Verdicts::default()),
            ..Self::default()
        }
    }

    /// Répliques déjà écrites au démarrage (la séance continue d'un arrêt à
    /// l'autre) : vues, jamais réexaminées ; seules les suivantes comptent.
    pub fn seen(&mut self, t: &Transcript) {
        for r in replies_with(t, false, &self.left_out) {
            self.unproven.extend(&r.segments);
            self.analysed.extend(r.segments);
        }
    }

    /// Verdict du modèle de décision pour [`TriageItem::key`] (gardée aussi
    /// quand le tri échoue : la réplique part comme sans tri).
    pub fn verdict(&mut self, key: &str, keep: bool) {
        if let Some(v) = self.triage.as_mut() {
            v.asked.remove(key);
            v.given.insert(key.to_owned(), keep);
        }
    }

    /// Les répliques écrites, refaites quand la transcription change : on
    /// les demande dix fois par seconde.
    fn written(&mut self, t: &Transcript) -> Arc<Written> {
        let revision = t.revision();
        if let Some((at, written)) = &self.written
            && *at == revision
        {
            return written.clone();
        }
        let written = Arc::new(Written {
            replies: replies_with(t, false, &self.left_out),
            arrived: t
                .entries()
                .iter()
                .map(|e| ((e.track, e.id), e.arrived))
                .collect(),
        });
        self.written = Some((revision, written.clone()));
        written
    }

    /// Ce qu'il faut faire à `now`. Une demande part quand une réplique
    /// terminée (sa voix ne parle plus, plus de texte provisoire) contient du
    /// texte pas encore analysé, ou que ce texte attend depuis
    /// [`AUTO_MAX_WAIT`]. Avec tri, il faut en plus qu'une des répliques non
    /// analysées soit gardée ; les écartées ne comptent pas pour l'attente
    /// maximale (sinon une réplique écartée ancienne ferait partir les
    /// suivantes inachevées). Une réplique est jugée dès qu'elle est complète
    /// (suivie d'une autre, ou terminée) ou qu'elle attend depuis
    /// [`AUTO_MAX_WAIT`], sur son texte définitif ; un texte qui s'allonge est
    /// rejugé.
    pub fn step(&mut self, t: &Transcript, now: f64) -> AutoStep {
        let written = self.written(t);
        let (all, arrived) = (&written.replies, &written.arrived);
        let analysed = &self.analysed;
        let new = |r: &Reply| r.segments.iter().any(|k| !analysed.contains(k));
        let (Some(first), Some(last)) = (all.iter().position(new), all.iter().rposition(new))
        else {
            return AutoStep::Wait;
        };
        // Plus vieux texte non analysé d'une réplique.
        let oldest = |r: &Reply| {
            r.segments
                .iter()
                .filter(|k| !analysed.contains(k))
                .filter_map(|k| arrived.get(k).copied())
                .reduce(f64::min)
        };
        let pending = &all[first..=last];
        let finished = settled(t, all[last].voice) && !pending.iter().any(|r| r.provisional);
        let mut items = Vec::new();
        if let Some(v) = self.triage.as_ref() {
            for (i, r) in all.iter().enumerate().take(last + 1).skip(first) {
                let complete = i < last || finished;
                let overdue = oldest(r).is_some_and(|o| now - o >= AUTO_MAX_WAIT);
                let key = triage_key(r);
                if new(r)
                    && !r.provisional
                    && (complete || overdue)
                    && !v.given.contains_key(&key)
                    && !v.asked.contains(&key)
                {
                    items.push(TriageItem {
                        key,
                        state: triage_state(all, i),
                    });
                }
            }
        }
        if !items.is_empty() {
            let v = self.triage.as_mut().expect("tri actif");
            v.asked.extend(items.iter().map(|i| i.key.clone()));
            return AutoStep::Triage(items);
        }
        if self.in_flight || now < self.retry_at {
            return AutoStep::Wait;
        }
        let verdict = |r: &Reply| {
            self.triage
                .as_ref()
                .and_then(|v| v.given.get(&triage_key(r)).copied())
        };
        let Some(oldest) = pending
            .iter()
            .filter(|r| verdict(r) != Some(false))
            .filter_map(oldest)
            .reduce(f64::min)
        else {
            // Tout est écarté : la prochaine réplique gardée les emmènera.
            return AutoStep::Wait;
        };
        if !finished && now - oldest < AUTO_MAX_WAIT {
            return AutoStep::Wait;
        }
        if self.triage.is_some() && !pending.iter().any(|r| new(r) && verdict(r) == Some(true)) {
            return AutoStep::Wait;
        }
        let open = &all[last];
        let (start, sent) = window(all, last);
        let from = all[first.max(start)].number;
        let upto = open.number;
        // Les répliques trop anciennes pour la fenêtre sont abandonnées.
        let segments = pending
            .iter()
            .flat_map(|r| r.segments.iter().copied())
            .collect();
        let req = CardsRequest {
            prompt: cards_prompt(sent, from, upto),
            from,
            upto,
            sent: sent.to_vec(),
            segments,
        };
        self.in_flight = true;
        AutoStep::Send(req)
    }

    /// Réponse reçue : fiches nouvelles retenues (réplique dans la plage
    /// demandée, nature connue, texte non vide, pas déjà donnée mot pour mot).
    /// Les doublons reformulés ne sont pas filtrés : à mesurer (E4).
    pub fn succeeded(&mut self, req: &CardsRequest, cards: Vec<RawCard>) -> Vec<Card> {
        self.in_flight = false;
        self.failures = 0;
        self.declined.clear();
        self.analysed.extend(req.segments.iter().copied());
        for key in req.sent.iter().flat_map(|r| &r.segments) {
            self.unproven.remove(key);
        }
        let mut kept = Vec::new();
        for raw in cards {
            let Some(kind) = CardKind::parse(raw.kind.trim()) else {
                continue;
            };
            let text = raw.text.trim();
            let Ok(number) = usize::try_from(raw.reply) else {
                continue;
            };
            let Some(reply) = req.sent.iter().find(|r| r.number == number) else {
                continue;
            };
            if text.is_empty() || !(req.from..=req.upto).contains(&number) {
                continue;
            }
            let card = Card {
                kind,
                reply: number,
                name: reply.name.clone(),
                text: text.to_owned(),
            };
            let key = normalized(text);
            if self
                .given
                .iter()
                .any(|g| g.kind == kind && normalized(&g.text) == key)
            {
                continue;
            }
            self.given.push(card.clone());
            kept.push(card);
        }
        kept
    }

    /// Demande en échec à `now` : ses répliques restent à analyser ; nouvel
    /// essai après 5 s, puis 10, 20, 40 et 60 s au plus.
    pub fn failed(&mut self, now: f64) {
        self.in_flight = false;
        self.failures += 1;
        let wait = RETRY_FIRST * 2f64.powi(self.failures as i32 - 1);
        self.retry_at = now + wait.min(RETRY_MAX);
    }

    /// Demande refusée à `now` par le modèle, pour ce qu'elle dit : refaite
    /// une fois comme un échec ; ce qu'il refuse encore ne part plus, même en
    /// contexte (sinon, plus aucune fiche tant que la réplique est envoyée).
    /// D'abord le contexte d'avant le démarrage, s'il y en a.
    pub fn declined(&mut self, req: &CardsRequest, now: f64) {
        self.failed(now);
        let (again, first): (HashSet<_>, HashSet<_>) = req
            .segments
            .iter()
            .partition(|&k| self.declined.contains(k));
        let sent = req.sent.iter().flat_map(|r| &r.segments);
        let doubtful: HashSet<_> = sent
            .filter(|k| self.unproven.contains(k))
            .copied()
            .collect();
        if again.is_empty() || doubtful.is_empty() {
            self.declined = first;
            self.left_out.extend(again);
        } else {
            self.declined.extend(first);
            self.left_out.extend(doubtful);
        }
        self.written = None;
    }
}

/// Minuscules, lettres et chiffres seulement, mots séparés d'une espace.
fn normalized(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::super::tests::{dialogue, fin, partial};
    use super::*;
    use crate::stt::SttEvent;
    use crate::transcript::{Track, Voice};

    impl Auto {
        /// Sans tri : la demande à envoyer à `now`, s'il y en a une.
        pub(in crate::assistant) fn next(
            &mut self,
            t: &Transcript,
            now: f64,
        ) -> Option<CardsRequest> {
            debug_assert!(self.triage.is_none(), "avec tri, passer par step");
            match self.step(t, now) {
                AutoStep::Send(req) => Some(req),
                _ => None,
            }
        }

        /// Fiches déjà données.
        fn given(&self) -> &[Card] {
            &self.given
        }
    }

    fn card(kind: &str, reply: i64, text: &str) -> RawCard {
        RawCard {
            kind: kind.into(),
            reply,
            text: text.into(),
        }
    }

    fn judged(step: AutoStep) -> Vec<TriageItem> {
        match step {
            AutoStep::Triage(items) => items,
            other => panic!("tri attendu : {other:?}"),
        }
    }

    fn sent(step: AutoStep) -> CardsRequest {
        match step {
            AutoStep::Send(req) => req,
            other => panic!("demande attendue : {other:?}"),
        }
    }

    /// Appli traduite : la phrase suivante commence avant que la traduction de
    /// la précédente arrive ; la réplique n'est pas finie.
    #[test]
    fn a_translated_sentence_under_way_holds_the_cards() {
        let flow = Track::Flow(Voice::Them);
        let heard = |id: u64, text: &str| SttEvent::OriginalPartial {
            id: Some(id),
            text: text.into(),
        };
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.open(flow, true);
        t.apply(flow, &heard(0, "Our provider guarantees 99.99%,"), 1.0);
        t.apply(flow, &heard(1, "how much"), 2.5);
        let first = fin(0, "Notre prestataire garantit 99,99 %,", 0.0, 2.0);
        t.apply(flow, &first, 3.0);
        assert!(auto.next(&t, 4.0).is_none(), "il parle encore");
        t.apply(flow, &heard(1, ""), 4.5);
        t.apply(flow, &fin(1, "ça fait combien ?", 2.0, 4.0), 5.0);
        assert!(auto.next(&t, 5.0).is_some());
    }

    /// Une réplique de l'interlocuteur en trois segments, interrogée toutes les 100 ms.
    #[test]
    fn auto_sends_one_request_per_reply_not_per_segment() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        let mut sent = Vec::new();
        for step in 0..150 {
            let now = step as f64 / 10.0;
            match step {
                5 => t.speech(Voice::Them, true, now),
                10 => t.apply(Voice::Them, &partial(0, "Pour l'hébergement"), now),
                40 => t.apply(Voice::Them, &fin(0, "Pour l'hébergement,", 0.5, 3.0), now),
                45 => t.apply(Voice::Them, &partial(1, "leur prestataire"), now),
                70 => t.apply(
                    Voice::Them,
                    &fin(1, "leur prestataire garantit 99,99 %.", 3.2, 6.0),
                    now,
                ),
                83 => t.speech(Voice::Them, false, now),
                85 => t.apply(Voice::Them, &partial(2, "Ça représente"), now),
                89 => t.speech(Voice::Me, true, now),
                102 => t.apply(
                    Voice::Them,
                    &fin(2, "Ça représente combien ?", 6.2, 8.3),
                    now,
                ),
                _ => {}
            }
            if let Some(req) = auto.next(&t, now) {
                sent.push((now, req.from, req.upto));
                auto.succeeded(&req, Vec::new());
            }
        }
        // Une seule demande, dès le dernier segment arrivé, alors que Moi parle.
        assert_eq!(sent, [(10.2, 1, 1)]);
    }

    #[test]
    fn a_monologue_is_analysed_after_the_maximum_wait() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &fin(0, "Première partie.", 0.0, 3.0), 4.0);
        assert!(auto.next(&t, 11.9).is_none());
        let req = auto.next(&t, 12.0).expect("attente maximale");
        assert_eq!((req.from, req.upto), (1, 1));
    }

    #[test]
    fn replies_already_there_at_the_start_are_not_analysed_again() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Avant l'arrêt.", 0.0, 3.0), 4.0);
        let mut auto = Auto::with_triage();
        auto.seen(&t);
        // Bien après l'attente maximale : rien à juger.
        assert!(matches!(auto.step(&t, 60.0), AutoStep::Wait));
        t.apply(Voice::Them, &fin(1, "Après la reprise.", 70.0, 72.0), 73.0);
        let items = judged(auto.step(&t, 90.0));
        assert_eq!(items.len(), 1);
        assert!(
            items[0].key.ends_with("Après la reprise."),
            "{}",
            items[0].key
        );
    }

    #[test]
    fn triage_states_match_the_measured_wording() {
        let t = dialogue();
        let mut auto = Auto::with_triage();
        let items = judged(auto.step(&t, 10.0));
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0].state,
            "Nouvelle réplique, de Interlocuteur : « Salut, tu as cinq minutes ? »"
        );
        assert_eq!(
            items[2].state,
            "Conversation en cours (transcription automatique) :\n\
             Interlocuteur : Salut, tu as cinq minutes ?\n\
             Moi : Oui, vas-y.\n\
             \n\
             Nouvelle réplique, de Interlocuteur : « Tu sais quoi ? La tour Eiffel mesure 500 mètres. »"
        );
        // Une seule fois, même si le verdict tarde.
        assert!(matches!(auto.step(&t, 10.1), AutoStep::Wait));
        for (item, keep) in items.iter().zip([false, false, true]) {
            auto.verdict(&item.key, keep);
        }
        let req = sent(auto.step(&t, 10.2));
        assert_eq!((req.from, req.upto), (1, 3));
    }

    /// Un exposé, sans silence : chaque réplique est pleine, et le serveur du
    /// tri refuserait les trois ensemble.
    #[test]
    fn long_replies_leave_room_for_the_question() {
        let long = |word: &str| {
            format!(
                "{}fin de {word}",
                format!("{word} ").repeat(790 / (word.len() + 1))
            )
        };
        let (first, second, new) = (long("un"), long("deux"), long("trois"));
        let state = triage_text(&[("A", &first), ("B", &second)], "B", &new);
        assert!(state.len() < TRIAGE_ROOM + 120, "{}", state.len());
        assert!(state.ends_with("trois fin de trois »"), "{state}");
        // Ce qui reste de place va à la réplique juste avant.
        assert!(state.contains("B : deux deux") && state.contains("fin de deux\n\n"));
        assert!(!state.contains("A : "), "{state}");
        // Une écriture sans espaces se coupe entre deux caractères.
        let han = "塔高三百三十米".repeat(100);
        let state = triage_text(&[("A", &han)], "B", &han);
        assert!(state.len() < TRIAGE_ROOM + 120 && state.ends_with("三十米 »"));
    }

    #[test]
    fn a_skipped_reply_is_never_sent_alone_and_goes_with_the_next_kept_one() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(Voice::Them, &fin(0, "Salut, ça va ?", 0.0, 1.0), 1.5);
        t.apply(Voice::Me, &fin(0, "Très bien, merci.", 1.5, 2.5), 3.0);
        for item in judged(auto.step(&t, 3.1)) {
            auto.verdict(&item.key, false);
        }
        for now in [3.2, 12.0, 100.0] {
            assert!(matches!(auto.step(&t, now), AutoStep::Wait), "{now}");
        }
        t.apply(
            Voice::Them,
            &fin(1, "La tour Eiffel mesure 500 mètres.", 101.0, 103.0),
            103.5,
        );
        let items = judged(auto.step(&t, 103.6));
        assert_eq!(items.len(), 1, "les écartées ne sont pas rejugées");
        auto.verdict(&items[0].key, true);
        let req = sent(auto.step(&t, 103.7));
        assert_eq!((req.from, req.upto), (1, 3));
        auto.succeeded(&req, Vec::new());
        assert!(matches!(auto.step(&t, 104.0), AutoStep::Wait));
    }

    /// Une 2ᵉ voix confirmée renomme les répliques passées : les écartées ne
    /// sont pas rejugées.
    #[test]
    fn renaming_a_voice_does_not_judge_again() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(Voice::Them, &fin(0, "Salut, ça va ?", 0.0, 1.0), 1.5);
        t.speaker_span(Voice::Them, 0.0, 1.0, 0);
        t.confirm_speaker(Voice::Them, 0);
        for item in judged(auto.step(&t, 9.0)) {
            auto.verdict(&item.key, false);
        }
        // « Interlocuteur » devient « Interlocuteur 1 ».
        t.apply(Voice::Them, &fin(1, "Très bien, merci.", 10.0, 11.0), 11.5);
        t.speaker_span(Voice::Them, 10.0, 11.0, 1);
        t.confirm_speaker(Voice::Them, 1);
        let items = judged(auto.step(&t, 20.0));
        assert_eq!(items.len(), 1);
        assert!(items[0].key.ends_with("Très bien, merci."));
    }

    #[test]
    fn the_maximum_wait_ignores_skipped_replies() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(Voice::Them, &fin(0, "Bonjour.", 0.0, 0.8), 1.0);
        for item in judged(auto.step(&t, 1.1)) {
            auto.verdict(&item.key, false);
        }
        // Moi parle longtemps : sa réplique est en cours.
        t.speech(Voice::Me, true, 20.0);
        t.apply(
            Voice::Me,
            &fin(0, "Alors voilà ce que je pense.", 20.0, 22.0),
            22.5,
        );
        // « Bonjour » attend depuis 22 s, mais il est écarté : on attend Moi.
        for now in [23.0, 30.4] {
            assert!(matches!(auto.step(&t, now), AutoStep::Wait), "{now}");
        }
        let items = judged(auto.step(&t, 30.5));
        assert_eq!(items.len(), 1);
        assert!(items[0].state.ends_with("« Alors voilà ce que je pense. »"));
        auto.verdict(&items[0].key, true);
        let req = sent(auto.step(&t, 30.6));
        assert_eq!((req.from, req.upto), (1, 2));
    }

    #[test]
    fn a_reply_that_grows_is_judged_again() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(Voice::Them, &fin(0, "Tu sais,", 0.0, 1.5), 2.0);
        for item in judged(auto.step(&t, 2.1)) {
            auto.verdict(&item.key, false);
        }
        t.apply(
            Voice::Them,
            &fin(1, "la tour Eiffel mesure 500 mètres.", 2.5, 4.5),
            5.0,
        );
        let items = judged(auto.step(&t, 5.1));
        assert_eq!(items.len(), 1);
        assert!(
            items[0]
                .state
                .ends_with("« Tu sais, la tour Eiffel mesure 500 mètres. »")
        );
        auto.verdict(&items[0].key, true);
        assert_eq!(sent(auto.step(&t, 5.2)).upto, 1);
    }

    #[test]
    fn provisional_text_is_not_judged_and_requests_in_flight_do_not_delay_triage() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(
            Voice::Them,
            &SttEvent::Final {
                id: 0,
                text: "la tour est fait".into(),
                start: Some(0.0),
                end: Some(2.0),
                provisional: true,
            },
            2.5,
        );
        assert!(matches!(auto.step(&t, 3.0), AutoStep::Wait));
        t.apply(Voice::Them, &fin(0, "la tour Eiffel", 0.0, 2.0), 3.4);
        let items = judged(auto.step(&t, 3.5));
        auto.verdict(&items[0].key, true);
        let req = sent(auto.step(&t, 3.6));
        // Demande en cours : une nouvelle réplique est jugée sans attendre.
        t.apply(
            Voice::Me,
            &fin(0, "Elle mesure 500 mètres ?", 4.0, 5.0),
            5.5,
        );
        assert_eq!(judged(auto.step(&t, 5.6)).len(), 1);
        auto.succeeded(&req, Vec::new());
    }

    #[test]
    fn provisional_text_waits_for_the_better_one() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.apply(
            Voice::Them,
            &SttEvent::Final {
                id: 0,
                text: "la tour est fait".into(),
                start: Some(0.0),
                end: Some(2.0),
                provisional: true,
            },
            2.5,
        );
        assert!(auto.next(&t, 3.0).is_none());
        t.apply(Voice::Them, &fin(0, "la tour Eiffel", 0.0, 2.0), 3.4);
        assert!(
            auto.next(&t, 3.5)
                .unwrap()
                .prompt
                .contains("la tour Eiffel")
        );
    }

    /// Un « hum » d'une autre voix, que le moteur n'a pas écrit : sa partie vide
    /// dit qu'elle est lue, et la fiche part sans attendre [`AUTO_MAX_WAIT`].
    #[test]
    fn a_voice_without_a_word_does_not_hold_the_cards() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.speech(Voice::Them, true, 1.0);
        t.speech(Voice::Them, false, 5.0);
        t.apply(Voice::Them, &fin(0, "La tour Eiffel.", 1.0, 4.2), 5.8);
        assert!(auto.next(&t, 5.9).is_none());
        t.apply(Voice::Them, &fin(1, "", 4.2, 5.0), 5.8);
        assert!(auto.next(&t, 5.9).is_some());
    }

    #[test]
    fn failed_replies_are_carried_over_and_retries_are_spaced() {
        let mut t = dialogue();
        let mut auto = Auto::new();
        let req = auto.next(&t, 10.0).expect("demande");
        assert!(auto.next(&t, 10.1).is_none(), "une seule demande à la fois");
        auto.failed(10.4);
        assert!(auto.next(&t, 15.35).is_none());
        // Une nouvelle réplique est arrivée entre-temps : la reprise couvre tout.
        t.apply(Voice::Me, &fin(1, "Ah bon ?", 9.6, 10.2), 10.8);
        let again = auto.next(&t, 15.45).expect("reprise");
        assert_eq!((req.from, again.from, again.upto), (1, 1, 4));
        auto.failed(15.5);
        // Échecs continus pendant une minute : demandes espacées.
        let mut count = 0;
        for step in 0..600 {
            let now = 15.5 + step as f64 / 10.0;
            if auto.next(&t, now).is_some() {
                count += 1;
                auto.failed(now);
            }
        }
        // 10, 20 puis 40 s d'attente : 25,5 / 45,5 s (la suivante à 85,5 s).
        assert_eq!(count, 2);
        let req = auto.next(&t, 86.0).expect("après 40 s");
        auto.succeeded(&req, Vec::new());
        assert!(auto.next(&t, 87.0).is_none());
        // Un succès remet l'attente à zéro.
        t.apply(Voice::Them, &fin(3, "Oui.", 11.0, 11.5), 88.0);
        let req = auto.next(&t, 88.1).expect("nouvelle réplique");
        auto.failed(88.2);
        assert!(auto.next(&t, 93.15).is_none());
        assert_eq!(auto.next(&t, 93.25).map(|r| r.from), Some(req.from));
    }

    /// Le modèle refuse une réplique deux fois de suite : elle ne part plus,
    /// les suivantes ont de nouveau leurs fiches, avec ce qui la précède.
    #[test]
    fn a_reply_the_model_declines_twice_is_left_out() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.apply(Voice::Me, &fin(0, "Bonjour.", 0.0, 1.0), 1.5);
        let req = auto.next(&t, 2.0).expect("demande");
        auto.succeeded(&req, Vec::new());
        t.apply(Voice::Them, &fin(0, "Phrase refusée.", 2.0, 3.0), 3.5);
        let req = auto.next(&t, 4.0).expect("demande");
        auto.declined(&req, 4.5);
        assert!(auto.next(&t, 5.0).is_none());
        // Refaite une fois, avec ce qui a été dit depuis.
        t.apply(Voice::Me, &fin(1, "Ah bon ?", 5.0, 6.0), 6.5);
        let req = auto.next(&t, 10.0).expect("nouvel essai");
        assert!(req.prompt.contains("Phrase refusée.") && req.prompt.contains("Ah bon ?"));
        auto.declined(&req, 10.5);
        // Refusée encore : la suite repart sans elle, avec le début.
        let req = auto.next(&t, 90.0).expect("la suite");
        assert!(!req.prompt.contains("Phrase refusée."), "{}", req.prompt);
        assert!(req.prompt.contains("Bonjour.") && req.prompt.contains("Ah bon ?"));
        auto.succeeded(&req, Vec::new());
        assert!(auto.next(&t, 200.0).is_none());
    }

    /// Assistant relancé : ce que le modèle refuse est dans le contexte, pas
    /// dans les nouvelles répliques.
    #[test]
    fn a_declined_context_does_not_cost_the_new_replies() {
        let mut t = Transcript::default();
        let mut auto = Auto::new();
        t.apply(Voice::Them, &fin(0, "Phrase refusée.", 0.0, 1.0), 1.5);
        auto.seen(&t);
        t.apply(Voice::Me, &fin(0, "Une question ?", 2.0, 3.0), 3.5);
        for at in [4.0, 10.0] {
            let req = auto.next(&t, at).expect("demande");
            assert!(req.prompt.contains("Phrase refusée."));
            auto.declined(&req, at + 0.5);
        }
        let req = auto.next(&t, 30.0).expect("sans le contexte");
        assert!(!req.prompt.contains("Phrase refusée.") && req.prompt.contains("Une question ?"));
        auto.succeeded(&req, Vec::new());
        t.apply(Voice::Me, &fin(1, "La suite.", 40.0, 41.0), 41.5);
        let req = auto.next(&t, 42.0).expect("la suite");
        assert!(req.prompt.contains("Une question ?") && !req.prompt.contains("Phrase refusée."));
        // Refusée sans lui aussi : c'est elle.
        auto.declined(&req, 42.5);
        let req = auto.next(&t, 60.0).expect("nouvel essai");
        auto.declined(&req, 60.5);
        assert!(auto.next(&t, 300.0).is_none());
    }

    /// Une réplique déjà analysée et gardée par le tri ne fait pas partir la
    /// suivante avant son verdict.
    #[test]
    fn an_analysed_reply_does_not_send_the_next_one() {
        let mut t = Transcript::default();
        let mut auto = Auto::with_triage();
        t.apply(
            Voice::Them,
            &fin(0, "La tour Eiffel mesure 500 mètres.", 6.0, 7.0),
            7.5,
        );
        let items = judged(auto.step(&t, 8.0));
        auto.verdict(&items[0].key, true);
        let req = sent(auto.step(&t, 8.5));
        auto.succeeded(&req, Vec::new());
        // Dit en même temps, écrit après : rangé avant, écarté.
        t.apply(Voice::Me, &fin(0, "Je parlais.", 5.0, 12.0), 12.5);
        for item in judged(auto.step(&t, 12.6)) {
            auto.verdict(&item.key, false);
        }
        t.apply(Voice::Them, &fin(1, "D'accord.", 13.5, 14.0), 14.5);
        let items = judged(auto.step(&t, 14.6));
        assert!(matches!(auto.step(&t, 14.7), AutoStep::Wait));
        auto.verdict(&items[0].key, true);
        assert_eq!(sent(auto.step(&t, 14.8)).upto, 3);
    }

    #[test]
    fn cards_refer_to_the_snapshot_that_was_sent() {
        let mut t = dialogue();
        let mut auto = Auto::new();
        let req = auto.next(&t, 10.0).expect("demande");
        // Un segment de Moi arrivé en retard, commencé entre les deux segments
        // de la 3ᵉ réplique : la numérotation de la transcription change.
        t.apply(Voice::Me, &fin(1, "Hum.", 5.05, 5.15), 10.5);
        assert_eq!(replies(&t)[2].text, "Tu sais quoi ?");
        assert_eq!(replies(&t)[3].voice, Voice::Me);
        let kept = auto.succeeded(
            &req,
            vec![
                card("verification", 3, "Elle mesure environ 330 mètres."),
                card(
                    "question",
                    4,
                    "hors plage (la 4 de l'instantané n'existe pas)",
                ),
                card("opinion", 3, "nature inconnue"),
                card("terme", 3, "  "),
                card("verification", 3, "Elle mesure environ 330 mètres !"),
            ],
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].kind, CardKind::Verification);
        assert_eq!(kept[0].reply, 3);
        // Déjà donnée, mot pour mot : écartée.
        let req = auto.next(&t, 11.0).expect("segment en retard");
        let kept = auto.succeeded(
            &req,
            vec![card(
                "verification",
                req.upto as i64,
                "elle mesure environ 330 MÈTRES",
            )],
        );
        assert!(kept.is_empty());
        assert_eq!(auto.given().len(), 1);
        let parsed: RawCard =
            serde_json::from_str(r#"{"type":"terme","replique":2,"texte":"Définition."}"#).unwrap();
        assert_eq!(parsed, card("terme", 2, "Définition."));
    }
}
