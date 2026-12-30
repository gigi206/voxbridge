//! Sous-titres traduits (D4d) : la traduction en direct de Gemini, son audio
//! jeté. Son texte arrive en fragments continus (≈ 1 par seconde, ponctués),
//! sans aucune fin de tour (essais du 2026-10-20) ; les phrases sont
//! découpées ici ([`Phrases`]) :
//!
//! - quand un fragment commence une nouvelle phrase (majuscule après `. ? !`) ;
//!   « 99. » suivi de « 99 % », ou « week. » suivi de « and », restent dans la
//!   même phrase ;
//! - sur un silence de la traduction (sans ponctuation finale, seulement si
//!   l'interlocuteur s'est tu, d'après la détection locale Silero) ;
//! - de force au-delà d'une longueur maximale.
//!
//! Le texte traduit arrive après la parole : les bornes d'une phrase sont
//! estimées d'après l'arrivée de son texte, puis recalées sur un début et une
//! fin de parole de Silero tombés dans les fenêtres de retard mesurées.
//! Temps en secondes du flux de la voie.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use voxbridge_core::config::{Lang, Side};
use voxbridge_core::engine::{
    EngineEvent, EngineIo, EngineStatus, SessionControl, TranscriptKind, TranslationEngine,
};
use voxbridge_core::stt::{STT_RATE, SttEvent, dictation_text};
use voxbridge_core::text::{ends_sentence, sentence_ends, unspaced};
use voxbridge_core::voice::OutputSink;
use voxbridge_gemini::engine::GeminiEngine;
use voxbridge_gemini::reconnect::Outage;
use voxbridge_gemini::turns::MUTE_AFTER;

use super::SOUND_PEAK;
use super::listening::{RATE, TICK};
use super::originals::{ORPHAN, Originals};
use crate::flows;

/// Une fois le texte arrivé : sans nouveau fragment depuis ce délai, plus rien ne vient
/// (fragments ≈ 1 par seconde).
const STOP_QUIET: Duration = Duration::from_millis(2000);
/// Phrase plus courte : gardée avec la suivante (« Great. By the way… »).
const MIN_SENTENCE: usize = 12;
/// Phrase sans fin coupée de force à cette longueur.
const MAX_CHARS: usize = 250;
/// Traduction muette depuis ce délai : phrase finie (sans ponctuation finale,
/// seulement si l'interlocuteur s'est tu).
const QUIET: f64 = 2.0;
/// Même chose pour une phrase finie par sa ponctuation, l'interlocuteur s'étant
/// tu ; plus que l'écart entre deux fragments (≈ 0,7 à 1 s), pour que « week. »
/// suivi de « and the client project » reste une seule phrase.
const SENTENCE_QUIET: f64 = 1.2;
/// Premier mot traduit 1,8 à 4,4 s après le début de la parole (mesuré) :
/// début de parole cherché dans cette fenêtre avant son arrivée, sinon estimé.
const START_WINDOW: (f64, f64) = (4.5, 1.5);
const FIRST_LAG: f64 = 3.0;
/// Dernier mot traduit 0,86 à 3,07 s après la fin de la parole (30 fins de
/// réplique, essais du 2026-10-21 ; 1,3 à 2,8 s mesurés avant) : hors de la
/// fenêtre, la fin de phrase est estimée ≈ 1,2 s trop tôt.
const END_WINDOW: (f64, f64) = (3.5, 0.5);
const TEXT_LAG: f64 = 2.0;
/// Débuts et fins de parole gardés.
const KEPT_MARKS: usize = 64;
/// Audio en attente vers le moteur, et audio traduit avant d'être jeté : 2 s.
const INPUT_RING: usize = STT_RATE as usize * 2;
const OUTPUT_RING: usize = 48_000;
/// Silence au bout duquel l'écoute est peut-être oubliée : le son part
/// toujours à Gemini.
const FORGOTTEN: usize = RATE * 300;

/// Découpage en phrases du texte traduit.
#[derive(Debug, Default)]
pub struct Phrases {
    id: u64,
    text: String,
    /// Arrivée du premier et du dernier fragment de la phrase en cours.
    first_at: f64,
    last_at: f64,
    /// Débuts et fins de parole récents (Silero).
    starts: VecDeque<f64>,
    ends: VecDeque<f64>,
    speaking: bool,
    /// Fin de la phrase précédente.
    prev_end: f64,
}

impl Phrases {
    /// Début (`true`) ou fin de parole détectés à `at`.
    pub fn speech(&mut self, started: bool, at: f64) {
        self.speaking = started;
        let marks = if started {
            &mut self.starts
        } else {
            &mut self.ends
        };
        marks.push_back(at);
        if marks.len() > KEPT_MARKS {
            marks.pop_front();
        }
    }

