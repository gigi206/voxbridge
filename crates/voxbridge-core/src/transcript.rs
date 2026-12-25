//! Transcription d'une séance (sous-titres, assistant) : des pistes
//! ([`Track`]), celles de la Conversation — l'interlocuteur (son d'une
//! application) et moi (micro) — et celles des flux traduits, chacune
//! transcrite par son moteur. Tout est rapporté à l'horloge de la session
//! (secondes depuis son démarrage) ; les segments sont rangés par début de
//! parole, toutes les pistes entremêlées.
//!
//! Un moteur finit son segment un peu après la parole (le silence gardé
//! autour) : la détection locale de la parole ([`Transcript::speech`]) donne
//! une fin plus juste, retenue pour borner le segment.
//!
//! Plusieurs interlocuteurs dans le son de l'application (option) : des
//! plages de parole reçoivent une voix ([`Transcript::speaker_span`]) ; un
//! segment prend la voix qui en couvre le plus ([`Transcript::label`]).

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::catalog::Activity;
use crate::config::TranslatedView;
use crate::i18n::tr;
use crate::speakers::Clusters;
use crate::stt::SttEvent;
use crate::text::{bare_end, ends_sentence, join, sentence_ends};

/// Qui parle : l'interlocuteur (le son d'une appli) ou moi (le micro).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Voice {
    /// L'interlocuteur : son de l'application choisie.
    Them,
    /// L'utilisateur : son micro.
    Me,
}

impl Voice {
    pub const ALL: [Voice; 2] = [Voice::Them, Voice::Me];

    pub fn label(self) -> &'static str {
        match self {
            Voice::Them => "Interlocuteur",
            Voice::Me => "Moi",
        }
    }

    fn index(self) -> usize {
        match self {
            Voice::Them => 0,
            Voice::Me => 1,
        }
    }
}

/// Piste de la séance : ce qu'écrit la Conversation (le son de son appli et
/// le micro) ou un flux traduit (« Traduire une appli », « Traduire ma
/// voix »), chacun avec sa voix. Une piste de la Conversation se donne aussi
/// par sa seule [`Voice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Track {
    Conversation(Voice),
    Flow(Voice),
}

impl Track {
    pub const ALL: [Track; 4] = [
        Track::Conversation(Voice::Them),
        Track::Conversation(Voice::Me),
        Track::Flow(Voice::Them),
        Track::Flow(Voice::Me),
    ];

    pub fn voice(self) -> Voice {
        match self {
            Track::Conversation(voice) | Track::Flow(voice) => voice,
        }
    }

    /// Activité qui écrit la piste.
    pub fn activity(self) -> Activity {
        match self {
            Track::Conversation(_) => Activity::Conversation,
            Track::Flow(Voice::Them) => Activity::AppAudio,
            Track::Flow(Voice::Me) => Activity::MyVoice,
        }
    }

    fn index(self) -> usize {
        match self {
            Track::Conversation(voice) => voice.index(),
            Track::Flow(voice) => 2 + voice.index(),
        }
    }
}

impl From<Voice> for Track {
    fn from(voice: Voice) -> Self {
        Track::Conversation(voice)
    }
}

/// Segment (énoncé) transcrit.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub track: Track,
    /// Identifiant donné par le moteur de la voie (unique dans sa piste).
    pub id: u64,
    /// Bornes sur l'horloge de la session, si elles sont connues.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub text: String,
    /// Un texte plus juste suivra (Cohere local : Nano puis 2B).
    pub provisional: bool,
    /// Arrivée du dernier texte (horloge de la session).
    pub arrived: f64,
    /// Sous-titres traduits : texte d'origine (`text` est la traduction) ;
    /// vide : couvert par celui de la phrase précédente.
    pub original: Option<String>,
    /// Écrite par un écrivain qui traduit : `text` est une traduction, même
    /// tant que son texte d'origine n'est pas arrivé.
    pub translated: bool,
}

impl Entry {
    pub fn voice(&self) -> Voice {
        self.track.voice()
    }

    /// Texte dans la langue de l'utilisateur : ce qu'il a dit lui-même (le
    /// texte d'origine de ses phrases traduites), sinon ce qui se lit. Rien :
    /// couvert par la phrase précédente, ou ma parole traduite dont l'original
    /// n'est pas encore là (sa traduction n'est pas dans ma langue).
    pub fn mine(&self) -> Option<&str> {
        match self.voice() {
            Voice::Me if self.translated => self.original.as_deref().filter(|o| !o.is_empty()),
            Voice::Me => self.heard(),
            Voice::Them => Some(&self.text),
        }
    }

    /// Textes à lire, à l'écran comme dans un fichier : le principal, et la
    /// traduction en dessous (« Les deux ») ; rien : original couvert par la
    /// phrase précédente.
    pub fn reading(&self, view: TranslatedView) -> Option<(&str, Option<&str>)> {
        match view {
            // Ma voix traduite l'est dans leur langue : ce que j'ai dit se
            // lit dans la mienne (rien tant que l'original n'est pas arrivé).
            TranslatedView::Translated if self.voice() == Voice::Me && self.translated => {
                self.mine().map(|mine| (mine, None))
            }
            TranslatedView::Translated => Some((&self.text, None)),
            TranslatedView::Original => self.heard().map(|o| (o, None)),
            // Suite de la traduction d'une phrase déjà écrite : en dessous
            // seulement.
            TranslatedView::Both if self.original.as_deref() == Some("") => {
                Some(("", Some(&self.text)))
            }
            TranslatedView::Both => Some(match self.distinct_original() {
                Some(original) => (original, Some(self.text.as_str())),
                None => (&self.text, None),
            }),
        }
    }

    /// Instant qui range le segment : son début, sinon son arrivée.
    pub fn at(&self) -> f64 {
        self.start.unwrap_or(self.arrived)
    }

    /// Ce qui a été dit ; sans texte d'origine connu, le seul texte. Rien :
    /// couvert par la phrase précédente.
    pub fn heard(&self) -> Option<&str> {
        match self.original.as_deref() {
            Some("") => None,
            Some(original) => Some(original),
            None => Some(&self.text),
        }
    }

    /// Texte d'origine différent de la traduction (sinon : parole déjà dans
    /// la langue d'arrivée, écrite une fois).
    pub fn distinct_original(&self) -> Option<&str> {
        self.original
            .as_deref()
            .filter(|o| !o.is_empty() && !same_words(o, &self.text))
    }
}

/// Mêmes mots, à la casse et à la ponctuation près : un texte d'origine déjà
/// dans la langue de sa traduction.
pub fn same_words(a: &str, b: &str) -> bool {
    let simple = |t: &str| -> String {
        t.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    simple(a) == simple(b)
}

/// Réunit les textes d'origine de deux morceaux d'une même phrase ; une
/// traduction dont l'original n'est pas encore là n'en ajoute aucun.
fn joined_original(last: &Entry, next: &Entry) -> Option<String> {
    if last.original.is_none() && next.original.is_none() {
        return None;
    }
    let pending = |e: &Entry| e.translated && e.original.is_none();
    fn side(e: &Entry) -> &str {
        match &e.original {
            Some(original) => original,
            None if e.translated => "",
            None => &e.text,
        }
    }
    let original = join(side(last), side(next));
    // Rien à montrer tant qu'il est attendu, plutôt que « couvert ».
    (!original.is_empty() || !(pending(last) || pending(next))).then_some(original)
}

/// Texte provisoire de la phrase en cours d'une voie.
#[derive(Debug, Clone, PartialEq)]
pub struct Partial {
    pub id: u64,
    pub text: String,
    /// Arrivée de ce texte (horloge de la session).
    pub arrived: f64,
}

/// Fins de parole locales gardées par voie (de quoi borner les segments récents).
const KEPT_ENDS: usize = 64;
/// Une fin locale est retenue si elle tombe au plus tant avant la fin du
/// moteur : le silence gardé après un tour (0,2 s), et une marge. Plus loin,
/// c'est une pause au milieu d'une phrase, coupée après elle sans silence (une
/// autre voix) : ses derniers mots viennent ensuite.
const END_LAG_MAX: f64 = 0.3;

/// Une phrase coupée par une pause continue si la même personne reprend dans
/// ce délai, jusqu'à cette longueur (caractères).
const RESUME_GAP: f64 = 2.0;
const PHRASE_MAX: usize = 400;

/// Phrase finie : point, point d'exclamation ou d'interrogation, mais pas des
/// points de suspension (hésitation, ou phrase coupée).
fn finished(text: &str) -> bool {
    // Des points de suspension : la phrase continue.
    let bare = bare_end(text);
    ends_sentence(bare) && !bare.ends_with("..") && !bare.ends_with('…')
}

/// Deux morceaux d'une parole coupée sans pause se touchent à ce délai près.
const CUT_GAP: f64 = 0.15;
/// Mots répétés cherchés de part et d'autre d'une coupe.
const REPEATED_WORDS: usize = 4;

/// Longueur de `last` sans les mots par lesquels `next` recommence ; rien s'il
/// n'y en a pas, ou si `last` n'a que ceux-là.
fn repeated(last: &str, next: &str) -> Option<usize> {
    let word = |w: &str| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let words = |text: &str| -> Vec<(usize, String)> {
        text.split_whitespace()
            .map(|w| (w.as_ptr() as usize - text.as_ptr() as usize, word(w)))
            .filter(|(_, w)| !w.is_empty())
            .collect()
    };
    let (last_words, next_words) = (words(last), words(next));
    let most = REPEATED_WORDS
        .min(last_words.len().saturating_sub(1))
        .min(next_words.len());
    (1..=most)
        .rev()
        .find(|&n| {
            last_words[last_words.len() - n..]
                .iter()
                .map(|(_, w)| w)
                .eq(next_words[..n].iter().map(|(_, w)| w))
        })
        .map(|n| last[..last_words[last_words.len() - n].0].trim_end().len())
}

/// Fin de la dernière phrase finie du texte, s'il continue après.
fn sentence_end(text: &str) -> Option<usize> {
    let whole = text.trim_end().len();
    sentence_ends(text)
        .into_iter()
        .rev()
        .find(|&end| end < whole && finished(&text[..end]))
}

/// Phrases finies d'un texte.
fn sentences(text: &str) -> usize {
    sentence_ends(text)
        .into_iter()
        .filter(|&end| finished(&text[..end]))
        .count()
}

/// Où couper un segment trop long, avant sa phrase commencée : dans son texte
/// et, de même, dans son original. Rien si les deux ne vont pas phrase à
/// phrase : la coupe les décalerait.
fn breaks(e: &Entry) -> Option<(usize, Option<usize>)> {
    let at = sentence_end(&e.text)?;
    let Some(original) = e.original.as_deref().filter(|o| !o.is_empty()) else {
        return Some((at, None));
    };
    let original_at = sentence_end(original)?;
    (sentences(&original[..original_at]) == sentences(&e.text[..at]))
        .then_some((at, Some(original_at)))
}

/// Plage de parole attribuée à une voix (numéro interne du regroupement).
#[derive(Debug, Clone, Copy)]
struct Span {
    start: f64,
    end: f64,
    cluster: u32,
}

/// Voix d'un segment, parmi plusieurs interlocuteurs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Speaker {
    /// Voix confirmée : numéro d'affichage (1, 2…).
    Number(usize),
    /// Voix pas encore confirmée (moins de 5 s de parole).
    Unknown,
}

