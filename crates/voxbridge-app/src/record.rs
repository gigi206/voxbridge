//! Enregistrement du son entendu par les activités en marche : sa propre
//! capture, à côté des moteurs, un fichier par son, écrit au fil de l'eau hors
//! du fil temps réel. Rien n'est enregistré tant que l'utilisateur n'a pas mis
//! l'interrupteur.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::civil::DateTime;
use voxbridge_audio_pw::{CaptureStats, RecordMic};
use voxbridge_core::config::{RecordFormat, RecordingConfig};
use voxbridge_core::stt::STT_RATE;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::transcript::Voice;
use voxbridge_media::{Format, RECORD_RATE, Writer};

use crate::files::{create_sound, documents, file_error, name_of};
use crate::flows::SharedPw;
use crate::i18n::{self, tr, tr_all};
use crate::subtitles::Source;

/// Anneau entre la capture et l'écriture, en secondes.
const RING_SECS: usize = 5;
/// Rythme de l'écriture.
const PERIOD: Duration = Duration::from_millis(50);
/// Retard sur l'horloge au-delà duquel le fichier est complété par du silence
/// (une appli qui se tait n'envoie rien) : les fichiers restent calés entre
/// eux.
const SILENCE_AFTER: Duration = Duration::from_millis(500);
/// Retard laissé après le silence ajouté : le son qui arrive encore.
const SILENCE_MARGIN: Duration = Duration::from_millis(100);
/// Entrée muette depuis tant : le son qui coule, même en retard (micro lent à
/// s'ouvrir, carte son moins rapide que l'horloge), n'est jamais coupé.
const QUIET: Duration = Duration::from_millis(300);

/// Format du réglage, avec son débit.
pub(crate) fn format(cfg: &RecordingConfig) -> Format {
    // Un débit écrit à la main et hors liste : le plus proche qui existe.
    let nearest = |wanted: u32, list: &[u32]| {
        list.iter()
            .copied()
            .min_by_key(|&k| k.abs_diff(wanted))
            .unwrap_or(wanted)
    };
    match cfg.format {
        RecordFormat::Opus => Format::Opus(nearest(cfg.opus_kbps, &Format::OPUS_KBPS)),
        RecordFormat::Mp3 => Format::Mp3(nearest(cfg.mp3_kbps, &Format::MP3_KBPS)),
        RecordFormat::Flac => Format::Flac,
    }
}

/// Dossier des enregistrements : celui choisi, sinon Documents.
pub(crate) fn folder(cfg: &RecordingConfig) -> Option<PathBuf> {
    cfg.folder
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(voxbridge_paths::typed_path)
        .or_else(documents)
}

/// Un son à enregistrer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    /// Clé du son ([`Source::key`]) : un son, un fichier.
    pub key: String,
    /// Micro désigné (`Source::Mic(Some(_))`) ou appli.
    pub source: Source,
    /// Dans le nom du fichier.
    pub label: String,
}

/// Rend la capture.
pub(crate) type Release = Box<dyn FnOnce() + Send>;

/// D'où vient le son.
pub(crate) trait Sounds {
    /// Capture `source` dans `producer`, mono à [`RECORD_RATE`].
    fn capture(&self, source: &Source, producer: rtrb::Producer<f32>) -> Result<Release, String>;
}

impl Sounds for SharedPw {
    fn capture(&self, source: &Source, producer: rtrb::Producer<f32>) -> Result<Release, String> {
        let lock = || self.locked();
        let pw = self.clone();
        let release: Release = match source {
            Source::App(app) => {
                let capture = lock()
                    .start_app_capture(app, RECORD_RATE, producer)
                    .map_err(|e| e.to_string())?;
                Box::new(move || {
                    let _ = pw.locked().stop_app_capture(capture.id);
                })
            }
            // Un trou de la capture est comblé par du silence : rien à dire.
            Source::Mic(Some(mic)) => mic_capture(self, mic, RECORD_RATE, producer)?.0,
            Source::Mic(None) => return Err(i18n::no_mic().to_string()),
        };
        Ok(release)
    }
}

