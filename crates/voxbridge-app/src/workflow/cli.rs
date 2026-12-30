//! `voxbridge workflow` : les mêmes enchaînements que la page, depuis le
//! terminal.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::transcript::Voice;
use voxbridge_core::workflow::{Output, Source};

use super::{Input, Progress, Setup, plain, run as execute, store};
use crate::analyze::{self, cli::Steps};
use crate::flows::SharedPw;
use crate::record::voice_of;
use crate::terminal::{say, tell};

#[derive(Debug, Args)]
pub struct WorkflowArgs {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Les workflows enregistrés.
    List,
    /// En exécute un.
    Run {
        /// Identifiant ou nom.
        workflow: String,
        /// Fichiers audio ou vidéo (pour une prise au micro : joués à sa place) ;
        /// le micro d'un enregistrement de voxbridge, donné avec d'autres sons, est
        /// étiqueté « Moi ».
        #[arg(long)]
        file: Vec<PathBuf>,
        /// Texte de départ.
        #[arg(long)]
        text: Option<String>,
        /// Dossier des fichiers écrits (sinon celui des enregistrements).
        #[arg(long)]
        folder: Option<PathBuf>,
    },
}

pub fn run(args: WorkflowArgs) -> Result<()> {
    let stored = store::load();
    if let Some(why) = &stored.read_only {
        tell!("{why}");
    }
    let (wanted, files, text, folder) = match args.action {
        Action::List => {
            for w in &stored.workflows.list {
                println!("{}\t{}\t{:?}", w.id, w.name, w.source);
            }
            return Ok(());
        }
        Action::Run {
            workflow,
            file,
            text,
            folder,
        } => (workflow, file, text, folder),
    };
    let workflow = stored
        .workflows
        .find(&wanted)
        .with_context(|| format!("workflow inconnu : {wanted}"))?;
    // Arrêté par Ctrl+C : le texte des étapes déjà faites s'imprime.
    let stop = crate::monitor::stop_flag()?;
    // Prise dont le fichier est abîmé : ce qui n'en est pas lu.
    let mut cut = None;
    let input = match workflow.source {
        Source::Text => Input::Text(text.context("--text est nécessaire")?),
        Source::Files => {
            anyhow::ensure!(!files.is_empty(), "--file est nécessaire");
            Input::Files(voiced(files))
        }
        Source::Microphone => {
            let (samples, missing) = take(&files, &stop)?;
            cut = missing;
            Input::Take(Arc::new(samples))
        }
    };
    if let Some(cut) = &cut {
        tell!("{cut}");
    }
    let live = crate::settings::for_command()?;
    let cfg = live.cfg;
    let pw: Option<SharedPw> = workflow
        .outputs
        .contains(&Output::Play)
        .then(voxbridge_audio_pw::PwThread::spawn)
        .transpose()?
        .map(|pw| Arc::new(Mutex::new(pw)));
    let setup = Setup::new(&cfg, folder, pw);
    let started = Instant::now();
    let at = || started.elapsed().as_secs_f64();
    let last = Mutex::new(std::collections::BTreeMap::new());
    let steps = Steps::default();
    let report = |progress: Progress| match progress {
        Progress::Notice(n) => tell!("{n}"),
        Progress::Step { step } => tell!("[{:6.1} s] étape {}", at(), step + 1),
        Progress::Text { step, phrases } => {
            last.locked().insert(step, plain(&phrases));
        }
        Progress::Listening(progress) => {
            if let Some(step) = steps.line(&progress) {
                tell!("[{:6.1} s] {step}", at());
            }
        }
    };
    let outcome = execute(workflow, input, &setup, &stop, &report).map_err(anyhow::Error::msg)?;
    for (step, text) in last.into_inner().unwrap_or_else(PoisonError::into_inner) {
        say!("--- étape {}\n{text}", step + 1);
    }
    if let Some(copy) = outcome.copy {
        say!("--- presse-papiers\n{copy}");
    }
    for path in outcome.saved {
        say!("écrit : {}", path.display());
    }
    if let Some(why) = outcome.failure {
        anyhow::bail!(why);
    }
    anyhow::ensure!(
        !stop.load(Ordering::Relaxed),
        "arrêt demandé : workflow incomplet"
    );
    // Un texte incomplet n'est pas un succès pour qui lance la commande.
    if let Some(cut) = cut {
        anyhow::bail!(cut);
    }
    tell!("[{:6.1} s] terminé", at());
    Ok(())
}

/// La prise jouée par un fichier, et ce qui lui manque s'il est abîmé.
fn take(files: &[PathBuf], stop: &AtomicBool) -> Result<(Vec<f32>, Option<String>)> {
    let [file] = files else {
        anyhow::bail!("un --file, et un seul, joue la prise");
    };
    let cancelled = || stop.load(Ordering::Relaxed);
    let report = |progress| {
        if let analyze::Progress::Notice(n) = progress {
            tell!("{n}");
        }
    };
    analyze::read_sound(file, &cancelled, &report).map_err(anyhow::Error::msg)
}

/// Chaque fichier et sa voix. Le micro sans autre son, même en plusieurs prises,
/// a pu entendre toute la salle : ses voix restent à distinguer.
fn voiced(files: Vec<PathBuf>) -> Vec<(PathBuf, Voice)> {
    let others = files.iter().any(|f| voice_of(f) == Voice::Them);
    let voiced = |file: PathBuf| {
        let voice = if others { voice_of(&file) } else { Voice::Them };
        (file, voice)
    };
    files.into_iter().map(voiced).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::silent_wav;

    #[test]
    fn the_microphone_is_me_only_next_to_another_sound() {
        let voices = |names: &[&str]| -> Vec<Voice> {
            let files = names.iter().map(PathBuf::from).collect();
            voiced(files).into_iter().map(|(_, voice)| voice).collect()
        };
        let mic = "séance-2026-12-22-09h34m05-micro.opus";
        let later = "séance-2026-12-22-10h50m12-micro.opus";
        assert_eq!(voices(&[mic]), [Voice::Them]);
        assert_eq!(voices(&[mic, later]), [Voice::Them, Voice::Them]);
        assert_eq!(voices(&[mic, "appel.wav"]), [Voice::Me, Voice::Them]);
    }

    /// Un fichier abîmé ou en trop ne passe pas pour la prise entière.
    #[test]
    fn a_take_says_what_it_leaves_out() {
        let path = silent_wav("prise", 4);
        let go = AtomicBool::new(false);
        let whole = take(std::slice::from_ref(&path), &go);
        let two = take(&[path.clone(), path.clone()], &go);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let half = take(std::slice::from_ref(&path), &go);
        std::fs::remove_file(&path).unwrap();
        let (whole, half) = (whole.unwrap(), half.unwrap());
        assert!(whole.1.is_none() && half.1.is_some());
        assert!(!half.0.is_empty() && half.0.len() < whole.0.len());
        assert!(two.is_err() && take(&[], &go).is_err());
    }
}