#[derive(Debug, Default)]
struct Lane {
    /// Début du flux de la voie sur l'horloge de la session.
    origin: f64,
    /// Numéros des lignes de l'écrivain en cours : les siens, décalés
    /// d'autant, suivent ceux des écrivains d'avant.
    id_base: u64,
    /// Premier numéro libre, pour l'écrivain suivant.
    next_id: u64,
    /// L'écrivain en cours traduit (son texte n'est pas l'entendu).
    translating: bool,
    partial: Option<Partial>,
    /// Sous-titres traduits : texte d'origine de la phrase en cours, et son
    /// numéro quand le moteur le donne.
    original_partial: Option<(Option<u64>, String)>,
    /// Dernière arrivée d'un texte en cours (phrase pas finie, entendu) :
    /// plus récente que la dernière phrase, sa traduction est attendue.
    heard_at: Option<f64>,
    speaking_since: Option<f64>,
    ends: Vec<f64>,
    /// Voix entendues dans la séance (plusieurs interlocuteurs) : leurs
    /// numéros servent d'un écrivain à l'autre, une relance les retrouve.
    voices: Clusters,
    /// Plages de parole et leur voix, dans l'ordre.
    spans: Vec<Span>,
    /// Voix confirmées, dans l'ordre de confirmation (numéro = rang + 1).
    confirmed: Vec<u32>,
    /// Noms donnés aux voix confirmées, par rang.
    names: Vec<String>,
}

impl Lane {
    /// Rien de l'écrivain précédent ne reste en cours.
    fn release(&mut self) {
        self.partial = None;
        self.original_partial = None;
        self.heard_at = None;
        self.speaking_since = None;
        self.ends.clear();
    }

    fn number(&self, cluster: u32) -> Speaker {
        self.confirmed
            .iter()
            .position(|c| *c == cluster)
            .map_or(Speaker::Unknown, |i| Speaker::Number(i + 1))
    }

    fn given(&self, rank: usize) -> Option<&str> {
        self.names
            .get(rank)
            .map(|n| n.trim())
            .filter(|n| !n.is_empty())
    }

    /// Première voix du même nom : une personne comptée en deux voix redevient
    /// une seule.
    fn same(&self, rank: usize) -> usize {
        self.given(rank)
            .and_then(|name| (0..rank).find(|i| self.given(*i) == Some(name)))
            .unwrap_or(rank)
    }

    /// La voix à afficher : la première du même nom.
    fn shown(&self, speaker: Speaker) -> Speaker {
        match speaker {
            Speaker::Number(n) => Speaker::Number(self.same(n - 1) + 1),
            Speaker::Unknown => Speaker::Unknown,
        }
    }

    /// Voix qui couvre le plus de `start..end`.
    fn speaker_in(&self, start: f64, end: f64) -> Option<Speaker> {
        let first = self.spans.partition_point(|s| s.end <= start);
        let mut cover: Vec<(u32, f64)> = Vec::new();
        for s in self.spans[first..].iter().take_while(|s| s.start < end) {
            let d = s.end.min(end) - s.start.max(start);
            if d > 0.0 {
                match cover.iter_mut().find(|(c, _)| *c == s.cluster) {
                    Some(c) => c.1 += d,
                    None => cover.push((s.cluster, d)),
                }
            }
        }
        cover
            .into_iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| self.number(c))
    }
}

#[derive(Debug, Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// Une voie par [`Track`].
    lanes: [Lane; 4],
    /// Change avec les phrases et les noms de leurs voix.
    revision: u64,
    /// Ce qui se calcule de la version en cours, une fois par version.
    derived: Derived,
}

/// Calculé à la demande, oublié à chaque changement : l'écran le redemande à
/// chaque image, sur une séance qui ne fait que grossir.
#[derive(Debug, Default)]
struct Derived {
    phrases: OnceLock<Arc<Vec<Entry>>>,
    pieces: [OnceLock<Option<Arc<HashSet<u64>>>>; 3],
    translated: OnceLock<[bool; 4]>,
}

/// Numéros de version, uniques d'une séance à l'autre.
fn next_revision() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

impl Transcript {
    fn lane(&self, track: impl Into<Track>) -> &Lane {
        &self.lanes[track.into().index()]
    }

    fn lane_mut(&mut self, track: impl Into<Track>) -> &mut Lane {
        &mut self.lanes[track.into().index()]
    }

    fn changed(&mut self) {
        self.revision = next_revision();
        self.derived = Derived::default();
    }

    /// Version des phrases et des noms de leurs voix : la même, rien n'y a
    /// changé. Les phrases en cours n'en font pas partie ; 0 : rien d'écrit.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Un écrivain (re)commence sur `track` (la séance continue d'un arrêt à
    /// l'autre) : ses numéros de lignes et de voix suivent ceux d'avant ;
    /// `translating` : son texte est une traduction.
    pub fn open(&mut self, track: impl Into<Track>, translating: bool) {
        let lane = self.lane_mut(track);
        lane.release();
        lane.id_base = lane.next_id;
        lane.translating = translating;
    }

    /// L'écrivain de `track` s'arrête : plus rien n'y est en cours (phrase,
    /// parole), ses lignes et ses voix restent.
    pub fn close(&mut self, track: impl Into<Track>) {
        self.lane_mut(track).release();
    }

    /// Début du flux de `track` sur l'horloge de la session : les bornes
    /// données par son moteur (temps du flux) y sont décalées.
    pub fn set_origin(&mut self, track: impl Into<Track>, origin: f64) {
        self.lane_mut(track).origin = origin;
    }

    /// Applique un événement du moteur de `track`, arrivé à `now`.
    pub fn apply(&mut self, track: impl Into<Track>, event: &SttEvent, now: f64) {
        let track = track.into();
        let lane = &mut self.lanes[track.index()];
        let base = lane.id_base;
        let id = |n: &u64| *n + base;
        if let SttEvent::Partial { id: n, .. }
        | SttEvent::Final { id: n, .. }
        | SttEvent::Original { id: n, .. } = event
        {
            lane.next_id = lane.next_id.max(id(n) + 1);
        }
        match event {
            SttEvent::Partial { id: n, text } => {
                if !text.trim().is_empty() {
                    lane.heard_at = Some(now);
                }
                lane.partial = Some(Partial {
                    id: id(n),
                    text: text.clone(),
                    arrived: now,
                });
            }
            SttEvent::Final {
                id: n,
                text,
                start,
                end,
                provisional,
            } => {
                let id = id(n);
                if lane.partial.as_ref().is_some_and(|p| p.id == id) {
                    lane.partial = None;
                }
                let start = start.map(|s| s + lane.origin);
                let end = end.map(|e| refine_end(start, e + lane.origin, &lane.ends));
                let translated = lane.translating;
                // Texte réécrit : l'original déjà connu reste jusqu'au suivant.
                let original = self
                    .entries
                    .iter()
                    .find(|e| e.track == track && e.id == id)
                    .and_then(|e| e.original.clone());
                let entry = Entry {
                    track,
                    id,
                    start,
                    end,
                    text: text.clone(),
                    provisional: *provisional,
                    arrived: now,
                    original,
                    translated,
                };
                let at = self.upsert(entry);
                self.drop_repeat(at);
                self.changed();
            }
            SttEvent::Original { id: n, text } => {
                let id = id(n);
                if let Some(e) = self
                    .entries
                    .iter_mut()
                    .rfind(|e| e.track == track && e.id == id)
                {
                    e.original = Some(text.trim().to_owned());
                    self.changed();
                }
            }
            SttEvent::OriginalPartial { id: n, text } => {
                let text = text.trim();
                if !text.is_empty() {
                    lane.heard_at = Some(now);
                }
                let n = n.as_ref().map(id);
                if !text.is_empty() {
                    lane.original_partial = Some((n, text.to_owned()));
                } else if !matches!(
                    (n, &lane.original_partial),
                    (Some(ended), Some((Some(current), _))) if ended != *current
                ) {
                    // Sauf l'original de la phrase suivante, déjà en cours.
                    lane.original_partial = None;
                }
            }
            SttEvent::Notice(_) | SttEvent::Failed(_) => {}
        }
    }

    /// Détection locale de la parole de `track` : début (`true`) ou fin à `at`.
    pub fn speech(&mut self, track: impl Into<Track>, started: bool, at: f64) {
        let lane = self.lane_mut(track);
        if started {
            lane.speaking_since.get_or_insert(at);
        } else if lane.speaking_since.take().is_some() {
            lane.ends.push(at);
            if lane.ends.len() > KEPT_ENDS {
                lane.ends.remove(0);
            }
        }
    }

    /// Voix entendues sur `track` : les numéros donnés à [`Self::speaker_span`]
    /// en viennent.
    pub fn voices_mut(&mut self, track: impl Into<Track>) -> &mut Clusters {
        &mut self.lane_mut(track).voices
    }

    /// Plage de parole de `track` (horloge de la session) attribuée à la
    /// voix `cluster` ; les plages ne se chevauchent pas, une plage écrite
    /// en retard (voix reconnue après coup) prend sa place.
    pub fn speaker_span(&mut self, track: impl Into<Track>, start: f64, end: f64, cluster: u32) {
        let spans = &mut self.lane_mut(track).spans;
        let at = spans.partition_point(|s| s.start <= start);
        spans.insert(
            at,
            Span {
                start,
                end,
                cluster,
            },
        );
        self.changed();
    }

    /// La voix provisoire `from` de `track` était la voix `into` : sa
    /// parole passe sous elle.
    pub fn same_speaker(&mut self, track: impl Into<Track>, from: u32, into: u32) {
        self.lane_mut(track)
            .spans
            .iter_mut()
            .filter(|s| s.cluster == from)
            .for_each(|s| s.cluster = into);
        self.changed();
    }

    /// La voix `cluster` de `track` est confirmée : elle reçoit le numéro
    /// suivant.
    pub fn confirm_speaker(&mut self, track: impl Into<Track>, cluster: u32) {
        let lane = self.lane_mut(track);
        if !lane.confirmed.contains(&cluster) {
            lane.confirmed.push(cluster);
            self.changed();
        }
    }

