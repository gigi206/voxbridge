//! Réponse en flux reçue ligne par ligne dans son propre fil : une connexion
//! muette ne retient ni l'arrêt demandé, ni l'échec.

use std::io::{self, BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::http::MAX_ANSWER;

/// Un arrêt demandé est vu au plus tard après ce temps.
const CANCEL_CHECK: Duration = Duration::from_millis(100);

/// Ce qu'a donné l'attente d'une ligne.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next<T> {
    Line(T),
    /// Plus rien ne viendra.
    End,
    /// Rien pendant tout le silence permis.
    Silent,
    Cancelled,
}

/// La ligne suivante de `lines`, ou pourquoi elle ne vient pas. `silence`
/// compte depuis cet appel : le traitement de la ligne d'avant n'en est pas.
pub(crate) fn next<T>(lines: &Receiver<T>, silence: Duration, cancel: &AtomicBool) -> Next<T> {
    let since = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Next::Cancelled;
        }
        let left = silence.saturating_sub(since.elapsed());
        match lines.recv_timeout(left.min(CANCEL_CHECK)) {
            Ok(line) => return Next::Line(line),
            Err(RecvTimeoutError::Disconnected) => return Next::End,
            Err(RecvTimeoutError::Timeout) if since.elapsed() >= silence => return Next::Silent,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Lignes de `body`, lues dans un fil tant que quelqu'un les attend ; une
/// erreur est la dernière.
pub(crate) fn of(body: ureq::Body) -> io::Result<Receiver<io::Result<String>>> {
    let (lines, received) = mpsc::channel();
    std::thread::Builder::new()
        .name("réponse".into())
        .spawn(move || {
            let body = body.into_with_config().limit(MAX_ANSWER);
            for line in BufReader::new(body.reader()).lines() {
                let last = line.is_err();
                if lines.send(line).is_err() || last {
                    break;
                }
            }
        })?;
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn a_wait_ends_on_a_line_the_end_a_silence_or_a_stop() {
        let go = AtomicBool::new(false);
        let (lines, received) = mpsc::channel();
        lines.send("a").unwrap();
        assert_eq!(next(&received, LONG, &go), Next::Line("a"));
        let short = Duration::from_millis(30);
        assert_eq!(next(&received, short, &go), Next::Silent);
        assert_eq!(
            next(&received, LONG, &AtomicBool::new(true)),
            Next::Cancelled
        );
        drop(lines);
        assert_eq!(next(&received, LONG, &go), Next::End);
    }
}
