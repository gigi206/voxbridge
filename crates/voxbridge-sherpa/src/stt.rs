//! Chaînes de reconnaissance locales (spike S-h §12-13 et §17) :
//! - sous-titres : Silero découpe la parole, Nemotron (en flux) ou Cohere Nano
//!   (segment retranscrit toutes les 0,5 s) l'affiche en direct, Cohere
//!   (facultatif avec Nemotron) réécrit chaque segment terminé ;
//! - dictée Cohere : morceaux coupés aux pauses (12 s au plus), transcrits
//!   pendant l'appui, recollés au relâchement. La dictée Nemotron n'a besoin que de [`NemotronStream`].
//!   Cohere perd parfois la ponctuation d'un morceau, sans régularité.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, mpsc};

use voxbridge_core::stt::{STT_RATE, SttEvent, join_segments};

use crate::asr::{CohereWorker, Nemotron, NemotronStream, Vad, VadEvent};

const RATE: usize = STT_RATE as usize;
/// Son nouveau avant que le Nano ne retranscrive le segment en cours.
const REDECODE: usize = RATE / 2;
/// Avance donnée au moteur en direct avant la détection de la parole.
const PRE_ROLL: usize = RATE / 2;
/// Le Nano perd plus facilement le premier mot : même marge que Cohere, en
/// plus du retard de la détection.
const NANO_PRE_ROLL: usize = RATE * 3 / 4;
/// Marges de l'audio donné à Cohere autour d'un segment : le détecteur rogne
/// le début des mots (6,1 % d'erreurs sans marge, 3,5 % avec ; Cohere 03-2026).
const MARGIN_BEFORE: usize = RATE * 4 / 10;
const MARGIN_AFTER: usize = RATE / 5;
/// Audio gardé pour les marges et l'avance (un segment fait 12 s au plus).
const KEEP: usize = RATE * 30;

/// Détecteur pour les sous-titres : segments courts.
pub const SUBTITLE_SILENCE: f32 = 0.5;
pub const SUBTITLE_MAX_SPEECH: f32 = 12.0;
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

/// Segment en attente de Cohere.
struct Pending {
    id: u64,
    start: f64,
    end: f64,
    /// Texte du direct, gardé si Cohere échoue.
    fallback: String,
    reply: mpsc::Receiver<Result<String, String>>,
}

/// Moteur qui écrit pendant la parole.
pub enum Live {
    Nemotron(Arc<Nemotron>),
    /// Cohere Nano, qui ne connaît pas le flux : le segment en cours est
    /// retranscrit en entier à chaque fois.
    Nano(CohereWorker),
}

/// Segment en cours.
enum LiveSegment {
    Nemotron(NemotronStream),
    Nano(Redecoded),
}

struct Redecoded {
    worker: CohereWorker,
    lang: String,
    /// Début du segment, fin du dernier son donné (échantillons du flux).
    start: usize,
    asked: usize,
    /// Une seule transcription à la fois : un processeur lent en fait moins.
    reply: Option<mpsc::Receiver<Result<String, String>>>,
    text: String,
}

impl Redecoded {
    /// Texte arrivé, s'il a changé.
    fn poll(&mut self) -> Option<Result<&str, String>> {
        let result = match self.reply.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("arrêté".to_owned()),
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
            self.reply = Some(self.worker.submit(audio, &self.lang, false));
        }
    }
}

/// Texte d'une phrase en cours, sans la ponctuation que Cohere met au bout de
/// chaque essai et retire au suivant.
fn unfinished(text: &str) -> &str {
    text.trim_end_matches(|c: char| ".…,;:".contains(c) || c.is_whitespace())
}

/// Sous-titres locaux : moteur en direct seul, ou réécrit par Cohere.
pub struct LocalSubtitles {
    live: Live,
    cohere: Option<CohereWorker>,
    vad: Vad,
    /// Langue du direct (« fr », ou « auto » pour Nemotron) et de Cohere (« fr »).
    live_lang: String,
    cohere_lang: String,
    recent: Recent,
    stream: Option<(u64, LiveSegment, usize)>,
    next_id: u64,
    pending: VecDeque<Pending>,
}

impl LocalSubtitles {
    /// `vad` : réglé avec [`SUBTITLE_SILENCE`] et [`SUBTITLE_MAX_SPEECH`].
    pub fn new(
        live: Live,
        cohere: Option<CohereWorker>,
        vad: Vad,
        live_lang: &str,
        cohere_lang: &str,
    ) -> Self {
        Self {
            live,
            cohere,
            vad,
            live_lang: live_lang.to_owned(),
            cohere_lang: cohere_lang.to_owned(),
            recent: Recent {
                keep: Some(KEEP),
                ..Recent::default()
            },
            stream: None,
            next_id: 0,
            pending: VecDeque::new(),
        }
    }

    /// Audio du flux (16 kHz) ; renvoie partiels et finals.
    pub fn push(&mut self, samples: &[f32]) -> Vec<SttEvent> {
        self.recent.push(samples);
        let mut windows = Vec::new();
        self.vad
            .accept(samples, |fed, events| windows.push((fed, events.to_vec())));
        let mut out = Vec::new();
        for (fed, events) in windows {
            self.window(fed, &events, &mut out);
        }
        out.extend(self.poll());
        out
    }

