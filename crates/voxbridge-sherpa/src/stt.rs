//! Chaînes de reconnaissance locales (spike S-h §12-13 et §17) :
//! - sous-titres : Silero découpe la parole, Nemotron affiche le segment en
//!   direct, Cohere (facultatif) réécrit chaque segment terminé ;
//! - dictée Cohere : morceaux coupés aux pauses (12 s au plus : au-delà de
//!   ~20 s Cohere perd la ponctuation, de ~40 s du texte), transcrits pendant l'appui, recollés
//!   au relâchement. La dictée Nemotron n'a besoin que de [`NemotronStream`].
//!   Cohere perd parfois la ponctuation d'un morceau, sans régularité.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, mpsc};

use voxbridge_core::stt::{STT_RATE, SttEvent, join_segments};

use crate::asr::{CohereWorker, Nemotron, NemotronStream, Vad, VadEvent};

const RATE: usize = STT_RATE as usize;
/// Avance donnée à Nemotron avant la détection de la parole.
const PRE_ROLL: usize = RATE / 2;
/// Marges de l'audio donné à Cohere autour d'un segment : le détecteur rogne
/// le début des mots (6,1 % d'erreurs sans marge, 3,5 % avec).
const MARGIN_BEFORE: usize = RATE * 4 / 10;
const MARGIN_AFTER: usize = RATE / 5;
/// Audio gardé pour les marges et l'avance (un segment fait 12 s au plus).
const KEEP: usize = RATE * 30;

/// Détecteur pour les sous-titres : segments courts.
pub const SUBTITLE_SILENCE: f32 = 0.5;
pub const SUBTITLE_MAX_SPEECH: f32 = 12.0;
/// Détecteur pour la dictée Cohere : coupure aux pauses d'au moins 0,5 s,
/// morceaux de 12 s au plus. Mesuré sur 8 extraits de 20 s (spike S-h §17) :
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
    /// Texte de Nemotron, gardé si Cohere échoue.
    fallback: String,
    reply: mpsc::Receiver<Result<String, String>>,
}

/// Sous-titres locaux : Nemotron seul, ou hybride avec Cohere.
pub struct LocalSubtitles {
    nemotron: Arc<Nemotron>,
    cohere: Option<CohereWorker>,
    vad: Vad,
    /// Langue de Nemotron (« fr », « auto ») et de Cohere (« fr »).
    nemotron_lang: String,
    cohere_lang: String,
    recent: Recent,
    stream: Option<(u64, NemotronStream, usize)>,
    next_id: u64,
    pending: VecDeque<Pending>,
}

impl LocalSubtitles {
    /// `vad` : réglé avec [`SUBTITLE_SILENCE`] et [`SUBTITLE_MAX_SPEECH`].
    pub fn new(
        nemotron: Arc<Nemotron>,
        cohere: Option<CohereWorker>,
        vad: Vad,
        nemotron_lang: &str,
        cohere_lang: &str,
    ) -> Self {
        Self {
            nemotron,
            cohere,
            vad,
            nemotron_lang: nemotron_lang.to_owned(),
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

    /// Audio du flux (16 kHz) ; renvoie partiels et finals de Nemotron.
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
            let chunk = self.recent.range(*upto..fed);
            *upto = fed;
            if let Some(text) = stream.accept(&chunk) {
                out.push(SttEvent::Partial {
                    id: *id,
                    text: text.to_owned(),
                });
            }
        }
        for event in events {
            match event {
                VadEvent::Started(at) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    let mut stream =
                        NemotronStream::new(self.nemotron.clone(), &self.nemotron_lang);
                    let lead = self.recent.range(at.saturating_sub(PRE_ROLL)..*at);
                    if let Some(text) = stream.accept(&lead) {
                        out.push(SttEvent::Partial {
                            id,
                            text: text.to_owned(),
                        });
                    }
                    self.stream = Some((id, stream, *at));
                }
                VadEvent::Segment(range) => self.end_segment(range.clone(), out),
            }
        }
    }

    fn end_segment(&mut self, range: Range<usize>, out: &mut Vec<SttEvent>) {
        let (id, text) = match self.stream.take() {
            Some((id, stream, _)) => (id, stream.finish()),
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

/// Texte définitif d'un segment (Cohere, ou Nemotron si Cohere échoue).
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