    /// Fragment traduit arrivé à `now` : la phrase précédente finie s'il en
    /// commence une nouvelle, puis le texte provisoire.
    pub fn text(&mut self, fragment: &str, now: f64) -> Vec<SttEvent> {
        let mut out = Vec::new();
        if ends_sentence(&self.text)
            && self.text.trim().chars().count() >= MIN_SENTENCE
            && starts_sentence(fragment)
            && self.still_ends_before(fragment)
        {
            out.extend(self.close());
        }
        if self.text.trim().is_empty() {
            self.text.clear();
            self.first_at = now;
        }
        append(&mut self.text, fragment);
        self.last_at = now;
        if self.text.chars().count() >= MAX_CHARS {
            out.extend(self.close());
        } else {
            let text = dictation_text(&self.text);
            if !text.is_empty() {
                out.push(SttEvent::Partial { id: self.id, text });
            }
        }
        out
    }

    /// Avec la suite, le point finit toujours la phrase : pas « am 3. » devant
    /// « Mai ».
    fn still_ends_before(&self, fragment: &str) -> bool {
        let mut joined = self.text.clone();
        append(&mut joined, fragment);
        sentence_ends(&joined).contains(&self.text.trim_end().len())
    }

    /// Phrase finie par le silence de la traduction.
    pub fn tick(&mut self, now: f64) -> Option<SttEvent> {
        let wait = match (ends_sentence(&self.text), self.speaking) {
            (true, false) => SENTENCE_QUIET,
            (true, true) | (false, false) => QUIET,
            (false, true) => return None,
        };
        if now - self.last_at < wait {
            return None;
        }
        self.close()
    }

    /// Phrase en cours terminée (arrêt, relais).
    pub fn finish(&mut self) -> Option<SttEvent> {
        self.close()
    }

