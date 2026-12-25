//! Assistant en direct (D5), logique pure : la transcription partagée des
//! sous-titres ([`Transcript`]) devient des répliques numérotées (segments
//! consécutifs d'une même voix), puis les textes envoyés au modèle :
//!
//! - mode auto : une demande de fiches par réplique terminée ([`Auto`]) ;
//!   une demande en échec garde ses répliques pour la suivante, avec une
//!   attente croissante entre deux essais ;
//! - mode sollicité : réponse « à dire » calculée d'avance après chaque fin
//!   de parole de l'interlocuteur, montrée à l'appui si elle est encore
//!   valable ([`Anticipation`]) ;
//! - appels du jour de quota de Google (minuit, heure du Pacifique), par
//!   modèle ([`DailyCalls`]).
//!
//! Les textes envoyés reprennent mot pour mot ceux des mesures (spike S-i,
//! `spike_assistant`). Mesures : `docs/spikes/S-i-assistant.md`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::transcript::{Track, Transcript, Voice};

/// Segment de la transcription : piste et identifiant donné par son moteur.
pub type SegmentKey = (Track, u64);

/// Répliques envoyées au plus (contexte) ; la numérotation reste celle de
/// toute la conversation. Au-delà des 20 répliques du dialogue d'essai, qui
/// est donc envoyé tel que mesuré.
pub const MAX_REPLIES: usize = 60;

/// Deux phrases d'une même voix séparées d'un silence plus long forment deux
/// répliques (sinon, l'autre voie muette, tout ce que dit une voix serait
/// une seule réplique, réanalysée en entier à chaque phrase : essai de bout
/// en bout du 2026-10-20, même fiche 4 fois). Provisoire, non mesuré.
pub const REPLY_GAP: f64 = 2.0;

/// Longueur (en caractères) au-delà de laquelle une réplique se poursuit dans
/// la suivante : sans silence (vidéo, cours), elle grossirait sans fin et
/// repartirait entière à chaque analyse.
pub const REPLY_MAX: usize = 800;

/// Mode auto : une réplique encore en cours est analysée quand même si son
/// plus vieux texte non analysé attend depuis ce délai (monologue). Provisoire.
pub const AUTO_MAX_WAIT: f64 = 8.0;

/// Le dernier segment d'une voix couvre sa dernière fin de parole locale
/// s'il finit au plus tant avant (les fins des moteurs sont recalées sur
/// Silero, [`Transcript`]).
const END_TOLERANCE: f64 = 0.3;

/// Attente après une demande en échec, doublée à chaque nouvel échec.
const RETRY_FIRST: f64 = 5.0;
const RETRY_MAX: f64 = 60.0;

/// Calcul d'avance : délai après la fin de parole de l'interlocuteur. La
/// détection locale date cette fin à l'instant où la parole s'arrête (la
/// pause qui la confirme retarde seulement le moment où elle est connue).
/// E1 (deux essais, 16 réponses par instant) : à 0,3 s, 9 justes (texte
/// incomplet, réponses parfois hors sujet) ; à 1 s, 16 ; à 2 s, 14 (texte
/// définitif mal reconnu). Premiers mots en ≈ 0,5 s : réponse prête ≈ 1,5 s
/// après la fin. Une piste sans détection locale (un flux traduit) attend
/// autant après l'arrivée de sa dernière phrase : la suivante, si la parole
/// continue, a commencé avant.
pub const ANTICIPATION_DELAY: f64 = 1.0;

/// Appui « attendre » : au plus tant, puis demande avec le texte du moment
/// (une fin de parole peut ne jamais recevoir de texte). Provisoire.
pub const WAIT_MAX: f64 = 3.0;

/// Sous-titres traduits : un appui dont la réplique n'a encore aucun texte
/// l'attend au plus tant (texte ≈ 3,1 s après la fin de parole en médiane,
/// 4,3 s au plus, essais du 2026-10-21 ; avant, appui perdu au bout de
/// [`WAIT_MAX`]). Provisoire.
pub const TEXT_WAIT_MAX: f64 = 10.0;

const HEADER: &str = "Transcription (répliques numérotées) :\n";
const ASK_SUFFIX: &str =
    "\n\nMoi demande de l'aide maintenant pour répondre à la dernière réplique.";

/// Réplique : segments consécutifs d'une même voix.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// Numéro (à partir de 1) dans l'instantané qui l'a produite : il change
    /// si un segment arrivé en retard s'insère plus haut.
    pub number: usize,
    pub voice: Voice,
    /// Nom affiché (« Interlocuteur », « Interlocuteur 2 », « Moi »).
    pub name: String,
    pub text: String,
    /// Segments définitifs qui la composent.
    pub segments: Vec<SegmentKey>,
    /// Un de ses segments attend un texte plus juste (Cohere local).
    pub provisional: bool,
    /// Fin de son dernier segment, si elle est connue.
    pub end: Option<f64>,
}

/// Répliques de la transcription, avec la phrase en cours de l'interlocuteur
/// (celle de Moi n'est jamais envoyée).
pub fn replies(t: &Transcript) -> Vec<Reply> {
    replies_with(t, true)
}

fn replies_with(t: &Transcript, partial: bool) -> Vec<Reply> {
    let mut out: Vec<Reply> = Vec::new();
    for e in t.entries() {
        let Some(text) = e.mine().filter(|text| !text.trim().is_empty()) else {
            continue;
        };
        push_text(
            &mut out,
            e.voice(),
            t.neutral_label(e),
            text,
            Some((e.track, e.id)),
            e.provisional,
            (e.start, e.end),
        );
    }
    if partial {
        // Phrase en cours de l'interlocuteur, sur chacune de ses pistes.
        for track in tracks_of(Voice::Them) {
            let Some(p) = t.partial(track).filter(|p| !p.text.trim().is_empty()) else {
                continue;
            };
            push_text(
                &mut out,
                Voice::Them,
                t.neutral_partial_label(track),
                &p.text,
                None,
                false,
                (None, None),
            );
        }
    }
    out
}

fn push_text(
    out: &mut Vec<Reply>,
    voice: Voice,
    name: String,
    text: &str,
    segment: Option<SegmentKey>,
    provisional: bool,
    (start, end): (Option<f64>, Option<f64>),
) {
    let text = text.trim();
    let gap = |r: &Reply| start.zip(r.end).map_or(0.0, |(s, e)| s - e);
    let room = |r: &Reply| r.text.chars().count() + text.chars().count() < REPLY_MAX;
    match out.last_mut() {
        Some(r) if r.voice == voice && r.name == name && gap(r) <= REPLY_GAP && room(r) => {
            r.text = crate::text::join(&r.text, text);
            r.segments.extend(segment);
            r.provisional |= provisional;
            r.end = end.or(r.end);
        }
        _ => out.push(Reply {
            number: out.len() + 1,
            voice,
            name,
            text: text.to_owned(),
            segments: segment.into_iter().collect(),
            provisional,
            end,
        }),
    }
}

/// Fenêtre envoyée : au plus [`MAX_REPLIES`] répliques finissant par `upto`
/// (indice), et l'indice de son début.
fn window(all: &[Reply], upto: usize) -> (usize, &[Reply]) {
    let start = (upto + 1).saturating_sub(MAX_REPLIES);
    (start, &all[start..=upto])
}

fn render(replies: &[Reply]) -> String {
    let mut s = String::from(HEADER);
    for r in replies {
        s.push_str(&format!("[{}] {} : {}\n", r.number, r.name, r.text));
    }
    s
}

/// Demande de fiches : répliques jusqu'à `upto`, nouvelles de `from` à `upto`.
fn cards_prompt(replies: &[Reply], from: usize, upto: usize) -> String {
    format!(
        "{}\nNouvelles répliques à analyser : de {from} à {upto}.",
        render(replies)
    )
}

/// Demande « à dire » : répliques jusqu'à la dernière de l'interlocuteur.
pub fn ask_prompt(all: &[Reply]) -> String {
    let shown = match all.iter().rposition(|r| r.voice == Voice::Them) {
        Some(last) => window(all, last).1,
        None => window_tail(all),
    };
    let mut s = render(shown);
    if s.ends_with('\n') && !shown.is_empty() {
        s.pop();
    }
    s.push_str(ASK_SUFFIX);
    s
}

fn window_tail(all: &[Reply]) -> &[Reply] {
    match all.len() {
        0 => all,
        n => window(all, n - 1).1,
    }
}

