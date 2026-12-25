//! `voxbridge analyze` : la même analyse que la page, depuis le terminal.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::Result;
use clap::{Args, ValueEnum};
use voxbridge_core::config::{Lang, LocalAsr, SpeakerEngine, TranslatedView};
use voxbridge_core::transcript::Voice;

use super::{Job, Progress, Sound, Speakers, run as analyze};
use crate::dictation::listeners::Listener;
use crate::exports;
use crate::seance::{SharedTranscript, lock_transcript};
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
    let transcript = SharedTranscript::default();
    let t0 = Instant::now();
    let report = |progress: Progress| match progress {
        Progress::Notice(n) => eprintln!("{n}"),
        Progress::Transcribing { done, total } if done % 10 != 0 && done + 1 != total => {}
        other => eprintln!("[{:6.1} s] {other:?}", t0.elapsed().as_secs_f64()),
    };
    let done = analyze(&job, &transcript, &AtomicBool::new(false), &report);
    let transcript = lock_transcript(&transcript);
    // Échec en route : ce qui est transcrit s'imprime et s'écrit quand même.
    let mut written = Ok(());
    if done.is_ok() || !transcript.phrases().is_empty() {
        let view = TranslatedView::Both;
        print!("{}", transcript.to_text(view));
        if let Some(out) = args.out {
            written = exports::write([
                (with_added_extension(&out, "srt"), transcript.to_srt(view)),
                (with_added_extension(&out, "txt"), transcript.to_text(view)),
            ]);
        }
    }
    let done = done.map_err(anyhow::Error::msg)?;
    written?;
    let elapsed = t0.elapsed().as_secs_f64();
    eprintln!("{} phrases en {elapsed:.1} s", done.segments);
    // Un texte incomplet n'est pas un succès pour qui lance la commande.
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
    use super::*;

    #[test]
    fn a_dot_in_the_output_name_is_kept() {
        let out = Path::new("/tmp/reunion.v2");
        assert_eq!(
            with_added_extension(out, "srt"),
            Path::new("/tmp/reunion.v2.srt")
        );
    }
}