    /// Aucune phrase en cours.
    pub fn idle(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Parole écrite telle qu'entendue, sans traduction : une phrase à part,
    /// entre deux autres ([`Self::idle`]) ; `first_at`, `last_at` : arrivée
    /// de son premier et de son dernier fragment.
    pub fn as_is(&mut self, text: String, first_at: f64, last_at: f64) -> [SttEvent; 2] {
        let id = self.id;
        self.id += 1;
        let (start, end) = self.bounds(first_at, last_at);
        self.prev_end = end;
        [
            SttEvent::Final {
                id,
                text: text.clone(),
                start: Some(start),
                end: Some(end),
                provisional: false,
            },
            SttEvent::Original { id, text },
        ]
    }

    /// Arrivée du dernier fragment : avant un appel, celle de la phrase
    /// qu'il peut finir.
    pub fn last_at(&self) -> f64 {
        self.last_at
    }

    fn close(&mut self) -> Option<SttEvent> {
        let text = dictation_text(&self.text);
        self.text.clear();
        if text.is_empty() {
            return None;
        }
        let (start, end) = self.bounds(self.first_at, self.last_at);
        self.prev_end = end;
        let id = self.id;
        self.id += 1;
        Some(SttEvent::Final {
            id,
            text,
            start: Some(start),
            end: Some(end),
            provisional: false,
        })
    }

    /// Bornes d'une phrase : estimées d'après l'arrivée de son texte, puis
    /// recalées sur un début et une fin de parole dans les fenêtres de retard.
    fn bounds(&self, first_at: f64, last_at: f64) -> (f64, f64) {
        let from = self.prev_end;
        let (early, late) = (first_at - START_WINDOW.0, first_at - START_WINDOW.1);
        let start = self
            .starts
            .iter()
            .copied()
            .find(|&s| s >= from && (early..=late).contains(&s))
            .unwrap_or(first_at - FIRST_LAG)
            .max(from);
        let (early, late) = (last_at - END_WINDOW.0, last_at - END_WINDOW.1);
        let end = self
            .ends
            .iter()
            .rev()
            .copied()
            .find(|&e| e > start && (early..=late).contains(&e))
            .unwrap_or(last_at - TEXT_LAG)
            .max(start);
        (start, end)
    }
}

/// Début de phrase : première lettre majuscule (ou d'une écriture sans
/// casse) ; un chiffre ou une minuscule continuent la phrase.
fn starts_sentence(fragment: &str) -> bool {
    fragment
        .chars()
        .find(|c| c.is_alphanumeric())
        .is_some_and(|c| c.is_alphabetic() && !c.is_lowercase())
}

/// Ajoute un fragment. Il commence d'ordinaire par une espace ; sinon (vu une
/// fois sur ≈ 200 : « daughters' » puis « displeasure ») l'espace est remise
/// entre deux mots, sauf après une élision (« l' », « qu' ») et dans les
/// écritures qui n'en mettent pas.
pub(super) fn append(text: &mut String, fragment: &str) {
    if !text.is_empty()
        && !text.ends_with(char::is_whitespace)
        && !text.ends_with(unspaced)
        && fragment.starts_with(|c: char| c.is_alphanumeric() && !unspaced(c))
        && !elided(text)
    {
        text.push(' ');
    }
    text.push_str(fragment);
}

fn elided(text: &str) -> bool {
    let Some(stem) = text.strip_suffix(['\'', '’']) else {
        return false;
    };
    let word = stem
        .rsplit(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or_default()
        .to_lowercase();
    word.chars().count() == 1 || word.ends_with("qu")
}

/// Fragments d'une traduction en direct (l'entendu, sa traduction) rangés
/// en phrases traduites, chacune avec son texte d'origine : sous-titres
/// traduits de la Conversation et texte des flux traduits par Gemini.
/// Temps en secondes du flux.
#[derive(Debug, Default)]
pub struct Pairing {
    phrases: Phrases,
    originals: Originals,
    /// Arrivée du dernier fragment entendu, tant que sa traduction peut
    /// encore venir.
    awaited: Option<f64>,
}

impl Pairing {
    /// Détection locale de la parole (bornes des phrases).
    pub fn speech(&mut self, started: bool, at: f64) {
        self.phrases.speech(started, at);
    }

    /// Fragment de l'entendu arrivé à `now`.
    pub fn heard(&mut self, fragment: &str, now: f64) {
        self.originals.heard(fragment, now);
        self.awaited = Some(now);
    }

    /// Vrai une fois, quand le dernier entendu ne sera plus traduit : muet
    /// depuis [`ORPHAN`], et aucune phrase traduite en cours.
    pub fn gives_up(&mut self, now: f64) -> bool {
        let over = |at: &mut f64| now - *at >= ORPHAN;
        self.phrases.idle() && self.awaited.take_if(over).is_some()
    }

    /// Fragment de la traduction arrivé à `now`.
    pub fn translated(&mut self, fragment: &str, now: f64) -> Vec<SttEvent> {
        let closed = self.phrases.last_at();
        let events = self.phrases.text(fragment, now);
        self.closed(&events, closed);
        events
    }

    /// À appeler régulièrement : phrase finie par le silence, originaux
    /// rattachés.
    pub fn tick(&mut self, now: f64) -> Vec<SttEvent> {
        let closed = self.phrases.last_at();
        let mut out: Vec<SttEvent> = self.phrases.tick(now).into_iter().collect();
        self.closed(&out, closed);
        out.extend(self.apart(now, false));
        out.extend(self.originals.align(now, false));
        out
    }

    /// La parole restée sans traduction s'écrit à part, entre deux phrases.
    fn apart(&mut self, now: f64, finished: bool) -> Vec<SttEvent> {
        if !self.phrases.idle() {
            return Vec::new();
        }
        match self.originals.untranslated(now, finished) {
            Some((text, first_at, last_at)) => self.phrases.as_is(text, first_at, last_at).into(),
            None => Vec::new(),
        }
    }

    /// Phrases traduites finies, leur dernier fragment arrivé à `at`.
    fn closed(&mut self, events: &[SttEvent], at: f64) {
        for event in events {
            if let SttEvent::Final { id, text, .. } = event {
                self.originals.translated(*id, text, at);
            }
        }
    }

    /// Plus aucun son à partir de `now` : une parole en cours finit là.
    fn silenced(&mut self, now: f64) {
        if self.phrases.speaking {
            self.speech(false, now);
        }
    }

    /// Phrase en cours terminée, textes d'origine rattachés (arrêt, panne).
    pub fn finish(&mut self) -> Vec<SttEvent> {
        let at = self.phrases.last_at();
        let mut out: Vec<SttEvent> = self.phrases.finish().into_iter().collect();
        self.closed(&out, at);
        out.extend(self.apart(at + 10.0, true));
        out.extend(self.originals.align(at + 10.0, true));
        out
    }
}

/// Gemini qui ne répond plus : connexions de suite mises en route puis
/// lâchées sans une réponse, ou plus aucune qui s'ouvre (réseau coupé).
#[derive(Debug, Default)]
struct Unanswered {
    open: bool,
    count: u32,
    /// Plus aucune connexion ne s'ouvre.
    unreachable: Outage,
}

impl Unanswered {
    fn ready(&mut self) {
        self.open = true;
        self.unreachable.over();
    }

    fn answered(&mut self) {
        self.count = 0;
    }

    /// Connexion perdue, ou pas ouverte ; `attempt` 1 : la précédente avait
    /// répondu.
    fn lost(&mut self, attempt: u32, now: Instant) {
        if attempt == 1 {
            self.count = 0;
        }
        self.count += u32::from(std::mem::take(&mut self.open));
        self.unreachable.failed(now);
    }

    fn mute(&self) -> bool {
        self.count >= MUTE_AFTER || self.unreachable.lasting()
    }
}

/// Traduction en cours d'une voie : moteur de la traduction entrante
/// (rotation, reprise, chien de garde, refus définitifs), audio jeté.
pub struct Translation {
    session: Option<Box<dyn SessionControl>>,
    input: rtrb::Producer<f32>,
    output: rtrb::Consumer<f32>,
    events: mpsc::Receiver<EngineEvent>,
    pairing: Pairing,
    reconnecting: bool,
    unanswered: Unanswered,
    /// Ce que rend [`Self::mute`].
    mute: bool,
    /// Arrivée du dernier fragment, traduit ou d'origine.
    heard_at: Option<Instant>,
    /// Échantillons donnés depuis le dernier son.
    silent_for: usize,
    /// Comme `silent_for`, mais compté aussi avant le premier son.
    quiet: usize,
    /// L'oubli possible a été dit pour ce silence.
    warned: bool,
    /// Développement : `VOXBRIDGE_SUBTITLES_DIAG=1` fait suivre les relevés
    /// du moteur (connexion figée, serveur muet…) comme messages de la voie.
    diag: bool,
}

impl Translation {
    /// Traduction vers `target` ; le texte d'une parole déjà dans cette
    /// langue est répété (sinon aucun sous-titre, essai du 2026-10-20).
    pub fn start(key: String, model: &str, target: &Lang) -> Result<Self, String> {
        let engine = Box::new(GeminiEngine {
            api_key: key,
            model: model.to_owned(),
            target_language: target.to_string(),
            echo_target_language: true,
            context_window_compression: Some(
                flows::gemini_compression().map_err(|e| e.to_string())?,
            ),
            reconnect: flows::gemini_reconnect_config().map_err(|e| e.to_string())?,
            fault: flows::gemini_fault().map_err(|e| e.to_string())?,
            keep_early_audio: true,
        });
        let (input, engine_input) = rtrb::RingBuffer::new(INPUT_RING);
        let (engine_output, output) = rtrb::RingBuffer::new(OUTPUT_RING);
        let (tx, events) = mpsc::channel();
        let io = EngineIo {
            side: Side::Incoming,
            input: engine_input,
            output: OutputSink::new(engine_output),
        };
        let session = engine.start(io, tx).map_err(|e| e.to_string())?;
        Ok(Self {
            session: Some(session),
            input,
            output,
            events,
            pairing: Pairing::default(),
            reconnecting: false,
            unanswered: Unanswered::default(),
            mute: false,
            heard_at: None,
            silent_for: usize::MAX,
            quiet: 0,
            warned: false,
            diag: std::env::var_os("VOXBRIDGE_SUBTITLES_DIAG").is_some(),
        })
    }

    pub fn audio(&mut self, block: &[f32]) {
        if block.iter().any(|s| s.abs() > SOUND_PEAK) {
            self.silent_for = 0;
            self.quiet = 0;
        } else {
            self.silent_for = self.silent_for.saturating_add(block.len());
            self.quiet = self.quiet.saturating_add(block.len());
        }
        for &s in block {
            if self.input.push(s).is_err() {
                break;
            }
        }
    }

    pub fn speech(&mut self, started: bool, at: f64) {
        self.pairing.speech(started, at);
    }

    /// Texte traduit et état du moteur depuis le dernier passage, et l'avis
    /// d'une écoute peut-être oubliée ; `now` : position du flux de la voie.
    pub fn poll(&mut self, now: f64) -> Vec<SttEvent> {
        let mut out = self.received(now);
        out.extend(self.forgotten());
        out
    }

    /// Au dernier passage, Gemini ne répondait plus, ou n'était plus
    /// joignable : un relais peut prendre la suite.
    pub fn mute(&self) -> bool {
        self.mute
    }

    /// Dit une fois qu'aucun son n'arrive depuis longtemps, puis qu'il est
    /// revenu : ce second avis remplace le premier à l'écran.
    fn forgotten(&mut self) -> Option<SttEvent> {
        let forgotten = self.quiet >= FORGOTTEN;
        if forgotten == self.warned {
            return None;
        }
        self.warned = forgotten;
        let said = if forgotten {
            crate::i18n::tr!("subtitles_translated.no_sound_for_a_while")
        } else {
            crate::i18n::tr!("subtitles_translated.sound_is_back")
        };
        Some(SttEvent::Notice(said.into()))
    }

    /// Ce que le moteur a envoyé depuis le dernier passage.
    fn received(&mut self, now: f64) -> Vec<SttEvent> {
        let heard = self.output.slots();
        if let Ok(chunk) = self.output.read_chunk(heard) {
            chunk.commit_all();
        }
        let mut out = Vec::new();
        let mut refused = None;
        let events: Vec<EngineEvent> = self.events.try_iter().collect();
        for event in events {
            if matches!(event, EngineEvent::Transcript { .. }) {
                self.heard_at = Some(Instant::now());
                self.unanswered.answered();
            }
            match event {
                EngineEvent::Transcript {
                    kind: TranscriptKind::Translation,
                    text,
                    ..
                } => out.extend(self.pairing.translated(&text, now)),
                EngineEvent::Transcript {
                    kind: TranscriptKind::Source,
                    text,
                    ..
                } => self.pairing.heard(&text, now),
                EngineEvent::Status { status, .. } => match status {
                    EngineStatus::Reconnecting { attempt } => {
                        self.reconnecting = true;
                        self.unanswered.lost(attempt, Instant::now());
                        out.push(SttEvent::Notice(crate::i18n::tr!(
                            "subtitles_translated.gemini_reconnecting_attempt"
                        )));
                    }
                    EngineStatus::Ready => {
                        self.unanswered.ready();
                        if std::mem::take(&mut self.reconnecting) {
                            out.push(SttEvent::Notice(
                                crate::i18n::tr!("subtitles_translated.gemini_reconnected").into(),
                            ));
                        }
                    }
                    _ => {}
                },
                EngineEvent::Error {
                    message,
                    fatal: true,
                    ..
                } => refused = Some(message),
                EngineEvent::Error { message, .. } => {
                    out.push(SttEvent::Notice(gemini_says(&message)));
                }
                EngineEvent::Notice { message, .. } | EngineEvent::Diagnostic { message, .. }
                    if self.diag =>
                {
                    out.push(SttEvent::Notice(gemini_says(&message)));
                }
                _ => {}
            }
        }
        out.extend(self.pairing.tick(now));
        let mute = self.unanswered.mute();
        if refused.is_some() || mute && !self.mute {
            // Rien ne finira la phrase commencée : rendue avant le relais, et
            // en dernier, `tick` la reprendrait.
            out.extend(self.pairing.finish());
        }
        self.mute = mute;
        out.extend(refused.map(SttEvent::Failed));
        out
    }

    /// Arrêt, à la position `now` du flux : ce qui est déjà arrivé est lu
    /// d'abord (il dit si une suite est attendue), la traduction encore en route est
    /// attendue (le moteur reçoit du silence), au plus `limit` ; puis la phrase
    /// en cours est terminée. Elle l'est tant que la parole est récente (le
    /// dernier mot arrive jusqu'à [`END_WINDOW`] après elle) et tant que des
    /// fragments se suivent à moins de [`STOP_QUIET`].
    pub fn finish(&mut self, now: f64, limit: Duration) -> Vec<SttEvent> {
        let silent = Duration::from_secs_f64(self.silent_for as f64 / RATE as f64);
        let owed = Duration::from_secs_f64(END_WINDOW.0).saturating_sub(silent);
        let silence = vec![0.0; (TICK.as_secs_f64() * RATE as f64) as usize];
        self.pairing.silenced(now);
        let start = Instant::now();
        let failed = |events: &[SttEvent]| events.iter().any(|e| matches!(e, SttEvent::Failed(_)));
        let mut out = self.received(now);
        while !failed(&out)
            && start.elapsed() < limit
            && (start.elapsed() < owed || self.heard_at.is_some_and(|at| at.elapsed() < STOP_QUIET))
        {
            std::thread::sleep(TICK);
            self.audio(&silence);
            out.extend(self.received(now + start.elapsed().as_secs_f64()));
        }
        out.extend(self.pairing.finish());
        out
    }
}

impl Drop for Translation {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.stop();
        }
    }
}

