//! Chaînes de reconnaissance locales (spike S-h §12-13 et §17) :
//! - sous-titres : Silero découpe la parole, puis Nemotron (en flux) l'écrit
//!   seul, ou Cohere Nano l'affiche en direct (segment retranscrit toutes les
//!   0,5 s) et Cohere réécrit chaque segment terminé ;
//! - dictée Cohere : morceaux coupés aux pauses (12 s au plus), transcrits
//!   pendant l'appui, recollés au relâchement. La dictée Nemotron n'a besoin que de [`NemotronStream`].
//!   Cohere perd parfois la ponctuation d'un morceau, sans régularité.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, mpsc};

use voxbridge_core::i18n::tr;
use voxbridge_core::stt::{STT_RATE, SttEvent, join_segments};
use voxbridge_core::text::{sentence_ends, terminal};

use crate::asr::{
    CohereWorker, MIN_SPEECH, Nemotron, NemotronStream, Reply, VAD_WINDOW, Vad, VadEvent,
};

/// Le fil de Cohere s'est arrêté avant de rendre son texte.
pub fn cohere_stopped() -> String {
    tr!("sherpa_stt.cohere_stopped").to_owned()
}

const RATE: usize = STT_RATE as usize;
/// Son nouveau avant que le Nano ne retranscrive le segment en cours.
const REDECODE: usize = RATE / 2;
/// Avance donnée au moteur avant la parole : avec 0,5 s, des débuts de phrase
/// sont perdus (Nemotron, 428 mots : 49 erreurs, contre 32 avec 0,75 s et 35 à
/// 38 au-delà).
const LEAD: usize = RATE * 3 / 4;
/// La même en direct, comptée depuis la détection, qui vient [`SOONER`] plus tôt
/// que lors de cette mesure.
const PRE_ROLL: usize = LEAD - SOONER;
/// Marges de l'audio donné à Cohere autour d'un segment : le détecteur rogne
/// le début des mots (6,1 % d'erreurs sans marge, 3,5 % avec ; Cohere 03-2026).
const MARGIN_BEFORE: usize = RATE * 4 / 10;
const MARGIN_AFTER: usize = RATE / 5;
/// Audio gardé : une phrase entière, l'attente de ses voix et les marges.
const KEEP: usize = RATE * 60;
/// Phrase sans pause franche : coupée au meilleur endroit dès `long`, au plus
/// calme à `longest`. Les morceaux font au moins `shortest`. Échantillons.
#[derive(Clone, Copy, Debug)]
pub struct PhraseLimits {
    pub long: usize,
    pub longest: usize,
    pub shortest: usize,
}

/// Sous-titres : phrases longues tolérées, pour un texte lisible.
pub const SUBTITLE_LIMITS: PhraseLimits = PhraseLimits {
    long: RATE * 12,
    longest: RATE * 20,
    shortest: RATE * 5,
};

/// Son d'une appli lu à voix haute dans le casque : morceaux courts, pour que
/// la voix parle peu après l'orateur.
pub const VOICE_LIMITS: PhraseLimits = PhraseLimits {
    long: RATE * 4,
    longest: RATE * 5,
    shortest: RATE * 2,
};
/// Pause cherchée, et son niveau sous celui de la parole (puissance).
const PAUSE: usize = RATE / 4;
const PAUSE_POWER: f32 = 0.02;

/// Un mot dit seul (« non », « stop ») dure souvent moins que [`MIN_SPEECH`] :
/// [`subtitle_vad`] détecte la parole cinq fenêtres plus tôt, après 0,09 s.
/// 960 mots dits à la suite, Silero 4 : un tiers entendus après 0,25 s, trois
/// quarts après 0,15 s, 97 % après 0,09 s. Les bruits et les pauses retenus en
/// plus ne donnent aucun texte ; de petites musiques, un peu plus souvent
/// (10 sur 582, contre 4).
const SOONER: usize = 5 * VAD_WINDOW;
const SUBTITLE_SPEECH: f32 = (MIN_SPEECH * RATE as f32 - SOONER as f32) / RATE as f32;
// Au même échantillon : une phrase garde ses bornes et le son donné au moteur.
const _: () = assert!(
    (SUBTITLE_SPEECH * RATE as f32) as usize + SOONER == (MIN_SPEECH * RATE as f32) as usize
);
/// Détecteur pour les sous-titres : segments courts.
pub const SUBTITLE_SILENCE: f32 = 0.5;
/// Durée la plus longue d'un segment. En direct, un secours :
/// [`LocalSubtitles`] coupe avant elle les longues phrases. Dans un
/// enregistrement, la seule coupe d'une parole sans pause : passé cette durée,
/// Silero coupe à la première micro-pause (0,1 s), au milieu des phrases, et
/// peut attendre 40 s si elle ne vient pas.
const LIVE_MAX_SPEECH: f32 = 45.0;

/// Détecteur qui entend un mot dit seul : sous-titres, enregistrements, arrêt des
/// mains libres (`silero` : son fichier).
pub fn subtitle_vad(silero: &Path) -> Result<Vad, String> {
    Vad::create(silero, SUBTITLE_SPEECH, SUBTITLE_SILENCE, LIVE_MAX_SPEECH)
}

/// Détecteur pour la dictée Cohere : coupure aux pauses d'au moins 0,5 s,
/// morceaux de 12 s au plus. Mesuré avec Cohere 03-2026 sur 8 extraits de 20 s (spike S-h §17) :
/// 3,3 % d'erreurs et 0,75 s après le relâchement, contre 3,8 % et 2,6 s
/// (pauses de 1 s, 20 s au plus : ponctuation perdue) et 5,6 % (8 s au plus).
pub const DICTATION_SILENCE: f32 = 0.5;
pub const DICTATION_MAX_SPEECH: f32 = 12.0;

/// Audio récent : `buf[0]` est l'échantillon `start` du flux.
#[derive(Default)]
struct Recent {
    buf: VecDeque<f32>,
    start: usize,
    keep: Option<usize>,
}

impl Recent {
    fn push(&mut self, samples: &[f32]) {
        self.buf.extend(samples);
        if let Some(keep) = self.keep
            && self.buf.len() > keep
        {
            let extra = self.buf.len() - keep;
            self.buf.drain(..extra);
            self.start += extra;
        }
    }

    fn end(&self) -> usize {
        self.start + self.buf.len()
    }

    /// Échantillons `range` du flux (bornés à ce qui est gardé).
    fn range(&self, range: Range<usize>) -> Vec<f32> {
        let from = range.start.clamp(self.start, self.end());
        let to = range.end.clamp(from, self.end());
        self.buf
            .range(from - self.start..to - self.start)
            .copied()
            .collect()
    }
}

fn seconds(sample: usize) -> f64 {
    sample as f64 / RATE as f64
}

/// Segment terminé, en attente de ses voix ou de Cohere.
struct Ended {
    id: u64,
    range: Range<usize>,
    /// Texte du direct ; avec Cohere, gardé si Cohere échoue.
    text: String,
    /// Nemotron : début des mots de `text` (octet, échantillon du flux).
    words: Vec<(usize, usize)>,
    /// Une autre voix parle juste avant, juste après : pas de marge.
    cut_before: bool,
    cut_after: bool,
}