    fn window(&mut self, fed: usize, events: &[VadEvent], out: &mut Vec<SttEvent>) {
        // Le segment en cours suit la parole fenêtre par fenêtre.
        if let Some((id, stream, upto)) = &mut self.stream {
            let text = match stream {
                LiveSegment::Nemotron(stream) => Ok(stream
                    .accept(&self.recent.range(*upto..fed))
                    .map(str::to_owned)),
                LiveSegment::Nano(segment) => {
                    let text = segment.poll().transpose().map(|t| t.map(str::to_owned));
                    segment.ask(&self.recent, fed);
                    text
                }
            };
            *upto = fed;
            match text {
                Ok(Some(text)) => out.push(SttEvent::Partial { id: *id, text }),
                Ok(None) => {}
                Err(e) => out.push(SttEvent::Notice(format!("Cohere Nano : {e}"))),
            }
        }
        for event in events {
            match event {
                VadEvent::Started(at) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    let segment = match &self.live {
                        Live::Nemotron(model) => {
                            let mut stream = NemotronStream::new(model.clone(), &self.live_lang);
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
                        Live::Nano(worker) => {
                            let start = at.saturating_sub(NANO_PRE_ROLL);
                            let mut segment = Redecoded {
                                worker: worker.clone(),
                                lang: self.live_lang.clone(),
                                start,
                                asked: start,
                                reply: None,
                                text: String::new(),
                            };
                            segment.ask(&self.recent, *at);
                            LiveSegment::Nano(segment)
                        }
                    };
                    self.stream = Some((id, segment, *at));
                }
                VadEvent::Segment(range) => self.end_segment(range.clone(), out),
            }
        }
    }

    fn end_segment(&mut self, range: Range<usize>, out: &mut Vec<SttEvent>) {
        let (id, text) = match self.stream.take() {
            Some((id, LiveSegment::Nemotron(stream), _)) => (id, stream.finish()),
            // Derniers mots peut-être absents : Cohere suit.
            Some((id, LiveSegment::Nano(segment), _)) => (id, segment.text),
            None => {
                let id = self.next_id;
                self.next_id += 1;
                (id, String::new())
            }
        };
        let (start, end) = (seconds(range.start), seconds(range.end));
        out.push(SttEvent::Final {
            id,
            text: text.clone(),
            start: Some(start),
            end: Some(end),
            provisional: self.cohere.is_some(),
        });
        if let Some(cohere) = &self.cohere {
            let audio = self
                .recent
                .range(range.start.saturating_sub(MARGIN_BEFORE)..range.end + MARGIN_AFTER);
            self.pending.push_back(Pending {
                id,
                start,
                end,
                fallback: text,
                reply: cohere.submit(audio, &self.cohere_lang, false),
            });
        }
    }

    /// Textes de Cohere arrivés (sans attendre).
    pub fn poll(&mut self) -> Vec<SttEvent> {
        let mut out = Vec::new();
        while let Some(p) = self.pending.front() {
            let result = match p.reply.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => Err("Cohere arrêté".to_owned()),
            };
            let p = self.pending.pop_front().expect("segment en tête");
            out.extend(definitive(p, result));
        }
        out
    }

    /// Fin du flux : dernier segment, puis textes de Cohere attendus.
    pub fn finish(&mut self) -> Vec<SttEvent> {
        let mut out = Vec::new();
        let fed = self.vad_fed();
        let events = self.vad.flush();
        self.window(fed, &events, &mut out);
        while let Some(p) = self.pending.pop_front() {
            let result = p
                .reply
                .recv()
                .unwrap_or_else(|_| Err("Cohere arrêté".to_owned()));
            out.extend(definitive(p, result));
        }
        out
    }

    fn vad_fed(&self) -> usize {
        self.stream
            .as_ref()
            .map_or(self.recent.end(), |(_, _, upto)| *upto)
    }
}

/// Les modèles Cohere vivent dans leur thread : sans cet arrêt, ils
/// garderaient leur mémoire après les sous-titres.
impl Drop for LocalSubtitles {
    fn drop(&mut self) {
        if let Live::Nano(worker) = &self.live {
            worker.stop();
        }
        if let Some(cohere) = &self.cohere {
            cohere.stop();
        }
    }
}

/// Texte définitif d'un segment (Cohere, ou le direct si Cohere échoue).
fn definitive(p: Pending, result: Result<String, String>) -> Vec<SttEvent> {
    let mut out = Vec::new();
    let text = match result {
        Ok(text) => text,
        Err(e) => {
            out.push(SttEvent::Notice(format!("Cohere : {e}")));
            p.fallback
        }
    };
    out.push(SttEvent::Final {
        id: p.id,
        text,
        start: Some(p.start),
        end: Some(p.end),
        provisional: false,
    });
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
    jobs: Vec<mpsc::Receiver<Result<String, String>>>,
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
            let chunk = self.audio.range(self.boundary..at);
            self.jobs.push(self.cohere.submit(chunk, &self.lang, true));
        }
        self.boundary = at;
        self.speech = self.vad.speaking();
    }

    /// Relâchement : dernier morceau, puis texte complet (attend Cohere).
    pub fn finish(mut self) -> Result<String, String> {
        let end = self.audio.end();
        // Énoncé très court (« oui ») : sous le seuil du détecteur, mais
        // transcrit quand même s'il n'y a pas eu d'autre morceau.
        if !self.vad.flush().is_empty() || self.jobs.is_empty() {
            self.speech = true;
        }
        self.cut(end);
        let mut texts = Vec::new();
        for job in self.jobs {
            texts.push(job.recv().map_err(|_| "Cohere arrêté".to_owned())??);
        }
        Ok(join_segments(&texts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_text_has_no_final_punctuation() {
        assert_eq!(unfinished("Le feu prit du..."), "Le feu prit du");
        assert_eq!(unfinished("les livres de 3,5 …"), "les livres de 3,5");
        assert_eq!(unfinished("Vraiment ?"), "Vraiment ?");
        assert_eq!(unfinished("..."), "");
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
}