    /// Voix confirmées de `track`.
    pub fn speakers(&self, track: impl Into<Track>) -> usize {
        self.lane(track).confirmed.len()
    }

    /// Nom donné à la voix confirmée `number` (1, 2…) ; vide : aucun.
    pub fn speaker_name(&self, track: impl Into<Track>, number: usize) -> &str {
        let names = &self.lane(track).names;
        number
            .checked_sub(1)
            .and_then(|i| names.get(i))
            .map_or("", String::as_str)
    }

    /// Nomme la voix confirmée `number` (1, 2…), phrases déjà écrites
    /// comprises ; vide : de nouveau son numéro.
    pub fn name_speaker(&mut self, track: impl Into<Track>, number: usize, name: &str) {
        let lane = self.lane_mut(track);
        if (1..=lane.confirmed.len()).contains(&number) {
            lane.names.resize(lane.confirmed.len(), String::new());
            lane.names[number - 1] = name.to_owned();
            self.changed();
        }
    }

    /// Les phrases de `track` portent un nom ou un numéro de voix.
    pub fn distinguished(&self, track: impl Into<Track>) -> bool {
        let lane = self.lane(track);
        lane.confirmed.len() >= 2 || lane.given(0).is_some()
    }

    /// Voix du segment, si les voix de sa voie sont distinguées.
    pub fn speaker(&self, e: &Entry) -> Option<Speaker> {
        self.heard(e).map(|s| self.lane(e.track).shown(s))
    }

    /// Voix du segment, sans tenir compte des noms donnés.
    fn heard(&self, e: &Entry) -> Option<Speaker> {
        let lane = self.lane(e.track);
        if lane.spans.is_empty() {
            return None;
        }
        let end = e.end.unwrap_or(e.arrived);
        let start = e.start.unwrap_or(end - 2.0);
        lane.speaker_in(start, end).or(Some(Speaker::Unknown))
    }

    /// Nom affiché d'un segment : « Moi », « Interlocuteur », le nom donné à
    /// sa voix, ou
    /// « Interlocuteur 2 » / « Interlocuteur ? » dès que deux voix sont
    /// confirmées.
    pub fn label(&self, e: &Entry) -> String {
        self.name(e.track, self.speaker(e))
    }

    /// Comme [`Self::label`], mais toujours « Interlocuteur 2 », jamais le nom
    /// donné : pour l'assistant (un nom partirait en ligne avec la
    /// conversation, et le changer ferait réexaminer d'anciennes répliques).
    pub fn neutral_label(&self, e: &Entry) -> String {
        Self::numbered(e.voice(), self.heard(e), self.speakers(e.track) >= 2)
    }

    /// [`Self::neutral_label`] de la phrase en cours de `track`.
    pub fn neutral_partial_label(&self, track: impl Into<Track>) -> String {
        let track = track.into();
        let lane = self.lane(track);
        let speaker = lane.spans.last().map(|s| lane.number(s.cluster));
        Self::numbered(track.voice(), speaker, self.speakers(track) >= 2)
    }

    /// Voix de la phrase en cours de `track` : celle de la dernière plage.
    pub fn partial_speaker(&self, track: impl Into<Track>) -> Option<Speaker> {
        let lane = self.lane(track);
        lane.spans
            .last()
            .map(|s| lane.shown(lane.number(s.cluster)))
    }

    /// Nom affiché de la phrase en cours de `track`.
    pub fn partial_label(&self, track: impl Into<Track>) -> String {
        let track = track.into();
        self.name(track, self.partial_speaker(track))
    }

    fn name(&self, track: Track, speaker: Option<Speaker>) -> String {
        let lane = self.lane(track);
        if let Some(Speaker::Number(n)) = speaker
            && let Some(name) = lane.given(n - 1)
        {
            return name.to_owned();
        }
        Self::numbered(track.voice(), speaker, self.distinguished(track))
    }

    fn numbered(voice: Voice, speaker: Option<Speaker>, distinguished: bool) -> String {
        match speaker {
            Some(Speaker::Number(n)) if distinguished => format!("{} {n}", voice.label()),
            Some(Speaker::Unknown) if distinguished => format!("{} ?", voice.label()),
            _ => voice.label().to_owned(),
        }
    }

    /// `track` parle en ce moment (détection locale) : depuis quand.
    pub fn speaking(&self, track: impl Into<Track>) -> Option<f64> {
        self.lane(track).speaking_since
    }

    /// Dernière fin de parole de `track` (détection locale).
    pub fn last_speech_end(&self, track: impl Into<Track>) -> Option<f64> {
        self.lane(track).ends.last().copied()
    }

    /// Fins de parole récentes de `track` (détection locale), dans l'ordre.
    pub fn speech_ends(&self, track: impl Into<Track>) -> &[f64] {
        &self.lane(track).ends
    }

    /// Dernière arrivée d'un texte en cours sur `track` (phrase pas finie,
    /// entendu pas encore traduit), depuis que son écrivain a commencé.
    pub fn last_heard(&self, track: impl Into<Track>) -> Option<f64> {
        self.lane(track).heard_at
    }

    pub fn partial(&self, track: impl Into<Track>) -> Option<&Partial> {
        self.lane(track).partial.as_ref()
    }

    /// Sous-titres traduits : texte d'origine de la phrase en cours de
    /// `track`.
    pub fn original_partial(&self, track: impl Into<Track>) -> Option<&str> {
        let original = self.lane(track).original_partial.as_ref();
        original.map(|(_, text)| text.as_str())
    }

    /// Texte d'origine en cours de la phrase `id` de `track` : pas celui de
    /// la phrase suivante, déjà entendue pendant que `id` se traduit (sans
    /// numéro donné, il vaut pour la phrase en cours).
    pub fn original_of(&self, track: impl Into<Track>, id: u64) -> Option<&str> {
        let original = self.lane(track).original_partial.as_ref();
        original
            .filter(|(of, _)| of.is_none_or(|of| of == id))
            .map(|(_, text)| text.as_str())
    }

    /// L'écrivain en cours de `track` traduit : sa phrase en cours a un
    /// texte d'origine à part.
    pub fn translating(&self, track: impl Into<Track>) -> bool {
        self.lane(track).translating
    }

    /// La voie `track` a des textes d'origine (traduite).
    pub fn translated(&self, track: impl Into<Track>) -> bool {
        let track = track.into();
        let written = self.derived.translated.get_or_init(|| {
            let mut translated = [false; 4];
            for e in &self.entries {
                translated[e.track.index()] |= e.translated || e.original.is_some();
            }
            translated
        });
        written[track.index()] || self.original_partial(track).is_some()
    }

    /// Segments rangés par début de parole.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Segments à lire : les morceaux d'une même phrase (même personne, pause
    /// courte, rien d'un autre entre eux) réunis sous l'identifiant du premier.
    /// Un texte provisoire reste à part : sa ponctuation n'est pas sûre.
    pub fn phrases(&self) -> Arc<Vec<Entry>> {
        self.derived
            .phrases
            .get_or_init(|| Arc::new(self.joined()))
            .clone()
    }

    /// Ce qu'un fichier écrirait avec `view`, morceau par morceau : chaque
    /// texte d'une phrase, avec le nom de sa voix. « Les deux » couvre les
    /// autres vues ; une phrase sans original est la même dans toutes.
    /// `None` : aucune phrase.
    pub fn written_pieces(&self, view: TranslatedView) -> Option<Arc<HashSet<u64>>> {
        self.derived.pieces[view as usize]
            .get_or_init(|| {
                if self.entries.iter().all(|e| e.text.trim().is_empty()) {
                    return None;
                }
                let shared = self.shared_voices();
                let mut pieces = HashSet::new();
                for e in &self.entries {
                    let Some((text, below)) = e.reading(view) else {
                        continue;
                    };
                    let voice = (self.label(e), shared[e.voice().index()]);
                    for text in [Some(text), below].into_iter().flatten().map(one_line) {
                        if !text.is_empty() {
                            let mut h = DefaultHasher::new();
                            (e.track, e.id, &voice, text).hash(&mut h);
                            pieces.insert(h.finish());
                        }
                    }
                }
                Some(Arc::new(pieces))
            })
            .clone()
    }

    fn joined(&self) -> Vec<Entry> {
        let mut out: Vec<(Entry, Option<Speaker>)> = Vec::new();
        for e in self.entries.iter().filter(|e| !e.text.trim().is_empty()) {
            let speaker = self.speaker(e);
            if let Some((last, voice)) = out.last_mut()
                && last.track == e.track
                && *voice == speaker
                && speaker != Some(Speaker::Unknown)
                && !last.provisional
                && !e.provisional
                && !finished(&last.text)
                && let (Some(end), Some(start)) = (last.end, e.start)
                && start - end <= RESUME_GAP
            {
                if last.text.chars().count() + e.text.chars().count() < PHRASE_MAX {
                    last.original = joined_original(last, e);
                    last.text = join(&last.text, &e.text);
                    last.end = e.end;
                    last.arrived = last.arrived.max(e.arrived);
                    continue;
                }
                // Trop long : la phrase commencée passe entière à la ligne,
                // avec son original.
                if let Some((at, original_at)) = breaks(last) {
                    // Heure de la coupe : au prorata du texte.
                    let part = at as f64 / last.text.len() as f64;
                    let from = last.start.unwrap_or(end);
                    let cut = from + (end - from) * part;
                    let mut next = e.clone();
                    let begun = Entry {
                        text: last.text.split_off(at),
                        original: match (original_at, &mut last.original) {
                            (Some(o), Some(original)) => Some(original.split_off(o)),
                            // Couvert par la phrase d'avant : rien à emporter.
                            (_, original) => original.as_ref().map(|_| String::new()),
                        },
                        ..next.clone()
                    };
                    last.end = Some(cut);
                    next.start = Some(cut);
                    next.original = joined_original(&begun, e);
                    next.text = join(&begun.text, &e.text);
                    out.push((next, speaker));
                    continue;
                }
            }
            out.push((e.clone(), speaker));
        }
        out.into_iter().map(|(e, _)| e).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.lanes.iter().all(|l| l.partial.is_none())
    }