/// Voix connues jusqu'à `heard` (échantillons du flux) ; `cut` coupe une
/// étendue là où la voix change.
pub struct Voices<'a> {
    pub heard: usize,
    pub cut: &'a dyn Fn(&Range<usize>) -> Vec<Range<usize>>,
}

/// Retard des voix (≈ 1 s attendu) au-delà duquel une phrase terminée est
/// écrite sans les attendre.
const VOICES_LATE: usize = RATE * 4;
/// Son reçu après un changement de voix avant de couper la phrase en cours :
/// Nemotron a alors écrit tous les mots d'avant.
const SETTLED: usize = RATE;
/// Nemotron date un mot un peu après son début.
const WORD_LAG: usize = RATE / 10;
/// Avance d'un début de parole sur sa détection.
const DETECT_LAG: usize = RATE / 4 - SOONER;

/// Octet de `text` où commence la voix arrivée à `at`.
fn cut_at(text: &str, words: &[(usize, usize)], at: usize) -> usize {
    words
        .iter()
        .find(|(_, time)| *time >= at + WORD_LAG)
        .map_or(text.len(), |(byte, _)| *byte)
}

/// Écart à partir duquel Nemotron repart d'un flux neuf sur un enregistrement,
/// et durée au-delà de laquelle un flux est fermé à la pause suivante.
pub const GROUP_PAUSE: usize = RATE * 2;
const GROUP_LEN: usize = RATE * 60;

/// Enregistrement : phrases voisines que Nemotron lit d'un seul flux (indices
/// dans `phrases`, triées par début).
pub fn groups(phrases: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut groups = Vec::new();
    let mut first = 0;
    for i in 1..=phrases.len() {
        if i == phrases.len()
            || phrases[i].start.saturating_sub(phrases[i - 1].end) >= GROUP_PAUSE
            || (phrases[i].end.saturating_sub(phrases[first].start) > GROUP_LEN
                && phrases[i].start > phrases[i - 1].end)
        {
            groups.push(first..i);
            first = i;
        }
    }
    groups
}

/// Texte de chacune des phrases voisines `phrases` de `samples`, lues d'un seul
/// flux : Nemotron garde son contexte, puis le texte est réparti aux mots
/// datés. Une phrase sans aucun mot n'est pas rendue.
pub fn nemotron_phrases(
    model: &Arc<Nemotron>,
    lang: &str,
    samples: &[f32],
    phrases: &[Range<usize>],
) -> Vec<(Range<usize>, String)> {
    let (Some(first), Some(last)) = (phrases.first(), phrases.last()) else {
        return Vec::new();
    };
    let from = first.start.saturating_sub(LEAD);
    let to = (last.end + MARGIN_AFTER).min(samples.len());
    let mut stream = NemotronStream::new(model.clone(), lang);
    for chunk in samples[from.min(to)..to].chunks(RATE / 10) {
        stream.accept(chunk);
    }
    let (text, words) = stream.finish_words();
    let whole = Ended {
        id: 0,
        range: first.start..last.end,
        words: stream_words(words, from),
        text,
        cut_before: false,
        cut_after: false,
    };
    split_text(&whole, phrases)
        .into_iter()
        .filter(|(_, text)| !text.is_empty())
        .collect()
}

/// Enregistrement : audio à donner à un moteur qui lit une phrase à la fois,
/// élargi d'une avance et d'une traîne sans dépasser le milieu de l'écart avec
/// la phrase d'avant (`previous_end`) et celle d'après (`next_start`).
pub fn widened(
    range: &Range<usize>,
    previous_end: Option<usize>,
    next_start: Option<usize>,
    len: usize,
) -> Range<usize> {
    let mut start = range.start.saturating_sub(MARGIN_BEFORE);
    if let Some(end) = previous_end {
        start = start.max(end.midpoint(range.start).min(range.start));
    }
    let mut end = range.end + MARGIN_AFTER;
    if let Some(next) = next_start {
        end = end.min(range.end.midpoint(next).max(range.end));
    }
    start.min(len)..end.min(len)
}

/// Segment en attente de Cohere, en autant de parties que de voix.
struct Pending {
    segment: Ended,
    parts: Vec<Part>,
}

struct Part {
    id: u64,
    range: Range<usize>,
    reply: Reply,
    result: Option<Result<String, String>>,
}

impl Pending {
    /// Toutes les parties sont rendues : elles s'affichent ensemble, sinon un
    /// bout de la phrase disparaîtrait en attendant.
    fn ready(&mut self, wait: bool) -> bool {
        for part in self.parts.iter_mut().filter(|p| p.result.is_none()) {
            part.result = if wait {
                part.reply.recv().ok()
            } else {
                match part.reply.try_recv() {
                    Ok(result) => Some(result),
                    Err(mpsc::TryRecvError::Empty) => return false,
                    Err(mpsc::TryRecvError::Disconnected) => None,
                }
            };
            part.result.get_or_insert_with(|| Err(cohere_stopped()));
        }
        true
    }
}

/// Modèles des sous-titres locaux.
pub enum SubtitleModels {
    Nemotron(Arc<Nemotron>),
    /// `nano` ne connaît pas le flux : le segment en cours est retranscrit en
    /// entier à chaque fois. `last` réécrit les segments terminés.
    Cohere {
        nano: CohereWorker,
        last: CohereWorker,
    },
}

impl SubtitleModels {
    /// Pourquoi un de ses modèles n'a pas pu être chargé.
    fn failure(&self) -> Option<&str> {
        match self {
            SubtitleModels::Nemotron(_) => None,
            SubtitleModels::Cohere { nano, last } => last.failure().or_else(|| nano.failure()),
        }
    }
}

/// Segment en cours.
enum LiveSegment {
    Nemotron(NemotronStream),
    Nano(Redecoded),
}

/// Phrase en cours ; après un changement de voix, ce qu'en dit la nouvelle.
struct Live {
    id: u64,
    segment: LiveSegment,
    /// Son donné au moteur en direct.
    upto: usize,
    /// Début de la parole de cette voix.
    start: usize,
    /// Nemotron : début du flux du moteur, et octets déjà écrits.
    origin: usize,
    written: usize,
    /// Une autre voix vient de parler.
    cut_before: bool,
}

struct Redecoded {
    worker: CohereWorker,
    lang: String,
    /// Début du segment, fin du dernier son donné (échantillons du flux).
    start: usize,
    asked: usize,
    /// Une seule transcription à la fois : un processeur lent en fait moins.
    reply: Option<Reply>,
    text: String,
}

