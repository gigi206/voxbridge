//! Analyse d'un son enregistré, ou de tout fichier audio ou vidéo : découpe en
//! phrases, voix distinguées sur le fichier entier, transcription phrase par
//! phrase, traduction au besoin. Tout s'écrit dans une séance, dans l'ordre du
//! temps : le résumé, les questions et l'enregistrement du texte y marchent
//! comme après une conversation.

pub(crate) mod cli;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use voxbridge_core::config::{Lang, SpeakerEngine};
use voxbridge_core::speakers::{Settled, Turns};
use voxbridge_core::stt::{STT_RATE, SttEvent};
use voxbridge_core::transcript::{Transcript, Voice, clock};
use voxbridge_media::ReadError;
use voxbridge_sherpa::asr::{self, AsrModel, VadEvent};
use voxbridge_sherpa::diarize::{Diarizer, Source};
use voxbridge_sherpa::speakers::VoicePrint;
use voxbridge_sherpa::stt as local;

use crate::dictation::listeners::{Batch, Listener, Relays};
use crate::dictation::local::{LocalEngine, surroundings};
use crate::files::name_of;
use crate::gpu;
use crate::i18n::{colon, io_reason, tr};
use crate::listen_setup::{installed, language};
use crate::seance::{SharedTranscript, lock_transcript};
use crate::subtitles::lane::{assign, attribute, heard, print_of};
use crate::subtitles::local_translation::{LocalTranslator, long_wait};

/// Lots de suite non transcrits avant d'abandonner (service en panne).
const GIVE_UP: usize = 3;
/// Le suivi précis des voix lit tout le fichier ; au plus ce temps, plus
/// [`SPEAKERS_PER_SOUND`] fois la durée du son.
const SPEAKERS_LIMIT: Duration = Duration::from_secs(600);
/// Bien plus que le suivi ne prend, même sur le processeur : de la marge pour
/// une machine lente.
const SPEAKERS_PER_SOUND: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Speakers {
    pub engine: SpeakerEngine,
    pub gpu: bool,
}

/// Un son à analyser.
pub(crate) enum Sound {
    File(PathBuf),
    /// Une prise au micro (mono, 16 kHz), partagée avec qui la relancera.
    Take(Arc<Vec<f32>>),
}

/// Ce qu'on demande d'analyser.
pub(crate) struct Job {
    /// Chaque son et qui y parle.
    pub sounds: Vec<(Sound, Voice)>,
    pub listener: Listener,
    /// Écoutes de secours, dans l'ordre où elles prennent la main.
    pub backups: Vec<Listener>,
    pub language: Lang,
    /// Distinguer les interlocuteurs (jamais pour « Moi »).
    pub speakers: Option<Speakers>,
    /// Traduire vers cette langue (Hy-MT3).
    pub translate: Option<Lang>,
}

impl Job {
    /// Modèles demandés, quelle que soit l'écoute : la coupe en phrases, et ce
    /// qui distingue les voix des autres.
    fn models(&self) -> Vec<AsrModel> {
        let them = self.sounds.iter().any(|(_, voice)| *voice == Voice::Them);
        let speakers = self.speakers.filter(|_| them).map(|s| match s.engine {
            SpeakerEngine::Precise => AsrModel::Diarizer,
            SpeakerEngine::Light => AsrModel::Speakers,
        });
        std::iter::once(AsrModel::Silero).chain(speakers).collect()
    }

    /// Un de ces modèles manque : à dire avant de lire des heures de son.
    pub(crate) fn ready(&self) -> Result<(), String> {
        self.models()
            .into_iter()
            .try_for_each(|model| installed(model).map(drop))
    }
}

/// Où en est l'analyse.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Progress {
    /// Fichier en lecture, et la part lue quand sa durée est connue.
    Reading {
        name: String,
        part: Option<f32>,
    },
    Speakers,
    Loading,
    Transcribing {
        done: usize,
        total: usize,
    },
    Translating,
    /// Un incident qui n'arrête rien.
    Notice(String),
}

/// Un fichier lu : son et phrases.
struct Read {
    voice: Voice,
    samples: Vec<f32>,
    phrases: Vec<Range<usize>>,
}

/// Pourquoi le son d'un fichier ne se lit pas, dans la langue en service ; les
/// causes rares gardent le texte du décodeur.
fn read_error(e: &ReadError) -> String {
    match e {
        ReadError::Open(e) => io_reason(e),
        ReadError::Unsupported(why) => tr!("analysis.format_not_recognized"),
        ReadError::Codec(why) => {
            eprintln!("son illisible : {why}");
            tr!("analysis.sound_format_not_read").to_owned()
        }
        ReadError::Unknown => tr!("analysis.no_known_audio_track").to_owned(),
        ReadError::NoAudio => tr!("analysis.no_audio_track").to_owned(),
        ReadError::RateChanged => tr!("analysis.sample_rate_changes").to_owned(),
        ReadError::BadRate(rate) => tr!("common.impossible_sample_rate"),
        ReadError::TooLong(hours) => tr!("analysis.more_than_hours_of_sound"),
        ReadError::Decode(why) => why.clone(),
    }
}

