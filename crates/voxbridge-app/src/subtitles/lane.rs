//! Voie de la Conversation : abonnée à une écoute ([`super::listening`]),
//! elle écrit ce qui est reconnu dans sa piste de la séance, avec les prises
//! de parole (Silero), les interlocuteurs et la traduction locale.
//!
//! Ses positions comptent les échantillons depuis son abonnement ; celles du
//! moteur, depuis son début dans l'écoute.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use voxbridge_core::config::{Lang, SpeakerEngine};
use voxbridge_core::speakers::{Assignment, Bridge, Clusters, Settled, Turns};
use voxbridge_core::stt::SttEvent;
use voxbridge_core::transcript::{Transcript, Voice};
use voxbridge_sherpa::asr::{self, AsrModel, Vad, VadEvent};
use voxbridge_sherpa::diarize::{Diarizer, Heard, Source};
use voxbridge_sherpa::speakers::VoicePrint;
use voxbridge_sherpa::stt::{LocalSubtitles, Voices};

use super::listening::{Notify, RATE, seconds};
use super::local_translation::{self, LocalTranslator};
use super::{Levels, SubtitleEvent, level_slot};
use crate::gpu;
use crate::i18n::tr;
use crate::listen_setup::installed;
use crate::seance::Writer;

/// Détection locale de la parole : fin après 0,3 s de silence (calcul
/// d'avance de l'assistant, spike S-i), longues prises de parole permises.
const SPEECH_SILENCE: f32 = 0.3;
/// Tour le plus long envoyé à Gemini (son texte n'arrive qu'à la fin du tour).
const SPEECH_MAX: f32 = 15.0;
/// Son ajouté après la fin d'un tour envoyé à Gemini : mots entiers.
const TURN_POST_ROLL: f64 = 0.2;
/// Plusieurs interlocuteurs : pause qui termine une phrase (et un tour) ;
/// à 0,3 s, des répliques serrées étaient mêlées (spike S-j : 73-84 % de
/// parole bien attribuée, contre 97-98 % à 0,15 s).
const SPEAKER_SILENCE: f32 = 0.15;
/// Son gardé après la fin d'un tour quand on coupe à 0,15 s : moins que la
/// pause, sinon le tour mord sur la réplique suivante (dont le début serait
/// perdu, comme « Oui, » en D4a).
const SPEAKER_POST_ROLL: f64 = SPEAKER_SILENCE as f64 / 2.0;
/// Son récent gardé pour l'empreinte d'une phrase (plus que la plus longue).
const VOICE_HISTORY: f32 = SPEECH_MAX + 5.0;
/// Suivi des voix : retard signalé (≈ 1 s attendu).
const VOICES_TOO_LATE: f64 = 10.0;
/// Attente des dernières voix à l'arrêt.
const VOICES_FINISH: Duration = Duration::from_secs(3);
/// Arrêt : attente des traductions locales en cours (0,2 s chacune).
const TRANSLATION_FINISH: Duration = Duration::from_secs(5);
/// Délai de détection d'un début de parole par Silero (parole minimale).
const SPEECH_DETECT_LAG: f64 = 0.25;

/// Ce qu'il faut pour ouvrir une voie.
pub(super) struct LaneSetup {
    pub voice: Voice,
    /// Langue entendue.
    pub lang: Lang,
    /// Sa piste dans la séance.
    pub writer: Writer,
    pub events: mpsc::Sender<SubtitleEvent>,
    pub notify: Notify,
    pub levels: Levels,
    /// Distinguer plusieurs voix (voie Interlocuteur, option).
    pub speakers: Option<SpeakerEngine>,
    pub speakers_gpu: bool,
    /// Traduite dans cette langue (sur cette machine avec un moteur local).
    pub translate: Option<Lang>,
}

/// Voie abonnée à une écoute.
pub(crate) struct Lane {
    voice: Voice,
    lang: Lang,
    writer: Writer,
    events: mpsc::Sender<SubtitleEvent>,
    notify: Notify,
    levels: Levels,
    translate: Option<Lang>,
    translator: Option<LocalTranslator>,
    /// À traduire, et personne pour le faire (Hy-MT3 absent, ou voie déjà
    /// dans la langue d'arrivée) : le texte du moteur local reste tel quel.
    as_heard: bool,
    split: Option<VoiceSplit>,
    /// Silero : prises de parole (et phrases, pour les empreintes).
    speech: Option<Vad>,
    post_roll: f64,
    /// Son récent (empreintes) et position de son début.
    history: VecDeque<f32>,
    history_start: usize,
    /// Échantillon de l'écoute où la voie commence.
    from: usize,
    /// Son entendu par la voie.
    fed: usize,
    /// Passage en cours : prises de parole (début ?, position), phrases
    /// terminées, empreintes, suivi des voix arrêté.
    marks: Vec<(bool, usize)>,
    phrases: Vec<Range<usize>>,
    printed: Vec<(Range<usize>, Vec<f32>)>,
    retired: Option<Bridge>,
}