impl Redecoded {
    /// Texte arrivé, s'il a changé.
    fn poll(&mut self) -> Option<Result<&str, String>> {
        let result = match self.reply.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(tr!("sherpa_stt.stopped").to_owned()),
        };
        self.reply = None;
        match result.as_deref().map(unfinished) {
            Ok(text) if text == self.text => None,
            Ok(text) => {
                self.text = text.to_owned();
                Some(Ok(&self.text))
            }
            Err(e) => Some(Err(e.clone())),
        }
    }

    /// Nouvelle transcription si la précédente est rendue et qu'assez de son
    /// est arrivé.
    fn ask(&mut self, recent: &Recent, fed: usize) {
        if self.reply.is_none() && fed >= self.asked + REDECODE {
            self.asked = fed;
            let audio = recent.range(self.start..fed);
            self.reply = Some(self.worker.submit(audio, &self.lang));
        }
    }
}

/// Texte d'une phrase en cours, sans la ponctuation que Cohere met au bout de
/// chaque essai et retire au suivant.
fn unfinished(text: &str) -> &str {
    text.trim_end_matches(|c: char| ".…,;:。、，；：،؛".contains(c) || c.is_whitespace())
}

/// Sous-titres locaux.
pub struct LocalSubtitles {
    models: SubtitleModels,
    vad: Vad,
    /// « fr », ou « auto » pour Nemotron.
    lang: String,
    recent: Recent,
    stream: Option<Live>,
    next_id: u64,
    /// Segments gardés jusqu'à ce que leurs voix soient connues.
    by_voice: bool,
    uncut: VecDeque<Ended>,
    pending: VecDeque<Pending>,
    limits: PhraseLimits,
    /// Un modèle illisible a été dit.
    reported: bool,
}

impl LocalSubtitles {
    /// `vad` : celui de [`subtitle_vad`].
    pub fn new(models: SubtitleModels, vad: Vad, lang: &str) -> Self {
        Self {
            models,
            vad,
            lang: lang.to_owned(),
            recent: Recent {
                keep: Some(KEEP),
                ..Recent::default()
            },
            stream: None,
            next_id: 0,
            by_voice: false,
            uncut: VecDeque::new(),
            pending: VecDeque::new(),
            limits: SUBTITLE_LIMITS,
            reported: false,
        }
    }

    /// Limites de coupe des phrases sans pause (défaut : [`SUBTITLE_LIMITS`]).
    pub fn set_limits(&mut self, limits: PhraseLimits) {
        self.limits = limits;
    }

    /// Langue des phrases suivantes ; celle en cours garde la sienne.
    pub fn set_lang(&mut self, lang: &str) {
        self.lang = lang.to_owned();
    }

    /// Sépare le texte de chaque voix : il faut alors appeler [`Self::cut`]
    /// régulièrement.
    pub fn set_by_voice(&mut self, on: bool) -> Vec<SttEvent> {
        self.by_voice = on;
        if on { Vec::new() } else { self.write_whole() }
    }

    /// Phrases terminées écrites sans leurs voix.
    fn write_whole(&mut self) -> Vec<SttEvent> {
        self.cut_ended(&Voices {
            heard: usize::MAX,
            cut: &|range| vec![range.clone()],
        })
    }

    /// Coupe là où la voix change : la phrase en cours, puis les phrases
    /// terminées dont les voix sont connues.
    pub fn cut(&mut self, voices: &Voices) -> Vec<SttEvent> {
        if !self.by_voice {
            return Vec::new();
        }
        let mut out = self.cut_ended(voices);
        while self.cut_live(voices, &mut out) {}
        self.cut_long(voices.heard, &mut out);
        out
    }

    fn cut_ended(&mut self, voices: &Voices) -> Vec<SttEvent> {
        let mut out = Vec::new();
        while let Some(segment) = self.uncut.front() {
            let end = segment.range.end;
            if voices.heard < end && self.recent.end() < end + VOICES_LATE {
                break;
            }
            let segment = self.uncut.pop_front().expect("segment en tête");
            let ranges = (voices.cut)(&segment.range);
            match &self.models {
                SubtitleModels::Cohere { .. } => self.submit(segment, ranges),
                SubtitleModels::Nemotron(_) => {
                    let parts = split_text(&segment, &ranges);
                    for (i, (range, text)) in parts.into_iter().enumerate() {
                        let id = if i == 0 {
                            segment.id
                        } else {
                            new_id(&mut self.next_id)
                        };
                        out.push(written(id, text, &range, false));
                    }
                }
            }
        }
        out
    }

    /// Termine la phrase en cours au premier changement de voix établi ; la
    /// nouvelle voix commence une autre phrase.
    fn cut_live(&mut self, voices: &Voices, out: &mut Vec<SttEvent>) -> bool {
        let Some(live) = &self.stream else {
            return false;
        };
        let known = voices.heard.min(live.upto);
        if known <= live.start {
            return false;
        }
        let ranges = (voices.cut)(&(live.start..known));
        let at = ranges[0].end;
        if ranges.len() < 2 || live.upto < at + SETTLED {
            return false;
        }
        self.split_live(at, out);
        true
    }

    /// Coupe la phrase en cours si elle est longue : entre deux phrases de
    /// Nemotron, sinon à la pause la plus franche. Ce qui précède `heard` n'a
    /// qu'une voix.
    fn cut_long(&mut self, heard: usize, out: &mut Vec<SttEvent>) {
        let Some(live) = &self.stream else {
            return;
        };
        let len = live.upto.saturating_sub(live.start);
        let PhraseLimits {
            long,
            longest,
            shortest,
        } = self.limits;
        if len < long {
            return;
        }
        let late = len >= longest + VOICES_LATE;
        let to = if late {
            live.upto - SETTLED
        } else {
            (live.upto - SETTLED).min(heard)
        };
        let from = live.start + shortest;
        if to <= from + PAUSE {
            return;
        }
        let sentence = match &live.segment {
            LiveSegment::Nemotron(stream) => sentence_start(
                stream.text(),
                &stream_words(stream.words(), live.origin),
                from..to,
            ),
            LiveSegment::Nano(_) => None,
        };
        let at = sentence.or_else(|| {
            let samples = self.recent.range(from..to);
            let (at, power) = quietest(&samples)?;
            (power < PAUSE_POWER || len >= longest).then_some(from + at)
        });
        if let Some(at) = at {
            self.split_live(at, out);
        }
    }

    /// Termine la phrase en cours à `at` ; la suite en commence une autre.
    fn split_live(&mut self, at: usize, out: &mut Vec<SttEvent>) {
        let next = new_id(&mut self.next_id);
        let live = self.stream.as_mut().expect("phrase en cours");
        let range = live.start..at;
        let (id, cut_before) = (live.id, live.cut_before);
        live.id = next;
        live.start = at;
        live.cut_before = true;
        match &mut live.segment {
            LiveSegment::Nemotron(stream) => {
                let words = stream_words(stream.words(), live.origin);
                let text = stream.text();
                let to = cut_at(text, &words, at).max(live.written);
                out.push(written(
                    id,
                    part_text(text.get(live.written..to).unwrap_or("")).to_owned(),
                    &range,
                    false,
                ));
                live.written = to;
                out.push(SttEvent::Partial {
                    id: next,
                    text: part_text(text.get(to..).unwrap_or("")).to_owned(),
                });
            }
            LiveSegment::Nano(segment) => {
                // Le texte du direct déborde sur la suite, jusqu'à
                // celui de Cohere (≈ 1 s).
                let text = std::mem::take(&mut segment.text);
                segment.start = at;
                segment.asked = at;
                segment.reply = None;
                out.push(written(id, text.clone(), &range, true));
                let ended = Ended {
                    id,
                    range: range.clone(),
                    text,
                    words: Vec::new(),
                    cut_before,
                    cut_after: true,
                };
                self.submit(ended, vec![range]);
            }
        }
    }