/// Son donné d'un coup à la découpe en phrases : de quoi s'arrêter entre deux.
const CUT_BLOCK: usize = 10 * STT_RATE as usize;

/// Phrases de `samples` (Silero, réglé comme les sous-titres) : bornes en
/// échantillons ; aucune une fois `cancelled`.
fn phrases(samples: &[f32], cancelled: &dyn Fn() -> bool) -> Result<Vec<Range<usize>>, String> {
    let silero = installed(AsrModel::Silero)?.join(asr::SILERO.0);
    let mut vad = local::subtitle_vad(&silero)?;
    let mut out = Vec::new();
    let mut keep = |events: &[VadEvent]| {
        for event in events {
            if let VadEvent::Segment(r) = event {
                out.push(r.clone());
            }
        }
    };
    for block in samples.chunks(CUT_BLOCK) {
        if cancelled() {
            return Ok(Vec::new());
        }
        vad.accept(block, |_, events| keep(events));
    }
    keep(&vad.flush());
    let end = samples.len();
    Ok(out
        .into_iter()
        .map(|r| r.start.min(end)..r.end.min(end))
        .filter(|r| !r.is_empty())
        .collect())
}

/// Phrases d'un son, chaque prise (`starts` : leurs débuts) découpée pour
/// elle-même : elle donne le même texte seule ou à la suite d'une autre.
fn phrases_by_take(
    samples: &[f32],
    starts: &[usize],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Range<usize>>, String> {
    let mut out = Vec::new();
    for take in stretches(starts, samples.len()) {
        let from = take.start;
        let found = phrases(&samples[take], cancelled)?;
        out.extend(found.into_iter().map(|r| from + r.start..from + r.end));
    }
    Ok(out)
}

/// Part de chaque prise dans un son de `len` échantillons ; sans celles où il
/// ne contient rien.
fn stretches(starts: &[usize], len: usize) -> Vec<Range<usize>> {
    let ends = starts.iter().skip(1).copied().chain([len]);
    starts
        .iter()
        .zip(ends)
        .map(|(&from, to)| from.min(len)..to.min(len))
        .filter(|r| !r.is_empty())
        .collect()
}

fn seconds(sample: usize) -> f64 {
    sample as f64 / f64::from(STT_RATE)
}

/// Temps laissé au suivi des voix pour un son de `samples` échantillons.
fn speakers_limit(samples: usize) -> Duration {
    SPEAKERS_LIMIT + SPEAKERS_PER_SOUND * Duration::from_secs_f64(seconds(samples))
}

/// Début de la prise dont vient ce fichier, si c'est un enregistrement.
fn take_of(path: &Path) -> Option<String> {
    crate::record::recorded(&name_of(path)).map(|r| r.started)
}

/// Des enregistrements de plusieurs prises, et rien d'autre : ils se suivent
/// au lieu de commencer ensemble.
pub(crate) fn several_takes<'a>(files: impl Iterator<Item = &'a Path>) -> bool {
    let takes: Option<BTreeSet<String>> = files.map(take_of).collect();
    takes.is_some_and(|takes| takes.len() > 1)
}

/// Met bout à bout les prises qui se suivent (`takes`, une par son), séparées
/// par assez de silence pour ne jamais être lues d'un seul flux. Le son d'une prise prolonge celui de la même
/// voix, s'il y en a un. Rend aussi où commence chaque prise.
fn line_up(
    takes: &[String],
    sounds: Vec<(Voice, Vec<f32>)>,
) -> (Vec<(Voice, Vec<f32>)>, Vec<usize>) {
    let mut by_take: BTreeMap<&String, Vec<(Voice, Vec<f32>)>> = BTreeMap::new();
    for (take, sound) in takes.iter().zip(sounds) {
        by_take.entry(take).or_default().push(sound);
    }
    let mut out: Vec<(Voice, Vec<f32>)> = Vec::new();
    let mut starts = Vec::new();
    let mut from = 0;
    for sounds in by_take.into_values() {
        starts.push(from);
        let mut free: Vec<usize> = (0..out.len()).collect();
        for (voice, samples) in sounds {
            let same = free.iter().position(|&i| out[i].0 == voice);
            let at = match same {
                Some(i) => free.remove(i),
                None => {
                    out.push((voice, Vec::new()));
                    out.len() - 1
                }
            };
            let sound = &mut out[at].1;
            sound.resize(from, 0.0);
            sound.extend(samples);
        }
        let longest = out.iter().map(|(_, s)| s.len()).max().unwrap_or(0);
        from = longest + local::GROUP_PAUSE;
    }
    (out, starts)
}