impl Lane {
    /// Ouvre la voie : suivi des voix et Silero chargés ici, hors de l'écoute.
    pub(super) fn new(setup: LaneSetup) -> Self {
        let (voice, gpu) = (setup.voice, setup.speakers_gpu);
        let speakers = setup.speakers;
        let mut lane = Self::plain(setup);
        lane.split = speakers.and_then(|kind| {
            lane.voice_split(kind, gpu)
                .map_err(|e| lane.notice(tr!("subtitles_lane.speakers_not_told_apart")))
                .ok()
        });
        let telling = lane.split.is_some();
        lane.writer.lock().tell_apart(voice, telling);
        let silence = if telling {
            lane.post_roll = SPEAKER_POST_ROLL;
            SPEAKER_SILENCE
        } else {
            SPEECH_SILENCE
        };
        // Absent : l'écoute le dit.
        if let Ok(dir) = installed(AsrModel::Silero) {
            lane.speech = lane.detector(&dir, silence);
        }
        lane
    }

    /// Le détecteur de parole de `dir` ; illisible, la voie le dit.
    fn detector(&self, dir: &Path, silence: f32) -> Option<Vad> {
        Vad::load(&dir.join(asr::SILERO.0), silence, SPEECH_MAX)
            .map_err(|why| self.notice(why))
            .ok()
    }

    /// La voie marque les prises de parole.
    pub(super) fn hears_speech(&self) -> bool {
        self.speech.is_some()
    }

    /// Voie sans aucun modèle : ni prises de parole, ni voix distinguées.
    fn plain(setup: LaneSetup) -> Self {
        let LaneSetup {
            voice,
            lang,
            writer,
            events,
            notify,
            levels,
            translate,
            ..
        } = setup;
        Self {
            voice,
            lang,
            writer,
            events,
            notify,
            levels,
            translate,
            translator: None,
            as_heard: false,
            split: None,
            speech: None,
            post_roll: TURN_POST_ROLL,
            history: VecDeque::new(),
            history_start: 0,
            from: 0,
            fed: 0,
            marks: Vec::new(),
            phrases: Vec::new(),
            printed: Vec::new(),
            retired: None,
        }
    }

    pub(super) fn voice(&self) -> Voice {
        self.voice
    }

    pub(super) fn notify(&self) -> Notify {
        self.notify.clone()
    }