/// Message de Gemini rapporté dans les sous-titres.
fn gemini_says(message: &str) -> String {
    format!("Gemini{}{message}", crate::i18n::colon())
}

#[cfg(test)]
mod tests {
    use voxbridge_gemini::reconnect::UNREACHABLE_AFTER;

    use super::*;

    fn closed(events: &[SttEvent]) -> Vec<(String, f64, f64)> {
        events
            .iter()
            .filter_map(|e| match e {
                SttEvent::Final {
                    text,
                    start: Some(s),
                    end: Some(e),
                    ..
                } => Some((text.clone(), *s, *e)),
                _ => None,
            })
            .collect()
    }

    fn feed(p: &mut Phrases, fragments: &[(&str, f64)]) -> Vec<SttEvent> {
        fragments
            .iter()
            .flat_map(|(f, at)| p.text(f, *at))
            .collect()
    }

    #[test]
    fn a_new_sentence_closes_the_previous_one() {
        let mut p = Phrases::default();
        // Réplique 22,1 → 29,3 s, traduite de 25 à 31 s (dialogue du 2026-10-20).
        p.speech(true, 22.1);
        let events = feed(
            &mut p,
            &[("Great.", 25.0), (" By the way, did you know?", 28.0)],
        );
        assert!(
            closed(&events).is_empty(),
            "« Great. » trop courte : gardée"
        );
        assert!(matches!(
            events.last(),
            Some(SttEvent::Partial { id: 0, text }) if text == "Great. By the way, did you know?"
        ));
        p.speech(false, 29.3);
        let events = p.text(" My son told me yesterday.", 31.0);
        // Début recalé sur la parole, fin estimée (aucune fin dans la fenêtre).
        assert_eq!(
            closed(&events),
            [("Great. By the way, did you know?".to_owned(), 22.1, 26.0)]
        );
        assert!(matches!(
            events.last(),
            Some(SttEvent::Partial { id: 1, .. })
        ));
        assert_eq!(p.tick(32.0), None, "silence trop court");
        // Fin de la réplique : fin de parole recalée ; début estimé.
        let last = p.tick(32.3).map(|e| closed(&[e]));
        assert_eq!(
            last,
            Some(vec![("My son told me yesterday.".to_owned(), 28.0, 29.3)])
        );
    }