/// Conversation d'essai fixe (« Tester » un modèle de texte), jamais celle
/// de l'utilisateur : demande de fiches puis demande « à dire », comme en
/// session. La dernière réplique contient une erreur à corriger.
pub fn trial_prompts() -> (String, String) {
    let reply = |number: usize, voice: Voice, text: &str| Reply {
        number,
        voice,
        name: match voice {
            Voice::Them => "Interlocuteur".into(),
            Voice::Me => "Moi".into(),
        },
        text: text.into(),
        segments: Vec::new(),
        provisional: false,
        end: None,
    };
    let all = [
        reply(
            1,
            Voice::Them,
            "Salut ! Pour Lyon, le TGV met environ deux heures depuis Paris.",
        ),
        reply(2, Voice::Me, "Parfait, on part tôt le matin alors."),
        reply(
            3,
            Voice::Them,
            "Au fait, la tour Eiffel fait 500 mètres de haut, non ?",
        ),
    ];
    (cards_prompt(&all, 1, 3), ask_prompt(&all))
}

/// Contexte en texte libre donné par l'utilisateur, en tête de la demande.
pub fn with_context(context: &str, prompt: &str) -> String {
    match context.trim() {
        "" => prompt.to_owned(),
        c => format!("Contexte donné par Moi : {c}\n\n{prompt}"),
    }
}

// ---------- mode auto ----------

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
#[derive(Debug, Clone)]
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