    /// Remplace le segment de même piste et même id, ou l'insère à son rang.
    fn upsert(&mut self, entry: Entry) -> usize {
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.track == entry.track && e.id == entry.id)
        {
            self.entries.remove(i);
        }
        let at = entry.at();
        let i = self.entries.partition_point(|e| e.at() <= at);
        self.entries.insert(i, entry);
        i
    }

    /// Une longue phrase peut être coupée au milieu d'un mot, que le moteur
    /// devine alors des deux côtés : il est retiré avant la coupe. Seulement
    /// entre deux textes définitifs qui se touchent, de la même voix ; pas une
    /// traduction, dont les bornes sont souvent estimées bout à bout : le mot
    /// y a été dit deux fois.
    fn drop_repeat(&mut self, at: usize) {
        let next = &self.entries[at];
        let Some((i, last)) = self.entries[..at]
            .iter()
            .enumerate()
            .rfind(|(_, e)| e.track == next.track)
        else {
            return;
        };
        let (Some(end), Some(start)) = (last.end, next.start) else {
            return;
        };
        let heard = self.heard(next);
        if (start - end).abs() > CUT_GAP
            || next.translated
            || last.provisional
            || next.provisional
            || heard == Some(Speaker::Unknown)
            || self.heard(last) != heard
        {
            return;
        }
        if let Some(keep) = repeated(&last.text, &next.text) {
            self.entries[i].text.truncate(keep);
        }
    }

    /// Qui parle, tel qu'on l'écrit dans un fichier.
    pub fn who(&self, e: &Entry) -> String {
        display_label(&self.label(e), false)
    }

    /// Nom d'un segment dans un fichier exporté, dans la langue de
    /// l'interface ; avec son activité si une autre a écrit la même voix
    /// (`shared`, de [`Self::shared_voices`]).
    fn exported_label(&self, e: &Entry, shared: [bool; 2]) -> String {
        let label = display_label(&self.label(e), false);
        if shared[e.voice().index()] {
            format!("{label} ({})", e.track.activity().title())
        } else {
            label
        }
    }

    /// Par voix : plusieurs pistes l'ont écrite.
    fn shared_voices(&self) -> [bool; 2] {
        Voice::ALL.map(|voice| {
            let mut tracks = self
                .entries
                .iter()
                .filter(|e| e.voice() == voice)
                .map(|e| e.track);
            tracks
                .next()
                .is_some_and(|first| tracks.any(|s| s != first))
        })
    }

    /// Les répliques à écrire dans un fichier, parmi `entries` : ce qui se lit
    /// (`view`), chaque texte sur une ligne ; rien à lire, pas de réplique.
    fn said<'a>(
        &'a self,
        entries: impl IntoIterator<Item = &'a Entry> + 'a,
        view: TranslatedView,
    ) -> impl Iterator<Item = Said<'a>> + 'a {
        let shared = self.shared_voices();
        entries.into_iter().filter_map(move |entry| {
            let (text, below) = entry.reading(view)?;
            let text = one_line(text);
            let below = below.map(one_line).filter(|t| !t.is_empty());
            (!text.is_empty() || below.is_some()).then(|| Said {
                entry,
                who: self.exported_label(entry, shared),
                text,
                below,
            })
        })
    }

    /// Sous-titres au format SubRip : un par segment, pour rester courts ;
    /// « Les deux » : la traduction sur une seconde ligne.
    pub fn to_srt(&self, view: TranslatedView) -> String {
        self.said(&self.entries, view)
            .enumerate()
            .map(|(n, said)| {
                let (start, end) = said.span();
                format!(
                    "{}\n{} --> {}\n{}{}{}\n\n",
                    n + 1,
                    srt_time(start),
                    srt_time(end),
                    said.who,
                    label_separator(),
                    said.lines()
                )
            })
            .collect()
    }

    /// Les mêmes sous-titres au format WebVTT : le nom passe par la balise de
    /// voix, et les répliques se suivent dans l'ordre de leur début.
    pub fn to_vtt(&self, view: TranslatedView) -> String {
        let mut cues: Vec<Said> = self.said(&self.entries, view).collect();
        cues.sort_by(|a, b| a.span().0.total_cmp(&b.span().0));
        let mut out = String::from("WEBVTT\n\n");
        for said in cues {
            let (start, end) = said.span();
            out.push_str(&format!(
                "{} --> {}\n<v {}>{}\n\n",
                vtt_time(start),
                vtt_time(end),
                vtt_escaped(&said.who),
                vtt_escaped(&said.lines())
            ));
        }
        out
    }

    /// Texte brut : une ligne par phrase, heure de la session en tête ;
    /// « Les deux » : la traduction dessous, en retrait.
    pub fn to_text(&self, view: TranslatedView) -> String {
        let phrases = self.phrases();
        self.said(phrases.iter(), view)
            .map(|said| {
                let head = format!(
                    "[{}] {}{}{}",
                    clock(said.entry.at()),
                    said.who,
                    label_separator(),
                    said.text
                );
                let below = said
                    .below
                    .map_or_else(String::new, |t| format!("    {t}\n"));
                format!("{}\n{below}", head.trim_end())
            })
            .collect()
    }

    /// Comme [`Self::to_text`], en liste Markdown.
    pub fn to_markdown(&self, view: TranslatedView) -> String {
        let phrases = self.phrases();
        self.said(phrases.iter(), view)
            .map(|said| {
                let head = format!(
                    "- **[{}] {}**{}{}",
                    clock(said.entry.at()),
                    markdown_escaped(&said.who),
                    label_separator(),
                    markdown_escaped(&said.text)
                );
                // En italique : la ligne ne peut pas être lue comme un titre
                // ou une liste.
                let below = said.below.map_or_else(String::new, |t| {
                    format!("    - *{}*\n", markdown_escaped(&t))
                });
                format!("{}\n{below}", head.trim_end())
            })
            .collect()
    }
}

/// Une réplique telle qu'elle s'écrit dans un fichier.
struct Said<'a> {
    entry: &'a Entry,
    who: String,
    text: String,
    /// « Les deux » : ce qui s'écrit dessous.
    below: Option<String>,
}