    #[test]
    fn a_quick_translation_still_ends_on_the_speech_end() {
        // Essai du 2026-10-21 (réplique 11) : dernier mot traduit 0,86 s après
        // la fin de parole ; avec une fenêtre de 1 à 3 s, fin estimée 1,1 s
        // trop tôt (67,73 s) et réplique tenue pour non transcrite.
        let mut p = Phrases::default();
        p.speech(true, 66.4);
        feed(&mut p, &[("Do you know", 68.4)]);
        p.speech(false, 68.87);
        feed(&mut p, &[(" what that means exactly?", 69.73)]);
        let last = p.tick(70.93).map(|e| closed(&[e]));
        assert_eq!(
            last,
            Some(vec![(
                "Do you know what that means exactly?".to_owned(),
                66.4,
                68.87
            )])
        );
    }

    /// Le point d'un ordinal allemand : « Mai » continue la phrase.
    #[test]
    fn a_point_the_next_words_continue_does_not_close() {
        let mut p = Phrases::default();
        let events = feed(
            &mut p,
            &[("Wir treffen uns am 3.", 3.0), (" Mai in Berlin.", 4.0)],
        );
        assert!(!events.iter().any(|e| matches!(e, SttEvent::Final { .. })));
        assert!(matches!(
            p.finish(),
            Some(SttEvent::Final { text, .. }) if text == "Wir treffen uns am 3. Mai in Berlin."
        ));
    }

