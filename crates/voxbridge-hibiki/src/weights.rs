//! Poids Hibiki : emplacement local à une révision épinglée (pas de « main »
//! mouvant) et téléchargement vérifié (SHA-256) depuis Hugging Face.

use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use voxbridge_core::config::HibikiWeights;

/// Révision Hugging Face et fichiers attendus (nom, taille, SHA-256), relevés
/// et vérifiés au spike S-b1.
struct Pinned {
    revision: &'static str,
    files: &'static [(&'static str, u64, &'static str)],
}

fn pinned(weights: HibikiWeights) -> Option<Pinned> {
    match weights {
        HibikiWeights::Q8 => Some(Pinned {
            revision: "f1773534bf30050b3a372b14c3f62603d9f1fbfd",
            files: &[
                (
                    "config.toml",
                    1_171,
                    "132a1bb5b59a669c1f4caaa1a975e7eed014d585cd96ab873287c351b5f44058",
                ),
                (
                    "tokenizer_spm_48k_multi6_2.model",
                    857_314,
                    "c22110fb855aa049e17346ea2e88355bdd664f06cbfd09948380ab5e85b39697",
                ),
                (
                    "mimi-dbaa9758@125.safetensors",
                    384_644_900,
                    "31c14cf365353131094e8248150c6fe58e8642cf91899c50d9e450f861630e55",
                ),
                (
                    "hibiki-rs-dc2cf5a5@80.q8.gguf",
                    1_913_122_976,
                    "6a56c0b6ecf7fc8000c7cfe221ae58e65e2643fb90aec0352b7a999d4fc48615",
                ),
            ],
        }),
        // Relevé sur l'API Hugging Face (empreintes LFS) ; config.toml haché
        // après téléchargement : seul `moshi_name` diffère de celui de Q8.
        HibikiWeights::Q6k => Some(Pinned {
            revision: "b9d459b39898c3fc3556273ff8c006b75fac6110",
            files: &[
                (
                    "config.toml",
                    1_172,
                    "ef616551db8aef4b2f13f56d6f60cae19a053d580e237966964fd7165fce3685",
                ),
                (
                    "tokenizer_spm_48k_multi6_2.model",
                    857_314,
                    "c22110fb855aa049e17346ea2e88355bdd664f06cbfd09948380ab5e85b39697",
                ),
                (
                    "mimi-dbaa9758@125.safetensors",
                    384_644_900,
                    "31c14cf365353131094e8248150c6fe58e8642cf91899c50d9e450f861630e55",
                ),
                (
                    "hibiki-rs-dc2cf5a5@80.q6k.gguf",
                    1_477_236_160,
                    "2e274e64499e46666eaaf651de6229b788d64cd279a12be3b79d7dded680779f",
                ),
            ],
        }),
    }
}

/// Fichier identique (même nom, taille et SHA-256) déjà présent dans un de
/// ces dossiers : Mimi et le tokenizer sont communs aux variantes.
fn find_identical(
    dirs: impl IntoIterator<Item = PathBuf>,
    name: &str,
    size: u64,
    sha256: &str,
) -> Result<Option<PathBuf>, String> {
    for dir in dirs {
        let path = dir.join(name);
        if path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256 {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn target_dir(weights: HibikiWeights) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join(".cache/voxbridge/models")
            .join(weights.hf_repo())
            .join(pinned(weights)?.revision),
    )
}

/// Dossier des poids s'il est complet : tous les fichiers épinglés, à la
/// bonne taille (le SHA-256, 2,3 Go à relire, n'est vérifié qu'au
/// téléchargement). Un fichier tronqué rend les poids absents : le
/// téléchargement les répare.
pub fn local_dir(weights: HibikiWeights) -> Option<PathBuf> {
    let dir = target_dir(weights)?;
    is_complete(&dir, &pinned(weights)?).then_some(dir)
}

fn is_complete(dir: &Path, pin: &Pinned) -> bool {
    pin.files.iter().all(|&(name, size, _)| {
        dir.join(name)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == size)
    })
}