/// Réunit en un les sons de `voice`, qui commencent ensemble.
fn mix(sounds: &mut Vec<(Voice, Vec<f32>)>, voice: Voice) {
    let Some(first) = sounds.iter().position(|(v, _)| *v == voice) else {
        return;
    };
    let mut i = first + 1;
    while i < sounds.len() {
        if sounds[i].0 != voice {
            i += 1;
            continue;
        }
        let (_, other) = sounds.remove(i);
        let sum = &mut sounds[first].1;
        if sum.len() < other.len() {
            sum.resize(other.len(), 0.0);
        }
        for (s, o) in sum.iter_mut().zip(&other) {
            *s = (*s + o).clamp(-1.0, 1.0);
        }
    }
}

/// Voix du fichier : plages attribuées à la séance, et phrases coupées là où
/// la voix change.
fn tell_apart(
    read: &mut Read,
    speakers: Speakers,
    transcript: &SharedTranscript,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<(), String> {
    lock_transcript(transcript).tell_apart(read.voice, true);
    match speakers.engine {
        SpeakerEngine::Precise => {
            let file = installed(AsrModel::Diarizer)?.join(asr::DIARIZER.0);
            let compute = gpu::voices_compute(speakers.gpu);
            let mut diarizer =
                Diarizer::spawn(file, compute, Source::Recording).map_err(|e| e.to_string())?;
            for block in read.samples.chunks(STT_RATE as usize) {
                diarizer.audio(block);
            }
            let mut turns = Turns::default();
            let cancelled = || cancel.load(Ordering::Relaxed);
            let limit = speakers_limit(read.samples.len());
            let (news, whole) = diarizer.finish_unless(limit, cancelled);
            if cancelled() {
                return Ok(());
            }
            if !whole {
                report(Progress::Notice(
                    tr!("analyze.speakers_not_followed_to_the_end").into(),
                ));
            }
            let (spans, notices, _) = heard(news, &mut turns);
            notices
                .into_iter()
                .for_each(|n| report(Progress::Notice(n)));
            let voices = Settled {
                spans,
                same: Vec::new(),
            };
            attribute(&mut lock_transcript(transcript), read.voice, voices, 0.0);
            read.phrases = read
                .phrases
                .drain(..)
                .flat_map(|r| {
                    let cuts = turns.cut(r.clone());
                    if cuts.is_empty() { vec![r] } else { cuts }
                })
                .collect();
        }
        SpeakerEngine::Light => {
            let dir = installed(AsrModel::Speakers)?;
            let prints = match VoicePrint::load(&dir) {
                Ok(prints) => Some(prints),
                // Modèle abîmé : le texte reste possible, sans qui parle.
                Err(e) => {
                    let why = tr!("subtitles_lane.speakers_not_told_apart");
                    report(Progress::Notice(why));
                    return Ok(());
                }
            };
            let printed = read
                .phrases
                .iter()
                .take_while(|_| !cancel.load(Ordering::Relaxed))
                .filter_map(|r| {
                    let print = print_of(&prints, &read.samples[r.clone()])?;
                    Some((r.clone(), print))
                })
                .collect();
            let mut transcript = lock_transcript(transcript);
            let voices = assign(transcript.voices_mut(read.voice), printed);
            attribute(&mut transcript, read.voice, voices, 0.0);
        }
    }
    Ok(())
}

/// L'écoute choisie et ses secours. Après [`GIVE_UP`] échecs de suite, le
/// choix n'est plus essayé : les secours gardent la main.
struct Ears {
    chosen: Result<Batch, String>,
    relays: Relays,
    /// Échecs de suite du choix.
    down: usize,
    /// Avis de relais déjà donnés.
    said: HashSet<String>,
}

impl Ears {
    fn load(job: &Job) -> Result<Self, String> {
        let chosen = Batch::load(&job.listener).and_then(Batch::ready);
        if let Err(why) = &chosen
            && job.backups.is_empty()
        {
            return Err(why.clone());
        }
        Ok(Self {
            chosen,
            relays: Relays::new(job.backups.clone()),
            down: 0,
            said: HashSet::new(),
        })
    }

    fn groups(&self, phrases: &[Range<usize>]) -> Vec<Range<usize>> {
        match &self.chosen {
            Ok(engine) => engine.groups(phrases),
            Err(_) => (0..phrases.len()).map(|i| i..i + 1).collect(),
        }
    }

    /// Texte de chaque phrase du lot.
    fn hear(
        &mut self,
        samples: &[f32],
        phrases: &[Range<usize>],
        group: Range<usize>,
        lang: &Lang,
        report: &dyn Fn(Progress),
    ) -> Result<Vec<(Range<usize>, String)>, String> {
        let failure = match &self.chosen {
            Ok(engine) if self.down < GIVE_UP => {
                match engine.recording(samples, phrases, group.clone(), lang) {
                    Ok(heard) => {
                        self.down = 0;
                        return Ok(heard);
                    }
                    Err(e) => e,
                }
            }
            Ok(_) => tr!("analyze.the_chosen_transcription_no_longer_answers").to_owned(),
            Err(why) => why.clone(),
        };
        self.down += 1;
        group
            .map(|i| {
                let around = surroundings(phrases, i, samples.len());
                let said = &mut self.said;
                let (text, _) =
                    self.relays
                        .take_over(&failure, &samples[around], lang, |notice| {
                            if said.insert(notice.clone()) {
                                report(Progress::Notice(notice));
                            }
                        })?;
                Ok((phrases[i].clone(), text))
            })
            .collect()
    }
}

/// Phrases transcrites, par numéro : de quoi les écrire quand elles
/// reviennent, traduites ou non.
struct Heard {
    translating: bool,
    phrases: Vec<Phrase>,
}

struct Phrase {
    voice: Voice,
    start: f64,
    end: f64,
    /// Ce qui a été entendu.
    text: String,
}

impl Heard {
    fn new(translating: bool) -> Self {
        Self {
            translating,
            phrases: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.phrases.len()
    }

    /// Retient une phrase ; rend son événement, à écrire ou à faire traduire.
    fn add(&mut self, voice: Voice, range: &Range<usize>, text: &str) -> SttEvent {
        let (start, end) = (seconds(range.start), seconds(range.end));
        self.phrases.push(Phrase {
            voice,
            start,
            end,
            text: text.to_owned(),
        });
        SttEvent::Final {
            id: self.phrases.len() as u64 - 1,
            text: text.to_owned(),
            start: Some(start),
            end: Some(end),
            provisional: false,
        }
    }

    /// Écrit les phrases que rendent `events`, traduites ou non.
    fn write(&mut self, transcript: &SharedTranscript, events: Vec<SttEvent>) {
        let mut transcript = lock_transcript(transcript);
        for event in events {
            if let SttEvent::Final { id, text, .. } = event {
                self.put(&mut transcript, id as usize, text);
            }
        }
    }

    /// Écrit la phrase `i` avec `text` (vide : ce qui a été entendu) ; une
    /// traduction garde toujours son texte d'origine à côté.
    fn put(&mut self, transcript: &mut Transcript, i: usize, text: String) {
        let Some(phrase) = self.phrases.get(i) else {
            return;
        };
        let id = i as u64;
        let text = if text.trim().is_empty() {
            phrase.text.clone()
        } else {
            text
        };
        let written = SttEvent::Final {
            id,
            text,
            start: Some(phrase.start),
            end: Some(phrase.end),
            provisional: false,
        };
        transcript.apply(phrase.voice, &written, phrase.end);
        if self.translating {
            let original = SttEvent::Original {
                id,
                text: phrase.text.clone(),
            };
            transcript.apply(phrase.voice, &original, phrase.end);
        }
    }
}

/// Son du fichier `path` à la fréquence de la transcription, sa lecture dite
/// à chaque point gagné, et ce qui en manque s'il est abîmé ou interrompu ;
/// `cancelled` l'arrête.
pub(crate) fn read_sound(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    report: &dyn Fn(Progress),
) -> Result<(Vec<f32>, Option<String>), String> {
    let name = name_of(path);
    report(Progress::Reading {
        name: name.clone(),
        part: None,
    });
    let mut samples = Vec::new();
    let mut said = 0;
    let read = voxbridge_media::decode(path, STT_RATE, &mut |block, part| {
        samples.extend_from_slice(block);
        if let Some(part) = part {
            let percent = (part * 100.0) as u32;
            if percent > said {
                said = percent;
                report(Progress::Reading {
                    name: name.clone(),
                    part: Some(part),
                });
            }
        }
        !cancelled()
    })
    .map_err(|e| format!("{}{}{}", name_of(path), colon(), read_error(&e)))?;
    if read.tracks > 1 {
        report(Progress::Notice(tr!("analyze.several_sound_tracks")));
    }
    let cut = (!read.whole).then(|| {
        let at = clock(read.seconds);
        tr!("analyze.file_damaged_read_up_to")
    });
    Ok((samples, cut))
}

/// Ce qu'une analyse menée au bout a donné.
#[derive(Debug, Default)]
pub(crate) struct Analyzed {
    /// Phrases écrites.
    pub(crate) segments: usize,
    /// Fichiers qui n'ont pas pu être lus jusqu'au bout.
    pub(crate) cut: Vec<String>,
    /// Phrases dont l'écoute a échoué : elles manquent au texte.
    pub(crate) lost: usize,
    /// Pourquoi des phrases sont restées dans leur langue, s'il y en a.
    pub(crate) untranslated: Option<String>,
}

impl Analyzed {
    /// Ce qui manque au texte : la fin d'un fichier abîmé, des phrases non
    /// transcrites, ou restées dans leur langue. Des échecs, comme [`incomplete_translation`].
    pub(crate) fn missing(self) -> impl Iterator<Item = String> {
        let lost = self.lost;
        self.cut
            .into_iter()
            .chain((lost > 0).then(|| tr!("analyze.sentences_not_transcribed")))
            .chain(self.untranslated.map(incomplete_translation))
    }
}

/// Une traduction incomplète est un échec : rien ne doit être fait d'un texte
/// resté en partie dans sa langue.
pub(crate) fn incomplete_translation(why: String) -> String {
    tr!("workflow.translation_incomplete")
}

/// Analyse `job` et écrit le texte dans `transcript` (vide au départ).
/// `cancel` arrête entre deux phrases, ce qui est écrit reste.
pub(crate) fn run(
    job: &Job,
    transcript: &SharedTranscript,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<Analyzed, String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    // Un service sans sa clé, un modèle à télécharger se disent avant de tout
    // lire ; un modèle d'ici ne se charge qu'une fois celui des voix parti.
    let ready = match job.listener.local() {
        None => Some(Ears::load(job)?),
        Some(kind) => {
            if job.backups.is_empty() {
                language(kind, &job.language)?;
                LocalEngine::dir(kind)?;
            }
            None
        }
    };
    if let Some(target) = &job.translate {
        LocalTranslator::ready(target)?;
    }
    // Lecture, découpe, voix : rien n'est encore transcrit.
    let mut sounds = Vec::new();
    let mut cut = Vec::new();
    for (sound, voice) in &job.sounds {
        let samples = match sound {
            Sound::Take(samples) => samples.to_vec(),
            Sound::File(path) => {
                let (samples, missing) = read_sound(path, &cancelled, report)?;
                if let Some(missing) = missing {
                    report(Progress::Notice(missing.clone()));
                    cut.push(missing);
                }
                samples
            }
        };
        if cancelled() {
            return Ok(Analyzed::default());
        }
        sounds.push((*voice, samples));
    }
    let files = || {
        job.sounds.iter().filter_map(|(sound, _)| match sound {
            Sound::File(path) => Some(path.as_path()),
            Sound::Take(_) => None,
        })
    };
    let mut starts = vec![0];
    if several_takes(files()) {
        let takes: Vec<String> = files().filter_map(take_of).collect();
        (sounds, starts) = line_up(&takes, sounds);
    }
    // Les voix se distinguent sur un seul son : les fichiers des autres, pris
    // au même moment, sont réunis pour que leurs numéros ne se confondent pas.
    if job.speakers.is_some() {
        mix(&mut sounds, Voice::Them);
    }
    let mut reads = Vec::new();
    for (voice, samples) in sounds {
        let phrases = phrases_by_take(&samples, &starts, &cancelled)?;
        if cancelled() {
            return Ok(Analyzed::default());
        }
        reads.push(Read {
            voice,
            samples,
            phrases,
        });
    }
    let translating = job.translate.is_some();
    for voice in Voice::ALL {
        if reads.iter().any(|r| r.voice == voice) {
            lock_transcript(transcript).open(voice, translating);
        }
    }
    let done = transcribe(job, ready, &mut reads, transcript, cancel, report);
    for voice in Voice::ALL {
        lock_transcript(transcript).close(voice);
    }
    done.map(|done| Analyzed { cut, ..done })
}

fn transcribe(
    job: &Job,
    ready: Option<Ears>,
    reads: &mut [Read],
    transcript: &SharedTranscript,
    cancel: &AtomicBool,
    report: &dyn Fn(Progress),
) -> Result<Analyzed, String> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if let Some(speakers) = job.speakers {
        report(Progress::Speakers);
        for read in reads.iter_mut().filter(|r| r.voice == Voice::Them) {
            tell_apart(read, speakers, transcript, cancel, report)?;
        }
    }
    let total: usize = reads.iter().map(|r| r.phrases.len()).sum();
    if total == 0 || cancelled() {
        return Ok(Analyzed::default());
    }
    report(Progress::Loading);
    let mut ears = match ready {
        Some(ears) => ears,
        None => Ears::load(job)?,
    };
    let translator = job
        .translate
        .as_ref()
        .map(LocalTranslator::start)
        .transpose()?;
    // Les lots de phrases de tous les fichiers, dans l'ordre du temps.
    let mut order: Vec<(usize, Range<usize>)> = reads
        .iter()
        .enumerate()
        .flat_map(|(i, r)| ears.groups(&r.phrases).into_iter().map(move |g| (i, g)))
        .collect();
    order.sort_by_key(|(i, g)| (reads[*i].phrases[g.start].start, *i));
    let mut said = Heard::new(translator.is_some());
    let (mut done, mut failures, mut lost) = (0, 0, 0);
    // Pourquoi la dernière phrase perdue l'a été.
    let mut last_error = None;
    for (i, group) in order {
        if cancelled() {
            break;
        }
        report(Progress::Transcribing { done, total });
        let size = group.len();
        done += size;
        let read = &reads[i];
        let heard = ears.hear(&read.samples, &read.phrases, group, &job.language, report);
        let events = match heard {
            Ok(phrases) => {
                failures = 0;
                phrases
                    .into_iter()
                    .filter(|(_, text)| !text.trim().is_empty())
                    .map(|(range, text)| said.add(read.voice, &range, text.trim()))
                    .collect()
            }
            Err(e) => {
                failures += 1;
                lost += size;
                let last = last_error.insert(e);
                if failures == GIVE_UP {
                    break;
                }
                report(Progress::Notice(last.clone()));
                Vec::new()
            }
        };
        match &translator {
            Some(translator) => {
                translator.feed(events);
                said.write(transcript, translator.poll());
            }
            None => said.write(transcript, events),
        }
    }
    // Écoute abandonnée : ce qui est transcrit s'écrit quand même. Rien
    // d'écrit alors qu'une phrase est perdue : pas un son sans parole.
    let gave_up = last_error.filter(|_| !cancelled() && (failures == GIVE_UP || said.len() == 0));
    if lost > 0 && gave_up.is_none() {
        report(Progress::Notice(tr!("analyze.sentences_not_transcribed")));
    }
    let mut untranslated = None;
    if let Some(translator) = translator {
        report(Progress::Translating);
        let failed = translator.failure();
        // Trop long, arrêt, panne : il rend alors les phrases telles
        // qu'entendues.
        let wait = long_wait(translator.owed());
        said.write(transcript, translator.finish_unless(wait, cancelled));
        if let Some(why) = failed.get() {
            if !cancelled() {
                untranslated = Some(why.clone());
                report(Progress::Notice(why.clone()));
            }
            report(Progress::Notice(
                tr!("common.part_of_it_could_not_be").to_owned(),
            ));
        }
    }
    let segments = said.len();
    gave_up.map_or(
        Ok(Analyzed {
            segments,
            lost,
            untranslated,
            cut: Vec::new(),
        }),
        Err,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use voxbridge_core::config::LocalAsr;

    use crate::dictation::listeners::ServiceListener;
    use crate::services::http::testing;

    use super::*;

    /// WAV muet de `seconds` secondes, à effacer.
    pub(crate) fn silent_wav(name: &str, seconds: u32) -> PathBuf {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: STT_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let path = std::env::temp_dir().join(format!("vb-{name}-{}.wav", std::process::id()));
        let mut wav = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..STT_RATE * seconds {
            wav.write_sample(0i16).unwrap();
        }
        wav.finalize().unwrap();
        path
    }

    /// Un service sans clé, à une adresse où rien ne répond.
    pub(super) fn service() -> Listener {
        Listener::Service(ServiceListener {
            id: "essai".into(),
            keyless: true,
            address: "http://127.0.0.1:9".into(),
            model: "whisper".into(),
            name: "whisper · Essai".into(),
        })
    }

    pub(super) fn job_of(path: &Path, listener: Listener) -> Job {
        Job {
            sounds: vec![(Sound::File(path.to_owned()), Voice::Them)],
            listener,
            backups: Vec::new(),
            language: Lang::new("fr"),
            speakers: None,
            translate: None,
        }
    }

    /// Aucune phrase transcrite, une au moins en échec : pas un son sans
    /// parole. Annulée, l'analyse n'a pas échoué pour autant.
    #[test]
    fn a_sound_nobody_could_transcribe_is_a_failure() {
        let analyzed = |answers: &[&str], cancelled: bool| {
            let answers: Vec<_> = answers
                .iter()
                .map(|text| match *text {
                    "échec" => testing::http("400 Bad Request", "", "panne"),
                    text => testing::http("200 OK", "", format!(r#"{{"text": "{text}"}}"#)),
                })
                .collect();
            let second = STT_RATE as usize;
            let mut reads = [Read {
                voice: Voice::Them,
                samples: vec![0.1; second * 5],
                phrases: (0..answers.len())
                    .map(|n| n * second..(n + 1) * second)
                    .collect(),
            }];
            let (address, _asked) = testing::serve(answers);
            let mut listener = service();
            if let Listener::Service(s) = &mut listener {
                s.address = address;
            }
            let job = job_of(Path::new("court.wav"), listener);
            let (text, go) = (SharedTranscript::default(), AtomicBool::new(false));
            let report = |p| {
                if matches!(p, Progress::Transcribing { .. }) {
                    go.store(cancelled, Ordering::Relaxed);
                }
            };
            transcribe(&job, None, &mut reads, &text, &go, &report).map(|a| (a.segments, a.lost))
        };
        assert_eq!(analyzed(&[], false), Ok((0, 0)));
        assert_eq!(analyzed(&[""], false), Ok((0, 0)));
        for none in [
            &["échec"][..],
            &["échec", "échec"],
            &["", "échec"],
            &["échec", "échec", "", "échec"],
        ] {
            let why = analyzed(none, false).unwrap_err();
            assert!(why.contains("panne"), "{none:?} : {why}");
        }
        assert_eq!(analyzed(&["bonjour", "échec"], false), Ok((1, 1)));
        assert_eq!(analyzed(&["échec"], true), Ok((0, 1)));
    }

    /// Une heure de réunion lue pour rien, sinon.
    #[test]
    fn a_service_that_cannot_listen_is_told_before_reading() {
        let path = silent_wav("sans-clé", 1);
        let job = job_of(
            &path,
            Listener::Unavailable {
                name: String::new(),
                why: "pas de clé".into(),
            },
        );
        let (transcript, go) = (SharedTranscript::default(), AtomicBool::new(false));
        let done = run(&job, &transcript, &go, &|p| panic!("déjà {p:?}"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(done.err().as_deref(), Some("pas de clé"));
    }

    /// De même, une langue que le modèle d'ici ne transcrit pas.
    #[test]
    fn a_language_that_cannot_be_heard_is_told_before_reading() {
        let path = silent_wav("sans-langue", 1);
        let job = Job {
            language: Lang::new("auto"),
            ..job_of(&path, Listener::Local(LocalAsr::Cohere))
        };
        let (transcript, go) = (SharedTranscript::default(), AtomicBool::new(false));
        let done = run(&job, &transcript, &go, &|p| panic!("déjà {p:?}"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(done.err(), language(LocalAsr::Cohere, &job.language).err());
    }

    /// Les modèles à vérifier d'avance : ceux que l'analyse demandera.
    #[test]
    fn an_analysis_knows_the_models_it_needs() {
        let needed = |voice, engine: Option<SpeakerEngine>| {
            let mut job = job_of(Path::new("x.wav"), service());
            job.sounds[0].1 = voice;
            job.speakers = engine.map(|engine| Speakers { engine, gpu: false });
            job.models()
        };
        let silero = AsrModel::Silero;
        assert_eq!(needed(Voice::Them, None), [silero]);
        assert_eq!(
            needed(Voice::Them, Some(SpeakerEngine::Precise)),
            [silero, AsrModel::Diarizer]
        );
        assert_eq!(
            needed(Voice::Them, Some(SpeakerEngine::Light)),
            [silero, AsrModel::Speakers]
        );
        // Ma voix ne se distingue pas.
        assert_eq!(needed(Voice::Me, Some(SpeakerEngine::Light)), [silero]);
    }

    /// De même, une langue que rien ici ne traduit.
    #[test]
    fn a_translation_that_cannot_be_done_is_told_before_reading() {
        let path = silent_wav("sans-traduction", 1);
        let to = Lang::new("xx");
        let job = Job {
            translate: Some(to.clone()),
            ..job_of(&path, service())
        };
        let (transcript, go) = (SharedTranscript::default(), AtomicBool::new(false));
        let done = run(&job, &transcript, &go, &|p| panic!("déjà {p:?}"));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(done.err(), LocalTranslator::ready(&to).err());
    }

    /// Un fichier coupé est analysé jusqu'où il va, et la page le dit.
    #[test]
    fn a_cut_file_is_told_while_it_is_analyzed() {
        let path = silent_wav("coupé", 4);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let job = job_of(&path, service());
        let notices = std::cell::RefCell::new(Vec::new());
        // Rien n'y est dit : rien n'est envoyé au service.
        let _ = run(
            &job,
            &SharedTranscript::default(),
            &AtomicBool::new(false),
            &|p| {
                if let Progress::Notice(notice) = p {
                    notices.borrow_mut().push(notice);
                }
            },
        );
        std::fs::remove_file(&path).unwrap();
        let notices = notices.into_inner();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains(&name_of(&path)), "{notices:?}");
    }

    #[test]
    fn reading_a_long_file_says_how_far_it_is() {
        let path = silent_wav("lecture", 20);
        let parts = std::cell::RefCell::new(Vec::new());
        let samples = read_sound(&path, &|| false, &|p| {
            if let Progress::Reading { part, .. } = p {
                parts.borrow_mut().push(part);
            }
        });
        std::fs::remove_file(&path).unwrap();
        let (samples, cut) = samples.unwrap();
        assert_eq!((samples.len(), cut), (STT_RATE as usize * 20, None));
        let parts = parts.into_inner();
        assert_eq!(parts[0], None);
        let read: Vec<f32> = parts.iter().flatten().copied().collect();
        assert!(read.len() > 10 && read.len() <= 100, "{}", read.len());
        assert!(read.is_sorted());
        assert_eq!(read.last(), Some(&1.0));
    }

    /// La traduction d'une phrase n'arrive pas (délai, arrêt, panne) : elle
    /// s'écrit dans sa langue, à sa place, et « Moi » la garde.
    #[test]
    fn a_sentence_is_written_even_if_its_translation_never_comes() {
        let transcript = SharedTranscript::default();
        lock_transcript(&transcript).open(Voice::Me, true);
        let mut said = Heard::new(true);
        let (translator, _given, answer) = LocalTranslator::detached();
        for (i, text) in ["un", "deux", "trois"].into_iter().enumerate() {
            let at = i * STT_RATE as usize;
            let event = said.add(Voice::Me, &(at..at + STT_RATE as usize), text);
            translator.feed(vec![event]);
        }
        let translated = SttEvent::Final {
            id: 1,
            text: "two".into(),
            start: None,
            end: None,
            provisional: false,
        };
        answer.send(translated).unwrap();
        answer
            .send(SttEvent::Original {
                id: 1,
                text: "deux".into(),
            })
            .unwrap();
        said.write(&transcript, translator.finish(Duration::from_millis(50)));
        assert_eq!(said.len(), 3);
        let transcript = lock_transcript(&transcript);
        let got: Vec<_> = transcript
            .entries()
            .iter()
            .map(|e| (e.text.as_str(), e.mine()))
            .collect();
        assert_eq!(
            got,
            [
                ("un", Some("un")),
                ("two", Some("deux")),
                ("trois", Some("trois")),
            ]
        );
    }

    #[test]
    fn the_time_left_to_speaker_tracking_grows_with_the_sound() {
        let hour = 3600 * STT_RATE as usize;
        assert_eq!(speakers_limit(0), SPEAKERS_LIMIT);
        assert!(speakers_limit(2 * hour) > Duration::from_secs(2 * 3600));
    }

    /// Deux prises d'une réunion se suivent, chacune avec ses deux sons ;
    /// d'autres fichiers commencent ensemble.
    #[test]
    fn takes_recorded_one_after_another_follow_each_other() {
        let several = |names: &[&str]| several_takes(names.iter().map(Path::new));
        let (first, second) = ("séance-2026-12-22-09h34m05", "séance-2026-12-22-10h02m40");
        let name = |take: &str, label: &str| format!("/tmp/{take}-{label}.opus");
        let (mic, app) = (name(first, "micro"), name(first, "Firefox"));
        let later = name(second, "Firefox");
        assert!(!several(&[&mic, &app]), "une seule prise");
        assert!(several(&[&mic, &app, &later]));
        assert!(!several(&[&mic, &later, "/tmp/autre.mp3"]));
        let takes = [second, first, first].map(str::to_owned);
        let sounds = vec![
            (Voice::Them, vec![0.3]),
            (Voice::Me, vec![0.1, 0.1]),
            (Voice::Them, vec![0.2]),
        ];
        let (lined, starts) = line_up(&takes, sounds);
        assert_eq!(lined[0], (Voice::Me, vec![0.1, 0.1]));
        let (voice, them) = &lined[1];
        assert_eq!((*voice, lined.len()), (Voice::Them, 2));
        assert_eq!(them.len(), 2 + local::GROUP_PAUSE + 1);
        assert_eq!((them[0], them[1], them.last()), (0.2, 0.0, Some(&0.3)));
        // Chaque prise se découpe à part ; rien pour celle où la voix manque.
        let next = 2 + local::GROUP_PAUSE;
        assert_eq!(starts, [0, next]);
        let parts = [0..next, next..next + 1];
        assert_eq!(stretches(&starts, them.len()), parts);
        assert_eq!(stretches(&[0, next, 2 * next], them.len()), parts);
        // Deux phrases aux bords de deux prises ne partagent pas leur flux.
        assert_eq!(local::groups(&[0..2, next..next + 1]).len(), 2);
    }

    #[test]
    fn the_other_voices_files_become_one_sound() {
        let mut sounds = vec![
            (Voice::Them, vec![0.25, 0.75]),
            (Voice::Me, vec![0.5]),
            (Voice::Them, vec![0.25, 0.75, -0.5]),
        ];
        mix(&mut sounds, Voice::Them);
        assert_eq!(
            sounds,
            [(Voice::Them, vec![0.5, 1.0, -0.5]), (Voice::Me, vec![0.5]),]
        );
    }
}