    #[test]
    fn numbers_and_lowercase_words_continue_the_sentence() {
        let mut p = Phrases::default();
        let events = feed(
            &mut p,
            &[
                ("Their provider guarantees 99.", 3.0),
                (" 99% availability.", 4.0),
                (" Does that represent", 5.0),
                ("I checked next week.", 6.0),
                (" and the client project", 7.0),
            ],
        );
        let texts: Vec<String> = closed(&events).into_iter().map(|c| c.0).collect();
        assert_eq!(
            texts,
            ["Their provider guarantees 99. 99% availability."],
            "{events:?}"
        );
    }

    #[test]
    fn without_final_punctuation_the_speaker_must_be_silent() {
        let mut p = Phrases::default();
        p.speech(true, 1.0);
        p.speech(false, 3.5);
        feed(&mut p, &[("and the client project", 4.5)]);
        assert_eq!(p.tick(6.0), None);
        let last = p.tick(6.5).map(|e| closed(&[e]));
        assert_eq!(
            last,
            Some(vec![("and the client project".to_owned(), 1.0, 3.5)])
        );
        p.speech(true, 7.0);
        feed(&mut p, &[("but", 9.0)]);
        assert_eq!(
            p.tick(12.0),
            None,
            "interlocuteur toujours en train de parler"
        );
        feed(&mut p, &[(" it works.", 12.5)]);
        assert_eq!(p.tick(14.0), None, "fin de phrase, mais il parle encore");
        assert!(p.tick(14.5).is_some());
        feed(&mut p, &[("but", 15.0)]);
        assert!(p.finish().is_some(), "arrêt : phrase en cours gardée");
        assert_eq!(p.finish(), None);
    }