/// Taille totale à télécharger, en octets.
pub fn download_size(weights: HibikiWeights) -> Option<u64> {
    Some(pinned(weights)?.files.iter().map(|(_, size, _)| size).sum())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub file: String,
    pub done: u64,
    pub total: u64,
}

/// Télécharge les poids dans un dossier `.partial`, vérifie chaque fichier
/// (taille et SHA-256) puis renomme le dossier : les poids ne sont jamais
/// vus comme présents s'ils sont incomplets.
pub fn download(
    weights: HibikiWeights,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let pin = pinned(weights).ok_or("révision non épinglée pour ces poids")?;
    let dir = target_dir(weights).ok_or("dossier personnel introuvable")?;
    let url = |name: &str| {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            weights.hf_repo(),
            pin.revision,
            name.replace('@', "%40")
        )
    };
    // Mimi et le tokenizer des autres variantes déjà présentes.
    let others = || {
        HibikiWeights::ALL
            .into_iter()
            .filter(|&w| w != weights)
            .filter_map(local_dir)
            .collect()
    };
    install(&dir, &pin, url, others, on_progress, cancel, LIMITS)?;
    Ok(dir)
}

/// Rend `dir` complet pour `pin` (voir [`download`]).
fn install(
    dir: &Path,
    pin: &Pinned,
    url: impl Fn(&str) -> String,
    others: impl Fn() -> Vec<PathBuf>,
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    if is_complete(dir, pin) {
        return Ok(());
    }
    let parent = dir.parent().ok_or("dossier des poids invalide")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    // Un seul téléchargement à la fois (interface et `download-weights`) :
    // verrou libéré à la fin de cette fonction, même en cas d'erreur.
    let lock = File::create(dir.with_extension("lock")).map_err(|e| e.to_string())?;
    lock.try_lock()
        .map_err(|_| "téléchargement déjà en cours dans un autre voxbridge".to_owned())?;
    if is_complete(dir, pin) {
        return Ok(());
    }
    let partial = dir.with_extension("partial");
    // Dossier final incomplet (fichier tronqué ou disparu) : il redevient un
    // dossier partiel, dont les fichiers intacts ne sont pas retéléchargés.
    if dir.exists() {
        if partial.exists() {
            return Err(format!(
                "{} incomplet et {} présent : supprimer l'un des deux",
                dir.display(),
                partial.display()
            ));
        }
        std::fs::rename(dir, &partial).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    let total: u64 = pin.files.iter().map(|(_, size, _)| size).sum();
    let mut done_before = 0u64;
    for &(name, size, sha256) in pin.files {
        let path = partial.join(name);
        // Reprise : un fichier déjà complet et vérifié n'est pas retéléchargé.
        let already =
            path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256;
        let reused = !already
            && match find_identical(others(), name, size, sha256)? {
                // Lien physique (même disque), sinon copie.
                Some(src) => std::fs::hard_link(&src, &path)
                    .or_else(|_| std::fs::copy(&src, &path).map(|_| ()))
                    .is_ok(),
                None => false,
            };
        if !already && !reused {
            fetch(&url(name), &path, size, sha256, cancel, limits, |n| {
                on_progress(&DownloadProgress {
                    file: name.to_owned(),
                    done: done_before + n,
                    total,
                })
            })?;
        }
        done_before += size;
        on_progress(&DownloadProgress {
            file: name.to_owned(),
            done: done_before,
            total,
        });
    }
    std::fs::rename(&partial, dir).map_err(|e| e.to_string())?;
    // Le renommage lui-même doit survivre à une coupure de courant.
    File::open(parent)
        .and_then(|d| d.sync_all())
        .map_err(|e| e.to_string())
}

/// Délais du téléchargement. ureq 3 n'a pas de délai d'inactivité, seulement
/// une durée maximale par étape : le fichier est lu par tranches (`Range`)
/// bornées dans le temps, pour qu'une connexion figée au milieu d'un fichier
/// de 1,9 Go soit détectée (et l'annulation prise en compte).
#[derive(Debug, Clone, Copy)]
struct FetchLimits {
    chunk: u64,
    connect: Duration,
    response: Duration,
    /// Durée maximale de réception d'une tranche ; une tranche inachevée
    /// (connexion lente ou figée) reprend où elle s'est arrêtée.
    body: Duration,
    /// Essais consécutifs sans aucun octet reçu avant d'abandonner.
    max_stalls: u32,
    /// Pause avant un nouvel essai sans aucun octet reçu.
    stall_pause: Duration,
}

const LIMITS: FetchLimits = FetchLimits {
    chunk: 16 << 20,
    connect: Duration::from_secs(15),
    response: Duration::from_secs(20),
    body: Duration::from_secs(20),
    max_stalls: 3,
    stall_pause: Duration::from_secs(2),
};

const CANCELLED: &str = "téléchargement annulé";

enum RangeError {
    Cancelled,
    /// Inutile de réessayer (refus du serveur, disque).
    Fatal(String),
    /// Délai dépassé, connexion coupée : on reprend où on en est.
    Transient(String),
}

fn fetch(
    url: &str,
    path: &Path,
    size: u64,
    sha256: &str,
    cancel: &AtomicBool,
    limits: FetchLimits,
    mut on_bytes: impl FnMut(u64),
) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(limits.connect))
        .timeout_recv_response(Some(limits.response))
        .timeout_recv_body(Some(limits.body))
        .build()
        .into();
    // Jamais d'écriture à travers un lien physique (fichier partagé avec une
    // autre variante) : nouveau fichier.
    let _ = std::fs::remove_file(path);
    let mut file = File::create(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut written = 0u64;
    let mut stalls = 0;
    while written < size {
        let start = written;
        let end = size.min(start + limits.chunk);
        let mut sink = |data: &[u8]| -> io::Result<()> {
            file.write_all(data)?;
            hasher.update(data);
            written += data.len() as u64;
            on_bytes(written);
            Ok(())
        };
        match read_range(&agent, url, start..end, size, cancel, &mut buf, &mut sink) {
            Ok(()) => stalls = 0,
            Err(RangeError::Cancelled) => return Err(CANCELLED.into()),
            Err(RangeError::Fatal(e)) => return Err(format!("{url} : {e}")),
            // Progrès malgré l'interruption : reprise immédiate.
            Err(RangeError::Transient(_)) if written > start => stalls = 0,
            Err(RangeError::Transient(e)) => {
                stalls += 1;
                if stalls >= limits.max_stalls {
                    return Err(format!("{url} : {e} ({stalls} essais sans réponse)"));
                }
                std::thread::sleep(limits.stall_pause);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    let got = hex(&hasher.finalize());
    if got != sha256 {
        let _ = std::fs::remove_file(path);
        return Err(format!(
            "{} : fichier corrompu (SHA-256 {got})",
            path.display()
        ));
    }
    Ok(())
}

/// Lit les octets `range` du fichier distant (de taille `size`) vers `sink`.
fn read_range(
    agent: &ureq::Agent,
    url: &str,
    range: Range<u64>,
    size: u64,
    cancel: &AtomicBool,
    buf: &mut [u8],
    sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), RangeError> {
    let (start, end) = (range.start, range.end);
    let last = end - 1;
    let response = match agent
        .get(url)
        .header("Range", format!("bytes={start}-{last}"))
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(code))
            if (400..500).contains(&code) && !matches!(code, 408 | 429) =>
        {
            return Err(RangeError::Fatal(format!("refus HTTP {code}")));
        }
        Err(e) => return Err(RangeError::Transient(e.to_string())),
    };
    if response.status() != 206 {
        return Err(RangeError::Fatal(format!(
            "lecture par tranches refusée (HTTP {})",
            response.status().as_u16()
        )));
    }
    let expected = format!("bytes {start}-{last}/{size}");
    let content_range = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if content_range != expected {
        return Err(RangeError::Fatal(format!(
            "tranche « {content_range} » reçue au lieu de « {expected} »"
        )));
    }
    let mut reader = response.into_body().into_reader().take(end - start);
    let mut received = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(RangeError::Cancelled);
        }
        let n = reader
            .read(buf)
            .map_err(|e| RangeError::Transient(e.to_string()))?;
        if n == 0 {
            break;
        }
        sink(&buf[..n]).map_err(|e| RangeError::Fatal(e.to_string()))?;
        received += n as u64;
    }
    if received < end - start {
        return Err(RangeError::Transient(format!(
            "tranche interrompue ({received}/{} octets)",
            end - start
        )));
    }
    Ok(())
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_is_pinned_with_its_four_files() {
        for weights in HibikiWeights::ALL {
            let pin = pinned(weights).unwrap();
            assert_eq!(pin.files.len(), 4, "{weights:?}");
            assert!(pin.files.iter().all(|(_, _, h)| h.len() == 64));
        }
        assert_eq!(download_size(HibikiWeights::Q8), Some(2_298_626_361));
        assert_eq!(download_size(HibikiWeights::Q6k), Some(1_862_739_546));
        // Mimi et le tokenizer sont communs : réutilisables d'une variante à l'autre.
        let (q8, q6k) = (
            pinned(HibikiWeights::Q8).unwrap(),
            pinned(HibikiWeights::Q6k).unwrap(),
        );
        assert_eq!(q8.files[1..3], q6k.files[1..3]);
    }

    #[test]
    fn identical_file_is_found_by_name_size_and_hash() {
        let root = std::env::temp_dir().join(format!("voxbridge-same-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("f"), b"abd").unwrap();
        std::fs::write(b.join("f"), b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let dirs = || [root.join("absent"), a.clone(), b.clone()];
        assert_eq!(
            find_identical(dirs(), "f", 3, abc).unwrap(),
            Some(b.join("f"))
        );
        assert_eq!(find_identical(dirs(), "f", 4, abc).unwrap(), None);
        assert_eq!(find_identical(dirs(), "g", 3, abc).unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    // ---------------------------------------------- téléchargement (local)

    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU32;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    /// Comportement du serveur de test.
    #[derive(Clone, Copy)]
    enum Serve {
        Ranges,
        /// La réponse se fige après cet octet, `n` fois.
        Stall {
            at: u64,
            times: u32,
        },
        /// Fichier entier (HTTP 200) même si une tranche est demandée.
        NoRanges,
    }

    struct Server {
        base: String,
        /// Requêtes reçues : (fichier, en-tête Range).
        requests: Arc<Mutex<Vec<(String, String)>>>,
    }

    /// Serveur HTTP local (une connexion par requête) qui sert `files`.
    fn serve(files: Vec<(&'static str, Vec<u8>)>, mode: Serve) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let (files, log) = (Arc::new(files), requests.clone());
        let stalls_left = Arc::new(AtomicU32::new(match mode {
            Serve::Stall { times, .. } => times,
            _ => 0,
        }));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, files, log, stalls_left) = (
                    stream.unwrap(),
                    files.clone(),
                    log.clone(),
                    stalls_left.clone(),
                );
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let first = lines.next().unwrap().unwrap();
                    let name = first.split(' ').nth(1).unwrap().trim_start_matches('/');
                    let mut range = String::new();
                    for line in lines.map(Result::unwrap) {
                        if line.is_empty() {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: ") {
                            range = v.to_owned();
                        }
                    }
                    log.lock().unwrap().push((name.to_owned(), range.clone()));
                    let data = &files.iter().find(|(n, _)| *n == name).unwrap().1;
                    let len = data.len() as u64;
                    let (first, last) = match range.strip_prefix("bytes=") {
                        Some(r) if !matches!(mode, Serve::NoRanges) => {
                            let (a, b) = r.split_once('-').unwrap();
                            (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap())
                        }
                        _ => {
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(data);
                            return;
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n\
                         Content-Range: bytes {first}-{last}/{len}\r\nConnection: close\r\n\r\n",
                        last - first + 1
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let mut body = &data[first as usize..=last as usize];
                    if let Serve::Stall { at, .. } = mode
                        && (first..=last).contains(&at)
                        && stalls_left
                            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                            .is_ok()
                    {
                        body = &body[..(at - first) as usize];
                        let _ = stream.write_all(body);
                        // Connexion figée : ni données ni fermeture.
                        std::thread::sleep(Duration::from_secs(5));
                        return;
                    }
                    let _ = stream.write_all(body);
                });
            }
        });
        Server { base, requests }
    }

    const TEST_LIMITS: FetchLimits = FetchLimits {
        chunk: 16 << 10,
        connect: Duration::from_secs(2),
        response: Duration::from_secs(2),
        body: Duration::from_millis(300),
        max_stalls: 3,
        stall_pause: Duration::ZERO,
    };

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("voxbridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Télécharge `data` depuis `server` ; renvoie le résultat et la durée.
    fn fetch_from(
        server: &Server,
        data: &[u8],
        path: &Path,
        cancel: &AtomicBool,
    ) -> (Result<(), String>, Duration, u64) {
        let sha = hex(&Sha256::digest(data));
        let mut last = 0;
        let t = Instant::now();
        let result = fetch(
            &format!("{}/f", server.base),
            path,
            data.len() as u64,
            &sha,
            cancel,
            TEST_LIMITS,
            |n| last = n,
        );
        (result, t.elapsed(), last)
    }

    #[test]
    fn fetch_reads_in_ranges_and_checks_the_hash() {
        let dir = test_dir("tranches");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let (result, _, last) = fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        result.unwrap();
        assert_eq!(last, 100_000);
        assert_eq!(std::fs::read(dir.join("f")).unwrap(), data);
        let ranges: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(ranges.len(), 7, "{ranges:?}");
        assert_eq!(ranges[0], "bytes=0-16383");
        assert_eq!(ranges[6], "bytes=98304-99999");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stalled_transfer_resumes_where_it_stopped() {
        let dir = test_dir("reprise");
        let data = pattern(100_000);
        let server = serve(
            vec![("f", data.clone())],
            Serve::Stall {
                at: 40_000,
                times: 1,
            },
        );
        let (result, elapsed, _) =
            fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        result.unwrap();
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_eq!(std::fs::read(dir.join("f")).unwrap(), data);
        // La tranche figée reprend à l'octet où elle s'est arrêtée.
        let ranges: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(ranges[3], "bytes=40000-56383", "{ranges:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dead_connection_gives_up_after_a_few_attempts() {
        let dir = test_dir("abandon");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::Stall { at: 0, times: 99 });
        let (result, elapsed, _) =
            fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        let error = result.unwrap_err();
        assert!(error.contains("3 essais sans réponse"), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_is_honoured_during_a_stall() {
        let dir = test_dir("annulation");
        let data = pattern(100_000);
        let server = serve(
            vec![("f", data.clone())],
            Serve::Stall {
                at: 20_000,
                times: 99,
            },
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.store(true, Ordering::Relaxed);
        });
        let (result, elapsed, _) = fetch_from(&server, &data, &dir.join("f"), &cancel);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wrong_hash_or_missing_range_support_is_an_error() {
        let dir = test_dir("refus");
        let data = pattern(50_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let path = dir.join("f");
        let error = fetch(
            &format!("{}/f", server.base),
            &path,
            50_000,
            &"0".repeat(64),
            &AtomicBool::new(false),
            TEST_LIMITS,
            |_| {},
        )
        .unwrap_err();
        assert!(error.contains("fichier corrompu"), "{error}");
        assert!(!path.exists());
        let server = serve(vec![("f", data.clone())], Serve::NoRanges);
        let (result, _, _) = fetch_from(&server, &data, &path, &AtomicBool::new(false));
        let error = result.unwrap_err();
        assert!(error.contains("tranches refusée (HTTP 200)"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Table épinglée de test : deux petits fichiers servis par `server`.
    fn test_pin(a: &[u8], b: &[u8]) -> Pinned {
        let entry = |name, data: &[u8]| {
            let sha: &'static str = Box::leak(hex(&Sha256::digest(data)).into_boxed_str());
            (name, data.len() as u64, sha)
        };
        Pinned {
            revision: "test",
            files: Box::leak(vec![entry("a", a), entry("b", b)].into_boxed_slice()),
        }
    }

    #[test]
    fn install_repairs_an_incomplete_directory() {
        let root = test_dir("reparation");
        let (a, b) = (pattern(30_000), pattern(70_000));
        let pin = test_pin(&a, &b);
        let dir = root.join("rev");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), &a).unwrap();
        std::fs::write(dir.join("b"), &b[..1_000]).unwrap();
        assert!(!is_complete(&dir, &pin));
        let server = serve(vec![("a", a.clone()), ("b", b.clone())], Serve::Ranges);
        let url = |name: &str| format!("{}/{name}", server.base);
        install(
            &dir,
            &pin,
            url,
            Vec::new,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        assert!(is_complete(&dir, &pin));
        assert_eq!(std::fs::read(dir.join("b")).unwrap(), b);
        assert!(!root.join("rev.partial").exists());
        // Le fichier intact n'est pas retéléchargé.
        let names: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect();
        assert!(names.iter().all(|n| n == "b"), "{names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_download_is_refused_while_one_runs() {
        let root = test_dir("verrou");
        let pin = test_pin(b"abc", b"de");
        let dir = root.join("rev");
        let held = File::create(dir.with_extension("lock")).unwrap();
        held.try_lock().unwrap();
        let error = install(
            &dir,
            &pin,
            |_| unreachable!(),
            Vec::new,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap_err();
        assert!(error.contains("déjà en cours"), "{error}");
        drop(held);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sha256_hex_of_known_input() {
        // Vecteur de test FIPS 180-2 : "abc".
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// Vérifie les fichiers locaux contre la table épinglée (2,3 Go lus).
    /// `cargo test -p voxbridge-hibiki -- --ignored local_files`
    #[test]
    #[ignore = "lit les poids locaux (2,3 Go)"]
    fn local_files_match_pinned_hashes() {
        let dir = local_dir(HibikiWeights::Q8).expect("poids absents");
        for (name, size, sha256) in pinned(HibikiWeights::Q8).unwrap().files {
            let path = dir.join(name);
            assert_eq!(path.metadata().unwrap().len(), *size, "{name}");
            assert_eq!(file_sha256(&path).unwrap(), *sha256, "{name}");
        }
    }

    /// Télécharge deux petits fichiers (≈ 0,9 Mo) pour tester le chemin réseau :
    /// `config.toml` (servi directement) et le tokenizer (LFS, redirection CDN).
    /// `cargo test -p voxbridge-hibiki -- --ignored fetch_small`
    #[test]
    #[ignore = "accès réseau à Hugging Face"]
    fn fetch_small_files_from_hugging_face() {
        let pin = pinned(HibikiWeights::Q8).unwrap();
        let dir = std::env::temp_dir().join(format!("voxbridge-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for &(name, size, sha256) in &pin.files[..2] {
            let url = format!(
                "https://huggingface.co/{}/resolve/{}/{name}",
                HibikiWeights::Q8.hf_repo(),
                pin.revision
            );
            let mut last = 0;
            let cancel = AtomicBool::new(false);
            // Tranches plus petites que le tokenizer : plusieurs `Range`,
            // à travers la redirection vers le CDN.
            let limits = FetchLimits {
                chunk: 256 << 10,
                ..LIMITS
            };
            fetch(&url, &dir.join(name), size, sha256, &cancel, limits, |n| {
                last = n
            })
            .unwrap();
            assert_eq!(last, size, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
