//! `voxbridge workflow` : les mêmes enchaînements que la page, depuis le
//! terminal.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use voxbridge_core::stt::STT_RATE;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::transcript::Voice;
use voxbridge_core::workflow::{Output, Source};

use super::{Input, Progress, Setup, plain, run as execute, store};
use crate::analyze;
use crate::flows::SharedPw;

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
        /// Fichiers audio ou vidéo (pour une prise au micro : joués à sa place).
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
        eprintln!("{why}");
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
    let input = match workflow.source {
        Source::Text => Input::Text(text.context("--text est nécessaire")?),
        Source::Files => {
            anyhow::ensure!(!files.is_empty(), "--file est nécessaire");
            Input::Files(files.into_iter().map(|f| (f, Voice::Them)).collect())
        }
        Source::Microphone => {
            let file = files.first().context("--file joue la prise")?;
            let mut samples = Vec::new();
            voxbridge_media::decode(file, STT_RATE, &mut |block, _| {
                samples.extend_from_slice(block);
                !stop.load(Ordering::Relaxed)
            })
            .map_err(anyhow::Error::msg)?;
            Input::Take(Arc::new(samples))
        }
    };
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
    let report = |progress: Progress| match progress {
        Progress::Notice(n) => eprintln!("{n}"),
        Progress::Step { step } => eprintln!("[{:6.1} s] étape {}", at(), step + 1),
        Progress::Text { step, phrases } => {
            last.locked().insert(step, plain(&phrases));
        }
        Progress::Listening(analyze::Progress::Transcribing { done, total }) if done % 20 == 0 => {
            eprintln!("[{:6.1} s] phrases {done}/{total}", at());
        }
        Progress::Listening(_) => {}
    };
    let outcome = execute(workflow, input, &setup, &stop, &report).map_err(anyhow::Error::msg)?;
    for (step, text) in last.into_inner().unwrap_or_else(PoisonError::into_inner) {
        println!("--- étape {}\n{text}", step + 1);
    }
    if let Some(copy) = outcome.copy {
        println!("--- presse-papiers\n{copy}");
    }
    for path in outcome.saved {
        println!("écrit : {}", path.display());
    }
    if let Some(why) = outcome.failure {
        anyhow::bail!(why);
    }
    anyhow::ensure!(
        !stop.load(Ordering::Relaxed),
        "arrêt demandé : workflow incomplet"
    );
    eprintln!("[{:6.1} s] terminé", at());
    Ok(())
}