    #[test]
    fn without_voice_detection_bounds_are_estimated_in_order() {
        let mut p = Phrases::default();
        let events = feed(&mut p, &[("Hello there.", 5.0), ("Again it works.", 5.5)]);
        assert_eq!(closed(&events), [("Hello there.".to_owned(), 2.0, 3.0)]);
        let (_, start, end) = closed(&[p.finish().unwrap()])[0].clone();
        assert_eq!((start, end), (3.0, 3.5), "pas avant la phrase précédente");
        let long = "word ".repeat(60);
        assert_eq!(closed(&p.text(&long, 8.0)).len(), 1, "coupée de force");
    }

    #[test]
    fn fragments_are_joined_with_one_space() {
        let mut t = String::new();
        for f in ["his other daughters'", "displeasure", " against", ","] {
            append(&mut t, f);
        }
        assert_eq!(t, "his other daughters' displeasure against,");
        let mut t = "tout l'".to_owned();
        append(&mut t, "argent, jusqu'");
        append(&mut t, "ici");
        assert_eq!(t, "tout l'argent, jusqu'ici");
        assert!(ends_sentence("Il a dit « oui. »"));
        assert!(ends_sentence("(Really?) "));
        assert!(ends_sentence("今日は。"));
        assert!(!ends_sentence("the sons of"));
        assert!(starts_sentence(" « Bonjour"));
        assert!(starts_sentence("今日"));
        assert!(!starts_sentence(" 99%"));
        assert!(!starts_sentence(" and"));
        // Chinois : les fragments se suivent sans espace.
        let mut t = String::from("今天");
        append(&mut t, "天气很好。");
        append(&mut t, "iPhone");
        assert_eq!(t, "今天天气很好。iPhone");
    }

    /// Un moteur qui ne fait que ce qu'on lui fait dire par le canal rendu.
    fn silent_engine() -> (Translation, mpsc::Sender<EngineEvent>) {
        let (input, _) = rtrb::RingBuffer::new(INPUT_RING);
        let (_, output) = rtrb::RingBuffer::new(OUTPUT_RING);
        let (tx, events) = mpsc::channel();
        let translation = Translation {
            session: None,
            input,
            output,
            events,
            pairing: Pairing::default(),
            reconnecting: false,
            unanswered: Unanswered::default(),
            mute: false,
            heard_at: None,
            silent_for: usize::MAX,
            quiet: 0,
            warned: false,
            diag: false,
        };
        (translation, tx)
    }

    fn said(text: &str) -> EngineEvent {
        EngineEvent::Transcript {
            side: Side::Incoming,
            kind: TranscriptKind::Translation,
            text: text.into(),
            lang: None,
        }
    }

    fn texts(events: &[SttEvent]) -> Vec<String> {
        closed(events).into_iter().map(|(text, ..)| text).collect()
    }

    /// Refus définitif juste après une phrase entendue, pas encore traduite :
    /// elle reste écrite, avec celle d'avant.
    #[test]
    fn what_was_heard_before_a_final_refusal_stays_written() {
        let heard = |text: &str| EngineEvent::Transcript {
            side: Side::Incoming,
            kind: TranscriptKind::Source,
            text: text.into(),
            lang: None,
        };
        let (mut t, tx) = silent_engine();
        let mut out = Vec::new();
        tx.send(heard("Bonjour à tous.")).unwrap();
        out.extend(t.poll(0.5));
        tx.send(said("Hello everyone.")).unwrap();
        for tenth in 10..45 {
            out.extend(t.poll(f64::from(tenth) / 10.0));
        }
        tx.send(heard(" On commence par le budget.")).unwrap();
        out.extend(t.poll(4.5));
        let refused = EngineEvent::Error {
            side: Side::Incoming,
            message: "clé refusée".into(),
            fatal: true,
        };
        tx.send(refused).unwrap();
        out.extend(t.poll(5.5));
        let original = out.iter().rev().find_map(|e| match e {
            SttEvent::Original { text, .. } => Some(text.as_str()),
            _ => None,
        });
        assert_eq!(original, Some("Bonjour à tous. On commence par le budget."));
        assert!(matches!(out.last(), Some(SttEvent::Failed(why)) if why == "clé refusée"));
    }

    #[test]
    fn connections_that_never_answer_are_mute() {
        let status = |status| EngineEvent::Status {
            side: Side::Incoming,
            status,
        };
        let (mut t, tx) = silent_engine();
        let unanswered = |attempt| {
            tx.send(status(EngineStatus::Ready)).unwrap();
            tx.send(status(EngineStatus::Reconnecting { attempt }))
                .unwrap();
        };
        tx.send(said("Hello there, my dear friends")).unwrap();
        for attempt in 1..MUTE_AFTER {
            unanswered(attempt);
        }
        assert!(texts(&t.poll(1.0)).is_empty());
        assert!(!t.mute());
        unanswered(MUTE_AFTER);
        // La phrase commencée est rendue avant que le relais prenne la suite.
        assert_eq!(texts(&t.poll(1.0)), ["Hello there, my dear friends"]);
        assert!(t.mute());
        // Une réponse : Gemini est revenu.
        tx.send(said("Again.")).unwrap();
        t.poll(2.0);
        assert!(!t.mute());
    }