    fn submit(&mut self, segment: Ended, ranges: Vec<Range<usize>>) {
        let SubtitleModels::Cohere { last, .. } = &self.models else {
            return;
        };
        let mut parts = Vec::with_capacity(ranges.len());
        for (i, range) in ranges.into_iter().enumerate() {
            // Marges dans le silence autour de la phrase, jamais dans la
            // réplique d'une autre voix.
            let from = if range.start == segment.range.start && !segment.cut_before {
                range.start.saturating_sub(MARGIN_BEFORE)
            } else {
                range.start
            };
            let to = if range.end == segment.range.end && !segment.cut_after {
                range.end + MARGIN_AFTER
            } else {
                range.end
            };
            let id = if i == 0 {
                segment.id
            } else {
                new_id(&mut self.next_id)
            };
            parts.push(Part {
                id,
                reply: last.submit(self.recent.range(from..to), &self.lang),
                range,
                result: None,
            });
        }
        self.pending.push_back(Pending { segment, parts });
    }

    /// Audio du flux (16 kHz) ; renvoie partiels et finals. Un modèle qui
    /// n'a pas pu être chargé est dit une fois ([`SttEvent::Failed`]).
    pub fn push(&mut self, samples: &[f32]) -> Vec<SttEvent> {
        self.recent.push(samples);
        let mut windows = Vec::new();
        self.vad
            .accept(samples, |fed, events| windows.push((fed, events.to_vec())));
        let mut out = Vec::new();
        for (fed, events) in windows {
            self.window(fed, &events, &mut out);
        }
        if !self.by_voice {
            self.cut_long(usize::MAX, &mut out);
        }
        out.extend(self.poll());
        if !self.reported
            && let Some(error) = self.models.failure()
        {
            self.reported = true;
            out.push(SttEvent::Failed(error.to_owned()));
        }
        out
    }

    fn window(&mut self, fed: usize, events: &[VadEvent], out: &mut Vec<SttEvent>) {
        // Le segment en cours suit la parole fenêtre par fenêtre.
        if let Some(live) = &mut self.stream {
            let text = match &mut live.segment {
                LiveSegment::Nemotron(stream) => Ok(stream
                    .accept(&self.recent.range(live.upto..fed))
                    .map(|text| part_text(text.get(live.written..).unwrap_or("")).to_owned())),
                LiveSegment::Nano(segment) => {
                    let text = segment.poll().transpose().map(|t| t.map(str::to_owned));
                    segment.ask(&self.recent, fed);
                    text
                }
            };
            live.upto = fed;
            match text {
                Ok(Some(text)) => out.push(SttEvent::Partial { id: live.id, text }),
                Ok(None) => {}
                Err(e) => out.push(SttEvent::Notice(format!("Cohere Nano : {e}"))),
            }
        }
        for event in events {
            match event {
                VadEvent::Started(at) => {
                    let id = new_id(&mut self.next_id);
                    let segment = match &self.models {
                        SubtitleModels::Nemotron(model) => {
                            let mut stream = NemotronStream::new(model.clone(), &self.lang);
                            if let Some(text) =
                                stream.accept(&self.recent.range(at.saturating_sub(PRE_ROLL)..*at))
                            {
                                out.push(SttEvent::Partial {
                                    id,
                                    text: text.to_owned(),
                                });
                            }
                            LiveSegment::Nemotron(stream)
                        }
                        SubtitleModels::Cohere { nano, .. } => {
                            let start = at.saturating_sub(PRE_ROLL);
                            let mut segment = Redecoded {
                                worker: nano.clone(),
                                lang: self.lang.clone(),
                                start,
                                asked: start,
                                reply: None,
                                text: String::new(),
                            };
                            segment.ask(&self.recent, *at);
                            LiveSegment::Nano(segment)
                        }
                    };
                    self.stream = Some(Live {
                        id,
                        segment,
                        upto: *at,
                        start: at.saturating_sub(DETECT_LAG),
                        origin: at.saturating_sub(PRE_ROLL),
                        written: 0,
                        cut_before: false,
                    });
                }
                VadEvent::Segment(range) => self.end_segment(range.clone(), out),
            }
        }
    }

    fn end_segment(&mut self, range: Range<usize>, out: &mut Vec<SttEvent>) {
        let mut ended = match self.stream.take() {
            Some(live) => {
                let (text, words) = match live.segment {
                    LiveSegment::Nemotron(stream) => {
                        let (text, words) = stream.finish_words();
                        // Seulement ce que dit la voix en cours.
                        let from = live.written.min(text.len());
                        let words = stream_words(words, live.origin)
                            .into_iter()
                            .filter(|(byte, _)| *byte >= from)
                            .map(|(byte, time)| (byte - from, time))
                            .collect();
                        (text.get(from..).unwrap_or("").to_owned(), words)
                    }
                    // Derniers mots peut-être absents : Cohere suit.
                    LiveSegment::Nano(segment) => (segment.text, Vec::new()),
                };
                let start = if live.cut_before {
                    live.start.min(range.end)
                } else {
                    range.start
                };
                Ended {
                    id: live.id,
                    range: start..range.end,
                    text,
                    words,
                    cut_before: live.cut_before,
                    cut_after: false,
                }
            }
            None => Ended {
                id: new_id(&mut self.next_id),
                range,
                text: String::new(),
                words: Vec::new(),
                cut_before: false,
                cut_after: false,
            },
        };
        let rewritten = matches!(self.models, SubtitleModels::Cohere { .. });
        let shown = part_text(&ended.text).to_owned();
        out.push(written(
            ended.id,
            shown.clone(),
            &ended.range,
            rewritten || self.by_voice,
        ));
        if self.by_voice {
            self.uncut.push_back(ended);
        } else if rewritten {
            ended.text = shown;
            let range = ended.range.clone();
            self.submit(ended, vec![range]);
        }
    }

    /// Textes de Cohere arrivés (sans attendre).
    pub fn poll(&mut self) -> Vec<SttEvent> {
        let mut out = Vec::new();
        while self.pending.front_mut().is_some_and(|p| p.ready(false)) {
            let p = self.pending.pop_front().expect("segment en tête");
            out.extend(definitive(p));
        }
        out
    }

    /// Fin du flux : dernier segment, puis textes de Cohere attendus.
    /// `voices` : coupe par voix, même aux voix encore inconnues.
    pub fn finish(&mut self, voices: Option<&Voices>) -> Vec<SttEvent> {
        let mut out = Vec::new();
        let fed = self.vad_fed();
        let events = self.vad.flush();
        self.window(fed, &events, &mut out);
        out.extend(match voices {
            Some(voices) => self.cut_ended(&Voices {
                heard: usize::MAX,
                cut: voices.cut,
            }),
            None => self.write_whole(),
        });
        while let Some(mut p) = self.pending.pop_front() {
            p.ready(true);
            out.extend(definitive(p));
        }
        out
    }