    pub(super) fn send(&self, event: SubtitleEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    pub(super) fn notice(&self, message: String) {
        self.send(SubtitleEvent::Notice {
            voice: self.voice,
            message,
        });
    }

    /// Un avis pendant l'arrêt.
    fn late(&self, message: String) {
        let voice = self.voice;
        self.send(SubtitleEvent::Late { voice, message });
    }

    /// Le texte est coupé là où la voix change (suivi des voix en continu).
    pub(super) fn by_voice(&self) -> bool {
        matches!(self.split, Some(VoiceSplit::Tracked { .. }))
    }

    /// Son gardé après la fin d'un tour envoyé à Gemini.
    pub(super) fn post_roll(&self) -> f64 {
        self.post_roll
    }

    /// Un moteur démarre (le premier, ou le relais) : un moteur local est
    /// traduit sur cette machine.
    pub(super) fn engine_started(&mut self, local: bool) {
        if local
            && self.translator.is_none()
            && let Some(target) = self.translate.clone()
        {
            self.translator = self.local_translator(&target);
        }
        self.as_heard = local && self.translate.is_some() && self.translator.is_none();
    }

    /// Texte du moteur, son propre original s'il n'est pas traduit.
    fn given(&self, events: Vec<SttEvent>) -> Vec<SttEvent> {
        if !self.as_heard {
            return events;
        }
        events
            .into_iter()
            .flat_map(SttEvent::untranslated)
            .collect()
    }

    /// Traduction sur cette machine ; rien si la voie parle déjà la langue
    /// d'arrivée, ou si elle est impossible (dit).
    fn local_translator(&self, target: &Lang) -> Option<LocalTranslator> {
        if self.lang.same_language(target) {
            return None;
        }
        let started =
            local_translation::missing(target).map_or_else(|| LocalTranslator::start(target), Err);
        match started {
            Ok(translator) => {
                self.notice(tr!("subtitles_lane.loading_local_translation").into());
                Some(translator)
            }
            Err(why) => {
                self.notice(tr!("subtitles_lane.subtitles_without_translation"));
                None
            }
        }
    }

    /// Distinction des interlocuteurs ; pour les empreintes, Silero découpe
    /// les phrases.
    fn voice_split(&self, engine: SpeakerEngine, gpu: bool) -> Result<VoiceSplit, String> {
        match engine {
            SpeakerEngine::Light => {
                installed(AsrModel::Silero)?;
                let prints = VoicePrint::load(&installed(AsrModel::Speakers)?)?;
                Ok(VoiceSplit::Prints(prints))
            }
            SpeakerEngine::Precise => {
                let file = installed(AsrModel::Diarizer)?.join(asr::DIARIZER.0);
                let diarizer = Diarizer::spawn(file, gpu::voices_compute(gpu), Source::Live)
                    .map_err(|e| e.to_string())?;
                // Sans TitaNet, les voix d'une relance sont nouvelles.
                let prints = installed(AsrModel::Speakers).ok().and_then(|dir| {
                    VoicePrint::load(&dir)
                        .map_err(|e| {
                            self.notice(tr!("subtitles_lane.voices_not_recognized_from_one_start"))
                        })
                        .ok()
                });
                Ok(VoiceSplit::Tracked {
                    diarizer,
                    turns: Turns::default(),
                    bridge: Bridge::new(prints.is_some()),
                    prints,
                    late: false,
                })
            }
        }
    }

    /// Abonnée à une écoute qui avait déjà entendu `at` échantillons.
    pub(super) fn joined(&mut self, at: usize) {
        self.from = at;
    }

    /// Crête du son reçu à ce passage.
    pub(super) fn level(&self, peak: f32) {
        self.levels[level_slot(self.voice)].store(peak.to_bits(), Ordering::Relaxed);
    }

    /// Début du flux de l'écoute sur l'horloge de la séance.
    pub(super) fn set_origin(&self, at: f64) {
        self.writer.lock().set_origin(self.voice, at);
    }

    /// Prises de parole de ce passage (positions de la voie).
    pub(super) fn marks(&self) -> &[(bool, usize)] {
        &self.marks
    }

    /// Un bloc de son : suivi des voix, historique, prises de parole.
    pub(super) fn hear(&mut self, block: &[f32]) {
        if let Some(split) = &self.split {
            self.history.extend(block);
            if let VoiceSplit::Tracked { diarizer, .. } = split {
                diarizer.audio(block);
            }
        }
        if let Some(vad) = self.speech.as_mut() {
            let (marks, phrases) = (&mut self.marks, &mut self.phrases);
            vad.accept(block, |_, events| {
                for event in events {
                    marks.push(match event {
                        VadEvent::Started(at) => {
                            (true, at.saturating_sub(seconds(SPEECH_DETECT_LAG)))
                        }
                        VadEvent::Segment(r) => {
                            phrases.push(r.clone());
                            (false, r.end)
                        }
                    });
                }
            });
        }
        self.fed += block.len();
    }

    /// Après les blocs d'un passage : nouvelles du suivi des voix, texte du
    /// moteur local (`pipeline`, commencé à `engine_from` dans l'écoute)
    /// coupé là où la voix change, empreintes des phrases terminées.
    pub(super) fn listen(
        &mut self,
        mut pipeline: Option<&mut LocalSubtitles>,
        engine_from: usize,
        out: &mut Vec<SttEvent>,
    ) {
        let mut notices = Vec::new();
        let mut lost = false;
        if let Some(VoiceSplit::Tracked {
            diarizer,
            turns,
            bridge,
            prints,
            late,
        }) = &mut self.split
        {
            let (new, messages, failed) = heard(diarizer.poll(), turns);
            bridge.listen(
                &new,
                turns.heard(),
                |r| recent(&self.history, self.history_start, r),
                |s| print_of(prints, s),
            );
            notices.extend(messages);
            lost = failed;
            if !*late && self.fed >= turns.heard() + seconds(VOICES_TOO_LATE) {
                *late = true;
                notices.push(tr!("subtitles_lane.voices_behind_the_speech").into());
            }
        }
        for message in notices {
            self.notice(message);
        }
        // Suivi des voix arrêté : ce qu'il a entendu est rattaché, puis
        // appris, avant qu'il s'en aille.
        if lost {
            if let Some(VoiceSplit::Tracked {
                mut bridge, prints, ..
            }) = self.split.take()
            {
                bridge.end(
                    |r| recent(&self.history, self.history_start, r),
                    |s| print_of(&prints, s),
                );
                self.retired = Some(bridge);
            }
            self.writer.lock().tell_apart(self.voice, false);
            if let Some(pipeline) = pipeline.as_deref_mut() {
                out.extend(pipeline.set_by_voice(false));
            }
        }
        if let Some(pipeline) = pipeline {
            out.extend(self.voices(engine_from, |v| {
                v.map(|v| pipeline.cut(v)).unwrap_or_default()
            }));
        }
        self.print_phrases();
        let keep = seconds(f64::from(VOICE_HISTORY));
        if self.history.len() > keep {
            let extra = self.history.len() - keep;
            self.history.drain(..extra);
            self.history_start += extra;
        }
    }

    /// Empreintes des phrases terminées, calculées hors de la séance
    /// (≈ 15 ms par phrase).
    fn print_phrases(&mut self) {
        let phrases = std::mem::take(&mut self.phrases);
        if let Some(VoiceSplit::Prints(prints)) = &self.split {
            for r in phrases {
                let samples = recent(&self.history, self.history_start, r.clone());
                if let Some(e) = prints.embed(&samples) {
                    self.printed.push((r, e));
                }
            }
        }
    }

    /// Écrit le passage dans la piste : prises de parole, voix, et le texte
    /// du moteur (traduit ici s'il le faut), arrivé à `at`. `origin` : début
    /// du flux de l'écoute sur l'horloge de la séance.
    pub(super) fn write(&mut self, mut out: Vec<SttEvent>, origin: f64, at: f64) {
        if let Some(translator) = &self.translator {
            translator.feed(std::mem::take(&mut out));
            out = translator.poll();
        }
        let out = self.given(out);
        let origin = self.origin(origin);
        let marks: Vec<(bool, f64)> = self
            .marks
            .drain(..)
            .map(|(started, at)| (started, origin + at as f64 / RATE as f64))
            .collect();
        let mut changed = !marks.is_empty();
        {
            let mut transcript = self.writer.lock();
            for (started, at) in marks {
                transcript.speech(self.voice, started, at);
            }
            let known = transcript.voices_mut(self.voice);
            let mut voices = match &mut self.split {
                Some(VoiceSplit::Tracked { bridge, .. }) => bridge.settle(known),
                Some(VoiceSplit::Prints(_)) => assign(known, std::mem::take(&mut self.printed)),
                None => Settled::default(),
            };
            if let Some(mut bridge) = self.retired.take() {
                voices.extend(bridge.settle(known));
                bridge.learn(known);
            }
            changed |= !voices.spans.is_empty() || !voices.same.is_empty();
            attribute(&mut transcript, self.voice, voices, origin);
            for event in out {
                if let SttEvent::Notice(message) = event {
                    let _ = self.events.send(SubtitleEvent::Notice {
                        voice: self.voice,
                        message,
                    });
                } else {
                    transcript.apply(self.voice, &event, at);
                    changed = true;
                }
            }
        }
        if changed {
            (self.notify)();
        }
    }

    /// Début du flux de la voie sur l'horloge de la séance.
    fn origin(&self, listening: f64) -> f64 {
        listening + self.from as f64 / RATE as f64
    }

    /// Arrêt, avant la fin du moteur : dernières voix entendues, rattachées
    /// puis apprises par la séance. La phrase que Silero n'a pas vue finir
    /// l'est ici.
    pub(super) fn close_voices(&mut self, origin: Option<f64>) {
        if matches!(self.split, Some(VoiceSplit::Prints(_)))
            && let Some(vad) = &mut self.speech
        {
            let ended = vad.flush().into_iter().filter_map(|event| match event {
                VadEvent::Segment(r) => Some(r),
                VadEvent::Started(_) => None,
            });
            self.phrases.extend(ended);
            self.print_phrases();
            if let Some(origin) = origin {
                let origin = self.origin(origin);
                let printed = std::mem::take(&mut self.printed);
                let mut transcript = self.writer.lock();
                let voices = assign(transcript.voices_mut(self.voice), printed);
                attribute(&mut transcript, self.voice, voices, origin);
            }
            return;
        }
        let mut bridge = None;
        if let Some(VoiceSplit::Tracked {
            diarizer,
            turns,
            bridge: tracked,
            prints,
            ..
        }) = &mut self.split
        {
            let new = heard(diarizer.finish(VOICES_FINISH), turns).0;
            let audio = |r| recent(&self.history, self.history_start, r);
            tracked.listen(&new, turns.heard(), audio, |s| print_of(prints, s));
            tracked.end(audio, |s| print_of(prints, s));
            bridge = Some(std::mem::take(tracked));
        }
        if let (Some(origin), Some(mut bridge)) = (origin, bridge) {
            let origin = self.origin(origin);
            let mut transcript = self.writer.lock();
            let voices = bridge.settle(transcript.voices_mut(self.voice));
            attribute(&mut transcript, self.voice, voices, origin);
            bridge.learn(transcript.voices_mut(self.voice));
        }
    }

    /// Coupes par voix du moteur local commencé à `engine_from`, s'il y a un
    /// suivi des voix ; sinon `then(None)`.
    pub(super) fn voices<T>(
        &self,
        engine_from: usize,
        then: impl FnOnce(Option<&Voices>) -> T,
    ) -> T {
        match &self.split {
            Some(VoiceSplit::Tracked { turns, .. }) => {
                let offset = engine_from as i64 - self.from as i64;
                tracked_voices(turns, offset, |v| then(Some(v)))
            }
            _ => then(None),
        }
    }

    /// Départ d'une écoute qui continue sans elle : dernières voix, puis
    /// ses dernières phrases (`last`) et les traductions en cours, arrivées
    /// à `at` (hors de l'écoute, qui n'attend pas). `origin` : début du flux
    /// de l'écoute.
    pub(super) fn close(mut self, origin: Option<f64>, last: Vec<SttEvent>, at: f64) {
        self.close_voices(origin);
        self.write_last(last, at);
    }

    /// Arrêt, après la fin du moteur : dernière phrase traduite (attendue),
    /// arrivée à `at`.
    pub(super) fn write_last(mut self, mut last: Vec<SttEvent>, at: f64) {
        // Une phrase arrivée après une coupure ou une reconnexion ne manque pas :
        // rien à en dire.
        let arrived = last
            .iter()
            .rposition(|e| matches!(e, SttEvent::Final { .. }));
        for event in &last[arrived.unwrap_or(0)..] {
            if let SttEvent::Notice(message) = event {
                self.late(message.clone());
            }
        }
        last.retain(|e| !matches!(e, SttEvent::Notice(_)));
        let last = match self.translator.take() {
            Some(translator) => {
                translator.feed(last);
                let failed = translator.failure();
                let was_fine = failed.get().is_none();
                let done = translator.finish(TRANSLATION_FINISH);
                // Panne apparue à l'arrêt : des phrases restent dans leur langue.
                if was_fine && let Some(why) = failed.get() {
                    self.late(tr!(
                        "subtitles_local_translation.local_translation_sentence_left_as_is"
                    ));
                }
                done.into_iter()
                    .filter(|e| {
                        matches!(
                            e,
                            SttEvent::Partial { .. }
                                | SttEvent::Final { .. }
                                | SttEvent::Original { .. }
                        )
                    })
                    .collect()
            }
            None => self.given(last),
        };
        if !last.is_empty() {
            let mut transcript = self.writer.lock();
            for event in last {
                transcript.apply(self.voice, &event, at);
            }
        }
    }
}

/// Distinction des interlocuteurs ; les voix sont celles de la séance.
enum VoiceSplit {
    /// Une empreinte par phrase de Silero.
    Prints(VoicePrint),
    /// Voix suivies en continu, rattachées à celles de la séance par leur
    /// empreinte (`prints`, si TitaNet est là) ; retard signalé une seule
    /// fois.
    Tracked {
        diarizer: Diarizer,
        turns: Turns,
        bridge: Bridge,
        prints: Option<VoicePrint>,
        late: bool,
    },
}

/// Voix suivies (`turns`, positions de la voie), vues du moteur local dont
/// la position 0 est la position `offset` de la voie : négative quand le
/// moteur écoutait avant que la voie s'abonne (ce qui précède la voie n'a
/// pas de voix connue, il va au premier morceau).
fn tracked_voices<T>(turns: &Turns, offset: i64, then: impl FnOnce(&Voices) -> T) -> T {
    let to_lane = |p: usize| (p as i64 + offset).max(0) as usize;
    let to_engine = |p: usize| (p as i64 - offset).max(0) as usize;
    then(&Voices {
        heard: to_engine(turns.heard()),
        cut: &|range| {
            let mut cuts: Vec<Range<usize>> = turns
                .cut(to_lane(range.start)..to_lane(range.end))
                .into_iter()
                .map(|r| to_engine(r.start)..to_engine(r.end))
                .collect();
            if let Some(first) = cuts.first_mut() {
                first.start = range.start;
            }
            if let Some(last) = cuts.last_mut() {
                last.end = range.end;
            }
            cuts
        },
    })
}

/// Parole attribuée (échantillons de la voie).
pub(crate) type Attributed = Vec<(Range<usize>, Assignment)>;

/// Son récent de la voie (`history`, dont le premier échantillon est
/// `start`) sur `range` ; ce qui n'y est plus manque.
fn recent(history: &VecDeque<f32>, start: usize, range: Range<usize>) -> Vec<f32> {
    let from = range.start.max(start) - start;
    let to = range.end.min(start + history.len()).saturating_sub(start);
    if to <= from {
        return Vec::new();
    }
    history.range(from..to).copied().collect()
}

/// Empreinte d'un son, si TitaNet est là.
pub(crate) fn print_of(prints: &Option<VoicePrint>, samples: &[f32]) -> Option<Vec<f32>> {
    prints.as_ref().and_then(|p| p.embed(samples))
}

/// Nouvelles du suivi des voix : parole attribuée, message, et panne.
pub(crate) fn heard(news: Vec<Heard>, turns: &mut Turns) -> (Attributed, Vec<String>, bool) {
    let (mut voices, mut notices, mut failed) = (Vec::new(), Vec::new(), false);
    for news in news {
        match news {
            Heard::Voices { spans, upto } => voices.extend(turns.update(&spans, upto)),
            Heard::Notice(message) => notices.push(message),
            Heard::Failed(e) => {
                notices.push(tr!(
                    "subtitles_lane.speaker_tracking_stopped_speakers_not_told"
                ));
                failed = true;
            }
        }
    }
    (voices, notices, failed)
}

/// Voix de la séance (`known`) de chaque phrase et son empreinte.
pub(crate) fn assign(known: &mut Clusters, printed: Vec<(Range<usize>, Vec<f32>)>) -> Settled {
    let spans = printed
        .into_iter()
        .map(|(r, e)| {
            let at = known.assign(&e, r.len() as f64 / RATE as f64);
            (r, at)
        })
        .collect();
    Settled {
        spans,
        same: Vec::new(),
    }
}

/// Voix de la parole (échantillons de la voie, dont le flux commence à
/// `origin`), écrites dans la piste.
pub(crate) fn attribute(transcript: &mut Transcript, voice: Voice, voices: Settled, origin: f64) {
    let clock = |at: usize| origin + at as f64 / RATE as f64;
    for (r, at) in voices.spans {
        transcript.speaker_span(voice, clock(r.start), clock(r.end), at.cluster);
        if at.confirmed_now {
            transcript.confirm_speaker(voice, at.cluster);
        }
    }
    for (from, into) in voices.same {
        transcript.same_speaker(voice, from, into);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use voxbridge_core::sync::LockExt as _;
    use voxbridge_core::transcript::Entry;
    use voxbridge_sherpa::diarize::Compute;

    use super::*;
    use crate::seance::{Access, Seance};

    const S: usize = RATE;

    /// Voie « Interlocuteur » de la séance `access`, sans aucun modèle ; ce
    /// qu'elle dit à sa page, et combien de fois elle demande à se redessiner.
    pub(in crate::subtitles) fn plain_lane(
        access: &Access,
        translate: Option<&str>,
    ) -> (Lane, mpsc::Receiver<SubtitleEvent>, Arc<AtomicUsize>) {
        let (events, said) = mpsc::channel();
        let redrawn = Arc::<AtomicUsize>::default();
        let count = redrawn.clone();
        let lane = Lane::plain(LaneSetup {
            voice: Voice::Them,
            lang: Lang::new("fr"),
            writer: access.writer(Voice::Them, translate.is_some()),
            events,
            notify: Arc::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
            }),
            levels: Levels::default(),
            speakers: None,
            speakers_gpu: false,
            translate: translate.map(Lang::new),
        });
        (lane, said, redrawn)
    }