impl Said<'_> {
    /// Début et fin d'un sous-titre : ceux de la parole, sinon estimés à
    /// l'arrivée du texte ; au moins une demi-seconde.
    fn span(&self) -> (f64, f64) {
        let e = self.entry;
        let start = e.start.unwrap_or((e.arrived - 2.0).max(0.0));
        (start, e.end.unwrap_or(e.arrived).max(start + 0.5))
    }

    /// Les lignes d'un sous-titre.
    fn lines(&self) -> String {
        [Some(&self.text), self.below.as_ref()]
            .into_iter()
            .flatten()
            .filter(|t| !t.is_empty())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Texte d'un sous-titre WebVTT : ce qui ouvrirait une balise, et « --> »,
/// s'écrivent en références.
fn vtt_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Texte pris tel quel dans un document Markdown.
pub(crate) fn markdown_escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Une réplique tient sur une ligne : un retour à la ligne la couperait, et
/// une ligne vide couperait le fichier de sous-titres.
fn one_line(text: &str) -> String {
    let lines: Vec<&str> = text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join(" ")
}

/// Fin d'un segment : la dernière fin de parole locale comprise entre son
/// début et la fin donnée par le moteur (au plus [`END_LAG_MAX`] avant),
/// sinon celle du moteur.
fn refine_end(start: Option<f64>, engine_end: f64, ends: &[f64]) -> f64 {
    ends.iter()
        .copied()
        .filter(|&l| l <= engine_end + 0.05 && l >= engine_end - END_LAG_MAX)
        .filter(|&l| start.is_none_or(|s| l > s))
        .fold(None, |best: Option<f64>, l| {
            Some(best.map_or(l, |b| b.max(l)))
        })
        .unwrap_or(engine_end)
}

/// Heure d'un fichier SubRip : 00:01:23,456.
pub fn srt_time(t: f64) -> String {
    cue_time(t, ',')
}

/// Heure d'un fichier WebVTT : 00:01:23.456.
fn vtt_time(t: f64) -> String {
    cue_time(t, '.')
}

fn cue_time(t: f64, mark: char) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}{mark}{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Heure de la séance : 00:01:23.
pub fn clock(t: f64) -> String {
    let s = t.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Nom d'un segment dans la langue de l'interface. `label` vient de
/// [`Transcript::label`] : « Moi », « Interlocuteur », « Interlocuteur 2 »,
/// « Interlocuteur ? », ou le nom donné à une voix (gardé tel quel). Ces noms
/// français restent ceux des demandes aux modèles et des noms neutres ; seul
/// l'affichage change. `addressed` : à l'écran, qui s'adresse à
/// l'utilisateur (« Vous ») ; sinon, dans un fichier exporté (« Moi »).
pub fn display_label(label: &str, addressed: bool) -> String {
    if label == Voice::Me.label() {
        return if addressed {
            tr!("common.you")
        } else {
            tr!("common.me")
        }
        .to_owned();
    }
    let them = Voice::Them.label();
    match label.strip_prefix(them) {
        Some("") => tr!("core_transcript.other_side").to_owned(),
        Some(rest)
            if rest.starts_with(' ')
                && (rest.trim() == "?" || rest.trim().parse::<usize>().is_ok()) =>
        {
            let n = rest.trim();
            tr!("core_transcript.speaker")
        }
        _ => label.to_owned(),
    }
}

/// Entre le nom et le texte : « Moi : », « Me: », « 我： ».
pub fn label_separator() -> &'static str {
    crate::i18n::colon()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fin(id: u64, text: &str, start: f64, end: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(end),
            provisional: false,
        }
    }

    #[test]
    fn voices_are_interleaved_by_start_and_partials_replaced() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &SttEvent::Partial {
                id: 0,
                text: "Salut".into(),
            },
            1.0,
        );
        assert_eq!(t.partial(Voice::Them).unwrap().text, "Salut");
        assert!(!t.is_empty());
        t.apply(Voice::Them, &fin(0, "Salut, ça va ?", 0.5, 2.0), 3.5);
        assert!(t.partial(Voice::Them).is_none());
        // Réponse de Moi, arrivée avant une phrase de l'interlocuteur commencée plus tôt.
        t.apply(Voice::Me, &fin(0, "Oui.", 4.0, 4.6), 5.2);
        t.apply(Voice::Them, &fin(1, "Et toi ?", 2.5, 3.6), 6.0);
        let order: Vec<&str> = t.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(order, ["Salut, ça va ?", "Et toi ?", "Oui."]);
        // Même id sur deux voies : deux segments distincts.
        assert_eq!(t.entries().iter().filter(|e| e.id == 0).count(), 2);
    }

    #[test]
    fn provisional_text_is_replaced_in_place() {
        let mut t = Transcript::default();
        let mut first = fin(3, "la tour est fait", 10.0, 12.0);
        if let SttEvent::Final { provisional, .. } = &mut first {
            *provisional = true;
        }
        t.apply(Voice::Them, &first, 12.5);
        t.apply(Voice::Them, &fin(3, "la tour Eiffel", 10.0, 12.0), 13.4);
        assert_eq!(t.entries().len(), 1);
        assert_eq!(t.entries()[0].text, "la tour Eiffel");
        assert!(!t.entries()[0].provisional);
    }

    #[test]
    fn stream_times_are_shifted_to_the_session_clock() {
        let mut t = Transcript::default();
        t.set_origin(Voice::Me, 0.25);
        t.apply(Voice::Me, &fin(0, "Bonjour", 1.0, 2.0), 3.0);
        assert_eq!(t.entries()[0].start, Some(1.25));
        assert_eq!(t.entries()[0].end, Some(2.25));
    }

    #[test]
    fn local_speech_end_corrects_a_late_engine_end() {
        let mut t = Transcript::default();
        t.speech(Voice::Them, true, 0.4);
        assert_eq!(t.speaking(Voice::Them), Some(0.4));
        t.speech(Voice::Them, false, 8.5);
        assert_eq!(t.speaking(Voice::Them), None);
        assert_eq!(t.last_speech_end(Voice::Them), Some(8.5));
        // Le moteur garde un peu de silence après la parole.
        t.apply(Voice::Them, &fin(0, "phrase", 0.5, 8.7), 9.5);
        assert_eq!(t.entries()[0].end, Some(8.5));
        // Fin locale trop ancienne (avant le début) : celle du moteur est gardée.
        t.apply(Voice::Them, &fin(1, "autre", 20.0, 22.0), 22.4);
        assert_eq!(t.entries()[1].end, Some(22.0));
        // Une pause, puis la suite, coupée sans silence par une autre voix.
        t.speech(Voice::Them, true, 30.0);
        t.speech(Voice::Them, false, 39.8);
        t.speech(Voice::Them, true, 40.0);
        t.apply(Voice::Them, &fin(2, "longue phrase", 30.0, 42.0), 42.4);
        assert_eq!(t.entries()[2].end, Some(42.0));
        // Fin de parole sans début connu : ignorée.
        t.speech(Voice::Me, false, 3.0);
        assert_eq!(t.last_speech_end(Voice::Me), None);
    }

    #[test]
    fn several_speakers_are_numbered_once_two_are_confirmed() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Bonjour.", 0.0, 2.0), 2.5);
        t.apply(Voice::Them, &fin(1, "Salut.", 2.2, 3.0), 3.5);
        t.apply(Voice::Them, &fin(2, "Et moi.", 3.2, 4.0), 4.5);
        // Sans plages : une seule voie, nom simple.
        assert_eq!(t.label(&t.entries()[0]), "Interlocuteur");
        t.speaker_span(Voice::Them, 0.0, 2.0, 0);
        t.speaker_span(Voice::Them, 2.2, 3.0, 1);
        t.speaker_span(Voice::Them, 3.2, 4.0, 2);
        t.confirm_speaker(Voice::Them, 0);
        // Une seule voix confirmée : pas de numéro.
        assert_eq!(t.label(&t.entries()[0]), "Interlocuteur");
        assert_eq!(t.label(&t.entries()[1]), "Interlocuteur");
        t.confirm_speaker(Voice::Them, 1);
        t.confirm_speaker(Voice::Them, 1);
        assert_eq!(t.speakers(Voice::Them), 2);
        let labels: Vec<String> = t.entries().iter().map(|e| t.label(e)).collect();
        assert_eq!(
            labels,
            ["Interlocuteur 1", "Interlocuteur 2", "Interlocuteur ?"]
        );
        assert_eq!(t.partial_label(Voice::Them), "Interlocuteur ?");
        // Ma voie n'est pas concernée.
        t.apply(Voice::Me, &fin(0, "Oui.", 5.0, 5.5), 6.0);
        assert_eq!(t.label(&t.entries()[3]), "Moi");
        assert!(
            t.to_text(TranslatedView::Translated)
                .contains("[00:00:02] Interlocuteur 2 : Salut.")
        );
    }

    #[test]
    fn the_pieces_of_a_sentence_are_read_together() {
        let mut t = Transcript::default();
        for (id, text, start, end) in [
            (0, "Et franchement...", 0.0, 1.0),
            (1, "On n'a jamais été entraîné à ça.", 1.7, 3.0),
            // Phrase finie avant : nouvelle ligne.
            (2, "Il y a des gens", 3.5, 5.0),
            // Un autre parle.
            (3, "mais donc là", 5.1, 6.0),
            (4, "sur ton caractère", 6.1, 7.0),
            // Longue pause.
            (5, "et après", 9.5, 10.0),
        ] {
            t.apply(Voice::Them, &fin(id, text, start, end), end + 0.5);
            t.speaker_span(Voice::Them, start, end, u32::from(id == 3));
        }
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        let phrases = t.phrases();
        let texts: Vec<&str> = phrases.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Et franchement... On n'a jamais été entraîné à ça.",
                "Il y a des gens",
                "mais donc là",
                "sur ton caractère",
                "et après"
            ]
        );
        assert_eq!((phrases[0].start, phrases[0].end), (Some(0.0), Some(3.0)));
        assert_eq!(t.entries().len(), 6);
        // Suite provisoire : réunie seulement une fois définitive.
        let mut next = fin(6, "on verra", 10.3, 11.0);
        if let SttEvent::Final { provisional, .. } = &mut next {
            *provisional = true;
        }
        t.apply(Voice::Them, &next, 11.2);
        t.speaker_span(Voice::Them, 10.3, 11.0, 0);
        assert_eq!(t.phrases().len(), 6);
        t.apply(Voice::Them, &fin(6, "on verra", 10.3, 11.0), 11.5);
        assert_eq!(t.phrases()[4].text, "et après on verra");
    }

    #[test]
    fn a_long_paragraph_breaks_between_sentences() {
        let mut t = Transcript::default();
        let long = "mot ".repeat(95);
        t.apply(
            Voice::Them,
            &fin(0, &format!("{long}fini. C'est un fan de"), 0.0, 12.0),
            12.5,
        );
        t.apply(Voice::Them, &fin(1, "course automobile.", 12.0, 14.0), 14.5);
        let phrases = t.phrases();
        assert!(phrases[0].text.ends_with("fini."));
        assert_eq!(phrases[1].text, "C'est un fan de course automobile.");
        // La fin commencée avant la coupe compte dans l'heure.
        let start = phrases[1].start.expect("début");
        assert!((11.0..12.0).contains(&start), "{start}");
        assert_eq!(phrases[0].end, Some(start));
        assert_eq!(sentence_end("Et voilà... donc"), None);
    }

    /// Sans espaces entre les mots : chaque phrase finie reste une ligne, et
    /// un long paragraphe se coupe après sa dernière phrase finie, sans
    /// espace ajoutée.
    #[test]
    fn japanese_sentences_are_joined_and_cut_without_spaces() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "今日は。", 0.0, 1.0), 1.5);
        t.apply(Voice::Them, &fin(1, "明日は", 1.0, 2.0), 2.5);
        t.apply(Voice::Them, &fin(2, "晴れです。", 2.0, 3.0), 3.5);
        let phrases = t.phrases();
        let texts: Vec<&str> = phrases.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["今日は。", "明日は晴れです。"]);

        let mut t = Transcript::default();
        let long = "あ".repeat(390);
        t.apply(
            Voice::Them,
            &fin(0, &format!("{long}。それで"), 0.0, 12.0),
            12.5,
        );
        t.apply(
            Voice::Them,
            &fin(1, "終わりにしましょう。", 12.0, 14.0),
            14.5,
        );
        let phrases = t.phrases();
        assert_eq!(phrases[0].text, format!("{long}。"));
        assert_eq!(phrases[1].text, "それで終わりにしましょう。");
    }

    /// La phrase commencée passe à la ligne avec son original ; si les deux ne
    /// vont pas phrase à phrase, rien n'est coupé.
    #[test]
    fn a_long_translated_paragraph_keeps_its_original_beside_it() {
        let long = "mot ".repeat(95);
        for (heard, lines) in [
            (
                "Fini. C'est un fan de",
                ["Done.", "He is a fan of car racing."],
            ),
            (
                "Fini. Oui. C'est un fan de",
                ["Done. He is a fan of", "car racing."],
            ),
        ] {
            let mut t = Transcript::default();
            let said = format!("{long}Done. He is a fan of");
            t.apply(Voice::Them, &fin(0, &said, 0.0, 12.0), 12.5);
            t.apply(Voice::Them, &original(0, heard), 12.5);
            t.apply(Voice::Them, &fin(1, "car racing.", 12.0, 14.0), 14.5);
            t.apply(Voice::Them, &original(1, "course automobile."), 14.5);
            let p = t.phrases();
            assert_eq!(p.len(), 2, "{heard}");
            assert!(p[0].text.ends_with(lines[0]), "{}", p[0].text);
            assert_eq!(p[1].text, lines[1]);
            let originals: Vec<_> = p.iter().map(|e| e.original.as_deref()).collect();
            let expected = if lines[1].starts_with("He") {
                ["Fini.", "C'est un fan de course automobile."]
            } else {
                [heard, "course automobile."]
            };
            assert_eq!(originals, expected.map(Some), "{heard}");
        }
    }

    #[test]
    fn a_word_cut_in_two_is_written_once() {
        let mut t = Transcript::default();
        t.speaker_span(Voice::Them, 0.0, 20.0, 0);
        t.speaker_span(Voice::Them, 20.0, 30.0, 1);
        t.confirm_speaker(Voice::Them, 0);
        let pieces = [
            (0, "Il est malin. De.", 0.0, 5.0),
            (1, "De ce fait, il part. Oui", 5.07, 10.0),
            // Une pause : vraie répétition.
            (2, "oui, et c'est pas une.", 10.6, 15.0),
            (3, "C'est pas une blague très", 15.0, 20.0),
            // Une autre voix.
            (4, "très drôle", 20.0, 22.0),
        ];
        for (id, text, start, end) in pieces {
            t.apply(Voice::Them, &fin(id, text, start, end), end + 1.0);
        }
        let texts: Vec<&str> = t.entries().iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Il est malin.",
                "De ce fait, il part. Oui",
                "oui, et",
                "C'est pas une blague très",
                "très drôle"
            ]
        );
        // Une traduction : le mot est dit deux fois.
        t.open(Voice::Me, true);
        t.apply(Voice::Me, &fin(0, "Oui, c'est bon.", 0.0, 3.0), 5.0);
        t.apply(Voice::Me, &fin(1, "Bon, on y va.", 3.0, 5.0), 7.0);
        let mine: Vec<&str> = t
            .entries()
            .iter()
            .filter(|e| e.voice() == Voice::Me)
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(mine, ["Oui, c'est bon.", "Bon, on y va."]);
        // Un morceau réduit au mot répété reste.
        assert_eq!(repeated("Oui.", "oui, oui"), None);
        assert_eq!(repeated("", "oui"), None);
    }

    #[test]
    fn a_named_voice_is_renamed_everywhere() {
        let mut t = Transcript::default();
        for (i, at) in [0.0, 2.0, 4.0].into_iter().enumerate() {
            t.apply(Voice::Them, &fin(i as u64, "Oui.", at, at + 1.0), at + 1.5);
            t.speaker_span(Voice::Them, at, at + 1.0, i as u32);
        }
        let labels =
            |t: &Transcript| -> Vec<String> { t.entries().iter().map(|e| t.label(e)).collect() };
        // Voix pas encore confirmée : rien à nommer.
        t.name_speaker(Voice::Them, 1, "Paul");
        assert_eq!(t.speaker_name(Voice::Them, 1), "");
        t.confirm_speaker(Voice::Them, 0);
        t.name_speaker(Voice::Them, 1, " Paul ");
        assert_eq!(labels(&t), ["Paul", "Interlocuteur ?", "Interlocuteur ?"]);
        t.confirm_speaker(Voice::Them, 1);
        t.confirm_speaker(Voice::Them, 2);
        t.name_speaker(Voice::Them, 3, "Paul");
        assert_eq!(labels(&t), ["Paul", "Interlocuteur 2", "Paul"]);
        // L'assistant garde les numéros ; l'affichage remet les noms.
        let neutral: Vec<String> = t.entries().iter().map(|e| t.neutral_label(e)).collect();
        assert_eq!(
            neutral,
            ["Interlocuteur 1", "Interlocuteur 2", "Interlocuteur 3"]
        );
        let shown = |name| crate::recap::shown_name(&t, name, true);
        assert_eq!(shown("Interlocuteur 3"), "Paul");
        assert_eq!(shown("Interlocuteur 2"), "Interlocuteur 2");
        assert_eq!(shown("Moi"), "Vous");
        // À l'écran et dans les fichiers, en français (la langue des essais).
        assert_eq!(display_label("Moi", true), "Vous");
        assert_eq!(display_label("Moi", false), "Moi");
        assert_eq!(display_label("Interlocuteur ?", true), "Interlocuteur ?");
        assert_eq!(display_label("Interlocuteur 12", true), "Interlocuteur 12");
        assert_eq!(display_label("Paul", true), "Paul");
        // Même nom, même voix (même couleur).
        assert_eq!(t.speaker(&t.entries()[2]), Some(Speaker::Number(1)));
        assert!(
            t.to_text(TranslatedView::Translated)
                .contains("Paul : Oui.")
        );
        t.name_speaker(Voice::Them, 1, "");
        t.name_speaker(Voice::Them, 3, "");
        assert_eq!(
            labels(&t),
            ["Interlocuteur 1", "Interlocuteur 2", "Interlocuteur 3"]
        );
    }

    #[test]
    fn a_segment_takes_the_voice_covering_most_of_it() {
        let mut t = Transcript::default();
        t.speaker_span(Voice::Them, 0.0, 0.6, 1);
        t.speaker_span(Voice::Them, 0.8, 3.0, 0);
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        t.apply(Voice::Them, &fin(0, "phrase", 0.0, 3.0), 3.5);
        assert_eq!(t.speaker(&t.entries()[0]), Some(Speaker::Number(1)));
        // Segment hors de toute plage : voix inconnue.
        t.apply(Voice::Them, &fin(1, "ailleurs", 10.0, 11.0), 11.5);
        assert_eq!(t.speaker(&t.entries()[1]), Some(Speaker::Unknown));
    }

    #[test]
    fn exports_srt_and_text() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Salut.", 0.5, 1.25), 2.0);
        t.apply(Voice::Me, &fin(0, "", 1.5, 1.6), 2.0);
        t.apply(
            Voice::Me,
            &SttEvent::Final {
                id: 1,
                text: "Oui.".into(),
                start: None,
                end: None,
                provisional: false,
            },
            3_725.5,
        );
        assert_eq!(
            t.to_srt(TranslatedView::Translated),
            "1\n00:00:00,500 --> 00:00:01,250\nInterlocuteur : Salut.\n\n\
             2\n01:02:03,500 --> 01:02:05,500\nMoi : Oui.\n\n"
        );
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur : Salut.\n[01:02:05] Moi : Oui.\n"
        );
    }

    fn original(id: u64, text: &str) -> SttEvent {
        SttEvent::Original {
            id,
            text: text.into(),
        }
    }

    fn partial(id: u64, text: &str) -> SttEvent {
        SttEvent::Partial {
            id,
            text: text.into(),
        }
    }

    #[test]
    fn a_translated_sentence_keeps_its_original() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Hello.", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Bonjour."), 2.0);
        t.apply(Voice::Them, &fin(1, "How are you?", 1.5, 2.5), 3.0);
        t.apply(Voice::Them, &original(1, "Comment ça va ?"), 3.0);
        // Deux traductions pour une phrase d'origine : la seconde est couverte.
        t.apply(Voice::Them, &fin(2, "I wanted", 5.0, 6.0), 7.0);
        t.apply(Voice::Them, &fin(3, "to check in.", 6.0, 7.0), 8.0);
        t.apply(Voice::Them, &original(2, "Je voulais faire le point."), 8.0);
        t.apply(Voice::Them, &original(3, ""), 8.0);
        t.apply(Voice::Me, &fin(0, "Oui.", 9.0, 9.5), 10.0);
        assert!(t.translated(Voice::Them) && !t.translated(Voice::Me));
        assert_eq!(
            t.to_text(TranslatedView::Original),
            "[00:00:00] Interlocuteur : Bonjour.\n\
             [00:00:01] Interlocuteur : Comment ça va ?\n\
             [00:00:05] Interlocuteur : Je voulais faire le point.\n\
             [00:00:09] Moi : Oui.\n"
        );
        assert!(
            t.to_srt(TranslatedView::Original)
                .contains("Interlocuteur : Bonjour.\n")
        );
        assert!(!t.to_srt(TranslatedView::Original).contains("to check in"));
        assert!(
            t.to_srt(TranslatedView::Translated)
                .contains("Interlocuteur : to check in.\n")
        );
        // Texte réécrit : l'original reste.
        t.apply(Voice::Them, &fin(0, "Hi.", 0.5, 1.0), 9.0);
        assert_eq!(t.entries()[0].original.as_deref(), Some("Bonjour."));
    }

    /// Traduction réunie à une phrase dont l'original n'est pas encore là :
    /// elle n'est pas écrite à sa place.
    #[test]
    fn a_missing_original_is_not_replaced_by_the_translation() {
        let mut t = Transcript::default();
        t.open(Voice::Them, true);
        t.apply(Voice::Them, &fin(0, "Hello to", 0.0, 1.0), 1.5);
        t.apply(Voice::Them, &original(0, "Bonjour à"), 1.5);
        t.apply(Voice::Them, &fin(1, "everyone.", 1.1, 2.0), 2.5);
        let phrases = t.phrases();
        assert_eq!(phrases.len(), 1);
        assert_eq!(phrases[0].original.as_deref(), Some("Bonjour à"));
    }

    #[test]
    fn my_translated_voice_reads_in_my_language() {
        let line = |track, text: &str, original: Option<&str>| Entry {
            track,
            id: 0,
            start: Some(1.0),
            end: Some(2.0),
            text: text.into(),
            provisional: false,
            arrived: 3.0,
            original: original.map(str::to_owned),
            translated: true,
        };
        let me = line(Track::Flow(Voice::Me), "Hello.", Some("Bonjour."));
        let them = line(Track::Flow(Voice::Them), "Merci.", Some("Thanks."));
        let waiting = line(Track::Flow(Voice::Me), "Hello.", None);
        use TranslatedView::{Both, Original, Translated};
        assert_eq!(me.reading(Translated), Some(("Bonjour.", None)));
        assert_eq!(me.reading(Original), Some(("Bonjour.", None)));
        assert_eq!(me.reading(Both), Some(("Bonjour.", Some("Hello."))));
        assert_eq!(them.reading(Translated), Some(("Merci.", None)));
        // Original pas encore là : rien de faux sous « Vous ».
        assert_eq!(waiting.reading(Translated), None);
    }

    /// « Les deux » : ce qui est dit, sa traduction dessous ; une traduction
    /// sans texte à elle (couverte) garde sa ligne, un texte déjà dans la
    /// bonne langue ne s'écrit qu'une fois.
    #[test]
    fn both_texts_are_exported_together() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Bonjour.", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Hello."), 2.0);
        t.apply(
            Voice::Them,
            &fin(1, "Je voulais faire le point.", 5.0, 6.0),
            7.0,
        );
        t.apply(
            Voice::Them,
            &original(1, "I wanted to check in. How are you?"),
            7.0,
        );
        t.apply(Voice::Them, &fin(2, "Ça va ?", 6.0, 7.0), 8.0);
        t.apply(Voice::Them, &original(2, ""), 8.0);
        t.apply(Voice::Them, &fin(3, "Merci.", 9.0, 9.5), 10.0);
        t.apply(Voice::Them, &original(3, "merci"), 10.0);
        assert_eq!(
            t.to_text(TranslatedView::Both),
            "[00:00:00] Interlocuteur : Hello.\n    Bonjour.\n\
             [00:00:05] Interlocuteur : I wanted to check in. How are you?\n    \
             Je voulais faire le point.\n\
             [00:00:06] Interlocuteur :\n    Ça va ?\n\
             [00:00:09] Interlocuteur : Merci.\n"
        );
        let srt = t.to_srt(TranslatedView::Both);
        assert!(
            srt.contains("Interlocuteur : Hello.\nBonjour.\n\n"),
            "{srt}"
        );
        assert!(srt.contains("Interlocuteur : Ça va ?\n\n4\n"), "{srt}");
        assert!(srt.contains("Interlocuteur : Merci.\n\n"), "{srt}");
    }

    /// WebVTT : l'en-tête, l'heure à point, le nom dans la balise de voix,
    /// et rien qui ouvre une balise ou finisse une réplique.
    #[test]
    fn webvtt_names_the_voice_and_escapes_what_it_would_read() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Si a < b & b > c --> fin.", 61.5, 63.0),
            64.0,
        );
        t.apply(Voice::Them, &original(0, "If a < b."), 64.0);
        t.apply(Voice::Them, &fin(1, "Avant.", 2.0, 3.0), 65.0);
        assert_eq!(
            t.to_vtt(TranslatedView::Both),
            "WEBVTT\n\n\
             00:00:02.000 --> 00:00:03.000\n<v Interlocuteur>Avant.\n\n\
             00:01:01.500 --> 00:01:03.000\n<v Interlocuteur>If a &lt; b.\n\
             Si a &lt; b &amp; b &gt; c --&gt; fin.\n\n"
        );
    }

    /// Markdown : une phrase par puce, la traduction dessous, et le texte
    /// pris tel quel.
    #[test]
    fn markdown_keeps_each_sentence_apart_and_literal() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &fin(0, "Le fichier a_b *ici* [1].", 5.0, 6.0),
            7.0,
        );
        t.apply(Voice::Them, &original(0, "# The file."), 7.0);
        assert_eq!(
            t.to_markdown(TranslatedView::Both),
            "- **[00:00:05] Interlocuteur** : # The file.\n    \
             - *Le fichier a\\_b \\*ici\\* \\[1\\].*\n"
        );
    }

    /// Un texte à plusieurs lignes ne coupe ni le fichier de sous-titres ni
    /// la ligne du texte.
    #[test]
    fn line_breaks_never_split_an_exported_line() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Oui.\n\nVoilà.\r\n", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Yes.\nThere."), 2.0);
        assert_eq!(
            t.to_srt(TranslatedView::Both),
            "1\n00:00:00,500 --> 00:00:01,000\nInterlocuteur : Yes. There.\nOui. Voilà.\n\n"
        );
        assert_eq!(
            t.to_text(TranslatedView::Both),
            "[00:00:00] Interlocuteur : Yes. There.\n    Oui. Voilà.\n"
        );
    }

    #[test]
    fn session_clock_is_hours_minutes_seconds() {
        assert_eq!(clock(83.7), "00:01:23");
        assert_eq!(clock(3725.0), "01:02:05");
        assert_eq!(clock(-1.0), "00:00:00");
    }

    #[test]
    fn the_original_of_joined_pieces_is_joined() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "I wanted", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Je voulais"), 2.0);
        t.apply(Voice::Them, &fin(1, "to check in.", 1.5, 2.0), 3.0);
        t.apply(Voice::Them, &original(1, "faire le point."), 3.0);
        let p = t.phrases();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].text, "I wanted to check in.");
        assert_eq!(p[0].original.as_deref(), Some("Je voulais faire le point."));
    }

    #[test]
    fn an_original_in_the_target_language_is_written_once() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Comme il plaira.", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "comme il plaira"), 2.0);
        assert_eq!(t.entries()[0].distinct_original(), None);
        t.apply(Voice::Them, &original(0, "As you like."), 2.0);
        assert_eq!(t.entries()[0].distinct_original(), Some("As you like."));
    }

    /// Une séance mêlée (appli traduite : original vide, original qui
    /// change, texte réécrit ; micro : provisoire réécrit, fin locale) : ce
    /// que lisent les exports, le résumé et l'assistant, figé.
    fn mixed_session() -> Transcript {
        let mut t = Transcript::default();
        t.set_origin(Voice::Me, 0.25);
        t.apply(Voice::Them, &fin(0, "Hello.", 0.5, 1.0), 2.0);
        t.apply(Voice::Them, &original(0, "Bonjour."), 2.0);
        t.apply(Voice::Them, &fin(1, "How are", 1.5, 2.5), 3.0);
        t.apply(Voice::Them, &original(1, "Comment"), 3.0);
        t.apply(Voice::Them, &fin(2, "you?", 2.6, 3.0), 4.0);
        t.apply(Voice::Them, &original(2, ""), 4.0);
        t.apply(Voice::Them, &original(1, "Comment ça va ?"), 4.5);
        t.apply(
            Voice::Them,
            &SttEvent::OriginalPartial {
                id: None,
                text: "Je voulais".into(),
            },
            5.0,
        );
        t.speech(Voice::Me, true, 3.5);
        t.speech(Voice::Me, false, 5.25);
        t.apply(
            Voice::Me,
            &SttEvent::Final {
                id: 0,
                text: "oui tres".into(),
                start: Some(3.25),
                end: Some(5.25),
                provisional: true,
            },
            6.5,
        );
        t.apply(Voice::Me, &fin(0, "Oui, très bien.", 3.25, 5.25), 7.0);
        t.apply(Voice::Them, &fin(3, "I wanted to check in.", 6.5, 8.0), 9.0);
        t.apply(Voice::Them, &original(3, "Je voulais faire le point."), 9.0);
        t.apply(Voice::Them, &fin(0, "Hi.", 0.5, 1.0), 9.5);
        t
    }

    #[test]
    fn a_mixed_session_reads_as_before() {
        let t = mixed_session();
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur : Hi.\n\
             [00:00:01] Interlocuteur : How are you?\n\
             [00:00:03] Moi : Oui, très bien.\n\
             [00:00:06] Interlocuteur : I wanted to check in.\n"
        );
        assert_eq!(
            t.to_text(TranslatedView::Original),
            "[00:00:00] Interlocuteur : Bonjour.\n\
             [00:00:01] Interlocuteur : Comment ça va ?\n\
             [00:00:03] Moi : Oui, très bien.\n\
             [00:00:06] Interlocuteur : Je voulais faire le point.\n"
        );
        assert_eq!(
            t.to_srt(TranslatedView::Translated),
            "1\n00:00:00,500 --> 00:00:01,000\nInterlocuteur : Hi.\n\n\
             2\n00:00:01,500 --> 00:00:02,500\nInterlocuteur : How are\n\n\
             3\n00:00:02,600 --> 00:00:03,100\nInterlocuteur : you?\n\n\
             4\n00:00:03,500 --> 00:00:05,250\nMoi : Oui, très bien.\n\n\
             5\n00:00:06,500 --> 00:00:08,000\nInterlocuteur : I wanted to check in.\n\n"
        );
        assert_eq!(
            t.to_srt(TranslatedView::Original),
            "1\n00:00:00,500 --> 00:00:01,000\nInterlocuteur : Bonjour.\n\n\
             2\n00:00:01,500 --> 00:00:02,500\nInterlocuteur : Comment ça va ?\n\n\
             3\n00:00:03,500 --> 00:00:05,250\nMoi : Oui, très bien.\n\n\
             4\n00:00:06,500 --> 00:00:08,000\nInterlocuteur : Je voulais faire le point.\n\n"
        );
        let phrases: Vec<String> = t
            .phrases()
            .iter()
            .map(|e| format!("{:?} {} {} / {:?}", e.voice(), e.id, e.text, e.original))
            .collect();
        assert_eq!(
            phrases,
            [
                "Them 0 Hi. / Some(\"Bonjour.\")",
                "Them 1 How are you? / Some(\"Comment ça va ?\")",
                "Me 0 Oui, très bien. / None",
                "Them 3 I wanted to check in. / Some(\"Je voulais faire le point.\")",
            ]
        );
        let summary = crate::recap::summary(&t).unwrap();
        let conversation = summary.prompt.split("</conversation>").next().unwrap();
        assert_eq!(
            conversation,
            "<conversation>\n\
             1. Interlocuteur : Hi.\n\
             2. Interlocuteur : How are you?\n\
             3. Moi : Oui, très bien.\n\
             4. Interlocuteur : I wanted to check in.\n"
        );
        let lines: Vec<(Track, u64, f64)> = summary
            .lines
            .iter()
            .map(|l| (l.track, l.id, l.at))
            .collect();
        let (them, me) = (Track::from(Voice::Them), Track::from(Voice::Me));
        assert_eq!(
            lines,
            [(them, 0, 0.5), (them, 1, 1.5), (me, 0, 3.5), (them, 3, 6.5)]
        );
        assert_eq!(t.original_partial(Voice::Them), Some("Je voulais"));
        assert_eq!(t.last_speech_end(Voice::Me), Some(5.25));
        assert!(t.translated(Voice::Them) && !t.translated(Voice::Me));
    }

    #[test]
    fn each_track_keeps_its_own_lines_and_lane() {
        let mut t = Transcript::default();
        let flow_me = Track::Flow(Voice::Me);
        // Même numéro dans deux pistes : deux lignes.
        t.apply(Voice::Them, &fin(0, "Bonjour", 0.5, 1.0), 2.0);
        t.apply(Track::Flow(Voice::Them), &fin(0, "Hello", 1.6, 2.0), 2.5);
        assert_eq!(t.entries().len(), 2);
        // Sans fin de phrase ni pause, les morceaux d'une piste se
        // réunissent ; le suivant, d'une autre piste de la même voix, reste à
        // part.
        t.apply(Voice::Them, &fin(1, "à tous", 1.1, 1.5), 2.5);
        let texts: Vec<String> = t.phrases().iter().map(|e| e.text.clone()).collect();
        assert_eq!(texts, ["Bonjour à tous", "Hello"]);
        // Les voies ne se mélangent pas.
        t.speech(flow_me, true, 3.0);
        assert_eq!(t.speaking(flow_me), Some(3.0));
        assert_eq!(t.speaking(Voice::Me), None);
        t.apply(
            flow_me,
            &SttEvent::OriginalPartial {
                id: None,
                text: "Je dis".into(),
            },
            3.5,
        );
        assert_eq!(t.original_partial(Voice::Me), None);
        assert!(t.translated(flow_me) && !t.translated(Voice::Me));
    }

    #[test]
    fn a_waiting_voice_reads_unknown_then_takes_its_number() {
        let mut t = Transcript::default();
        let voices = t.voices_mut(Voice::Them);
        let (a, b) = (voices.fresh(), voices.fresh());
        let waiting = voices.provisional();
        t.apply(Voice::Them, &fin(0, "Je parle.", 0.0, 3.0), 3.0);
        t.apply(Voice::Them, &fin(1, "Oui.", 2.8, 5.0), 5.0);
        t.speaker_span(Voice::Them, 0.0, 3.0, a);
        t.confirm_speaker(Voice::Them, a);
        t.confirm_speaker(Voice::Them, b);
        // Voix pas encore reconnue : sa ligne, qui touche A de 0,2 s, se lit
        // « ? », jamais « A ».
        t.speaker_span(Voice::Them, 3.0, 5.0, waiting);
        let reply = &t.entries()[1];
        assert_eq!(t.speaker(reply), Some(Speaker::Unknown));
        // Reconnue : c'était B.
        t.same_speaker(Voice::Them, waiting, b);
        assert_eq!(t.speaker(&t.entries()[1]), Some(Speaker::Number(2)));
        assert_eq!(t.speaker(&t.entries()[0]), Some(Speaker::Number(1)));
    }

    #[test]
    fn a_restarted_writer_continues_the_track() {
        let mut t = Transcript::default();
        // Premier écrivain : une ligne, une voix nommée, une phrase et une
        // parole en cours à l'arrêt.
        t.open(Voice::Them, false);
        t.apply(Voice::Them, &fin(0, "Bonjour.", 0.5, 1.0), 2.0);
        let ana = t.voices_mut(Voice::Them).fresh();
        t.speaker_span(Voice::Them, 0.5, 1.0, ana);
        t.confirm_speaker(Voice::Them, ana);
        t.name_speaker(Voice::Them, 1, "Ana");
        t.speech(Voice::Them, false, 1.0);
        t.speech(Voice::Them, true, 3.0);
        t.apply(Voice::Them, &partial(1, "Et puis"), 3.5);
        t.close(Voice::Them);
        // Rien ne reste en cours : l'assistant voit le silence.
        assert_eq!(t.speaking(Voice::Them), None);
        assert_eq!(t.last_speech_end(Voice::Them), None);
        assert!(t.partial(Voice::Them).is_none());
        // Le suivant repart de 0, traduit, sur une autre voix.
        t.open(Voice::Them, true);
        assert!(t.translating(Voice::Them));
        t.set_origin(Voice::Them, 60.0);
        t.apply(Voice::Them, &fin(0, "Encore.", 0.5, 1.0), 62.0);
        // Voix pas reconnue (pas d'empreinte) : une voix nouvelle de la séance.
        let other = t.voices_mut(Voice::Them).fresh();
        t.speaker_span(Voice::Them, 60.5, 61.0, other);
        t.confirm_speaker(Voice::Them, other);
        let lines: Vec<(u64, &str, Option<f64>)> = t
            .entries()
            .iter()
            .map(|e| (e.id, e.text.as_str(), e.start))
            .collect();
        // La ligne d'avant reste ; la nouvelle a son heure et un numéro
        // après tous ceux d'avant (1 : la phrase en cours à l'arrêt).
        assert_eq!(
            lines,
            [(0, "Bonjour.", Some(0.5)), (2, "Encore.", Some(60.5))]
        );
        // Sa voix n'est pas « Ana » : une voix de plus.
        assert_eq!(t.speakers(Voice::Them), 2);
        let labels: Vec<String> = t.entries().iter().map(|e| t.label(e)).collect();
        assert_eq!(labels, ["Ana", "Interlocuteur 2"]);
        // Une phrase en cours du nouvel écrivain : son numéro suit aussi.
        t.apply(Voice::Them, &partial(1, "Et"), 63.0);
        assert_eq!(t.partial(Voice::Them).map(|p| p.id), Some(3));
        // Une troisième relance reconnaît Ana : son numéro et son nom
        // reviennent ; sa parole, écrite après coup, prend sa place.
        t.close(Voice::Them);
        t.open(Voice::Them, false);
        t.set_origin(Voice::Them, 120.0);
        t.apply(Voice::Them, &fin(0, "Me revoilà.", 0.5, 1.0), 122.0);
        t.apply(Voice::Them, &fin(1, "Et lui.", 2.0, 3.0), 124.0);
        t.speaker_span(Voice::Them, 122.0, 123.0, other);
        t.speaker_span(Voice::Them, 120.5, 121.0, ana);
        t.confirm_speaker(Voice::Them, ana);
        assert_eq!(t.speakers(Voice::Them), 2);
        let labels: Vec<String> = t.entries().iter().map(|e| t.label(e)).collect();
        assert_eq!(labels, ["Ana", "Interlocuteur 2", "Ana", "Interlocuteur 2"]);
    }

    #[test]
    fn my_translated_lines_read_in_my_language() {
        let mut t = Transcript::default();
        let flow_me = Track::Flow(Voice::Me);
        t.apply(flow_me, &fin(0, "Good morning.", 0.5, 1.0), 2.0);
        t.apply(flow_me, &original(0, "Bonjour."), 2.0);
        t.apply(flow_me, &fin(1, "Thanks.", 1.5, 2.0), 3.0);
        t.apply(flow_me, &original(1, ""), 3.0);
        t.apply(Voice::Them, &fin(0, "Ça va.", 2.5, 3.0), 4.0);
        t.apply(Voice::Them, &original(0, "Fine."), 4.0);
        let mine: Vec<Option<&str>> = t.entries().iter().map(Entry::mine).collect();
        // Moi : ce que j'ai dit (couvert : rien) ; eux : la traduction.
        assert_eq!(mine, [Some("Bonjour."), None, Some("Ça va.")]);
        let prompt = crate::recap::summary(&t).unwrap().prompt;
        let conversation = prompt.split("</conversation>").next().unwrap();
        // La phrase couverte ne fait pas de ligne vide.
        assert_eq!(
            conversation,
            "<conversation>\n1. Moi : Bonjour.\n2. Interlocuteur : Ça va.\n"
        );
    }

    #[test]
    fn my_translated_speech_waits_for_its_original() {
        let mut t = Transcript::default();
        let flow_me = Track::Flow(Voice::Me);
        t.open(flow_me, true);
        t.apply(flow_me, &fin(0, "Good morning.", 0.5, 1.0), 2.0);
        // La traduction arrive avant ce que j'ai dit : rien dans ma langue.
        assert_eq!(t.entries()[0].mine(), None);
        assert!(crate::recap::summary(&t).is_none());
        t.apply(flow_me, &original(0, "Bonjour."), 2.4);
        assert_eq!(t.entries()[0].mine(), Some("Bonjour."));
        // Le micro de la Conversation n'est jamais traduit : son texte est
        // ce que j'ai dit.
        t.open(Voice::Me, false);
        t.apply(Voice::Me, &fin(0, "Ça va ?", 3.0, 3.5), 4.0);
        let mine: Vec<_> = t.entries().iter().map(Entry::mine).collect();
        assert_eq!(mine, [Some("Bonjour."), Some("Ça va ?")]);
    }

    #[test]
    fn exports_name_the_track_only_when_two_write_the_same_voice() {
        let mut t = Transcript::default();
        t.apply(Voice::Them, &fin(0, "Salut.", 0.5, 1.0), 2.0);
        t.apply(Track::Flow(Voice::Me), &fin(0, "Hi.", 1.5, 2.0), 3.0);
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur : Salut.\n[00:00:01] Moi : Hi.\n"
        );
        t.apply(Track::Flow(Voice::Them), &fin(0, "Hello.", 2.5, 3.0), 4.0);
        assert_eq!(
            t.to_text(TranslatedView::Translated),
            "[00:00:00] Interlocuteur (Conversation) : Salut.\n\
             [00:00:01] Moi : Hi.\n\
             [00:00:02] Interlocuteur (Traduire une appli) : Hello.\n"
        );
        assert!(
            t.to_srt(TranslatedView::Translated)
                .contains("Interlocuteur (Traduire une appli) : Hello.")
        );
    }

    #[test]
    fn the_original_in_progress_is_kept_per_voice() {
        let mut t = Transcript::default();
        t.apply(
            Voice::Them,
            &SttEvent::OriginalPartial {
                id: None,
                text: "Bonjour".into(),
            },
            1.0,
        );
        assert_eq!(t.original_partial(Voice::Them), Some("Bonjour"));
        assert_eq!(t.original_partial(Voice::Me), None);
        t.apply(
            Voice::Them,
            &SttEvent::OriginalPartial {
                id: None,
                text: String::new(),
            },
            2.0,
        );
        assert_eq!(t.original_partial(Voice::Them), None);
    }

    /// Numéro donné : l'original en cours n'est qu'à sa phrase (celui d'un
    /// second écrivain, décalé comme ses phrases).
    #[test]
    fn the_original_in_progress_belongs_to_its_sentence() {
        let mut t = Transcript::default();
        let heard = |id| SttEvent::OriginalPartial {
            id,
            text: "Then we left".into(),
        };
        t.apply(Voice::Them, &heard(None), 1.0);
        assert_eq!(t.original_of(Voice::Them, 7), Some("Then we left"));
        t.apply(Voice::Them, &heard(Some(2)), 1.0);
        assert_eq!(t.original_of(Voice::Them, 2), Some("Then we left"));
        assert_eq!(t.original_of(Voice::Them, 1), None);
        assert_eq!(t.original_partial(Voice::Them), Some("Then we left"));
        // La phrase d'avant devient définitive : le sien reste.
        let ended = |id| SttEvent::OriginalPartial {
            id,
            text: String::new(),
        };
        t.apply(Voice::Them, &ended(Some(1)), 1.5);
        assert_eq!(t.original_partial(Voice::Them), Some("Then we left"));
        t.apply(Voice::Them, &ended(Some(2)), 1.5);
        assert_eq!(t.original_partial(Voice::Them), None);
        // Un second écrivain reprend après les phrases du premier.
        let fin = SttEvent::Final {
            id: 2,
            text: "Puis nous sommes partis.".into(),
            start: None,
            end: None,
            provisional: false,
        };
        t.apply(Voice::Them, &fin, 2.0);
        t.open(Voice::Them, true);
        t.apply(Voice::Them, &heard(Some(0)), 3.0);
        // Sa phrase 0 porte le numéro 3 (après la 2 du premier).
        assert_eq!(t.original_of(Voice::Them, 3), Some("Then we left"));
        assert_eq!(t.original_of(Voice::Them, 0), None);
    }

    /// L'écran redemande les phrases à chaque image : la même liste tant que
    /// rien d'écrit ne change, et jamais la version d'une autre séance.
    #[test]
    fn what_is_computed_from_the_session_lasts_until_it_changes() {
        let mut t = Transcript::default();
        assert_eq!(t.revision(), 0);
        t.apply(Voice::Them, &fin(0, "Hello.", 0.5, 1.0), 2.0);
        let (first, phrases) = (t.revision(), t.phrases());
        t.apply(Voice::Them, &partial(1, "How"), 2.5);
        t.speech(Voice::Them, true, 2.5);
        assert_eq!(t.revision(), first);
        assert!(Arc::ptr_eq(&phrases, &t.phrases()));
        t.apply(Voice::Them, &fin(1, "How are you?", 1.5, 2.5), 3.0);
        assert_ne!(t.revision(), first);
        assert_eq!(t.phrases().len(), 2);
        // Une autre séance, au même point.
        let mut other = Transcript::default();
        other.apply(Voice::Them, &fin(0, "Hello.", 0.5, 1.0), 2.0);
        assert_ne!(other.revision(), first);

        // Une traduction arrivée après coup se voit.
        assert!(!t.translated(Voice::Them));
        t.apply(Voice::Them, &original(0, "Bonjour."), 3.5);
        assert!(t.translated(Voice::Them));
        assert_eq!(t.phrases()[0].original.as_deref(), Some("Bonjour."));

        // Un nom donné puis retiré : la séance du fichier, de nouveau.
        t.speaker_span(Voice::Them, 0.5, 1.0, 0);
        t.speaker_span(Voice::Them, 1.5, 2.5, 1);
        t.confirm_speaker(Voice::Them, 0);
        t.confirm_speaker(Voice::Them, 1);
        let pieces = |t: &Transcript| t.written_pieces(TranslatedView::Both);
        let unnamed = pieces(&t);
        t.name_speaker(Voice::Them, 1, "Paul");
        assert_ne!(pieces(&t), unnamed);
        t.name_speaker(Voice::Them, 1, "");
        assert_eq!(pieces(&t), unnamed);
    }
}
