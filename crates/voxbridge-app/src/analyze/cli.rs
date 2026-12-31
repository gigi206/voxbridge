//! `voxbridge analyze` : la même analyse que la page, depuis le terminal.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::Result;
use clap::{Args, ValueEnum};
use voxbridge_core::config::{Lang, LocalAsr, SpeakerEngine, TranslatedView};
use voxbridge_core::transcript::Voice;

use super::{Job, Progress, Sound, Speakers, run as analyze};
use crate::dictation::listeners::Listener;
use crate::exports;
use crate::language_names::lang_name;
use crate::monitor;
use crate::seance::{SharedTranscript, lock_transcript};
use crate::settings;
use crate::subtitles::cli::ComputeArg;
use crate::terminal::{say, tell};
use voxbridge_sherpa::diarize::GPU_BUILD;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum EngineArg {
    Cohere,
    Nemotron,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SpeakersArg {
    Precise,
    Light,
}

#[derive(Debug, Args)]
pub struct AnalyzeArgs {
    /// Fichiers audio ou vidéo (les autres voix).
    files: Vec<PathBuf>,
    /// Fichiers de votre micro (étiquetés « Moi »).
    #[arg(long = "me")]
    mine: Vec<PathBuf>,
    #[arg(long, value_enum, default_value_t = EngineArg::Cohere)]
    engine: EngineArg,
    /// Langue parlée.
    #[arg(long, default_value = "fr-FR")]
    lang: String,
    /// Distinguer les interlocuteurs.
    #[arg(long, value_enum)]
    speakers: Option<SpeakersArg>,
    /// Calcul de la distinction précise (défaut : configuration) ; `carte` :
    /// carte graphique, version CUDA seulement.
    #[arg(long, value_enum, requires = "speakers")]
    calcul: Option<ComputeArg>,
    /// Traduire vers cette langue (Hy-MT3).
    #[arg(long)]
    translate: Option<String>,
    /// Sorties : `<out>.srt` et `<out>.txt` (aucune : affichage seul).
    #[arg(long)]
    out: Option<PathBuf>,
}

pub fn run(args: AnalyzeArgs) -> Result<()> {
    let files: Vec<(PathBuf, Voice)> = args
        .files
        .into_iter()
        .map(|f| (f, Voice::Them))
        .chain(args.mine.into_iter().map(|f| (f, Voice::Me)))
        .collect();
    anyhow::ensure!(!files.is_empty(), "aucun fichier");
    if let Some(out) = &args.out {
        check_out(out)?;
    }
    let speakers = args.speakers.map(|engine| speakers_of(engine, args.calcul));
    let language = Lang::new(&args.lang);
    let job = Job {
        sounds: files
            .into_iter()
            .map(|(path, voice)| (Sound::File(path), voice))
            .collect(),
        backups: Vec::new(),
        listener: Listener::Local(match args.engine {
            EngineArg::Cohere => LocalAsr::Cohere,
            EngineArg::Nemotron => LocalAsr::Nemotron,
        }),
        translate: target(&language, args.translate.as_deref()),
        language,
        speakers: speakers.transpose()?,
    };
    job.ready().map_err(anyhow::Error::msg)?;
    // Arrêtée par Ctrl+C : ce qui est transcrit s'écrit et s'imprime.
    let stop = monitor::stop_flag()?;
    analyze_and_write(&job, args.out.as_deref(), &stop)
}

/// Langue où traduire ; aucune, et c'est dit, si le son y est déjà.
fn target(spoken: &Lang, asked: Option<&str>) -> Option<Lang> {
    let to = Lang::new(asked?);
    if spoken.same_language(&to) {
        tell!("déjà en {}, rien à traduire", lang_name(spoken));
        return None;
    }
    Some(to)
}

/// Qui distingue les voix, et où : ce que dit la commande, sinon le réglage.
fn speakers_of(engine: SpeakersArg, calcul: Option<ComputeArg>) -> Result<Speakers> {
    let card = match calcul {
        Some(at) => at.card()?,
        None => settings::for_command()?.cfg.subtitles.speakers_gpu,
    };
    Ok(Speakers {
        engine: match engine {
            SpeakersArg::Precise => SpeakerEngine::Precise,
            SpeakersArg::Light => SpeakerEngine::Light,
        },
        gpu: card && GPU_BUILD,
    })
}

/// Où en est une analyse, au terminal : chaque étape, et le compte des
/// phrases quand il a avancé d'une dizaine (elles arrivent par lots).
#[derive(Default)]
pub(crate) struct Steps {
    said: Cell<Option<usize>>,
}

impl Steps {
    pub(crate) fn line(&self, progress: &Progress) -> Option<String> {
        Some(match progress {
            Progress::Reading { name, part: None } => format!("lecture de {name}"),
            Progress::Reading { .. } | Progress::Notice(_) => return None,
            Progress::Speakers => "distinction des voix".to_owned(),
            Progress::Loading => "chargement".to_owned(),
            &Progress::Transcribing { done, total } => {
                let far = |said| done < said || done >= said + 10;
                if !self.said.get().is_none_or(far) {
                    return None;
                }
                self.said.set(Some(done));
                format!("phrases {done}/{total}")
            }
            Progress::Translating => "traduction".to_owned(),
        })
    }
}

fn analyze_and_write(job: &Job, out: Option<&Path>, stop: &AtomicBool) -> Result<()> {
    let transcript = SharedTranscript::default();
    let t0 = Instant::now();
    let steps = Steps::default();
    let report = |progress: Progress| {
        if let Progress::Notice(n) = &progress {
            tell!("{n}");
        } else if let Some(step) = steps.line(&progress) {
            tell!("[{:6.1} s] {step}", t0.elapsed().as_secs_f64());
        }
    };
    let done = analyze(job, &transcript, stop, &report);
    let stopped = stop.load(Ordering::Relaxed);
    let transcript = lock_transcript(&transcript);
    // Échec ou arrêt en route : ce qui est transcrit s'écrit et s'imprime quand
    // même ; rien encore, un fichier déjà là n'est pas vidé.
    let mut written = Ok(());
    if (done.is_ok() && !stopped) || !transcript.phrases().is_empty() {
        let view = TranslatedView::Both;
        let text = transcript.to_text(view);
        if let Some(out) = out {
            let [srt, txt] = outputs(out);
            written = exports::write([(&srt, transcript.to_srt(view)), (&txt, text.clone())]);
            if written.is_ok() {
                tell!("écrit : {}, {}", srt.display(), txt.display());
            }
        }
        if !text.is_empty() {
            say!("{}", text.trim_end());
        }
    }
    let done = done.map_err(anyhow::Error::msg)?;
    written?;
    let elapsed = t0.elapsed().as_secs_f64();
    tell!("{} phrases en {elapsed:.1} s", done.segments);
    // Un texte incomplet n'est pas un succès pour qui lance la commande.
    anyhow::ensure!(!stopped, "arrêt demandé : texte incomplet");
    let missing: Vec<String> = done.missing().collect();
    anyhow::ensure!(missing.is_empty(), "{}", missing.join("\n"));
    Ok(())
}

/// Un dossier du même nom que `out` ne gêne pas : seuls les fichiers comptent.
fn check_out(out: &Path) -> Result<()> {
    anyhow::ensure!(
        exports::named(out),
        "{} : un nom de fichier est attendu, pas un dossier",
        out.display()
    );
    outputs(out)
        .iter()
        .try_for_each(|path| exports::check(path))
}

/// `<out>.srt` et `<out>.txt` : l'extension s'ajoute, sans remplacer un « .v2 »
/// du nom.
fn outputs(out: &Path) -> [PathBuf; 2] {
    ["srt", "txt"].map(|ext| out.with_added_extension(ext))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{job_of, service, silent_wav};
    use super::*;

    /// Déjà dans la langue demandée : rien à traduire.
    #[test]
    fn a_file_already_in_the_language_asked_is_not_translated() {
        let to = |spoken: &str, asked| target(&Lang::new(spoken), asked);
        assert_eq!(to("fr-FR", Some("fr")), None);
        assert_eq!(to("fr-FR", None), None);
        for spoken in ["fr-FR", "auto"] {
            assert_eq!(to(spoken, Some("en")), Some(Lang::new("en")));
        }
    }

    /// Arrêtée avant la première phrase, l'analyse le dit, et ne vide pas les
    /// fichiers d'une autre.
    #[test]
    fn an_early_stop_leaves_the_files_alone() {
        let path = silent_wav("arrêt", 1);
        let [srt, text] = outputs(&path);
        std::fs::write(&text, "déjà là").unwrap();
        let job = job_of(&path, service());
        let done = analyze_and_write(&job, Some(&path), &AtomicBool::new(true));
        let kept = std::fs::read_to_string(&text).unwrap();
        let written = srt.exists();
        for file in [path, text] {
            std::fs::remove_file(file).unwrap();
        }
        assert!(done.unwrap_err().to_string().contains("arrêt demandé"));
        assert!(kept == "déjà là" && !written);
    }

    /// « --out réunion » écrit « réunion.srt », même à côté d'un dossier
    /// « réunion ».
    #[test]
    fn a_folder_of_the_same_name_is_no_obstacle() {
        let dir = std::env::temp_dir().join(format!("voxbridge-out-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("réunion.v2")).unwrap();
        let checked = [
            dir.join("réunion.v2"),
            dir.join("réunion.v2/"),
            dir.join("absent/réunion"),
        ]
        .map(|out| check_out(&out).is_ok());
        let [srt, txt] = outputs(Path::new("réunion.v2"));
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(checked, [true, false, false]);
        assert_eq!(
            [srt, txt],
            ["réunion.v2.srt", "réunion.v2.txt"].map(PathBuf::from)
        );
    }

    /// Une ligne par étape, en français ; les phrases par lots, quel que soit
    /// leur nombre.
    #[test]
    fn progress_is_said_in_words_and_not_for_each_phrase() {
        let steps = Steps::default();
        let read = |part| Progress::Reading {
            name: "a.wav".into(),
            part,
        };
        assert_eq!(steps.line(&read(None)).unwrap(), "lecture de a.wav");
        assert_eq!(steps.line(&read(Some(0.4))), None);
        let said: Vec<String> = [0, 6, 12, 18, 24, 4]
            .into_iter()
            .filter_map(|done| steps.line(&Progress::Transcribing { done, total: 30 }))
            .collect();
        assert_eq!(
            said,
            [
                "phrases 0/30",
                "phrases 12/30",
                "phrases 24/30",
                "phrases 4/30"
            ]
        );
    }
}