    pub(in crate::subtitles) fn fin(id: u64, text: &str, start: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(start + 1.0),
            provisional: false,
        }
    }

    /// Phrases écrites dans la séance.
    pub(in crate::subtitles) fn written(access: &Access) -> Vec<Entry> {
        access.transcript().locked().entries().to_vec()
    }

    fn original(id: u64, text: &str) -> SttEvent {
        SttEvent::Original {
            id,
            text: text.into(),
        }
    }

    /// Détecteur de parole abîmé : la voie le dit, et ne promet aucune marque
    /// (Gemini, qui les attendrait, n'écrirait jamais rien).
    #[test]
    fn a_damaged_speech_detector_is_said() {
        let access = Seance::default().access();
        let (mut lane, said, _) = plain_lane(&access, None);
        let dir = std::env::temp_dir().join(format!("voxbridge-vad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(asr::SILERO.0), "pas un modèle\n".repeat(100)).unwrap();
        lane.speech = lane.detector(&dir, SPEECH_SILENCE);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!lane.hears_speech());
        assert!(matches!(said.try_recv(), Ok(SubtitleEvent::Notice { .. })));
    }

    /// Une voie arrivée en cours d'écoute : tout est ramené à l'horloge de la
    /// séance ; un message va à la page, pas dans le texte ; un passage sans
    /// rien de neuf ne redessine rien.
    #[test]
    fn a_pass_is_written_on_the_session_clock() {
        let access = Seance::default().access();
        let (mut lane, said, redrawn) = plain_lane(&access, None);
        lane.joined(2 * S);
        lane.set_origin(10.0);
        lane.marks = vec![(true, S), (false, 3 * S)];
        let heard = vec![fin(0, "Bonjour.", 3.0), SttEvent::Notice("coupé".into())];
        lane.write(heard, 10.0, 16.0);
        let entry = &written(&access)[0];
        assert_eq!((entry.text.as_str(), entry.start), ("Bonjour.", Some(13.0)));
        assert_eq!(entry.arrived, 16.0);
        let transcript = access.transcript();
        assert_eq!(transcript.locked().speech_ends(Voice::Them), [15.0]);
        assert!(matches!(
            &said.try_iter().collect::<Vec<_>>()[..],
            [SubtitleEvent::Notice { message, .. }] if message == "coupé"
        ));
        assert_eq!(redrawn.load(Ordering::Relaxed), 1);
        lane.write(Vec::new(), 10.0, 17.0);
        assert_eq!(redrawn.load(Ordering::Relaxed), 1);
    }

    /// Déjà dans la langue d'arrivée : le texte du moteur local est aussi son
    /// original ; celui de Gemini, qui traduit lui-même, est laissé.
    #[test]
    fn a_text_nobody_translates_is_its_own_original() {
        let access = Seance::default().access();
        let (mut lane, said, _) = plain_lane(&access, Some("fr-CA"));
        lane.engine_started(true);
        lane.write(vec![fin(0, "Bonjour.", 0.0)], 0.0, 1.0);
        lane.engine_started(false);
        lane.write(vec![fin(1, "À demain.", 2.0)], 0.0, 3.0);
        let originals: Vec<_> = written(&access).into_iter().map(|e| e.original).collect();
        assert_eq!(originals, [Some("Bonjour.".to_owned()), None]);
        assert!(said.try_recv().is_err(), "rien à dire");
    }

    /// Traduite ici : seule la traduction s'écrit, et à l'arrêt la dernière
    /// phrase aussi ; celle que personne n'a traduite reste, et c'est dit.
    #[test]
    fn a_translated_lane_writes_every_sentence_up_to_the_last() {
        let access = Seance::default().access();
        let (mut lane, said, _) = plain_lane(&access, Some("fr"));
        let (translator, given, answer) = LocalTranslator::detached();
        lane.translator = Some(translator);
        lane.engine_started(true);
        lane.write(vec![fin(0, "Hello.", 0.0)], 0.0, 1.0);
        assert_eq!(
            given.try_iter().collect::<Vec<_>>(),
            [fin(0, "Hello.", 0.0)]
        );
        assert!(written(&access).is_empty());
        let translated = |id, text: &str, from: &str| [fin(id, text, 0.0), original(id, from)];
        for event in translated(0, "Bonjour.", "Hello.") {
            answer.send(event).unwrap();
        }
        lane.write(Vec::new(), 0.0, 2.0);
        // Une traduction en cours n'est pas son propre original.
        let started = SttEvent::Partial {
            id: 1,
            text: "À".into(),
        };
        answer.send(started).unwrap();
        lane.write(Vec::new(), 0.0, 3.0);
        let transcript = access.transcript();
        assert_eq!(transcript.locked().original_partial(Voice::Them), None);
        for event in translated(1, "À demain.", "See you tomorrow.") {
            answer.send(event).unwrap();
        }
        drop(answer);
        let last = vec![fin(1, "See you tomorrow.", 2.0), fin(2, "Bye.", 3.0)];
        lane.close(Some(0.0), last, 4.0);
        let pairs: Vec<_> = written(&access)
            .into_iter()
            .map(|e| (e.text, e.original.unwrap_or_default()))
            .collect();
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            pairs,
            [
                pair("Bonjour.", "Hello."),
                pair("À demain.", "See you tomorrow."),
                pair("Bye.", "Bye.")
            ]
        );
        let said: Vec<_> = said.try_iter().collect();
        assert!(
            matches!(&said[..], [SubtitleEvent::Late { .. }]),
            "{said:?}"
        );
    }

    /// Le moteur part sans confirmer une phrase, puis le traducteur sans la
    /// rendre : elle reste telle qu'entendue, définitive.
    #[test]
    fn a_sentence_lost_on_its_way_to_the_translation_is_definitive() {
        let access = Seance::default().access();
        let (mut lane, _said, _) = plain_lane(&access, Some("fr"));
        let (translator, _given, answer) = LocalTranslator::detached();
        lane.translator = Some(translator);
        lane.engine_started(true);
        let heard = SttEvent::Final {
            id: 0,
            text: "Hello.".into(),
            start: Some(0.0),
            end: Some(1.0),
            provisional: true,
        };
        let settled = heard.confirmed();
        lane.write(vec![heard], 0.0, 1.0);
        lane.write(settled.into_iter().collect(), 0.0, 1.0);
        drop(answer);
        lane.close(Some(0.0), Vec::new(), 2.0);
        let entries: Vec<_> = written(&access)
            .into_iter()
            .map(|e| (e.text, e.original, e.provisional))
            .collect();
        let hello = || "Hello.".to_owned();
        assert_eq!(entries, [(hello(), Some(hello()), false)]);
    }

    /// Le suivi des voix s'arrête en route : dit une fois, et la suite
    /// s'écrit sans voix.
    #[test]
    fn a_lost_voice_tracking_is_said_and_the_text_goes_on() {
        let access = Seance::default().access();
        let (mut lane, said, _) = plain_lane(&access, None);
        let file = PathBuf::from("/nonexistent/voix.gguf");
        lane.split = Some(VoiceSplit::Tracked {
            diarizer: Diarizer::spawn(file, Compute::Processor, Source::Live).unwrap(),
            turns: Turns::default(),
            bridge: Bridge::new(false),
            prints: None,
            late: false,
        });
        lane.writer.lock().tell_apart(Voice::Them, true);
        lane.write(vec![fin(0, "Avant.", 0.0)], 0.0, 1.0);
        let limit = Instant::now() + Duration::from_secs(20);
        while lane.by_voice() {
            assert!(Instant::now() < limit, "suivi toujours là");
            std::thread::sleep(Duration::from_millis(5));
            lane.hear(&[0.0; RATE / 10]);
            lane.listen(None, 0, &mut Vec::new());
        }
        lane.write(vec![fin(1, "Après.", 1.0)], 0.0, 2.0);
        let told: Vec<_> = written(&access).iter().map(|e| e.told).collect();
        assert_eq!(told, [true, false]);
        let said: Vec<_> = said.try_iter().collect();
        assert!(
            matches!(&said[..], [SubtitleEvent::Notice { .. }]),
            "{said:?}"
        );
    }

    /// Voie qui entend la voix 0 pendant 3 s, puis la voix 1.
    fn two_voices() -> Turns {
        let mut turns = Turns::default();
        turns.update(&[(0..3 * S, 0), (3 * S..6 * S, 1)], 6 * S);
        turns
    }

    #[test]
    fn a_lane_that_joins_a_running_engine_sees_its_positions_shifted() {
        let turns = two_voices();
        // Moteur commencé 10 s avant la voie : la voie entend jusqu'à 16 s
        // du moteur, la voix change à 13 s.
        tracked_voices(&turns, -10 * S as i64, |v| {
            assert_eq!(v.heard, 16 * S);
            assert_eq!((v.cut)(&(11 * S..16 * S)), [11 * S..13 * S, 13 * S..16 * S]);
            // Commencée avant la voie : son début va au premier morceau.
            assert_eq!((v.cut)(&(8 * S..16 * S)), [8 * S..13 * S, 13 * S..16 * S]);
            // Toute d'avant : un seul morceau.
            let before = 2 * S..6 * S;
            assert_eq!((v.cut)(&before), std::slice::from_ref(&before));
        });
    }

    #[test]
    fn a_relay_engine_started_after_the_lane_sees_its_own_positions() {
        let turns = two_voices();
        // Relais commencé 2 s après la voie : la voix change à 1 s de lui.
        tracked_voices(&turns, 2 * S as i64, |v| {
            assert_eq!(v.heard, 4 * S);
            assert_eq!((v.cut)(&(0..4 * S)), [0..S, S..4 * S]);
        });
    }
}
