//! `voxbridge subtitles` : sous-titres d'une conversation dans le terminal,
//! sans interface. Chaque phrase terminée s'affiche avec sa voie et son heure ;
//! exports à l'arrêt (Ctrl+C ou `--duree`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use clap::ValueEnum;
use voxbridge_audio_pw::{AudioError, PwThread};
use voxbridge_core::config::{Lang, SpeakerEngine, SubtitleEngine, TranslatedView};
use voxbridge_core::transcript::{Track, Transcript, Voice};
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::{SOUND_HOLD, SOUND_PEAK, Source, SubtitleEvent, SubtitleSettings, Subtitles};
use crate::language_names::lang_name;
use crate::seance::{Seance, lock_transcript};
use crate::terminal::{say, tell};
use crate::{exports, monitor, secrets, settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    Gemini,
    Nemotron,
    /// Cohere Nano en direct, réécrit par Cohere à la fin de chaque phrase.
    Cohere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SpeakersArg {
    /// Une empreinte de voix par phrase (TitaNet).
    Legere,
    /// Voix suivies en continu (Nemotron 3 Diarization).
    Precise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ComputeArg {
    Processeur,
    Carte,
}

impl ComputeArg {
    /// Sur la carte graphique ? Refusé si cette version ne sait pas s'en servir.
    pub(crate) fn card(self) -> Result<bool> {
        let card = self == Self::Carte;
        anyhow::ensure!(
            !card || GPU_BUILD,
            "--calcul carte : cette version ne sait pas utiliser la carte graphique"
        );
        Ok(card)
    }
}

#[derive(Debug, clap::Args)]
pub struct SubtitlesArgs {
    /// Voie « Interlocuteur » : `application.name` (voir `voxbridge apps`).
    #[arg(long)]
    app: Option<String>,
    /// Plusieurs interlocuteurs dans le son de l'application : voix
    /// distinguées (« Interlocuteur 2 »).
    #[arg(long)]
    interlocuteurs: bool,
    /// Distinction des voix (défaut : celle de la configuration).
    #[arg(long, value_enum, requires = "interlocuteurs")]
    distinction: Option<SpeakersArg>,
    /// Calcul de la distinction précise (défaut : configuration) ; `carte` :
    /// carte graphique, version CUDA seulement.
    #[arg(long, value_enum, requires = "interlocuteurs")]
    calcul: Option<ComputeArg>,
    /// Voie « Moi » : `node.name` du micro (voir `voxbridge mics`).
    #[arg(long)]
    mic: Option<String>,
    /// Voie « Moi » avec le micro par défaut (celui des Réglages, sinon celui
    /// du système).
    #[arg(long, conflicts_with = "mic")]
    default_mic: bool,
    /// Moteur (défaut : celui de la configuration).
    #[arg(long, value_enum)]
    engine: Option<EngineArg>,
    /// Pas de relais local quand Gemini échoue.
    #[arg(long)]
    no_fallback: bool,
    /// Langue de l'interlocuteur (BCP-47 ou « auto »).
    #[arg(long)]
    app_lang: Option<String>,
    /// Ma langue (BCP-47 ou « auto »).
    #[arg(long)]
    mic_lang: Option<String>,
    /// Modèle Gemini de transcription (défaut : configuration ; voir `voxbridge models`).
    #[arg(long)]
    model: Option<String>,
    /// Interlocuteur traduit dans cette langue (BCP-47) : par Gemini avec lui,
    /// par Hy-MT3 sur cette machine avec Nemotron ou Cohere.
    #[arg(long)]
    traduire: Option<String>,
    /// Modèle Gemini de traduction (défaut : configuration ; voir `voxbridge models`).
    #[arg(long)]
    translate_model: Option<String>,
    /// Dernières phrases aussi en bas de l'écran, par-dessus les fenêtres.
    #[arg(long)]
    superposition: bool,
    /// Arrêt après ce nombre de secondes (sinon Ctrl+C).
    #[arg(long)]
    duree: Option<f64>,
    /// Affiche aussi les textes provisoires.
    #[arg(long)]
    partials: bool,
    /// Export SubRip à l'arrêt.
    #[arg(long)]
    srt: Option<PathBuf>,
    /// Export texte à l'arrêt.
    #[arg(long)]
    text: Option<PathBuf>,
    /// Sous-titres traduits : la traduction dans les exports (défaut : le
    /// texte d'origine).
    #[arg(long)]
    traduit: bool,
    /// Développement : segments en TSV (voie, début, fin, arrivée, texte) pour les essais.
    #[arg(long, hide = true)]
    tsv: Option<PathBuf>,
}

impl SubtitlesArgs {
    /// Superposition demandée (`--superposition`).
    pub(crate) fn superposition(&self) -> bool {
        self.superposition
    }
}

fn engine(arg: EngineArg) -> SubtitleEngine {
    match arg {
        EngineArg::Gemini => SubtitleEngine::Gemini,
        EngineArg::Nemotron => SubtitleEngine::Nemotron,
        EngineArg::Cohere => SubtitleEngine::Cohere,
    }
}

fn settings_from(args: &SubtitlesArgs) -> Result<SubtitleSettings> {
    let mut cfg = settings::for_conversation(args.engine.is_some())?;
    // Sources données en ligne de commande : elles remplacent la configuration.
    if args.app.is_some() || args.mic.is_some() || args.default_mic {
        cfg.subtitles.app = args.app.clone();
        cfg.subtitles.mic_enabled = args.mic.is_some() || args.default_mic;
        cfg.subtitles.mic = args.mic.clone();
    }
    if let Some(arg) = args.engine {
        cfg.subtitles.engine = engine(arg);
    }
    cfg.subtitles.fallback &= !args.no_fallback;
    cfg.subtitles.speakers |= args.interlocuteurs;
    if let Some(arg) = args.distinction {
        cfg.subtitles.speaker_engine = match arg {
            SpeakersArg::Legere => SpeakerEngine::Light,
            SpeakersArg::Precise => SpeakerEngine::Precise,
        };
    }
    if let Some(at) = args.calcul {
        cfg.subtitles.speakers_gpu = at.card()?;
    }
    if let Some(lang) = &args.app_lang {
        cfg.subtitles.app_language = Lang::new(lang.clone());
    }
    if let Some(lang) = &args.mic_lang {
        cfg.subtitles.mic_language = Lang::new(lang.clone());
    }
    if let Some(model) = &args.model {
        cfg.gemini.transcribe_model = model.clone();
    }
    if let Some(lang) = &args.traduire {
        cfg.subtitles.translate = true;
        cfg.subtitles.translate_language = Lang::new(lang.clone());
    }
    if let Some(model) = &args.translate_model {
        cfg.gemini.subtitles_model = model.clone();
    }
    // Le terminal affiche les sous-titres : superposition sur demande seulement.
    cfg.subtitles.overlay = args.superposition;
    Ok(SubtitleSettings::from_config(&cfg))
}

fn tsv(t: &Transcript) -> String {
    let opt = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.3}"));
    let mut out = String::from("voie\tdebut\tfin\tarrivee\ttexte\n");
    for e in t.entries() {
        out.push_str(&format!(
            "{}\t{}\t{}\t{:.3}\t{}\n",
            t.label(e),
            opt(e.start),
            opt(e.end),
            e.arrived,
            e.text.replace(['\t', '\n'], " ")
        ));
    }
    out
}

/// Ce que la commande écoute, distingue et traduit, dit avant de commencer ;
/// `them` : le son d'une application est écouté.
fn opening(settings: &SubtitleSettings, them: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for (voice, source, lang) in &settings.voices {
        let what = match source {
            Source::App(app) => format!("application « {app} »"),
            Source::Mic(Some(mic)) => format!("micro {mic}"),
            Source::Mic(None) => "micro par défaut".into(),
        };
        let lang = if lang.is_auto() {
            "automatique".into()
        } else {
            lang_name(lang)
        };
        lines.push(format!("{} : {what}, langue : {lang}", voice.label()));
    }
    if settings.speakers && them {
        let how = match (settings.speaker_engine, settings.speakers_gpu) {
            (SpeakerEngine::Light, _) => "empreinte par phrase",
            (SpeakerEngine::Precise, true) => "suivi en continu, carte graphique",
            (SpeakerEngine::Precise, false) => "suivi en continu, processeur",
        };
        lines.push(format!(
            "Interlocuteur : plusieurs voix distinguées ({how})"
        ));
    }
    if let Some(target) = settings.translate.as_ref().filter(|_| them) {
        let spoken = settings.voices.iter().find_map(|(voice, _, lang)| {
            (*voice == Voice::Them && lang.same_language(target)).then_some(lang)
        });
        let lang = lang_name(target);
        let how = match spoken {
            // Gemini passe toujours par son modèle de traduction.
            _ if settings.engine == SubtitleEngine::Gemini => {
                format!("traduit en {lang}, par {}", settings.translate_model)
            }
            Some(spoken) => format!("déjà en {}, rien à traduire", lang_name(spoken)),
            None => format!("traduit en {lang}, par Hy-MT3 sur cette machine"),
        };
        lines.push(format!("Interlocuteur : {how}"));
    }
    lines
}

/// Service branché sur la session (assistant) : appelé à chaque passage de
/// la boucle (≈ 100 ms), puis arrêté avant la fin de la session.
pub(crate) trait Companion {
    fn tick(&mut self, session: &Subtitles);
    fn stop(&mut self);
}

/// `--duree` en secondes, refusée avant que rien ne soit lancé.
fn duration_of(seconds: f64) -> Result<Duration> {
    Duration::try_from_secs_f64(seconds)
        .map_err(|_| anyhow::anyhow!("--duree : un nombre de secondes positif, pas « {seconds} »"))
}

pub fn run(args: SubtitlesArgs) -> Result<()> {
    run_with(args, None)
}

pub(crate) fn run_with(
    args: SubtitlesArgs,
    mut companion: Option<&mut dyn Companion>,
) -> Result<()> {
    let duration = args.duree.map(duration_of).transpose()?;
    for path in [&args.srt, &args.text, &args.tsv].into_iter().flatten() {
        exports::check(path)?;
    }
    let settings = settings_from(&args)?;
    let app = settings
        .voices
        .iter()
        .find_map(|(_, source, _)| match source {
            Source::App(app) => Some(app.clone()),
            Source::Mic(_) => None,
        });
    for line in opening(&settings, app.is_some()) {
        tell!("{line}");
    }
    let settings_voices = settings.voices.clone();
    let stop = monitor::stop_flag()?;
    let pw = PwThread::spawn()?;
    let lost = pw.lost_flag();
    let pw = Arc::new(Mutex::new(pw));
    let key = secrets::gemini_key_or_say(settings.engine == SubtitleEngine::Gemini);
    let (tx, rx) = mpsc::channel();
    // Séance de la commande, le temps de son exécution.
    let seance = Seance::default().access();
    let t0 = seance.t0();
    let session = Subtitles::start(pw, settings, seance, key, tx, Arc::new(|| {}))
        .map_err(anyhow::Error::msg)?;
    let transcript = session.transcript();
    let mut shown = Shown::default();
    let mut partials: BTreeMap<Voice, String> = BTreeMap::new();
    let mut failed = 0;
    let mut linked = None;
    // Dernier son entendu par voie, et état affiché (son ou silence).
    let mut heard: BTreeMap<Voice, Instant> = BTreeMap::new();
    let mut sound_shown: BTreeMap<Voice, bool> = BTreeMap::new();
    // Au-delà de ce que l'horloge sait compter : pas de fin.
    let deadline = duration.and_then(|d| t0.checked_add(d));
    // Toutes les voies arrêtées sur une erreur, ou PipeWire perdu : plus rien
    // ne viendra.
    while !stop.load(Ordering::Relaxed)
        && !lost.load(Ordering::Relaxed)
        && deadline.is_none_or(|d| Instant::now() < d)
        && failed < settings_voices.len()
    {
        std::thread::sleep(Duration::from_millis(100));
        let at = t0.elapsed().as_secs_f64();
        failed += tell_events(&rx, at);
        // Application trouvée ou non : de quoi vérifier son nom.
        let streams = session.app_streams();
        if streams != linked
            && let (Some(n), Some(app)) = (streams, &app)
        {
            if n == 0 {
                tell!(
                    "[{at:7.2}] Interlocuteur : aucun son de « {app} » pour l'instant \
                     (lecture arrêtée, ou nom différent : voir `voxbridge apps`)"
                );
            } else {
                tell!("[{at:7.2}] Interlocuteur : « {app} » capté ({n} flux)");
            }
            linked = streams;
        }
        for (voice, _, _) in &settings_voices {
            let peak = session.level(*voice);
            if peak > SOUND_PEAK {
                heard.insert(*voice, Instant::now());
            }
            let sound = heard.get(voice).is_some_and(|t| t.elapsed() < SOUND_HOLD);
            if sound_shown.get(voice) != Some(&sound) {
                let state = if sound {
                    format!("son reçu (crête {:.0} dB)", 20.0 * peak.max(1e-6).log10())
                } else {
                    "silence".into()
                };
                tell!("[{at:7.2}] {} : {state}", voice.label());
                sound_shown.insert(*voice, sound);
            }
        }
        let t = lock_transcript(&transcript);
        // Plus personne ne lit (`| head`) : rien ne sert de continuer.
        let mut read = true;
        for line in shown.news(&t) {
            read &= say!("[{at:7.2}] {line}");
        }
        if args.partials {
            for voice in Voice::ALL {
                if let Some(p) = t.partial(voice)
                    && partials.get(&voice) != Some(&p.text)
                {
                    read &= say!("[{at:7.2}] {:16}   … {}", t.partial_label(voice), p.text);
                    partials.insert(voice, p.text.clone());
                }
            }
        }
        drop(t);
        if !read {
            break;
        }
        if let Some(c) = &mut companion {
            c.tick(&session);
        }
    }
    if let Some(c) = &mut companion {
        c.stop();
    }
    // Arrêt : captures fermées, derniers segments du moteur local.
    drop(session);
    let at = t0.elapsed().as_secs_f64();
    let t = lock_transcript(&transcript);
    let view = if args.traduit {
        TranslatedView::Translated
    } else {
        TranslatedView::Original
    };
    let exports = [
        args.srt.as_deref().map(|path| (path, t.to_srt(view))),
        args.text.as_deref().map(|path| (path, t.to_text(view))),
        args.tsv.as_deref().map(|path| (path, tsv(&t))),
    ];
    let written = exports::write(exports.into_iter().flatten());
    // Ce que l'arrêt a donné, et ce qui explique son état.
    failed += tell_events(&rx, at);
    for line in shown.news(&t) {
        say!("[{at:7.2}] {line}");
    }
    if written.is_err() {
        // La séance n'existe qu'ici : elle ne se perd pas avec son fichier.
        say!("{}", t.to_text(view));
    }
    tell!("{} segments", t.entries().len());
    written?;
    if lost.load(Ordering::Relaxed) {
        return Err(AudioError::Lost.into());
    }
    if failed > 0 && t.entries().is_empty() {
        bail!("aucun sous-titre (voie arrêtée sur une erreur)");
    }
    Ok(())
}

/// Dit ce que la session a signalé ; rend le nombre de voies en échec.
fn tell_events(events: &mpsc::Receiver<SubtitleEvent>, at: f64) -> usize {
    let mut failed = 0;
    for event in events.try_iter() {
        match event {
            SubtitleEvent::Ready { voice, engine } => {
                tell!("[{at:7.2}] {} : {engine} prêt", voice.label());
            }
            SubtitleEvent::Relay { voice, message }
            | SubtitleEvent::Notice { voice, message }
            | SubtitleEvent::Late { voice, message } => {
                tell!("[{at:7.2}] {} : {message}", voice.label());
            }
            SubtitleEvent::Failed { voice, message } => {
                tell!("[{at:7.2}] {} : ÉCHEC {message}", voice.label());
                failed += 1;
            }
            SubtitleEvent::Overlay(message) => tell!("[{at:7.2}] {message}"),
        }
    }
    failed
}

/// Ce qui est affiché de chaque segment (voie, id) : son texte, son nom, qui
/// change quand une voix est confirmée, et s'il est provisoire.
#[derive(Default)]
struct Shown(BTreeMap<(Track, u64), (String, String, bool)>);

impl Shown {
    /// Lignes des phrases nouvelles, réécrites, devenues définitives ou
    /// retirées (sans texte finalement) depuis le dernier appel.
    fn news(&mut self, t: &Transcript) -> Vec<String> {
        let mut lines = Vec::new();
        for e in t.entries() {
            let label = t.label(e);
            let said = (e.text.clone(), label.clone(), e.provisional);
            let before = self.0.get(&(e.track, e.id));
            let never_read = before.is_none_or(|(text, ..)| text.is_empty());
            if before == Some(&said) || (e.text.is_empty() && never_read) {
                continue;
            }
            self.0.insert((e.track, e.id), said);
            let span = match (e.start, e.end) {
                (Some(s), Some(end)) => format!("{s:7.2} → {end:7.2}"),
                _ => "      ?".into(),
            };
            let tag = match (e.text.is_empty(), e.provisional) {
                (true, _) => " (retirée)",
                (false, true) => " (provisoire)",
                (false, false) => "",
            };
            let line = format!("{label:16} ({span}){tag} {}", e.text);
            lines.push(line.trim_end().to_owned());
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::stt::SttEvent;

    fn say(t: &mut Transcript, id: u64, text: &str, provisional: bool) {
        let event = SttEvent::Final {
            id,
            text: text.into(),
            start: Some(id as f64),
            end: Some(id as f64 + 1.0),
            provisional,
        };
        t.apply(Voice::Them, &event, 5.0);
    }

    /// Ce que l'arrêt réécrit ou ajoute se montre, et rien d'autre.
    #[test]
    fn only_new_or_rewritten_sentences_are_shown() {
        let (mut t, mut shown) = (Transcript::default(), Shown::default());
        say(&mut t, 0, "Bonjour.", false);
        say(&mut t, 1, "On commence", true);
        assert_eq!(shown.news(&t).len(), 2);
        assert!(shown.news(&t).is_empty());
        say(&mut t, 1, "On commence demain.", false);
        say(&mut t, 2, "Merci.", false);
        let news = shown.news(&t);
        let ends = ["On commence demain.", "Merci."];
        assert_eq!(news.len(), 2, "{news:?}");
        assert!(news.iter().zip(ends).all(|(line, end)| line.ends_with(end)));
    }

    /// Une phrase affichée provisoire a toujours une suite : la définitive,
    /// même au texte inchangé, ou « (retirée) » si elle n'a plus de texte.
    #[test]
    fn a_provisional_sentence_is_always_followed_up() {
        let (mut t, mut shown) = (Transcript::default(), Shown::default());
        say(&mut t, 0, "À jeudi.", true);
        say(&mut t, 1, "Euh", true);
        say(&mut t, 2, "", true);
        let ends = |news: Vec<String>| {
            let end = |line: &String| line.split_once(')').unwrap().1.trim().to_owned();
            news.iter().map(end).collect::<Vec<_>>()
        };
        let first = ["(provisoire) À jeudi.", "(provisoire) Euh"];
        assert_eq!(ends(shown.news(&t)), first);
        say(&mut t, 0, "À jeudi.", false);
        say(&mut t, 1, "", false);
        say(&mut t, 2, "", false);
        assert_eq!(ends(shown.news(&t)), ["À jeudi.", "(retirée)"]);
        assert!(shown.news(&t).is_empty());
    }

    /// Les langues sont nommées, pas montrées par leur code.
    #[test]
    fn the_opening_names_the_languages() {
        let mut cfg = voxbridge_core::config::AppConfig::default();
        cfg.subtitles.app = Some("Firefox".into());
        cfg.subtitles.app_language = Lang::new("en-US");
        cfg.subtitles.mic_enabled = true;
        cfg.subtitles.mic_language = Lang::new("fr");
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        cfg.subtitles.translate = true;
        cfg.subtitles.translate_language = Lang::new("de");
        assert_eq!(
            opening(&SubtitleSettings::from_config(&cfg), true),
            [
                "Interlocuteur : application « Firefox », langue : anglais (États-Unis)",
                "Moi : micro par défaut, langue : français",
                "Interlocuteur : traduit en allemand, par Hy-MT3 sur cette machine",
            ]
        );
        let translation = |cfg: &_| opening(&SubtitleSettings::from_config(cfg), true).remove(2);
        cfg.subtitles.translate_language = Lang::new("en-GB");
        assert_eq!(
            translation(&cfg),
            "Interlocuteur : déjà en anglais (États-Unis), rien à traduire"
        );
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        assert!(translation(&cfg).contains("traduit en anglais (Royaume-Uni), par "));
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        cfg.subtitles.app_language = Lang::new("auto");
        let lines = opening(&SubtitleSettings::from_config(&cfg), true);
        assert!(lines[0].ends_with(", langue : automatique"), "{lines:?}");
        assert!(lines[2].contains("traduit en"), "{lines:?}");
    }

    /// Lu à l'arrêt aussi : un avis de la fin est dit, une voie en échec
    /// comptée.
    #[test]
    fn failures_are_counted_among_the_events() {
        let (events, heard) = mpsc::channel();
        let (voice, message) = (Voice::Them, String::from("Hy-MT3 trop lent"));
        let notice = SubtitleEvent::Notice {
            voice,
            message: message.clone(),
        };
        events.send(notice).unwrap();
        events
            .send(SubtitleEvent::Failed { voice, message })
            .unwrap();
        assert_eq!(tell_events(&heard, 1.0), 1);
        assert_eq!(tell_events(&heard, 2.0), 0);
    }
}