    /// Parole déjà dans la langue d'arrivée, jamais traduite : écrite avec sa
    /// durée, le retard du texte retiré.
    #[test]
    fn speech_left_as_heard_keeps_its_bounds() {
        let mut p = Pairing::default();
        let fragments = [
            (11.0, "Nous pouvons reprendre la réunion"),
            (12.0, " de ce matin sur le budget"),
            (13.0, " et le calendrier."),
        ];
        for (at, text) in fragments {
            p.heard(text, at);
            assert!(closed(&p.tick(at)).is_empty());
        }
        let out: Vec<SttEvent> = (13..30).flat_map(|at| p.tick(at.into())).collect();
        let text = fragments.map(|(_, t)| t).concat();
        assert_eq!(closed(&out), [(text, 8.0, 11.0)]);
    }

    /// Réseau coupé : aucune connexion ne s'ouvre. Une minute de patience.
    #[test]
    fn an_unreachable_gemini_is_mute_after_a_minute() {
        let now = Instant::now();
        let mut lost = Unanswered::default();
        lost.ready();
        lost.answered();
        for (attempt, after) in (1..).zip([0, 1, 3, 7, 15, 31, 59]) {
            lost.lost(attempt, now + Duration::from_secs(after));
            assert!(!lost.mute());
        }
        lost.lost(8, now + UNREACHABLE_AFTER);
        assert!(lost.mute());
        lost.ready();
        assert!(!lost.mute());
    }

    /// Silence depuis longtemps à l'arrêt : le texte arrivé juste avant est
    /// quand même lu.
    #[test]
    fn text_already_here_is_kept_when_stopping_in_silence() {
        let (mut t, tx) = silent_engine();
        tx.send(said("Hello there, my dear friends.")).unwrap();
        let out = t.finish(10.0, Duration::ZERO);
        assert_eq!(texts(&out), ["Hello there, my dear friends."]);
    }

    /// Une écoute sans son depuis longtemps le dit une fois, puis son retour ;
    /// l'arrêt ne dit rien.
    #[test]
    fn a_long_silence_is_told_once_and_the_return_of_sound_too() {
        let notices = |out: Vec<SttEvent>| {
            out.into_iter()
                .filter_map(|e| match e {
                    SttEvent::Notice(n) => Some(n),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let lost = crate::i18n::tr!("subtitles_translated.no_sound_for_a_while");
        let back = crate::i18n::tr!("subtitles_translated.sound_is_back");
        let (mut translation, _tx) = silent_engine();
        let minute = vec![0.0; RATE * 60];
        for _ in 0..2 {
            for _ in 0..4 {
                translation.audio(&minute);
                assert!(notices(translation.poll(0.0)).is_empty());
            }
            translation.audio(&minute);
            assert_eq!(notices(translation.poll(0.0)), [lost]);
            translation.audio(&minute);
            assert!(notices(translation.poll(0.0)).is_empty());
            translation.audio(&[0.5; 160]);
            assert_eq!(notices(translation.poll(0.0)), [back]);
        }
        // Le seuil atteint pendant l'arrêt n'est plus dit.
        translation.audio(&vec![0.0; FORGOTTEN - 1]);
        assert!(notices(translation.finish(0.0, Duration::from_secs(1))).is_empty());
    }

    /// Arrêté juste après une phrase, la traduction qui arrive 2,6 s plus tard
    /// est écrite.
    #[test]
    fn what_is_still_being_translated_is_written_at_stop() {
        let (mut translation, tx) = silent_engine();
        translation.audio(&[0.5; RATE / 10]);
        let engine = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2600));
            tx.send(said("Bonjour à tous.")).unwrap();
            tx
        });
        let out = translation.finish(10.0, Duration::from_secs(20));
        drop(engine.join().unwrap());
        assert_eq!(texts(&out), ["Bonjour à tous."]);
    }

    /// Sans parole récente ni fragment, l'arrêt ne fait pas attendre.
    #[test]
    fn stopping_after_a_silence_does_not_wait() {
        let (mut translation, _tx) = silent_engine();
        translation.audio(&[0.0; RATE / 10]);
        let start = Instant::now();
        assert!(translation.finish(10.0, Duration::from_secs(20)).is_empty());
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
