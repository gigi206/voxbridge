//! `voxbridge analyze` : la même analyse que la page, depuis le terminal.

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
use crate::monitor;
use crate::seance::{SharedTranscript, lock_transcript};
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
        exports::check(out)?;
    }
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
        language: Lang::new(&args.lang),
        speakers: args.speakers.map(|engine| Speakers {
            engine: match engine {
                SpeakersArg::Precise => SpeakerEngine::Precise,
                SpeakersArg::Light => SpeakerEngine::Light,
            },
            gpu: GPU_BUILD,
        }),
        translate: args.translate.as_deref().map(Lang::new),
    };
    job.ready().map_err(anyhow::Error::msg)?;
    // Arrêtée par Ctrl+C : ce qui est transcrit s'écrit et s'imprime.
    let stop = monitor::stop_flag()?;
    analyze_and_write(&job, args.out.as_deref(), &stop)
}

fn analyze_and_write(job: &Job, out: Option<&Path>, stop: &AtomicBool) -> Result<()> {
    let transcript = SharedTranscript::default();
    let t0 = Instant::now();
    let report = |progress: Progress| match progress {
        Progress::Notice(n) => tell!("{n}"),
        Progress::Transcribing { done, total } if done % 10 != 0 && done + 1 != total => {}
        other => tell!("[{:6.1} s] {other:?}", t0.elapsed().as_secs_f64()),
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
            written = exports::write([
                (with_added_extension(out, "srt"), transcript.to_srt(view)),
                (with_added_extension(out, "txt"), text.clone()),
            ]);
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

/// `<out>.<ext>` : l'extension s'ajoute, sans remplacer un « .v2 » du nom.
fn with_added_extension(out: &Path, ext: &str) -> PathBuf {
    let mut name = out.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{job_of, service, silent_wav};
    use super::*;

    /// Arrêtée avant la première phrase, l'analyse le dit, et ne vide pas les
    /// fichiers d'une autre.
    #[test]
    fn an_early_stop_leaves_the_files_alone() {
        let path = silent_wav("arrêt", 1);
        let text = with_added_extension(&path, "txt");
        std::fs::write(&text, "déjà là").unwrap();
        let job = job_of(&path, service());
        let done = analyze_and_write(&job, Some(&path), &AtomicBool::new(true));
        let kept = std::fs::read_to_string(&text).unwrap();
        let written = with_added_extension(&path, "srt").exists();
        for file in [path, text] {
            std::fs::remove_file(file).unwrap();
        }
        assert!(done.unwrap_err().to_string().contains("arrêt demandé"));
        assert!(kept == "déjà là" && !written);
    }

    #[test]
    fn a_dot_in_the_output_name_is_kept() {
        let out = Path::new("/tmp/reunion.v2");
        assert_eq!(
            with_added_extension(out, "srt"),
            Path::new("/tmp/reunion.v2.srt")
        );
    }
}