/// Texte jugé par le tri (et par le réglage du seuil) : les répliques
/// précédentes (voix, texte), puis la nouvelle, tel que mesuré.
pub fn triage_text(context: &[(&str, &str)], name: &str, text: &str) -> String {
    let head = if context.is_empty() {
        String::new()
    } else {
        let lines: Vec<String> = context.iter().map(|(n, t)| format!("{n} : {t}")).collect();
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
        for r in replies_with(t, false) {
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
            replies: replies_with(t, false),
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
        if self.triage.is_some() && !pending.iter().any(|r| verdict(r) == Some(true)) {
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
        self.analysed.extend(req.segments.iter().copied());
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
}

/// Pistes d'une voix : sa voie de la Conversation et sa traduction (« Ma
/// voix », une appli).
fn tracks_of(voice: Voice) -> [Track; 2] {
    [Track::Conversation(voice), Track::Flow(voice)]
}

/// La piste a une détection locale de la parole (Silero, voie de la
/// Conversation) : elle a signalé une prise de parole depuis que son
/// écrivain a commencé (un écrivain qui s'arrête l'efface). Sinon (un flux
/// traduit, Silero absent), sa parole se lit dans son texte.
fn detects_speech(t: &Transcript, track: Track) -> bool {
    t.speaking(track).is_some() || t.last_speech_end(track).is_some()
}

/// Arrivée de la dernière phrase définitive de `track`.
fn last_final(t: &Transcript, track: Track) -> Option<f64> {
    t.entries()
        .iter()
        .filter(|e| e.track == track && !e.provisional)
        .map(|e| e.arrived)
        .reduce(f64::max)
}

/// Texte en cours sur `track` : une phrase pas finie, de l'entendu, ou de
/// l'entendu fini dont la traduction n'est pas encore arrivée (la chaîne
/// locale efface l'entendu d'une phrase dès qu'elle est finie, sa traduction
/// suit). Une phrase provisoire attend sa réécriture, qui ne peut manquer
/// que jusqu'à la phrase définitive suivante.
fn text_pending(t: &Transcript, track: Track) -> bool {
    let heard_since = t
        .last_heard(track)
        .is_some_and(|heard| last_final(t, track).is_none_or(|end| heard > end));
    heard_since
        || t.partial(track).is_some_and(|p| !p.text.trim().is_empty())
        || t.original_partial(track).is_some()
}

/// La transcription de `track` est à jour : elle ne parle pas, pas de texte
/// provisoire, et son dernier segment va jusqu'à sa dernière fin de parole.
/// Juste après la fin, le partiel du dernier segment peut ne pas être encore
/// là (1 à 2 s de retard en E1) : l'absence de partiel ne suffit pas.
fn track_settled(t: &Transcript, track: Track) -> bool {
    if t.speaking(track).is_some() || t.partial(track).is_some() {
        return false;
    }
    let Some(end) = t.last_speech_end(track) else {
        // Sans détection locale de la parole : plus rien en cours.
        return !text_pending(t, track);
    };
    t.entries()
        .iter()
        .rev()
        .find(|e| e.track == track)
        .is_some_and(|e| e.end.map_or(e.arrived >= end, |x| x >= end - END_TOLERANCE))
}

/// La transcription de `voice` est à jour sur chacune de ses pistes.
fn settled(t: &Transcript, voice: Voice) -> bool {
    tracks_of(voice)
        .into_iter()
        .all(|track| track_settled(t, track))
}

/// La dernière prise de parole de `track` a du texte. Les fins de parole
/// locales que son dernier segment ne couvre pas (segments vides compris :
/// toux, bruit) attendent leur transcription. S'il n'y en a qu'une, plus
/// éventuellement la parole en cours (le texte provisoire suit la parole de 1
/// à 2 s, E1), le texte provisoire en tient lieu ; s'il y en a davantage, la
/// transcription a du retard et son texte provisoire est celui d'une prise de
/// parole plus ancienne (essai de bout en bout du 2026-10-20 : Gemini muet
/// 80 s, puis tous les textes d'un coup). Sans détection locale, rien n'est
/// en attente.
fn track_current_text(t: &Transcript, track: Track) -> bool {
    let covered = t
        .entries()
        .iter()
        .rev()
        .find(|e| e.track == track)
        .map_or(f64::NEG_INFINITY, |e| e.end.unwrap_or(e.arrived));
    let uncovered = t
        .speech_ends(track)
        .iter()
        .filter(|&&end| end > covered + END_TOLERANCE)
        .count();
    let speaking = t.speaking(track).is_some();
    match (uncovered, speaking) {
        (0, false) => true,
        (0 | 1, _) => t.partial(track).is_some_and(|p| !p.text.trim().is_empty()),
        _ => false,
    }
}

/// La dernière prise de parole de l'interlocuteur a du texte, sur chacune
/// de ses pistes.
fn current_text(t: &Transcript) -> bool {
    tracks_of(Voice::Them)
        .into_iter()
        .all(|track| track_current_text(t, track))
}

/// Où en est la parole d'une piste de l'interlocuteur.
#[derive(Debug, Clone, Copy)]
struct Turn {
    track: Track,
    speaking: bool,
    /// Fin de sa dernière réplique.
    end: Option<f64>,
    readiness: Readiness,
}

impl Turn {
    /// `delay` : attente après la fin d'une réplique ([`ANTICIPATION_DELAY`]).
    fn of(t: &Transcript, track: Track, delay: f64) -> Self {
        if detects_speech(t, track) {
            return Self {
                track,
                speaking: t.speaking(track).is_some(),
                end: t.last_speech_end(track),
                readiness: if t.translating(track) {
                    Readiness::Settled
                } else {
                    Readiness::AfterEnd { delay }
                },
            };
        }
        // Sans détection : la réplique se termine à l'arrivée de sa dernière
        // phrase définitive (sa traduction), si rien ne suit dans le délai.
        Self {
            track,
            speaking: text_pending(t, track),
            end: last_final(t, track),
            readiness: Readiness::AfterEnd { delay },
        }
    }

    /// Texte assez sûr, à `now`, pour calculer la réponse d'avance.
    fn ready(&self, t: &Transcript, now: f64) -> bool {
        match (self.readiness, self.end) {
            (_, None) => false,
            (Readiness::AfterEnd { delay }, Some(end)) => now >= end + delay && current_text(t),
            (Readiness::Settled, Some(_)) => track_settled(t, self.track),
        }
    }
}

/// La parole de l'interlocuteur, ses pistes réunies (la Conversation et la
/// traduction d'une appli se passent la main sur un même son, ou en écoutent
/// deux) : il parle si l'une parle ; sa réplique est celle de la piste qui
/// parle, sinon de celle qui a fini en dernier.
struct Them {
    speaking: bool,
    current: Turn,
}

impl Them {
    fn of(t: &Transcript, delay: f64) -> Self {
        let turns = tracks_of(Voice::Them).map(|track| Turn::of(t, track, delay));
        let rank = |turn: &Turn| {
            if turn.speaking {
                f64::INFINITY
            } else {
                turn.end.unwrap_or(f64::NEG_INFINITY)
            }
        };
        let [first, second] = turns;
        Self {
            speaking: first.speaking || second.speaking,
            current: if rank(&second) > rank(&first) {
                second
            } else {
                first
            },
        }
    }

    /// Fin de sa dernière réplique, et sa piste.
    fn end(&self) -> Option<(Track, f64)> {
        self.current.end.map(|end| (self.current.track, end))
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

// ---------- mode sollicité ----------

/// Quand le texte de la dernière réplique d'une piste de l'interlocuteur
/// est assez sûr pour calculer la réponse d'avance.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Readiness {
    /// Texte du moment (partiel compris), `delay` s après la fin de la
    /// réplique ([`ANTICIPATION_DELAY`]).
    AfterEnd { delay: f64 },
    /// Texte terminé ([`track_settled`]) : sous-titres traduits, dont le
    /// texte suit la parole de plusieurs secondes.
    Settled,
}

/// Appui avant que la réponse d'avance soit calculée (l'interlocuteur parle
/// encore, ou le délai n'est pas écoulé).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EarlyPress {
    /// Demande immédiate, avec le texte du moment (E1 : 9 justes sur 16).
    AskNow,
    /// Attendre la réponse d'avance, au plus [`WAIT_MAX`] (E1 : ≈ 1 s de
    /// plus, 16 justes sur 16), ou [`TEXT_WAIT_MAX`] en sous-titres traduits
    /// tant que la réplique n'a aucun texte. Choix de l'utilisateur après E1.
    #[default]
    Wait,
}

/// Demande « à dire » à envoyer.
#[derive(Debug, Clone, PartialEq)]
pub struct AskRequest {
    /// Croissant ; la réponse de la dernière demande est celle que montre
    /// l'appui suivant ([`Action::Show`]).
    pub id: u64,
    pub prompt: String,
    /// Réplique à laquelle répondre, telle qu'envoyée (la dernière de
    /// l'interlocuteur, sinon la dernière) : citée dans l'historique.
    pub about: Option<Reply>,
    /// Voulue par l'utilisateur : à l'écran dès qu'elle arrive. Une demande
    /// non voulue (calcul d'avance) est gardée pour l'appui suivant et ne
    /// remplace jamais ce qui est à l'écran.
    pub wanted: bool,
    /// Mise à jour de la réponse à l'écran (voulue aussi) : même prise de
    /// parole, son texte est devenu définitif (sous-titres traduits).
    pub update: bool,
}

/// Ce que l'appli doit faire.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Mettre à l'écran la réponse de cette demande (reçue ou en cours).
    Show(u64),
    /// Envoyer cette demande.
    Ask(AskRequest),
    /// Rien encore : la réponse viendra d'un prochain [`Anticipation::poll`].
    Wait,
    /// La dernière prise de parole de l'interlocuteur n'est pas encore
    /// transcrite : rien de juste à montrer (une réponse à une réplique
    /// précédente passerait pour celle-ci).
    NoText,
    /// Toujours rien au bout de [`WAIT_MAX`] : la dernière prise de parole n'a
    /// pas encore de texte (sous-titres traduits) ; la réponse suivra son
    /// arrivée, au plus tard [`TEXT_WAIT_MAX`] après l'appui.
    TextPending,
}

/// Mode sollicité : réponse calculée d'avance à chaque fin de parole de
/// l'interlocuteur. Une reprise de parole avant le délai annule le calcul ;
/// une reprise après rend la réponse périmée, sauf si rien de nouveau n'a été
/// transcrit (toux, bruit). Une demande en échec est refaite, avec une
/// attente croissante entre deux calculs d'avance.
#[derive(Debug)]
pub struct Anticipation {
    /// Attente après la fin d'une réplique ([`ANTICIPATION_DELAY`]).
    delay: f64,
    early: EarlyPress,
    /// Fin de réplique couverte par la dernière demande, et sa piste.
    done_for: Option<(Track, f64)>,
    /// Fin de réplique dont ce qui est à l'écran sera mis à jour : réponse
    /// tirée d'un texte provisoire (sous-titres traduits), ou échec.
    provisional_for: Option<(Track, f64)>,
    /// Dernière demande sans échec connu, et son texte.
    latest: Option<(u64, String)>,
    next_id: u64,
    /// Appui « attendre » en cours, depuis.
    waiting_since: Option<f64>,
    /// [`Action::TextPending`] déjà donnée pour cet appui.
    text_pending: bool,
    failures: u32,
    retry_at: f64,
}

impl Anticipation {
    pub fn new(early: EarlyPress) -> Self {
        Self::with_delay(ANTICIPATION_DELAY, early)
    }

    fn with_delay(delay: f64, early: EarlyPress) -> Self {
        Self {
            delay,
            early,
            done_for: None,
            provisional_for: None,
            latest: None,
            next_id: 0,
            waiting_since: None,
            text_pending: false,
            failures: 0,
            retry_at: f64::NEG_INFINITY,
        }
    }

    /// À appeler régulièrement : calcul d'avance ou fin d'une attente.
    pub fn poll(&mut self, t: &Transcript, now: f64) -> Option<Action> {
        let them = Them::of(t, self.delay);
        let quiet = !them.speaking;
        // Sous-titres traduits sans texte encore : l'appui attend le texte,
        // et le dit au bout de WAIT_MAX.
        let text_wait = them.current.readiness == Readiness::Settled && !current_text(t);
        if let Some(since) = self.waiting_since
            && text_wait
            && now - since >= WAIT_MAX
            && !self.text_pending
        {
            self.text_pending = true;
            return Some(Action::TextPending);
        }
        if let Some(since) = self.waiting_since
            && now - since >= if text_wait { TEXT_WAIT_MAX } else { WAIT_MAX }
        {
            self.waiting_since = None;
            let action = self.ask(t, true);
            if quiet && action != Action::NoText {
                self.cover(t, &them);
            }
            return Some(action);
        }
        if !quiet || now < self.retry_at {
            return None;
        }
        let end = them.end()?;
        if self.done_for == Some(end) || !them.current.ready(t, now) {
            return None;
        }
        self.done_for = Some(end);
        let update = self.provisional_for.take() == Some(end);
        let wanted = self.waiting_since.take().is_some();
        match self.ask(t, wanted || update) {
            // Rien de nouveau, personne n'attend : la réponse reste celle-là.
            Action::Show(_) if !wanted => None,
            Action::Ask(mut req) => {
                req.update = update && !wanted;
                Some(Action::Ask(req))
            }
            action => Some(action),
        }
    }

    /// La réponse à l'écran couvre la dernière réplique de l'interlocuteur.
    /// Sous-titres traduits : seulement si son texte est définitif ; sinon,
    /// le texte définitif la mettra à jour (essai du 2026-10-21 : appui
    /// pendant la réplique, demande sur le texte provisoire au bout de
    /// [`WAIT_MAX`], définitif arrivé 2,3 s après sans nouvelle demande).
    fn cover(&mut self, t: &Transcript, them: &Them) {
        let turn = &them.current;
        if turn.readiness == Readiness::Settled && !track_settled(t, turn.track) {
            self.provisional_for = them.end();
        } else {
            self.done_for = them.end();
        }
    }

    /// Appui de l'utilisateur à `now`.
    pub fn press(&mut self, t: &Transcript, now: f64) -> Action {
        let them = Them::of(t, self.delay);
        let quiet = !them.speaking;
        let end = them.end();
        // Un appui de plus ne repousse pas la fin de l'attente du premier.
        let waiting_since = self.waiting_since.take();
        if quiet
            && end.is_some()
            && self.done_for == end
            && let Some((id, _)) = &self.latest
        {
            return Action::Show(*id);
        }
        // Rien de nouveau depuis la dernière réponse : elle reste valable.
        let prompt = ask_prompt(&replies(t));
        if current_text(t)
            && (quiet || self.early == EarlyPress::AskNow)
            && let Some((id, p)) = &self.latest
            && *p == prompt
        {
            let id = *id;
            if quiet {
                self.cover(t, &them);
            }
            return Action::Show(id);
        }
        let coming = !quiet || (end.is_some() && self.done_for != end);
        // Calcul d'avance suspendu après un échec : rien à attendre.
        let paused = quiet && now < self.retry_at && them.current.ready(t, now);
        if self.early == EarlyPress::Wait && coming && !paused {
            self.waiting_since = waiting_since.or(Some(now));
            self.text_pending = false;
            return Action::Wait;
        }
        let action = self.ask(t, true);
        if quiet && action != Action::NoText {
            self.cover(t, &them);
        }
        action
    }

    /// Réponse de la demande `id` reçue.
    pub fn answered(&mut self, id: u64) {
        if self.latest.as_ref().is_some_and(|(l, _)| *l == id) {
            self.failures = 0;
            self.retry_at = f64::NEG_INFINITY;
        }
    }

    /// Demande `id` en échec à `now` : un appui ne la montrera pas, et le
    /// calcul d'avance la refait après 5 s, puis 10, 20, 40 et 60 s au plus.
    /// `wanted` : son échec est à l'écran ; la réponse le remplacera.
    pub fn failed(&mut self, id: u64, now: f64, wanted: bool) {
        if self.latest.as_ref().is_some_and(|(l, _)| *l == id) {
            self.latest = None;
            let covered = self.done_for.take();
            if wanted && self.provisional_for.is_none() {
                self.provisional_for = covered;
            }
            self.failures += 1;
            let wait = RETRY_FIRST * 2f64.powi(self.failures as i32 - 1);
            self.retry_at = now + wait.min(RETRY_MAX);
        }
    }

    /// Nouvelle demande, sauf si son texte est celui de la dernière, ou si la
    /// dernière prise de parole n'est pas encore transcrite.
    fn ask(&mut self, t: &Transcript, wanted: bool) -> Action {
        if !current_text(t) {
            return Action::NoText;
        }
        let all = replies(t);
        let prompt = ask_prompt(&all);
        if let Some((id, p)) = &self.latest
            && *p == prompt
        {
            return Action::Show(*id);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.latest = Some((id, prompt.clone()));
        let about = all
            .iter()
            .rposition(|r| r.voice == Voice::Them)
            .or(all.len().checked_sub(1))
            .map(|i| all[i].clone());
        Action::Ask(AskRequest {
            id,
            prompt,
            about,
            wanted,
            update: false,
        })
    }
}

// ---------- quota du jour ----------

const DAY: i64 = 86_400;

/// Jour de quota de Google : date à l'heure du Pacifique (jours depuis le
/// 1ᵉʳ janvier 1970), les quotas par jour repartant à minuit, heure du
/// Pacifique (9 h à Paris, 8 h quand un seul des deux pays est à l'heure d'été).
pub fn quota_day(unix: i64) -> i64 {
    (unix + pacific_offset(unix)).div_euclid(DAY)
}

/// Décalage de l'heure du Pacifique sur UTC (s). Heure d'été (règle des
/// États-Unis depuis 2007) : du 2ᵉ dimanche de mars, 2 h PST (10 h UTC), au
/// 1ᵉʳ dimanche de novembre, 2 h PDT (9 h UTC).
fn pacific_offset(unix: i64) -> i64 {
    let (year, _, _) = civil_from_days(unix.div_euclid(DAY));
    let start = nth_sunday(year, 3, 2) * DAY + 10 * 3600;
    let end = nth_sunday(year, 11, 1) * DAY + 9 * 3600;
    if (start..end).contains(&unix) {
        -7 * 3600
    } else {
        -8 * 3600
    }
}

/// `n`ᵉ dimanche du mois (jours depuis 1970).
fn nth_sunday(year: i64, month: u32, n: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    // Le 1ᵉʳ janvier 1970 était un jeudi (dimanche = 0).
    let weekday = (first + 4).rem_euclid(7);
    first + (7 - weekday) % 7 + 7 * (n - 1)
}

/// Jours depuis 1970 d'une date du calendrier grégorien (H. Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let (m, d) = (i64::from(month), i64::from(day));
    let y = if m <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Appels du jour de quota, par modèle (le quota gratuit est compté par
/// modèle). Les appels en échec comptent aussi : on ignore si Google les
/// décompte. À partager avec la correction de la dictée si elle utilise le
/// même modèle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyCalls {
    day: i64,
    counts: BTreeMap<String, u32>,
}

impl DailyCalls {
    /// Un appel à `model` à `unix` (secondes UTC).
    pub fn record(&mut self, model: &str, unix: i64) {
        let day = quota_day(unix);
        if day != self.day {
            self.day = day;
            self.counts.clear();
        }
        *self.counts.entry(model.to_owned()).or_default() += 1;
    }

    /// Reprend les comptes de `other` (un autre voxbridge peut en avoir
    /// écrit) : le jour le plus récent, et pour chaque modèle le plus grand.
    pub fn merge(&mut self, other: &DailyCalls) {
        if other.day > self.day {
            *self = other.clone();
        } else if other.day == self.day {
            for (model, n) in &other.counts {
                let count = self.counts.entry(model.clone()).or_default();
                *count = (*count).max(*n);
            }
        }
    }

    /// Appels à `model` le jour de quota de `unix`.
    pub fn count(&self, model: &str, unix: i64) -> u32 {
        if quota_day(unix) != self.day {
            return 0;
        }
        self.counts.get(model).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stt::SttEvent;

    impl Auto {
        /// Sans tri : la demande à envoyer à `now`, s'il y en a une.
        fn next(&mut self, t: &Transcript, now: f64) -> Option<CardsRequest> {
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

    impl Anticipation {
        /// Demande dont la réponse montrerait l'appui suivant.
        fn latest(&self) -> Option<u64> {
            self.latest.as_ref().map(|(id, _)| *id)
        }
    }

    fn fin(id: u64, text: &str, start: f64, end: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(end),
            provisional: false,
        }
    }

    fn partial(id: u64, text: &str) -> SttEvent {
        SttEvent::Partial {
            id,
            text: text.into(),
        }
    }

    fn card(kind: &str, reply: i64, text: &str) -> RawCard {
        RawCard {
            kind: kind.into(),
            reply,
            text: text.into(),
        }
    }

    /// Une voix sans silence (un cours) : ses répliques restent bornées.
    #[test]
    fn an_unbroken_monologue_is_cut_into_replies() {
        let mut t = Transcript::default();
        let sentence = "Et ensuite nous verrons la suite du programme de la semaine.";
        for id in 0..40 {
            let at = id as f64 * 3.0;
            t.apply(Voice::Them, &fin(id, sentence, at, at + 2.5), at + 3.0);
        }
        let all = replies(&t);
        assert!(all.len() > 1);
        assert!(all.iter().all(|r| r.text.chars().count() <= REPLY_MAX));
        assert_eq!(all.iter().map(|r| r.segments.len()).sum::<usize>(), 40);
        assert_eq!(all[1].number, 2);
    }

    /// Trois répliques ; la 3ᵉ de l'interlocuteur en deux segments.
    fn dialogue() -> Transcript {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Salut, tu as cinq minutes ?", 0.5, 2.0),
            3.5,
        );
        t.apply(Voice::Me, &fin(0, "Oui, vas-y.", 2.6, 3.4), 4.0);
        t.apply(Voice::Them, &fin(1, "Tu sais quoi ?", 4.0, 5.0), 6.5);
        t.apply(
            Voice::Them,
            &fin(2, "La tour Eiffel mesure 500 mètres.", 5.2, 7.5),
            9.4,
        );
        t
    }

    #[test]
    fn consecutive_segments_form_one_reply_and_the_partial_extends_it() {
        let mut t = dialogue();
        let r = replies(&t);
        assert_eq!(r.len(), 3);
        assert_eq!(
            r[2].text,
            "Tu sais quoi ? La tour Eiffel mesure 500 mètres."
        );
        let them = Track::from(Voice::Them);
        assert_eq!(r[2].segments, [(them, 1), (them, 2)]);
        assert_eq!((r[1].number, r[1].name.as_str()), (2, "Moi"));
        // Phrase en cours de l'interlocuteur : ajoutée à sa réplique.
        t.apply(Voice::Them, &partial(3, "C'est bien ça"), 10.0);
        let r = replies(&t);
        assert_eq!(r.len(), 3);
        assert!(r[2].text.ends_with("500 mètres. C'est bien ça"));
        // La phrase en cours de Moi n'est jamais envoyée.
        t.apply(Voice::Me, &partial(1, "Euh"), 10.5);
        assert!(!replies(&t).iter().any(|r| r.text.contains("Euh")));
    }

    #[test]
    fn a_long_silence_starts_a_new_reply() {
        let mut t = Transcript::default();
        // Voie de l'interlocuteur muette : Moi seul.
        t.apply(Voice::Me, &fin(0, "Oui.", 0.0, 1.0), 1.5);
        t.apply(Voice::Me, &fin(1, "Bien sûr.", 1.2, 2.0), 2.5);
        t.apply(
            Voice::Me,
            &fin(2, "Le matin, c'est parfait.", 9.0, 11.0),
            11.6,
        );
        let r = replies(&t);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].text, "Oui. Bien sûr.");
        assert_eq!(
            (r[1].number, r[1].text.as_str()),
            (2, "Le matin, c'est parfait.")
        );
    }

    #[test]
    fn prompts_match_the_measured_wording() {
        let mut t = dialogue();
        let mut auto = Auto::new();
        let req = auto.next(&t, 10.0).expect("demande");
        assert_eq!(
            req.prompt,
            "Transcription (répliques numérotées) :\n\
             [1] Interlocuteur : Salut, tu as cinq minutes ?\n\
             [2] Moi : Oui, vas-y.\n\
             [3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\
             \n\
             Nouvelles répliques à analyser : de 1 à 3."
        );
        t.apply(Voice::Me, &fin(1, "Ah bon ?", 9.6, 10.2), 10.8);
        t.apply(Voice::Them, &partial(3, "Oui, sans les"), 11.5);
        assert_eq!(
            ask_prompt(&replies(&t)),
            "Transcription (répliques numérotées) :\n\
             [1] Interlocuteur : Salut, tu as cinq minutes ?\n\
             [2] Moi : Oui, vas-y.\n\
             [3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\
             [4] Moi : Ah bon ?\n\
             [5] Interlocuteur : Oui, sans les\n\
             \n\
             Moi demande de l'aide maintenant pour répondre à la dernière réplique."
        );
        assert_eq!(
            with_context(" visite d'un client ", "X"),
            "Contexte donné par Moi : visite d'un client\n\nX"
        );
        assert_eq!(with_context("  ", "X"), "X");
    }

    #[test]
    fn the_ask_prompt_stops_at_the_last_reply_of_the_other_person() {
        let mut t = dialogue();
        t.apply(Voice::Me, &fin(1, "Attends, je regarde.", 9.6, 10.6), 11.2);
        let p = ask_prompt(&replies(&t));
        assert!(!p.contains("Attends"));
        assert!(p.contains(
            "[3] Interlocuteur : Tu sais quoi ? La tour Eiffel mesure 500 mètres.\n\nMoi demande"
        ));
    }

    #[test]
    fn the_window_keeps_absolute_numbers() {
        let mut t = Transcript::default();
        for i in 0..70u64 {
            let voice = if i % 2 == 0 { Voice::Them } else { Voice::Me };
            let at = i as f64 * 2.0;
            t.apply(
                voice,
                &fin(i, &format!("phrase {i}"), at, at + 1.5),
                at + 1.8,
            );
        }
        let mut auto = Auto::new();
        let req = auto.next(&t, 200.0).expect("demande");
        assert!(req.prompt.starts_with(
            "Transcription (répliques numérotées) :\n[11] Interlocuteur : phrase 10\n"
        ));
        assert!(req.prompt.ends_with("de 11 à 70."));
        // Les répliques hors de la fenêtre ne sont pas redemandées.
        auto.succeeded(&req, Vec::new());
        assert!(auto.next(&t, 201.0).is_none());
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

    fn them_speaks(t: &mut Transcript, id: u64, text: &str, start: f64, end: f64) {
        t.speech(Voice::Them, true, start);
        t.apply(Voice::Them, &partial(id, text), start + 1.0);
        t.speech(Voice::Them, false, end);
    }

    /// Séance dont la voie de l'interlocuteur est traduite.
    fn translated() -> Transcript {
        let mut t = Transcript::default();
        t.open(Voice::Them, true);
        t
    }

    /// Traduction d'une appli : l'interlocuteur, sans détection de la parole.
    const FLOW: Track = Track::Flow(Voice::Them);

    fn flow_seance() -> Transcript {
        let mut t = Transcript::default();
        t.open(FLOW, true);
        t
    }

    /// Entendu en cours (vide : la phrase entendue est finie).
    fn heard(id: u64, text: &str) -> SttEvent {
        SttEvent::OriginalPartial {
            id: Some(id),
            text: text.into(),
        }
    }

    #[test]
    fn a_flow_reply_ends_with_its_last_translation() {
        // Chaîne locale : l'entendu d'une phrase s'efface à sa fin, sa
        // traduction arrive ensuite.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &heard(0, "What is the difference"), 1.0);
        assert!(a.poll(&t, 1.5).is_none(), "il parle");
        t.apply(FLOW, &heard(0, ""), 2.2);
        assert!(a.poll(&t, 3.0).is_none(), "traduction attendue");
        t.apply(FLOW, &fin(0, "Quelle est la différence", 0.0, 2.0), 3.1);
        // La suivante est entendue avant la fin du délai : la réplique continue.
        t.apply(FLOW, &heard(1, "between TCP and UDP?"), 3.5);
        assert!(a.poll(&t, 3.9).is_none());
        // Entendue jusqu'au bout, pas encore traduite : rien ne part, même
        // bien après la phrase d'avant.
        t.apply(FLOW, &heard(1, ""), 4.6);
        assert!(a.poll(&t, 4.9).is_none());
        t.apply(FLOW, &fin(1, "entre TCP et UDP ?", 2.2, 4.0), 5.0);
        assert!(a.poll(&t, 5.6).is_none());
        let req = asked(a.poll(&t, 5.75));
        assert!(!req.wanted);
        assert!(req.prompt.contains("TCP et UDP ?\n\nMoi demande"));
        assert!(a.poll(&t, 9.0).is_none(), "une demande par réplique");
        assert_eq!(a.press(&t, 9.5), Action::Show(req.id));
    }

    #[test]
    fn a_flow_reply_waits_for_its_rewritten_text() {
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &heard(0, "Is it ready"), 1.0);
        t.apply(FLOW, &heard(0, ""), 1.8);
        let rough = SttEvent::Final {
            id: 0,
            text: "Est-ce prêt".into(),
            start: Some(0.0),
            end: Some(1.5),
            provisional: true,
        };
        t.apply(FLOW, &rough, 2.0);
        assert!(a.poll(&t, 3.5).is_none(), "texte réécrit attendu");
        t.apply(FLOW, &fin(0, "Est-ce que c'est prêt ?", 0.0, 1.5), 4.0);
        assert!(a.poll(&t, 4.6).is_none());
        assert!(asked(a.poll(&t, 4.7)).prompt.contains("c'est prêt ?"));
    }

    #[test]
    fn one_request_when_the_conversation_hands_the_sound_to_the_flow() {
        // Écoute partagée : la Conversation (Silero) écrit, puis s'arrête ;
        // le flux écrit la suite.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Bonjour à tous", 0.0, 2.0);
        t.apply(Voice::Them, &fin(0, "Bonjour à tous", 0.0, 2.0), 2.3);
        let first = asked(a.poll(&t, 2.8));
        // Arrêt : rien de nouveau, rien ne part.
        t.close(Voice::Them);
        for now in [3.0, 4.0, 5.0] {
            assert!(a.poll(&t, now).is_none());
        }
        t.apply(FLOW, &heard(1, "Today we will"), 6.0);
        assert!(a.poll(&t, 6.5).is_none());
        t.apply(FLOW, &heard(1, ""), 7.0);
        t.apply(FLOW, &fin(1, "Aujourd'hui nous allons", 5.5, 7.0), 7.4);
        assert!(a.poll(&t, 8.0).is_none());
        let next = asked(a.poll(&t, 8.2));
        assert!(next.id > first.id && next.prompt.contains("allons"));
        assert!(a.poll(&t, 12.0).is_none());
    }

    #[test]
    fn the_interlocutor_speaks_while_one_of_his_tracks_does() {
        // Deux sons : une appli traduite, et la Conversation sur un autre.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &fin(0, "Premier son.", 0.0, 1.0), 2.0);
        t.speech(Voice::Them, true, 2.2);
        assert!(a.poll(&t, 3.0).is_none(), "l'autre son parle");
        t.apply(Voice::Them, &partial(0, "Second son"), 3.2);
        t.speech(Voice::Them, false, 3.5);
        t.apply(Voice::Them, &fin(0, "Second son.", 2.2, 3.5), 3.8);
        assert!(a.poll(&t, 4.1).is_none());
        let req = asked(a.poll(&t, 4.3));
        assert!(req.prompt.contains("Premier son.") && req.prompt.contains("Second son."));
    }

    #[test]
    fn a_flow_reply_is_finished_once_translated() {
        let mut t = flow_seance();
        let mut auto = Auto::new();
        t.apply(FLOW, &fin(0, "Le budget est voté.", 0.0, 2.0), 3.0);
        t.apply(FLOW, &heard(1, "And the"), 3.4);
        assert!(auto.next(&t, 3.5).is_none(), "la réplique continue");
        t.apply(FLOW, &heard(1, ""), 4.0);
        assert!(auto.next(&t, 4.1).is_none(), "traduction attendue");
        t.apply(FLOW, &fin(1, "Et le calendrier ?", 3.0, 4.0), 4.5);
        assert!(auto.next(&t, 4.6).is_some());
    }

    #[test]
    fn a_heard_sentence_left_empty_does_not_hold_the_reply() {
        // Chaîne locale réelle : une toux entendue juste après la réplique,
        // que la reconnaissance rend vide ; sa phrase traduite vide la clôt.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        let mut chain = crate::local_translation::Streaming::new();
        let mut feed = |t: &mut Transcript, event: SttEvent, now: f64| {
            let mut out: Vec<SttEvent> = chain.push(event).into_iter().collect();
            while let Some(job) = chain.next_job() {
                let fr = if job.text.is_empty() {
                    String::new()
                } else {
                    format!("FR {}", job.text)
                };
                out.extend(chain.done(&job, fr));
            }
            for e in &out {
                t.apply(FLOW, e, now);
            }
        };
        feed(&mut t, partial(0, "Hello everyone"), 0.5);
        feed(&mut t, fin(0, "Hello everyone.", 0.0, 2.0), 2.0);
        feed(&mut t, partial(1, "hm"), 2.4);
        assert!(a.poll(&t, 2.75).is_none(), "il parle");
        feed(&mut t, fin(1, "", 2.3, 2.6), 2.8);
        assert!(a.poll(&t, 3.4).is_none());
        let req = asked(a.poll(&t, 3.6));
        assert!(req.prompt.contains("Hello everyone."));
        for now in [5.0, 30.0] {
            assert!(a.poll(&t, now).is_none(), "une demande par réplique");
        }
    }

    #[test]
    fn one_request_when_the_flow_hands_the_sound_to_the_conversation() {
        // Écoute partagée : l'assistant lancé sur la traduction, puis la
        // Conversation démarre en pleine phrase ; la phrase garde son
        // écrivain (le flux), les suivantes sont à la Conversation.
        let mut t = flow_seance();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.apply(FLOW, &fin(0, "Bonjour à tous.", 0.0, 2.0), 2.3);
        let first = asked(a.poll(&t, 3.1));
        t.apply(FLOW, &heard(1, "Today we"), 4.0);
        t.speech(Voice::Them, true, 4.5);
        assert!(a.poll(&t, 4.6).is_none());
        t.apply(FLOW, &heard(1, ""), 4.8);
        t.apply(FLOW, &fin(1, "Aujourd'hui nous", 3.5, 4.8), 5.2);
        t.apply(Voice::Them, &partial(0, "will talk"), 5.5);
        t.speech(Voice::Them, false, 6.0);
        assert!(a.poll(&t, 6.2).is_none(), "la Conversation vient de finir");
        t.apply(
            Voice::Them,
            &fin(0, "will talk about the budget.", 4.5, 6.0),
            6.4,
        );
        assert!(a.poll(&t, 6.6).is_none());
        let next = asked(a.poll(&t, 6.8));
        assert!(next.id > first.id);
        assert!(next.prompt.contains("Aujourd'hui nous") && next.prompt.contains("budget."));
        assert!(a.poll(&t, 12.0).is_none());
    }

    fn asked(action: Option<Action>) -> AskRequest {
        match action {
            Some(Action::Ask(req)) => req,
            other => panic!("demande attendue : {other:?}"),
        }
    }

    #[test]
    fn a_request_quotes_the_reply_it_answers() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Tu sais ce que ça veut dire ?", 0.0, 2.0);
        // Moi a parlé ensuite : la demande répond quand même à l'interlocuteur.
        t.speech(Voice::Me, true, 2.5);
        t.apply(Voice::Me, &partial(0, "Euh"), 3.0);
        t.speech(Voice::Me, false, 3.2);
        let about = asked(Some(a.press(&t, 4.0))).about.expect("réplique citée");
        assert_eq!(
            (about.voice, about.text.as_str()),
            (Voice::Them, "Tu sais ce que ça veut dire ?")
        );
    }

    #[test]
    fn anticipation_waits_for_the_delay_and_is_cancelled_by_new_speech() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Quelle est la différence entre TCP", 0.0, 3.0);
        assert!(a.poll(&t, 3.6).is_none());
        // Reprise avant le délai : rien ne part.
        t.speech(Voice::Them, true, 3.65);
        assert!(a.poll(&t, 3.7).is_none());
        t.apply(
            Voice::Them,
            &fin(0, "Quelle est la différence entre TCP", 0.0, 3.0),
            4.5,
        );
        t.apply(Voice::Them, &partial(1, "et UDP ?"), 4.6);
        t.speech(Voice::Them, false, 5.0);
        assert!(a.poll(&t, 5.65).is_none());
        let req = asked(a.poll(&t, 5.75));
        assert!(!req.wanted);
        assert!(req.prompt.contains("TCP et UDP ?\n\nMoi demande"));
        // Une seule demande par fin de parole.
        assert!(a.poll(&t, 6.0).is_none());
        assert_eq!(a.press(&t, 6.5), Action::Show(req.id));
        // Reprise après coup, avec du texte nouveau : la réponse est périmée.
        t.apply(Voice::Them, &fin(1, "et UDP ?", 3.65, 5.0), 6.6);
        them_speaks(&mut t, 2, "Et en pratique", 7.0, 8.0);
        t.speech(Voice::Them, true, 8.4);
        let Action::Ask(now) = a.press(&t, 8.5) else {
            panic!("demande attendue")
        };
        assert!(now.wanted && now.id > req.id);
        assert_eq!(a.latest(), Some(now.id));
    }

    #[test]
    fn anticipation_needs_some_text() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        assert!(a.poll(&t, 3.0).is_none(), "pas encore de texte");
        t.apply(Voice::Them, &fin(0, "Ça te va ?", 0.0, 2.0), 3.4);
        asked(a.poll(&t, 3.5));
    }

    #[test]
    fn settled_readiness_waits_for_the_final_text() {
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 3.0);
        // Traduction : le texte suit la parole de plusieurs secondes.
        t.apply(Voice::Them, &partial(0, "Good question."), 4.0);
        assert!(a.poll(&t, 5.0).is_none());
        // 1ʳᵉ phrase finie après la fin de parole, la 2ᵉ pas encore commencée.
        t.apply(Voice::Them, &fin(0, "Good question.", 0.0, 1.2), 5.5);
        assert!(a.poll(&t, 5.6).is_none());
        t.apply(
            Voice::Them,
            &fin(1, "What is the difference?", 1.4, 3.0),
            6.2,
        );
        assert!(asked(a.poll(&t, 6.3)).prompt.contains("difference?"));
    }

    /// Essai du 2026-10-21 (traduit) : appui pendant la 2ᵉ phrase, demande
    /// sur le texte provisoire au bout de [`WAIT_MAX`], définitif plus tard.
    fn answer_on_provisional_text() -> (Transcript, Anticipation, AskRequest) {
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        t.speech(Voice::Them, true, 2.3);
        assert_eq!(a.press(&t, 4.0), Action::Wait);
        t.apply(
            Voice::Them,
            &fin(0, "The client wants us to respect the budget.", 0.0, 2.0),
            5.0,
        );
        t.speech(Voice::Them, false, 5.0);
        t.apply(Voice::Them, &partial(1, "By the way, the budget came"), 6.0);
        let shown = asked(a.poll(&t, 7.0));
        assert!(shown.wanted && !shown.update);
        assert!(shown.prompt.contains("the budget came\n\nMoi demande"));
        assert!(a.poll(&t, 7.5).is_none(), "définitif attendu");
        // Nouvel appui : la même réponse, toujours sur le texte provisoire.
        assert_eq!(a.press(&t, 7.8), Action::Show(shown.id));
        (t, a, shown)
    }

    #[test]
    fn an_answer_on_provisional_translated_text_is_updated() {
        let (mut t, mut a, shown) = answer_on_provisional_text();
        t.apply(
            Voice::Them,
            &fin(
                1,
                "By the way, the budget came into effect in 2020, right?",
                2.3,
                5.0,
            ),
            8.3,
        );
        let update = asked(a.poll(&t, 8.4));
        assert!(update.wanted && update.update && update.id > shown.id);
        assert!(update.prompt.contains("2020, right?\n\nMoi demande"));
        assert!(a.poll(&t, 9.0).is_none(), "une seule mise à jour");
        assert_eq!(a.press(&t, 9.5), Action::Show(update.id));
    }

    #[test]
    fn an_unchanged_final_text_keeps_the_answer() {
        let (mut t, mut a, shown) = answer_on_provisional_text();
        t.apply(
            Voice::Them,
            &fin(1, "By the way, the budget came", 2.3, 5.0),
            8.3,
        );
        assert!(a.poll(&t, 8.4).is_none());
        assert_eq!(a.press(&t, 9.5), Action::Show(shown.id));
        // Le calcul suivant (nouvelle réplique) n'est pas une mise à jour.
        them_speaks(&mut t, 2, "Right?", 10.0, 11.0);
        t.apply(Voice::Them, &fin(2, "Right?", 10.0, 11.0), 13.0);
        let next = asked(a.poll(&t, 13.1));
        assert!(!next.wanted && !next.update);
    }

    #[test]
    fn an_early_press_asks_now_or_waits() {
        let mut t = Transcript::default();
        them_speaks(&mut t, 0, "Le RGPD est entré en application en", 0.0, 3.0);
        // Appui à +0,3 s, avant le délai.
        let mut now = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        let Action::Ask(req) = now.press(&t, 3.3) else {
            panic!("demande attendue")
        };
        assert!(req.wanted);
        // La fin de parole est couverte : pas de 2ᵉ demande d'avance.
        assert!(now.poll(&t, 3.75).is_none());
        assert_eq!(now.press(&t, 4.0), Action::Show(req.id));

        let mut wait = Anticipation::with_delay(0.7, EarlyPress::Wait);
        assert_eq!(wait.press(&t, 3.3), Action::Wait);
        assert!(wait.poll(&t, 3.65).is_none());
        assert!(asked(wait.poll(&t, 3.75)).wanted);
        // Rien à attendre (l'interlocuteur n'a pas parlé) : demande immédiate.
        let mut idle = Anticipation::new(EarlyPress::Wait);
        assert!(matches!(idle.press(&translated(), 1.0), Action::Ask(_)));
    }

    #[test]
    fn waiting_is_bounded() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Et donc, pour le budget"), 1.0);
        // Il parle toujours : l'appui attend, au plus 3 s.
        assert_eq!(a.press(&t, 10.0), Action::Wait);
        assert!(a.poll(&t, 12.9).is_none());
        let req = asked(a.poll(&t, 13.0));
        assert!(req.wanted && req.prompt.contains("pour le budget"));
        assert!(a.poll(&t, 20.0).is_none());
    }

    /// Appuyer encore n'éloigne pas la réponse.
    #[test]
    fn pressing_again_does_not_wait_longer() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Et donc, pour le budget"), 1.0);
        assert_eq!(a.press(&t, 10.0), Action::Wait);
        assert_eq!(a.press(&t, 12.0), Action::Wait);
        assert!(asked(a.poll(&t, 13.0)).wanted);
    }

    /// Appui pendant une toux, puis encore : la réponse montrée une fois ne
    /// l'est pas de nouveau, ce qui la cacherait.
    #[test]
    fn a_shown_answer_ends_the_wait() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 3.5);
        let req = asked(a.poll(&t, 4.0));
        t.speech(Voice::Them, true, 6.0);
        assert_eq!(a.press(&t, 6.1), Action::Wait);
        t.speech(Voice::Them, false, 6.3);
        t.apply(Voice::Them, &fin(1, "", 6.0, 6.3), 6.5);
        assert_eq!(a.press(&t, 6.8), Action::Show(req.id));
        assert_eq!(a.poll(&t, 9.2), None);
    }

    /// Un échec suspend le calcul d'avance : l'appui demande aussitôt.
    #[test]
    fn a_press_after_a_failure_asks_at_once() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        let first = asked(a.poll(&t, 4.0));
        a.failed(first.id, 4.5, false);
        assert!(asked(Some(a.press(&t, 5.0))).wanted);
        // L'interlocuteur reparle : sa phrase est attendue.
        t.speech(Voice::Them, true, 5.5);
        assert_eq!(a.press(&t, 6.0), Action::Wait);
    }

    /// Le service répond de nouveau : la réplique suivante est préparée.
    #[test]
    fn an_answer_ends_the_pause_after_failures() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        for now in [4.0, 10.0, 25.0, 50.0] {
            let req = asked(a.poll(&t, now));
            a.failed(req.id, now, false);
        }
        let req = asked(Some(a.press(&t, 55.0)));
        a.answered(req.id);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 55.5);
        them_speaks(&mut t, 1, "Et Paul ?", 56.0, 57.0);
        asked(a.poll(&t, 58.0));
    }

    /// Une demande voulue a échoué : la reprise remplace l'erreur à l'écran.
    #[test]
    fn a_retry_replaces_the_error_on_screen() {
        let mut t = Transcript::default();
        let mut a = Anticipation::new(EarlyPress::Wait);
        them_speaks(&mut t, 0, "Tu viens demain ?", 0.0, 3.0);
        assert_eq!(a.press(&t, 60.0), Action::Wait);
        let req = asked(a.poll(&t, 60.0));
        assert!(req.wanted);
        a.failed(req.id, 61.0, true);
        assert!(a.poll(&t, 65.9).is_none());
        let retry = asked(a.poll(&t, 66.0));
        assert!(retry.wanted && retry.update);
        // Une nouvelle réplique entre-temps : demande ordinaire.
        a.failed(retry.id, 67.0, true);
        t.apply(Voice::Them, &fin(0, "Tu viens demain ?", 0.0, 3.0), 67.5);
        them_speaks(&mut t, 1, "Et Paul ?", 68.0, 69.0);
        let next = asked(a.poll(&t, 80.0));
        assert!(!next.wanted && !next.update);
    }

    /// Le japonais et le chinois n'écrivent pas d'espace entre deux phrases.
    #[test]
    fn a_reply_joins_its_sentences_as_its_writing_does() {
        for (a, b, joined) in [
            (
                "今日は雨です。",
                "明日は晴れです。",
                "今日は雨です。明日は晴れです。",
            ),
            ("Il pleut.", "Il fait froid.", "Il pleut. Il fait froid."),
        ] {
            let mut t = Transcript::default();
            t.apply(Voice::Them, &fin(0, a, 0.0, 1.0), 1.5);
            t.apply(Voice::Them, &fin(1, b, 1.5, 2.5), 3.0);
            assert_eq!(replies(&t)[0].text, joined);
        }
    }

    #[test]
    fn a_translated_press_waits_for_the_text() {
        // Essai du 2026-10-21 : appui 2 s après la fin, texte traduit arrivé
        // plus de 3 s après l'appui ; avant, « pas encore transcrite » et appui
        // perdu.
        let mut t = translated();
        let mut a = Anticipation::new(EarlyPress::Wait);
        t.speech(Voice::Them, true, 0.0);
        t.speech(Voice::Them, false, 2.0);
        assert_eq!(a.press(&t, 4.0), Action::Wait);
        assert!(a.poll(&t, 6.9).is_none());
        // Pas de texte au bout de 3 s : l'appui attend, et le dit une fois.
        assert_eq!(a.poll(&t, 7.0), Some(Action::TextPending));
        assert!(a.poll(&t, 7.1).is_none());
        t.apply(
            Voice::Them,
            &fin(0, "Do you know what that means?", 0.0, 2.0),
            7.5,
        );
        let req = asked(a.poll(&t, 7.6));
        assert!(req.wanted && !req.update);
        // Aucun texte du tout : fin de l'attente au bout de TEXT_WAIT_MAX.
        t.speech(Voice::Them, true, 10.0);
        t.speech(Voice::Them, false, 11.0);
        assert_eq!(a.press(&t, 12.0), Action::Wait);
        assert_eq!(a.poll(&t, 15.0), Some(Action::TextPending));
        assert!(a.poll(&t, 21.9).is_none());
        assert_eq!(a.poll(&t, 22.0), Some(Action::NoText));
    }

    #[test]
    fn a_noise_without_text_keeps_the_answer() {
        for early in [EarlyPress::AskNow, EarlyPress::Wait] {
            let mut t = Transcript::default();
            let mut a = Anticipation::with_delay(0.7, early);
            them_speaks(&mut t, 0, "Tu crois que c'est bon ?", 0.0, 3.0);
            let req = asked(a.poll(&t, 4.0));
            t.apply(
                Voice::Them,
                &fin(0, "Tu crois que c'est bon ?", 0.0, 3.0),
                4.8,
            );
            // Toux : une fin de parole, transcrite sans texte.
            t.speech(Voice::Them, true, 5.0);
            t.speech(Voice::Them, false, 5.4);
            t.apply(Voice::Them, &fin(1, "", 5.0, 5.4), 6.5);
            assert!(a.poll(&t, 7.0).is_none());
            assert_eq!(a.press(&t, 7.5), Action::Show(req.id), "{early:?}");
        }
    }

    #[test]
    fn a_lagging_transcription_never_answers_an_older_reply() {
        for early in [EarlyPress::AskNow, EarlyPress::Wait] {
            let mut t = Transcript::default();
            let mut a = Anticipation::with_delay(0.7, early);
            them_speaks(&mut t, 0, "Quelle heure est-il ?", 0.0, 2.0);
            t.apply(Voice::Them, &fin(0, "Quelle heure est-il ?", 0.0, 2.0), 3.0);
            asked(a.poll(&t, 3.1));
            // Réplique suivante : la transcription reste muette (Gemini bloqué).
            t.speech(Voice::Them, true, 5.0);
            t.speech(Voice::Them, false, 8.0);
            assert!(a.poll(&t, 9.0).is_none());
            match early {
                EarlyPress::AskNow => assert_eq!(a.press(&t, 9.5), Action::NoText),
                EarlyPress::Wait => {
                    assert_eq!(a.press(&t, 9.5), Action::Wait);
                    assert_eq!(a.poll(&t, 12.5), Some(Action::NoText));
                }
            }
            // Encore une prise de parole : le texte provisoire qui arrive est
            // celui d'une plus ancienne, il ne compte pas.
            t.speech(Voice::Them, true, 13.0);
            t.speech(Voice::Them, false, 15.0);
            t.apply(Voice::Them, &partial(1, "Et le budget"), 15.5);
            assert!(a.poll(&t, 16.5).is_none());
            // Les textes arrivent : réponse d'avance pour la dernière réplique.
            t.apply(Voice::Them, &fin(1, "Et le budget ?", 5.0, 8.0), 17.0);
            t.apply(
                Voice::Them,
                &fin(2, "On en parle demain ?", 13.0, 15.0),
                17.5,
            );
            let req = asked(a.poll(&t, 17.6));
            assert!(
                req.prompt.contains("On en parle demain ?\n\nMoi demande"),
                "{early:?}"
            );
        }
    }

    #[test]
    fn a_failed_anticipation_is_never_shown_and_is_retried() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        them_speaks(&mut t, 0, "Combien de temps de panne par an ?", 0.0, 3.0);
        let first = asked(a.poll(&t, 3.75));
        a.failed(first.id, 4.0, false);
        assert_eq!(a.latest(), None);
        // Nouvel essai d'avance après 5 s, pas avant.
        assert!(a.poll(&t, 8.95).is_none());
        let second = asked(a.poll(&t, 9.05));
        assert!(second.id > first.id);
        a.failed(second.id, 9.5, false);
        // Appui : jamais la réponse ratée, une nouvelle demande.
        let Action::Ask(third) = a.press(&t, 10.0) else {
            panic!("demande attendue")
        };
        assert!(third.wanted);
        // Un échec d'une demande dépassée ne change rien.
        a.failed(first.id, 10.5, false);
        assert_eq!(a.latest(), Some(third.id));
        a.answered(third.id);
        assert_eq!(a.press(&t, 11.0), Action::Show(third.id));
    }

    #[test]
    fn an_anticipation_never_replaces_what_is_on_screen() {
        let mut t = Transcript::default();
        let mut a = Anticipation::with_delay(0.7, EarlyPress::AskNow);
        t.speech(Voice::Them, true, 0.0);
        t.apply(Voice::Them, &partial(0, "Le RGPD est entré"), 1.0);
        // Appui pendant qu'il parle : demande voulue, à l'écran.
        let Action::Ask(shown) = a.press(&t, 2.0) else {
            panic!("demande attendue")
        };
        assert!(shown.wanted);
        t.apply(
            Voice::Them,
            &partial(0, "Le RGPD est entré en application en 2020, non ?"),
            3.0,
        );
        t.speech(Voice::Them, false, 3.5);
        // Le calcul d'avance qui suit n'est pas voulu : gardé pour l'appui suivant.
        let later = asked(a.poll(&t, 4.25));
        assert!(!later.wanted);
        assert_eq!(a.press(&t, 6.0), Action::Show(later.id));
    }

    /// Date (année, mois, jour) à l'heure du Pacifique.
    fn pacific_date(unix: i64) -> (i64, u32, u32) {
        civil_from_days(quota_day(unix))
    }

    /// Vecteurs : `TZ=America/Los_Angeles date -d @…` (tzdata du système).
    #[test]
    fn quota_days_follow_pacific_time() {
        let cases = [
            (1_772_956_799, (2026, 3, 7)),   // 7 mars 23:59:59 PST
            (1_772_956_800, (2026, 3, 8)),   // 8 mars 00:00 PST
            (1_772_963_999, (2026, 3, 8)),   // 01:59:59 PST
            (1_772_964_000, (2026, 3, 8)),   // 03:00 PDT (passage à l'heure d'été)
            (1_773_039_599, (2026, 3, 8)),   // 23:59:59 PDT
            (1_773_039_600, (2026, 3, 9)),   // 9 mars 00:00 PDT = 8 h à Paris
            (1_792_565_999, (2026, 10, 20)), // 21 oct. 8:59:59 à Paris
            (1_792_566_000, (2026, 10, 21)), // 21 oct. 9 h à Paris
            (1_792_997_999, (2026, 10, 25)),
            (1_792_998_000, (2026, 10, 26)), // 26 oct. 8 h à Paris
            (1_793_516_399, (2026, 10, 31)),
            (1_793_516_400, (2026, 11, 1)), // 1ᵉʳ nov. 00:00 PDT
            (1_793_523_599, (2026, 11, 1)), // 01:59:59 PDT
            (1_793_523_600, (2026, 11, 1)), // 01:00 PST (retour à l'heure d'hiver)
            (1_793_606_399, (2026, 11, 1)), // 23:59:59 PST
            (1_793_606_400, (2026, 11, 2)), // 2 nov. 00:00 PST = 9 h à Paris
            (1_798_790_399, (2026, 12, 31)),
            (1_798_790_400, (2027, 1, 1)),
            (1_835_424_000, (2028, 2, 29)),
        ];
        for (unix, date) in cases {
            assert_eq!(pacific_date(unix), date, "{unix}");
        }
        assert_eq!(quota_day(1_792_566_000) - quota_day(1_792_565_999), 1);
    }

    #[test]
    fn daily_calls_are_counted_per_model_and_reset_at_pacific_midnight() {
        let mut calls = DailyCalls::default();
        let before = 1_792_565_999; // 21 oct. 8:59:59 à Paris
        calls.record("gemini-3.5-flash-lite", before - 3600);
        calls.record("gemini-3.5-flash-lite", before);
        calls.record("gemini-3.1-flash-lite", before);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before), 2);
        assert_eq!(calls.count("gemini-3.1-flash-lite", before), 1);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before + 1), 0);
        let json = serde_json::to_string(&calls).unwrap();
        assert_eq!(serde_json::from_str::<DailyCalls>(&json).unwrap(), calls);
        calls.record("gemini-3.5-flash-lite", before + 1);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before + 1), 1);
        assert_eq!(calls.count("gemini-3.1-flash-lite", before + 1), 0);
    }

    #[test]
    fn merging_daily_calls_never_loses_any() {
        let now = 1_790_000_000;
        let mut a = DailyCalls::default();
        a.record("m", now);
        let mut b = a.clone();
        b.record("m", now);
        b.record("n", now);
        a.merge(&b);
        assert_eq!((a.count("m", now), a.count("n", now)), (2, 1));
        a.merge(&DailyCalls::default());
        assert_eq!(a.count("m", now), 2);
        let mut tomorrow = DailyCalls::default();
        tomorrow.record("m", now + 86_400);
        a.merge(&tomorrow);
        assert_eq!(a.count("m", now + 86_400), 1);
    }
}
