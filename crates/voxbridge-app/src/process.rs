//! Programmes lancés pour une réponse (`nvidia-smi`, `gsettings`,
//! `llama-server --list-devices`) : jamais attendus sans fin.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::i18n::tr;

/// Rythme de l'attente.
const POLL: Duration = Duration::from_millis(10);
/// Temps laissé, au-delà de l'échéance, pour lire ce qu'un programme fini a
/// écrit.
const DRAIN: Duration = Duration::from_millis(100);

/// Commande lançant `program` depuis `/` : llama.cpp charge aussi des
/// bibliothèques du dossier courant, qui serait sinon celui d'où voxbridge a
/// été lancé (téléchargements, dépôt cloné…). Tout chemin passé est absolu.
pub(crate) fn from_root(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir("/");
    command
}

/// Comme [`Command::output`], avec une échéance : au-delà de `limit`, le
/// programme est tué et l'erreur est de genre [`std::io::ErrorKind::TimedOut`].
pub(crate) fn output_within(command: &mut Command, limit: Duration) -> std::io::Result<Output> {
    let deadline = Instant::now() + limit;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Lues pendant l'attente : un tuyau plein retiendrait le programme.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(no_answer());
        }
        std::thread::sleep(POLL);
    };
    // Un descendant peut garder un tuyau ouvert après la fin du programme.
    let read = |pipe: mpsc::Receiver<Vec<u8>>| {
        let left = deadline.saturating_duration_since(Instant::now());
        pipe.recv_timeout(left.max(DRAIN)).map_err(|_| no_answer())
    };
    Ok(Output {
        status,
        stdout: read(stdout)?,
        stderr: read(stderr)?,
    })
}

/// Lit `pipe` jusqu'au bout dans un fil, et rend ce qu'il a lu.
fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut all);
        }
        let _ = tx.send(all);
    });
    rx
}

fn no_answer() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        tr!("process.no_answer_in_time"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_program_that_hangs_is_stopped_at_the_limit() {
        let t = Instant::now();
        let out = output_within(&mut sh("exec sleep 30"), Duration::from_millis(200));
        assert_eq!(out.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    /// Plus qu'un tuyau n'en garde (64 Kio) : lu pendant l'attente.
    #[test]
    fn a_long_answer_is_read_whole() {
        let out = output_within(
            &mut sh("head -c 300000 /dev/zero; echo fin >&2"),
            Duration::from_secs(20),
        )
        .expect("réponse");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 300_000);
        assert_eq!(out.stderr, b"fin\n");
    }
}