    fn vad_fed(&self) -> usize {
        self.stream
            .as_ref()
            .map_or(self.recent.end(), |live| live.upto)
    }
}

/// Dernier début de phrase de Nemotron dans `within`, là où couper.
fn sentence_start(text: &str, words: &[(usize, usize)], within: Range<usize>) -> Option<usize> {
    let ends = sentence_ends(text);
    let starts = |byte: usize| {
        ends.iter()
            .any(|&end| end <= byte && text[end..byte].trim().is_empty())
    };
    words
        .iter()
        .rev()
        .filter(|(byte, _)| starts(*byte))
        .map(|(_, time)| time.saturating_sub(WORD_LAG))
        .find(|at| within.contains(at))
}

/// Milieu du passage le plus calme, long de [`PAUSE`], et sa puissance
/// rapportée à la moyenne.
fn quietest(samples: &[f32]) -> Option<(usize, f32)> {
    const STEP: usize = RATE / 50;
    let powers: Vec<f32> = samples
        .as_chunks::<STEP>()
        .0
        .iter()
        .map(|c| c.iter().map(|s| s * s).sum::<f32>())
        .collect();
    let mean = powers.iter().sum::<f32>() / powers.len().max(1) as f32;
    let wide = PAUSE / STEP;
    let (i, sum) = powers
        .windows(wide)
        .map(|w| w.iter().sum::<f32>())
        .enumerate()
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    let ratio = if mean > 0.0 {
        sum / wide as f32 / mean
    } else {
        0.0
    };
    Some((i * STEP + PAUSE / 2, ratio))
}

/// Mots de Nemotron, en échantillons du flux (`origin` : début de l'énoncé).
fn stream_words(words: Vec<(usize, f32)>, origin: usize) -> Vec<(usize, usize)> {
    words
        .into_iter()
        .map(|(byte, time)| (byte, origin + (time.max(0.0) * RATE as f32) as usize))
        .collect()
}

/// Texte d'une voix, sans la ponctuation de la voix d'avant, que Nemotron
/// n'écrit parfois qu'après la coupe.
fn part_text(text: &str) -> &str {
    text.trim()
        .trim_start_matches(|c: char| terminal(c) || ",;:、，；：".contains(c) || c.is_whitespace())
}

/// Texte de chaque voix, dans l'ordre. Une voix sans aucun mot n'y est pas, sauf
/// la dernière, vide : sa parole est lue, plus rien ne l'attend.
fn split_text(segment: &Ended, ranges: &[Range<usize>]) -> Vec<(Range<usize>, String)> {
    let mut parts = Vec::new();
    let mut from = 0;
    for (i, range) in ranges.iter().enumerate() {
        let to = if i + 1 == ranges.len() {
            segment.text.len()
        } else {
            cut_at(&segment.text, &segment.words, range.end).max(from)
        };
        let text = part_text(&segment.text[from..to]);
        if !text.is_empty() || i + 1 == ranges.len() {
            parts.push((range.clone(), text.to_owned()));
        }
        from = to;
    }
    parts
}

/// Numéro de la phrase suivante.
fn new_id(next: &mut u64) -> u64 {
    *next += 1;
    *next - 1
}

fn written(id: u64, text: String, range: &Range<usize>, provisional: bool) -> SttEvent {
    SttEvent::Final {
        id,
        text,
        start: Some(seconds(range.start)),
        end: Some(seconds(range.end)),
        provisional,
    }
}

/// Texte définitif d'un segment (Cohere, ou le direct si Cohere échoue).
fn definitive(p: Pending) -> Vec<SttEvent> {
    let mut out = Vec::new();
    for part in p.parts {
        match part.result {
            Some(Ok(text)) => out.push(written(part.id, text, &part.range, false)),
            // Le texte du direct vaut pour la phrase entière.
            Some(Err(e)) => {
                return vec![
                    SttEvent::Notice(format!("Cohere : {e}")),
                    written(p.segment.id, p.segment.text, &p.segment.range, false),
                ];
            }
            None => {}
        }
    }
    out
}

/// Dictée Cohere : morceaux transcrits pendant l'appui, recollés à la fin.
pub struct CohereDictation {
    cohere: CohereWorker,
    vad: Vad,
    lang: String,
    audio: Recent,
    /// Début du morceau en cours (échantillon de l'énoncé).
    boundary: usize,
    /// Parole entendue depuis `boundary`.
    speech: bool,
    /// Morceaux envoyés.
    jobs: Vec<(Range<usize>, Reply)>,
}