/// Capture le micro `mic` à `rate` Hz, à côté de ceux qui l'écoutent déjà : de
/// quoi le rendre, et ses compteurs.
pub(crate) fn mic_capture(
    pw: &SharedPw,
    mic: &str,
    rate: u32,
    producer: rtrb::Producer<f32>,
) -> Result<(Release, Arc<CaptureStats>), String> {
    let RecordMic { id, stats } = pw
        .locked()
        .start_record_mic(mic, rate, producer)
        .map_err(|e| e.to_string())?;
    let pw = pw.clone();
    let release: Release = Box::new(move || {
        let _ = pw.locked().stop_record_mic(id);
    });
    Ok((release, stats))
}

/// Longueur d'une prise au micro, au plus : elle reste en mémoire.
pub(crate) const TAKE_MOST: Duration = Duration::from_secs(30 * 60);

/// Prise au micro gardée en mémoire (mono, [`STT_RATE`]) : le départ d'un
/// workflow. Abandonnée, elle rend le micro.
pub(crate) struct MicTake {
    release: Option<Release>,
    stop: Arc<AtomicBool>,
    reading: Option<JoinHandle<Vec<f32>>>,
    started: Instant,
    stats: Arc<CaptureStats>,
}

impl MicTake {
    pub fn start(pw: &SharedPw, mic: &str) -> Result<Self, String> {
        let (producer, consumer) = rtrb::RingBuffer::new(STT_RATE as usize * RING_SECS);
        let (release, stats) = mic_capture(pw, mic, STT_RATE, producer)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let most = TAKE_MOST.as_secs() as usize * STT_RATE as usize;
        let reading = std::thread::Builder::new()
            .name("prise".into())
            .spawn(move || collect(consumer, &stopped, most));
        let mut take = Self {
            release: Some(release),
            stop,
            reading: None,
            started: Instant::now(),
            stats,
        };
        // Si le fil ne part pas, la prise abandonnée rend le micro.
        take.reading = Some(reading.map_err(|e| e.to_string())?);
        Ok(take)
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Le micro a disparu un moment : les mots dits alors manquent.
    pub fn cut(&self) -> bool {
        self.stats.went_away()
    }

    /// Rend le micro et donne ce qui a été pris.
    pub fn finish(mut self) -> Vec<f32> {
        self.close()
    }

    fn close(&mut self) -> Vec<f32> {
        if let Some(release) = self.release.take() {
            release();
        }
        self.stop.store(true, Ordering::Release);
        self.reading
            .take()
            .and_then(|r| r.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for MicTake {
    fn drop(&mut self) {
        self.close();
    }
}

/// Garde ce qui arrive de la capture jusqu'à `stop`, `most` échantillons au
/// plus.
fn collect(mut input: rtrb::Consumer<f32>, stop: &AtomicBool, most: usize) -> Vec<f32> {
    let mut samples = Vec::new();
    loop {
        let stopping = stop.load(Ordering::Acquire);
        take(&mut input, &mut samples);
        samples.truncate(most);
        if stopping {
            return samples;
        }
        std::thread::sleep(PERIOD);
    }
}

/// Un fichier en cours d'écriture.
struct Track {
    path: PathBuf,
    release: Option<Release>,
    /// Posé à l'arrêt : l'instant jusqu'où écrire.
    stop: Arc<OnceLock<Instant>>,
    writing: Option<JoinHandle<std::io::Result<()>>>,
}

impl Track {
    /// L'écriture s'est arrêtée d'elle-même (disque plein…).
    fn broken(&self) -> bool {
        self.writing.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Rend la capture ; la fin s'écrit dans le fil, sans l'attendre : le
    /// silence d'un son apparu tard prend des secondes à encoder.
    fn end(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
        let _ = self.stop.set(Instant::now());
    }

    /// Plus rien à attendre.
    fn written(&self) -> bool {
        self.writing.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Rend la capture et attend la fin ; l'erreur d'écriture s'il y en a eu.
    fn close(&mut self) -> Option<String> {
        self.end();
        match self.writing.take()?.join() {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(file_error(&self.path, &e)),
            Err(_) => {
                let path = self.path.display();
                Some(tr!("record.stopped_unexpectedly"))
            }
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        if let Some(e) = self.close() {
            eprintln!("voxbridge : {e}");
        }
    }
}

/// Ajoute à `chunk` ce que la capture a envoyé.
fn take(input: &mut rtrb::Consumer<f32>, chunk: &mut Vec<f32>) {
    let n = input.slots();
    if n > 0
        && let Ok(read) = input.read_chunk(n)
    {
        let (a, b) = read.as_slices();
        chunk.extend_from_slice(a);
        chunk.extend_from_slice(b);
        read.commit_all();
    }
}

/// Échantillons à une durée.
fn samples(d: Duration) -> u64 {
    (d.as_secs_f64() * f64::from(RECORD_RATE)) as u64
}

/// Silence à ajouter quand il manque `late` échantillons sur l'horloge et que
/// l'entrée est muette depuis `quiet` ; à la fin, tout ce qui manque.
fn silence_due(late: u64, quiet: Duration, stopping: bool) -> u64 {
    if stopping {
        late
    } else if quiet >= QUIET && late > samples(SILENCE_AFTER) {
        // De la marge pour le son qui arrive encore.
        late - samples(SILENCE_MARGIN)
    } else {
        0
    }
}

/// Écrit ce qui arrive de la capture jusqu'à `stop`, puis la fin. `origin` :
/// début de l'enregistrement de la séance.
fn drain(
    mut input: rtrb::Consumer<f32>,
    mut writer: Writer,
    stop: &OnceLock<Instant>,
    origin: Instant,
) -> std::io::Result<()> {
    let start = Instant::now();
    let mut chunk = Vec::new();
    // Un son apparu en cours d'enregistrement : son fichier commence par du
    // silence, pour rester calé sur les autres. La capture, déjà ouverte, est
    // vidée pendant ce temps.
    let quiet = vec![0.0; RECORD_RATE as usize];
    let mut lead = samples(start.saturating_duration_since(origin));
    while lead > 0 {
        let n = lead.min(quiet.len() as u64);
        writer.write(&quiet[..n as usize])?;
        lead -= n;
        take(&mut input, &mut chunk);
    }
    let mut written = 0u64;
    let mut heard_at = start;
    loop {
        let stopped = stop.get().copied();
        let stopping = stopped.is_some();
        take(&mut input, &mut chunk);
        if !chunk.is_empty() {
            heard_at = Instant::now();
        }
        // Le temps où rien n'arrive (appli muette, micro débranché).
        let until = stopped.unwrap_or_else(Instant::now);
        let due = samples(until.saturating_duration_since(start));
        let late = due.saturating_sub(written + chunk.len() as u64);
        let silence = silence_due(late, heard_at.elapsed(), stopping);
        chunk.resize(chunk.len() + silence as usize, 0.0);
        if !chunk.is_empty() {
            writer.write(&chunk)?;
            written += chunk.len() as u64;
            chunk.clear();
        }
        if stopping {
            return writer.finish();
        }
        std::thread::sleep(PERIOD);
    }
}

/// Ce mot, dans la langue de l'interface.
pub fn session_word() -> &'static str {
    tr!("record.session_word")
}

/// Étiquette du micro d'un enregistrement, dans la langue de l'interface.
pub fn mic_label() -> &'static str {
    tr!("record.mic_label")
}

/// Début des noms de fichiers d'une prise commencée à `at` : à la seconde,
/// pour que deux prises de la même minute ne se confondent pas. Les sons
/// d'une prise sont calés entre eux, pas d'une prise à l'autre.
pub fn take_stem(at: DateTime) -> String {
    format!("{}-{}", session_word(), at.strftime("%Y-%m-%d-%Hh%Mm%S"))
}

/// Un enregistrement retrouvé par son nom : début de la prise (année, mois,
/// jour, heure), son étiquette, et si c'est le micro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    /// « 2026-12-22-09h34m05 » : les sons d'une même prise ont le même.
    pub started: String,
    pub label: String,
    pub mic: bool,
}

/// Qui parle dans un fichier : vous dans le micro d'un enregistrement, un
/// interlocuteur dans tout autre.
pub fn voice_of(path: &Path) -> Voice {
    if recorded(&name_of(path)).is_some_and(|r| r.mic) {
        Voice::Me
    } else {
        Voice::Them
    }
}

/// `name` : le nom d'un fichier enregistré par une séance
/// (« séance-2026-12-22-09h34m05-micro.opus », « …-micro-2.opus », sans les
/// secondes pour un enregistrement plus ancien) ; `None` : un autre fichier.
pub fn recorded(name: &str) -> Option<Recorded> {
    let (stem, extension) = name.rsplit_once('.')?;
    if !Format::EXTENSIONS.contains(&extension) {
        return None;
    }
    let mut parts = stem.splitn(6, '-');
    // Les autres sons datés du dossier (la voix d'un workflow) n'en sont pas.
    // Un enregistrement garde son nom quand la langue change : toutes sont reconnues.
    parts
        .next()
        .filter(|p| tr_all!("record.session_word").contains(p))?;
    let digits = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_digit());
    let year = parts.next().filter(|p| digits(p, 4))?;
    let month = parts.next().filter(|p| digits(p, 2))?;
    let day = parts.next().filter(|p| digits(p, 2))?;
    let hour = parts.next().filter(|p| {
        p.split_once('h').is_some_and(|(h, rest)| {
            let (m, s) = rest
                .split_once('m')
                .map_or((rest, None), |(m, s)| (m, Some(s)));
            digits(h, 2) && digits(m, 2) && s.is_none_or(|s| digits(s, 2))
        })
    })?;
    let mut label = parts.next().filter(|p| !p.is_empty())?;
    // « -2 » : le nom était pris.
    if let Some((head, tail)) = label.rsplit_once('-')
        && !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        label = head;
    }
    Some(Recorded {
        started: format!("{year}-{month}-{day}-{hour}"),
        label: label.to_owned(),
        mic: tr_all!("record.mic_label").contains(&label),
    })
}

/// Le nom d'un son dans un nom de fichier.
fn file_label(label: &str) -> String {
    let clean: String = label
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .take(40)
        .collect();
    clean.trim_matches([' ', '.']).to_owned()
}

/// Un enregistrement en cours : l'interrupteur est mis.
pub(crate) struct Recorder {
    format: Format,
    folder: PathBuf,
    /// Début des noms de fichiers.
    stem: String,
    tracks: BTreeMap<String, Track>,
    /// Pistes arrêtées dont la fin s'écrit encore.
    ending: Vec<Track>,
    /// Sons dont la capture ou l'écriture a échoué : pas retentés tant qu'ils
    /// restent demandés.
    failed: BTreeSet<String>,
    errors: Vec<String>,
    /// Fichiers écrits ou en cours, dans l'ordre.
    files: Vec<PathBuf>,
    /// Premier son capturé.
    since: Option<Instant>,
}

impl Recorder {
    pub(crate) fn new(format: Format, folder: PathBuf, stem: String) -> Self {
        Self {
            format,
            folder,
            stem,
            tracks: BTreeMap::new(),
            ending: Vec::new(),
            failed: BTreeSet::new(),
            errors: Vec::new(),
            files: Vec::new(),
            since: None,
        }
    }

    /// Ajuste les captures à ce qui s'écoute : un son nouveau a son fichier,
    /// un son qui n'est plus entendu ferme le sien.
    pub(crate) fn follow(&mut self, sounds: &dyn Sounds, wanted: &[Wanted]) {
        let done: Vec<String> = self
            .tracks
            .iter()
            .filter(|(key, track)| track.broken() || !wanted.iter().any(|w| &w.key == *key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in done {
            let Some(mut track) = self.tracks.remove(&key) else {
                continue;
            };
            if !track.broken() {
                track.end();
                self.ending.push(track);
            } else if let Some(e) = track.close() {
                self.failed.insert(key);
                self.errors.push(e);
            }
        }
        self.reap();
        self.failed
            .retain(|key| wanted.iter().any(|w| &w.key == key));
        for w in wanted {
            if self.tracks.contains_key(&w.key) || self.failed.contains(&w.key) {
                continue;
            }
            let origin = self.since.unwrap_or_else(Instant::now);
            match self.open(sounds, w, origin) {
                Ok(track) => {
                    self.since.get_or_insert(origin);
                    self.files.push(track.path.clone());
                    self.tracks.insert(w.key.clone(), track);
                }
                Err(e) => {
                    self.failed.insert(w.key.clone());
                    self.errors.push(e);
                }
            }
        }
    }

    fn open(&self, sounds: &dyn Sounds, wanted: &Wanted, origin: Instant) -> Result<Track, String> {
        let stem = format!("{}-{}", self.stem, file_label(&wanted.label));
        let (writer, path) = create_sound(&self.folder, &stem, self.format)?;
        // Rien ne reste d'un fichier qui n'a pas commencé.
        let dropped = |e: String, path: &Path| {
            let _ = std::fs::remove_file(path);
            e
        };
        let (producer, input) = rtrb::RingBuffer::new(RECORD_RATE as usize * RING_SECS);
        let release = sounds
            .capture(&wanted.source, producer)
            .map_err(|e| dropped(e, &path))?;
        let stop = Arc::new(OnceLock::new());
        let mut track = Track {
            path,
            release: Some(release),
            stop: stop.clone(),
            writing: None,
        };
        track.writing = Some(
            std::thread::Builder::new()
                .name("enregistrement".into())
                .spawn(move || drain(input, writer, &stop, origin))
                .map_err(|e| e.to_string())?,
        );
        Ok(track)
    }

    /// Arrête tout, sans attendre : les captures sont rendues.
    pub(crate) fn stop(&mut self) {
        for (_, mut track) in std::mem::take(&mut self.tracks) {
            track.end();
            self.ending.push(track);
        }
    }

    /// Relève les pistes dont la fin est écrite.
    fn reap(&mut self) {
        let errors = &mut self.errors;
        self.ending.retain_mut(|track| {
            let written = track.written();
            if written && let Some(e) = track.close() {
                errors.push(e);
            }
            !written
        });
    }

    /// Après [`stop`](Self::stop) : tout est écrit.
    pub(crate) fn done(&mut self) -> bool {
        self.reap();
        self.tracks.is_empty() && self.ending.is_empty()
    }

    /// Ferme tous les fichiers, en attendant ; les rend, avec les erreurs.
    pub(crate) fn finish(mut self) -> (Vec<PathBuf>, Vec<String>) {
        self.stop();
        for mut track in std::mem::take(&mut self.ending) {
            if let Some(e) = track.close() {
                self.errors.push(e);
            }
        }
        (self.files, self.errors)
    }

    /// Les fichiers dont l'écriture n'est pas finie.
    pub(crate) fn writing(&self) -> impl Iterator<Item = &Path> {
        let tracks = self.tracks.values().chain(&self.ending);
        tracks.map(|track| track.path.as_path())
    }

    /// Fichiers en cours d'écriture.
    pub(crate) fn live(&self) -> usize {
        self.tracks.len()
    }

    /// Un son demandé ne s'enregistre pas : sa capture ou son écriture a
    /// échoué.
    pub(crate) fn failing(&self) -> bool {
        !self.failed.is_empty()
    }

    /// Depuis quand du son s'enregistre.
    pub(crate) fn since(&self) -> Option<Instant> {
        self.since
    }

    pub(crate) fn errors(&self) -> &[String] {
        &self.errors
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::f32::consts::TAU;
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn silence_is_added_only_where_nothing_arrives() {
        let (late, now) = (samples(Duration::from_millis(600)), Duration::ZERO);
        assert_eq!(silence_due(late, now, false), 0);
        let filled = late - samples(SILENCE_MARGIN);
        assert_eq!(silence_due(late, QUIET, false), filled);
        assert_eq!(silence_due(samples(SILENCE_AFTER), QUIET, false), 0);
        assert_eq!(silence_due(late, now, true), late);
    }

    #[test]
    fn a_take_keeps_what_was_heard_up_to_its_length() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(16);
        for n in 0..10 {
            producer.push(n as f32).expect("place");
        }
        let stop = AtomicBool::new(true);
        assert_eq!(collect(consumer, &stop, 4), [0.0, 1.0, 2.0, 3.0]);
    }

    /// Fausse capture : envoie 0,2 s d'un la, puis se tait.
    #[derive(Default)]
    struct Fake {
        released: Arc<AtomicUsize>,
        asked: RefCell<Vec<Source>>,
        /// Appli qui refuse.
        refuse: Option<String>,
    }

    impl Sounds for Fake {
        fn capture(
            &self,
            source: &Source,
            mut producer: rtrb::Producer<f32>,
        ) -> Result<Release, String> {
            self.asked.borrow_mut().push(source.clone());
            if matches!(source, Source::App(app) if Some(app) == self.refuse.as_ref()) {
                return Err("refus".into());
            }
            for i in 0..RECORD_RATE / 5 {
                let t = i as f32 / RECORD_RATE as f32;
                producer.push((TAU * 440.0 * t).sin() * 0.5).unwrap();
            }
            let released = self.released.clone();
            Ok(Box::new(move || {
                released.fetch_add(1, Ordering::Relaxed);
                drop(producer);
            }))
        }
    }

    fn mic() -> Wanted {
        Wanted {
            key: "micro:a".into(),
            source: Source::Mic(Some("a".into())),
            label: "micro".into(),
        }
    }

    fn app(name: &str) -> Wanted {
        Wanted {
            key: format!("app:{name}"),
            source: Source::App(name.into()),
            label: name.into(),
        }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("voxbridge-record-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seconds(path: &Path) -> f64 {
        voxbridge_media::decode(path, 16_000, &mut |_, _| true)
            .expect("relire")
            .seconds
    }

    #[test]
    fn the_setting_picks_a_bitrate_that_exists() {
        let cfg = |format, opus_kbps, mp3_kbps| RecordingConfig {
            format,
            opus_kbps,
            mp3_kbps,
            folder: None,
        };
        assert_eq!(format(&cfg(RecordFormat::Opus, 32, 128)), Format::Opus(32));
        assert_eq!(format(&cfg(RecordFormat::Opus, 20, 128)), Format::Opus(16));
        assert_eq!(format(&cfg(RecordFormat::Mp3, 32, 9999)), Format::Mp3(320));
        assert_eq!(format(&cfg(RecordFormat::Flac, 0, 0)), Format::Flac);
    }

    #[test]
    fn an_empty_folder_means_documents() {
        let mut cfg = RecordingConfig {
            folder: Some("  ".into()),
            ..RecordingConfig::default()
        };
        assert_eq!(folder(&cfg), documents());
        cfg.folder = Some("/srv/sons".into());
        assert_eq!(folder(&cfg), Some(PathBuf::from("/srv/sons")));
    }

    #[test]
    fn recordings_are_found_again_by_their_name() {
        let voices = ["micro.opus", "Firefox.opus"]
            .map(|end| voice_of(Path::new(&format!("/d/séance-2026-12-22-09h34-{end}"))));
        assert_eq!(voices, [Voice::Me, Voice::Them]);
        assert_eq!(voice_of(Path::new("micro.opus")), Voice::Them);
        let found = recorded("séance-2026-12-22-09h34-micro.opus").expect("micro");
        assert_eq!(found.started, "2026-12-22-09h34");
        assert!(found.mic);
        let app = recorded("session-2026-12-22-09h34-pw-play.mp3").expect("appli");
        assert_eq!((app.label.as_str(), app.mic), ("pw-play", false));
        let again = recorded("会话-2026-12-22-09h34-麦克风-2.flac").expect("repris");
        assert_eq!((again.label.as_str(), again.mic), ("麦克风", true));
        // Le nom qu'une prise se donne est relu, à la seconde.
        let at = jiff::civil::date(2026, 12, 22).at(10, 0, 7, 0);
        let name = format!("{}-micro.opus", take_stem(at));
        assert_eq!(name, "séance-2026-12-22-10h00m07-micro.opus");
        let take = recorded(&name).expect("prise");
        assert_eq!(take.started, "2026-12-22-10h00m07");
        for other in [
            "séance-2026-12-22-09h34.srt",
            "séance-2026-12-22-09h34.opus",
            "chanson.mp3",
            "a-2026-12-22-9h34-micro.opus",
            // La voix écrite par un workflow, et sa deuxième.
            "Traduire et dire-2026-12-22-11h12.opus",
            "Traduire et dire-2026-12-22-11h12-2.opus",
        ] {
            assert_eq!(recorded(other), None, "{other}");
        }
    }

    #[test]
    fn one_file_per_sound_kept_in_step() {
        let folder = Folder::new("un-par-son");
        let fake = Fake::default();
        let mut recorder = Recorder::new(Format::Flac, folder.0.clone(), "s".into());
        recorder.follow(&fake, &[mic(), app("Fire/fox")]);
        assert_eq!(recorder.live(), 2);
        assert!(recorder.since().is_some());
        // Inchangé : rien de nouveau.
        recorder.follow(&fake, &[mic(), app("Fire/fox")]);
        assert_eq!(fake.asked.borrow().len(), 2);
        std::thread::sleep(Duration::from_millis(900));
        // L'appli n'est plus entendue : sa capture est rendue, le micro reste.
        recorder.follow(&fake, &[mic()]);
        assert_eq!(recorder.live(), 1);
        assert_eq!(fake.released.load(Ordering::Relaxed), 1);
        std::thread::sleep(Duration::from_millis(600));
        let (files, errors) = recorder.finish();
        assert_eq!(fake.released.load(Ordering::Relaxed), 2);
        assert!(errors.is_empty(), "{errors:?}");
        let names: Vec<_> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["s-micro.flac", "s-Fire-fox.flac"]);
        // 0,2 s de son, puis le silence ajouté : la durée réelle.
        let (mic_s, app_s) = (seconds(&files[0]), seconds(&files[1]));
        assert!((1.35..=1.9).contains(&mic_s), "{mic_s}");
        assert!((0.75..=1.3).contains(&app_s), "{app_s}");
    }

    #[test]
    fn a_sound_that_appears_later_keeps_its_place_in_time() {
        let folder = Folder::new("plus-tard");
        let fake = Fake::default();
        let mut recorder = Recorder::new(Format::Flac, folder.0.clone(), "s".into());
        recorder.follow(&fake, &[mic()]);
        std::thread::sleep(Duration::from_millis(700));
        recorder.follow(&fake, &[mic(), app("x")]);
        std::thread::sleep(Duration::from_millis(500));
        let (files, errors) = recorder.finish();
        assert!(errors.is_empty(), "{errors:?}");
        let (mic_s, app_s) = (seconds(&files[0]), seconds(&files[1]));
        assert!((mic_s - app_s).abs() < 0.2, "{mic_s} {app_s}");
        let mut heard = Vec::new();
        voxbridge_media::decode(&files[1], 16_000, &mut |block, _| {
            heard.extend_from_slice(block);
            true
        })
        .expect("relire");
        let first = heard.iter().position(|s| s.abs() > 0.1).expect("du son");
        assert!((0.65..=0.9).contains(&(first as f64 / 16_000.0)), "{first}");
    }

    /// Arrêter n'attend pas l'écriture ; les fichiers sont entiers ensuite.
    #[test]
    fn stopping_does_not_wait_for_the_writing() {
        let folder = Folder::new("sans-attendre");
        let fake = Fake::default();
        let mut recorder = Recorder::new(Format::Opus(32), folder.0.clone(), "s".into());
        // Un son apparu une minute après le début : une minute de silence à écrire.
        let Some(origin) = Instant::now().checked_sub(Duration::from_secs(60)) else {
            return; // Machine démarrée depuis moins d'une minute.
        };
        recorder.since = Some(origin);
        recorder.follow(&fake, &[mic()]);
        let start = Instant::now();
        recorder.stop();
        assert!(start.elapsed() < Duration::from_millis(200));
        assert!(!recorder.done());
        assert_eq!(recorder.writing().count(), 1);
        assert_eq!(fake.released.load(Ordering::Relaxed), 1);
        let (files, errors) = recorder.finish();
        assert!(errors.is_empty(), "{errors:?}");
        let length = seconds(&files[0]);
        assert!((60.0..61.0).contains(&length), "{length}");
    }

    #[test]
    fn a_refused_sound_is_said_once_and_leaves_no_file() {
        let folder = Folder::new("refus");
        let fake = Fake {
            refuse: Some("x".into()),
            ..Fake::default()
        };
        let mut recorder = Recorder::new(Format::Opus(32), folder.0.clone(), "s".into());
        recorder.follow(&fake, &[app("x")]);
        recorder.follow(&fake, &[app("x")]);
        assert_eq!(fake.asked.borrow().len(), 1);
        assert_eq!(recorder.errors(), ["refus"]);
        assert!(recorder.failing());
        assert_eq!(recorder.live(), 0);
        assert!(recorder.since().is_none());
        assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 0);
        // Disparu puis revenu : retenté.
        recorder.follow(&fake, &[]);
        recorder.follow(&fake, &[app("x")]);
        assert_eq!(fake.asked.borrow().len(), 2);
    }

    #[test]
    fn never_writes_over_a_recording() {
        let folder = Folder::new("sans-ecraser");
        let fake = Fake::default();
        for _ in 0..2 {
            let mut recorder = Recorder::new(Format::Mp3(128), folder.0.clone(), "s".into());
            recorder.follow(&fake, &[mic()]);
            let (files, errors) = recorder.finish();
            assert_eq!((files.len(), errors.len()), (1, 0));
        }
        assert!(folder.0.join("s-micro.mp3").is_file());
        assert!(folder.0.join("s-micro-2.mp3").is_file());
    }
}