impl CohereDictation {
    /// `vad` : réglé avec [`DICTATION_SILENCE`] et [`DICTATION_MAX_SPEECH`].
    pub fn new(cohere: CohereWorker, vad: Vad, lang: &str) -> Self {
        Self {
            cohere,
            vad,
            lang: lang.to_owned(),
            audio: Recent::default(),
            boundary: 0,
            speech: false,
            jobs: Vec::new(),
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.audio.push(samples);
        let mut ends = Vec::new();
        let mut started = false;
        self.vad.accept(samples, |fed, events| {
            for event in events {
                match event {
                    VadEvent::Started(_) => started = true,
                    VadEvent::Segment(range) => ends.push((range.end, fed)),
                }
            }
        });
        self.speech |= started;
        for (end, fed) in ends {
            // Coupure dans la pause (≥ 0,5 s), jamais dans la parole.
            self.cut((end + RATE / 4).min(fed));
        }
    }

    /// Morceau `boundary..at` envoyé à Cohere s'il contient de la parole.
    fn cut(&mut self, at: usize) {
        if at <= self.boundary {
            return;
        }
        if self.speech {
            let range = self.boundary..at;
            let job = self
                .cohere
                .submit(self.audio.range(range.clone()), &self.lang);
            self.jobs.push((range, job));
        }
        self.boundary = at;
        self.speech = self.vad.speaking();
    }

    /// Les mots de `range`, même très courts, sans le silence autour.
    fn short_words(&self, range: Range<usize>) -> Option<Vec<f32>> {
        let sound = self.audio.range(range);
        let words = self.vad.short_words(&sound)?;
        Some(sound[widened(&words, None, None, sound.len())].to_vec())
    }

    /// Relâchement : dernier morceau, puis texte complet (attend Cohere).
    pub fn finish(mut self) -> Result<String, String> {
        let end = self.audio.end();
        // Un mot très court (« oui ») est sous le seuil du détecteur : seul, il
        // est transcrit d'office ; après d'autres, s'il s'entend.
        self.speech |= !self.vad.flush().is_empty()
            || self.jobs.is_empty()
            || self.short_words(self.boundary..end).is_some();
        self.cut(end);
        let written = |job: Reply| job.recv().map_err(|_| cohere_stopped())?;
        let mut texts = Vec::new();
        for (range, job) in std::mem::take(&mut self.jobs) {
            let mut text = written(job)?;
            // Cohere oublie souvent un mot court dans un long silence :
            // redemandé sans lui.
            if text.trim().is_empty()
                && let Some(words) = self.short_words(range)
            {
                text = written(self.cohere.submit(words, &self.lang))?;
            }
            texts.push(text);
        }
        Ok(join_segments(&texts, &self.lang))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Duration;

    use sherpa_onnx::LinearResampler;

    use super::*;
    use crate::asr::{self, AsrModel};
    use crate::piper::{self, PiperVoice};

    #[test]
    fn live_text_has_no_final_punctuation() {
        assert_eq!(unfinished("Le feu prit du..."), "Le feu prit du");
        assert_eq!(unfinished("les livres de 3,5 …"), "les livres de 3,5");
        assert_eq!(unfinished("Vraiment ?"), "Vraiment ?");
        assert_eq!(unfinished("..."), "");
        assert_eq!(unfinished("今日は。"), "今日は");
        assert_eq!(unfinished("本当？"), "本当？");
    }

    fn part(id: u64, range: Range<usize>, result: Result<&str, &str>) -> Part {
        let (tx, reply) = mpsc::channel();
        tx.send(result.map(str::to_owned).map_err(str::to_owned))
            .expect("récepteur présent");
        Part {
            id,
            range,
            reply,
            result: None,
        }
    }

    fn texts(events: &[SttEvent]) -> Vec<(u64, &str)> {
        events
            .iter()
            .filter_map(|e| match e {
                SttEvent::Final { id, text, .. } => Some((*id, text.as_str())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_parts_of_a_sentence_come_together_or_not_at_all() {
        let segment = || Ended {
            id: 4,
            range: 0..3 * RATE,
            text: "ça va oui".into(),
            words: Vec::new(),
            cut_before: false,
            cut_after: false,
        };
        let mut p = Pending {
            segment: segment(),
            parts: vec![
                part(4, 0..RATE, Ok("Ça va ?")),
                part(6, RATE..3 * RATE, Ok("Oui.")),
            ],
        };
        assert!(p.ready(false));
        assert_eq!(texts(&definitive(p)), [(4, "Ça va ?"), (6, "Oui.")]);
        // Une partie échoue : le texte du direct, entier.
        let mut p = Pending {
            segment: segment(),
            parts: vec![
                part(4, 0..RATE, Ok("Ça va ?")),
                part(6, RATE..3 * RATE, Err("trop court")),
            ],
        };
        assert!(p.ready(true));
        assert_eq!(texts(&definitive(p)), [(4, "ça va oui")]);
        // Une partie manque encore : rien.
        let (_tx, reply) = mpsc::channel();
        let mut waiting = part(6, RATE..3 * RATE, Ok(""));
        waiting.reply = reply;
        let mut p = Pending {
            segment: segment(),
            parts: vec![part(4, 0..RATE, Ok("Ça va ?")), waiting],
        };
        assert!(!p.ready(false));
    }

    #[test]
    fn long_speech_is_cut_at_the_widest_pause() {
        let mut samples = vec![0.3f32; RATE * 8];
        // Micro-pause, puis vraie pause.
        samples[RATE * 2..RATE * 2 + RATE / 10].fill(0.0);
        samples[RATE * 5..RATE * 5 + RATE / 2].fill(0.001);
        let (at, power) = quietest(&samples).expect("pause");
        assert!((RATE * 5..RATE * 5 + RATE / 2).contains(&at), "{at}");
        assert!(power < PAUSE_POWER);
        assert!(quietest(&vec![0.3; RATE]).expect("son").1 > PAUSE_POWER);
        assert_eq!(quietest(&[0.0; 10]), None);

        let text = "On revient.  Et donc on part. Voilà";
        let words = [
            (0, 0),
            (3, 10),
            (13, 5 * RATE),
            (16, 6 * RATE),
            (30, 9 * RATE),
        ];
        assert_eq!(
            sentence_start(text, &words, RATE..8 * RATE),
            Some(5 * RATE - WORD_LAG)
        );
        assert_eq!(sentence_start(text, &words, RATE..4 * RATE), None);
        // Ni un titre ni une date ne finissent une phrase ; un guillemet
        // fermant, si.
        for (text, word, starts) in [
            ("元気？はい", "はい", true),
            ("On a vu M. Dupont", "Dupont", false),
            ("C'est fini. Dupont arrive", "Dupont", true),
            ("Il a dit « oui. » Puis rien", "Puis", true),
        ] {
            let words = [(0, 0), (text.find(word).unwrap(), 5 * RATE)];
            assert_eq!(
                sentence_start(text, &words, RATE..8 * RATE),
                starts.then_some(5 * RATE - WORD_LAG),
                "{text}"
            );
        }
    }

    #[test]
    fn a_recording_is_read_in_groups_cut_at_pauses() {
        let s = |a: usize, b: usize| a * RATE..b * RATE;
        assert_eq!(groups(&[]), Vec::<Range<usize>>::new());
        // Pause de 3 s : deux flux.
        assert_eq!(groups(&[s(0, 4), s(5, 9), s(12, 15)]), vec![0..2, 2..3]);
        // Flux trop long : fermé à une pause, jamais entre deux voix collées.
        assert_eq!(
            groups(&[s(0, 30), s(31, 59), s(59, 70), s(71, 80)]),
            vec![0..3, 3..4]
        );
    }

    #[test]
    fn a_sentence_is_widened_up_to_the_middle_of_the_gap() {
        let range = 2 * RATE..3 * RATE;
        let alone = widened(&range, None, None, 10 * RATE);
        assert_eq!(alone, range.start - MARGIN_BEFORE..range.end + MARGIN_AFTER);
        // Voisines collées (changement de voix) : aucune marge.
        let tight = widened(&range, Some(range.start), Some(range.end), 10 * RATE);
        assert_eq!(tight, range);
        let near = widened(
            &range,
            Some(range.start - 1000),
            Some(range.end + 1000),
            10 * RATE,
        );
        assert_eq!(near, range.start - 500..range.end + 500);
        assert_eq!(widened(&(0..RATE), None, None, RATE), 0..RATE);
    }

    #[test]
    fn nemotron_text_is_split_between_the_words() {
        let text = "mais donc quid et bah oui";
        let at = |s: f64| (s * RATE as f64) as usize;
        let segment = Ended {
            id: 3,
            range: at(10.0)..at(14.0),
            text: text.into(),
            words: vec![
                (0, at(10.3)),
                (4, at(10.6)),
                (9, at(11.0)),
                (14, at(12.4)),
                (17, at(12.6)),
                (21, at(13.0)),
            ],
            cut_before: false,
            cut_after: false,
        };
        let parts = |ranges: &[Range<usize>]| -> Vec<String> {
            split_text(&segment, ranges)
                .into_iter()
                .map(|p| p.1)
                .collect()
        };
        let (a, b, c) = (at(10.0), at(12.0), at(14.0));
        assert_eq!(parts(&[a..b, b..c]), ["mais donc quid", "et bah oui"]);
        assert_eq!(part_text("?  Jamais ?"), "Jamais ?");
        assert_eq!(part_text("。、はい。"), "はい。");
        // Dernière voix sans aucun mot : vide, mais dite lue jusqu'au bout.
        assert_eq!(parts(&[a..at(13.5), at(13.5)..c]), [text, ""]);
        // Heures inconnues : tout à la première voix, rien de perdu.
        let unknown = Ended {
            words: Vec::new(),
            ..segment
        };
        let whole = split_text(&unknown, &[a..b, b..c.clone()]);
        assert_eq!(whole[0].1, text);
        assert_eq!(whole[1..], [(b..c, String::new())]);
    }

    #[test]
    fn recent_audio_is_bounded_and_ranges_are_clamped() {
        let mut r = Recent {
            keep: Some(5),
            ..Recent::default()
        };
        r.push(&[0.0, 1.0, 2.0, 3.0]);
        r.push(&[4.0, 5.0, 6.0]);
        assert_eq!((r.start, r.end()), (2, 7));
        assert_eq!(r.range(0..4), [2.0, 3.0]);
        assert_eq!(r.range(5..100), [5.0, 6.0]);
        assert_eq!(r.range(8..9), Vec::<f32>::new());
    }

    /// Dossier d'un modèle téléchargé.
    fn installed(model: AsrModel) -> PathBuf {
        model.local_dir().expect("modèle absent")
    }

    /// Demandés avant d'en charger un : l'essai finirait pendant qu'un fil
    /// charge encore le sien.
    fn needs(models: &[AsrModel]) {
        for model in models {
            installed(*model);
        }
    }

    fn vad(silence: f32, longest: f32) -> Vad {
        let silero = installed(AsrModel::Silero).join(asr::SILERO.0);
        Vad::load(&silero, silence, longest).unwrap()
    }

    fn cohere(model: AsrModel, file: &str, threads: i32) -> CohereWorker {
        CohereWorker::spawn(installed(model).join(file), threads).unwrap()
    }

    fn local_cohere() -> SubtitleModels {
        SubtitleModels::Cohere {
            nano: cohere(
                AsrModel::CohereNano,
                asr::COHERE_NANO.0,
                asr::nano_threads(),
            ),
            last: cohere(AsrModel::Cohere, asr::COHERE.0, asr::cohere_threads()),
        }
    }

    fn subtitles(models: SubtitleModels) -> LocalSubtitles {
        let silero = installed(AsrModel::Silero).join(asr::SILERO.0);
        LocalSubtitles::new(models, subtitle_vad(&silero).unwrap(), "fr")
    }

    const SENTENCES: [&str; 2] = [
        "la réunion commence demain matin",
        "merci de prévenir toute votre équipe",
    ];

    /// Ces phrases, dites par la voix siwis.
    fn spoken() -> [Vec<f32>; 2] {
        said(SENTENCES)
    }

    fn said<const N: usize>(texts: [&str; N]) -> [Vec<f32>; N] {
        let voice = PiperVoice::load(&piper::local_dir().expect("voix absente")).unwrap();
        texts.map(|text| {
            let sound = Arc::new(Mutex::new(Vec::new()));
            let heard = sound.clone();
            let keep = move |samples: &[f32]| {
                heard.lock().unwrap().extend_from_slice(samples);
                true
            };
            voice.speak(&format!("{text}."), keep).unwrap();
            let rate = piper::SAMPLE_RATE as i32;
            let resampler = LinearResampler::create(rate, STT_RATE as i32).unwrap();
            resampler.resample(&sound.lock().unwrap(), true)
        })
    }

    /// Le texte sans casse ni ponctuation.
    fn plain(text: &str) -> String {
        let bare = |w: &str| w.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
        let words = text.to_lowercase();
        let words: Vec<String> = words.split_whitespace().map(bare).collect();
        words.join(" ").trim().to_owned()
    }

    /// Phrases définitives : numéro, texte, début et fin.
    fn definitives(events: &[SttEvent]) -> Vec<(u64, String, f64, f64)> {
        events
            .iter()
            .filter_map(|e| match e {
                SttEvent::Final {
                    id,
                    text,
                    start: Some(start),
                    end: Some(end),
                    provisional: false,
                } => Some((*id, plain(text), *start, *end)),
                _ => None,
            })
            .collect()
    }

    /// Une phrase, une seconde de silence, une phrase : chacune est montrée
    /// pendant qu'elle se dit, puis écrite une fois, à son heure.
    /// `mise run test-isole local_subtitles`
    #[test]
    #[ignore = "modèles Nemotron, Cohere et Silero, voix siwis"]
    fn local_subtitles_write_each_sentence_at_its_time() {
        use AsrModel::{Cohere, CohereNano, Silero};
        needs(&[AsrModel::Nemotron, Cohere, CohereNano, Silero]);
        let [first, second] = spoken();
        let again = first.len() + RATE;
        let end = again + second.len();
        let sound = [first.clone(), vec![0.0; RATE], second, vec![0.0; RATE]].concat();
        let nemotron = Nemotron::load(&installed(AsrModel::Nemotron)).unwrap();
        for models in [SubtitleModels::Nemotron(nemotron), local_cohere()] {
            let mut subtitles = subtitles(models);
            let shown = |e: &SttEvent| matches!(e, SttEvent::Partial { .. });
            let mut events = Vec::new();
            for block in sound.chunks(RATE / 10) {
                events.extend(subtitles.push(block));
                // À l'heure du son jusqu'au premier texte : Cohere Nano écrit
                // dans son fil.
                if !events.iter().any(shown) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            events.extend(subtitles.finish(None));
            let written = definitives(&events);
            let texts: Vec<&str> = written.iter().map(|(_, text, ..)| text.as_str()).collect();
            assert_eq!(texts, SENTENCES, "{events:?}");
            assert!(events.iter().any(shown));
            assert!(written[0].0 < written[1].0);
            let times = [(0, first.len()), (again, end)];
            for ((_, text, from, to), (start, end)) in written.iter().zip(times) {
                let near = |at: f64, sample: usize| (at - seconds(sample)).abs() < 0.6;
                assert!(near(*from, start) && near(*to, end), "{text} {from} {to}");
            }
        }
    }

    /// Deux voix qui s'enchaînent sans pause : le texte est coupé là où la
    /// voix change.
    #[test]
    #[ignore = "modèles Nemotron et Silero, voix siwis"]
    fn local_subtitles_are_cut_where_the_voice_changes() {
        needs(&[AsrModel::Nemotron, AsrModel::Silero]);
        let [first, second] = spoken();
        let change = first.len();
        let sound = [first, second, vec![0.0; RATE]].concat();
        let cut = |range: &Range<usize>| {
            if range.contains(&change) && range.start < change {
                vec![range.start..change, change..range.end]
            } else {
                vec![range.clone()]
            }
        };
        let nemotron = Nemotron::load(&installed(AsrModel::Nemotron)).unwrap();
        let mut subtitles = subtitles(SubtitleModels::Nemotron(nemotron));
        assert!(subtitles.set_by_voice(true).is_empty());
        let mut events = Vec::new();
        for (i, block) in sound.chunks(RATE / 10).enumerate() {
            events.extend(subtitles.push(block));
            let heard = i * RATE / 10;
            events.extend(subtitles.cut(&Voices { heard, cut: &cut }));
        }
        let heard = sound.len();
        events.extend(subtitles.finish(Some(&Voices { heard, cut: &cut })));
        let written = definitives(&events);
        let texts: Vec<&str> = written.iter().map(|(_, text, ..)| text.as_str()).collect();
        assert_eq!(texts, SENTENCES, "{events:?}");
        assert!((written[0].3 - seconds(change)).abs() < 1e-6);
    }

    /// Une pièce calme : −46 dBFS, plus que ce que la dictée écarte.
    fn calm_room(samples: usize) -> Vec<f32> {
        let mut seed = 1_u32;
        let noise = std::iter::repeat_with(|| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.017
        });
        noise.take(samples).collect()
    }

    /// Un mot très court s'entend à chaque prise, même dit à voix basse et
    /// coupé net par le relâchement ; la pièce calme, non.
    #[test]
    #[ignore = "modèle Silero, voix siwis"]
    fn a_very_short_word_is_heard_every_time() {
        needs(&[AsrModel::Silero]);
        let vad = vad(DICTATION_SILENCE, DICTATION_MAX_SPEECH);
        assert_eq!(
            vad.short_words(&calm_room(2 * RATE)),
            None,
            "la pièce calme"
        );
        let takes = said(["Stop"; 40]);
        for level in [1.0, 0.05] {
            let lost = takes.iter().filter(|word| {
                let word = word.iter().map(|s| s * level);
                let heard: Vec<f32> = std::iter::repeat_n(0.0, RATE).chain(word).collect();
                vad.short_words(&heard).is_none()
            });
            assert_eq!(lost.count(), 0, "perdus, voix à {level}");
        }
    }

    /// Un mot dit seul a sa ligne ; une phrase garde les bornes que lui donne le
    /// détecteur ordinaire.
    #[test]
    #[ignore = "modèles Cohere et Silero, voix siwis"]
    fn a_word_said_alone_has_its_subtitle() {
        use AsrModel::{Cohere, CohereNano, Silero};
        needs(&[Cohere, CohereNano, Silero]);
        let quiet = vec![0.0; RATE];
        for sentence in spoken() {
            let segments = |mut vad: Vad| {
                let mut found = Vec::new();
                for block in [&quiet, &sentence, &quiet] {
                    vad.accept(block, |_, events| found.extend_from_slice(events));
                }
                found.retain(|e| matches!(e, VadEvent::Segment(_)));
                found
            };
            let short = subtitle_vad(&installed(Silero).join(asr::SILERO.0)).unwrap();
            let usual = segments(vad(SUBTITLE_SILENCE, LIVE_MAX_SPEECH));
            assert_eq!(usual.len(), 1);
            assert_eq!(segments(short), usual);
        }

        let mut subtitles = subtitles(local_cohere());
        let mut events = Vec::new();
        let takes: [&str; 30] = ["Stop", "Non", "Oui"].repeat(10).try_into().unwrap();
        for word in said(takes) {
            events.extend(subtitles.push(&quiet));
            events.extend(subtitles.push(&word));
        }
        events.extend(subtitles.push(&quiet));
        events.extend(subtitles.finish(None));
        let written = definitives(&events);
        let words = ["stop", "non", "oui"];
        let count = |w| written.iter().filter(|(_, text, ..)| text == w).count();
        let counts = words.map(count);
        assert!(counts.iter().sum::<usize>() >= 26, "{counts:?} {events:?}");
    }

    /// Nemotron écrit la plupart des « bon » dits seuls ; la pièce calme, non.
    #[test]
    #[ignore = "modèle Nemotron, voix siwis"]
    fn nemotron_writes_a_word_said_alone() {
        needs(&[AsrModel::Nemotron]);
        let model = Nemotron::load(&installed(AsrModel::Nemotron)).unwrap();
        let write = |sound: &[f32]| {
            let mut stream = NemotronStream::new(model.clone(), "fr");
            stream.accept(&vec![0.0; LEAD]);
            stream.accept(sound);
            plain(&stream.finish())
        };
        assert_eq!(write(&calm_room(5 * RATE)), "", "la pièce calme");
        let texts = said(["Bon"; 20]).map(|word| write(&word));
        let written = texts.iter().filter(|text| *text == "bon").count();
        assert!(written >= 12, "{texts:?}");
    }

    /// Une dictée d'un seul appui, pause comprise : tout son texte, dans
    /// l'ordre. Un appui sans parole, que Cohere reçoit en entier, n'en donne
    /// aucun.
    #[test]
    #[ignore = "modèles Cohere et Silero, voix siwis"]
    fn a_local_dictation_gives_its_whole_text() {
        needs(&[AsrModel::Cohere, AsrModel::Silero]);
        let [first, second] = spoken();
        let worker = cohere(AsrModel::Cohere, asr::COHERE.0, asr::cohere_threads());
        let vad = || vad(DICTATION_SILENCE, DICTATION_MAX_SPEECH);
        let mut dictation = CohereDictation::new(worker.clone(), vad(), "fr");
        for block in [first, vec![0.0; RATE], second].concat().chunks(RATE / 10) {
            dictation.push(block);
        }
        assert!(!dictation.jobs.is_empty(), "rien pendant l'appui");
        let text = dictation.finish().unwrap();
        let sentences: Vec<String> = text.split('.').map(plain).collect();
        assert_eq!(sentences, [SENTENCES[0], SENTENCES[1], ""], "{text}");

        // Un mot très court dans trop de silence pour Cohere : les mains libres
        // n'arrêtent la dictée que trois secondes après lui, et l'on peut
        // réfléchir longtemps avant.
        let room = |seconds: usize| calm_room(seconds * RATE).into_iter().map(|s| s / 10.0);
        let [sentence, stop, no] = said(["Je viendrai demain matin", "Stop", "Non"]);
        for (before, word, after, written) in [
            (2, &stop, 0, "stop"),
            (2, &stop, 3, "stop"),
            (10, &no, 2, "non"),
        ] {
            let sound = sentence.iter().copied().chain(room(before));
            let sound = sound.chain(word.iter().copied()).chain(room(after));
            let sound: Vec<f32> = sound.collect();
            let mut dictation = CohereDictation::new(worker.clone(), vad(), "fr");
            sound.chunks(RATE / 10).for_each(|b| dictation.push(b));
            let text = dictation.finish().unwrap();
            let expected = format!("je viendrai demain matin {written}");
            assert_eq!(plain(&text), expected, "{text}");
        }

        for quiet in [vec![0.0; 2 * RATE], calm_room(2 * RATE)] {
            let mut dictation = CohereDictation::new(worker.clone(), vad(), "fr");
            quiet.chunks(RATE / 10).for_each(|b| dictation.push(b));
            assert!(dictation.jobs.is_empty(), "de la parole entendue");
            assert_eq!(dictation.finish().as_deref(), Ok(""));
        }
    }
}
