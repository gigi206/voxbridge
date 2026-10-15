//! Poids Hibiki : emplacement local à une révision épinglée (pas de « main »
//! mouvant) et téléchargement vérifié (SHA-256) depuis Hugging Face.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Dossier des poids s'il est complet (`config.toml` présent).
pub fn local_dir(weights: HibikiWeights) -> Option<PathBuf> {
    let dir = target_dir(weights)?;
    dir.join("config.toml").is_file().then_some(dir)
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
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let pin = pinned(weights).ok_or("révision non épinglée pour ces poids")?;
    let dir = target_dir(weights).ok_or("dossier personnel introuvable")?;
    if local_dir(weights).is_some() {
        return Ok(dir);
    }
    let partial = dir.with_extension("partial");
    std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    let total: u64 = pin.files.iter().map(|(_, size, _)| size).sum();
    let mut done_before = 0u64;
    for &(name, size, sha256) in pin.files {
        let path = partial.join(name);
        // Reprise : un fichier déjà complet et vérifié n'est pas retéléchargé.
        let already =
            path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256;
        let others = HibikiWeights::ALL
            .into_iter()
            .filter(|&w| w != weights)
            .filter_map(local_dir);
        let reused = !already
            && match find_identical(others, name, size, sha256)? {
                // Lien physique (même disque), sinon copie.
                Some(src) => std::fs::hard_link(&src, &path)
                    .or_else(|_| std::fs::copy(&src, &path).map(|_| ()))
                    .is_ok(),
                None => false,
            };
        if !already && !reused {
            let url = format!(
                "https://huggingface.co/{}/resolve/{}/{}",
                weights.hf_repo(),
                pin.revision,
                name.replace('@', "%40")
            );
            fetch(&url, &path, size, sha256, cancel, |n| {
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
    std::fs::rename(&partial, &dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn fetch(
    url: &str,
    path: &PathBuf,
    size: u64,
    sha256: &str,
    cancel: &AtomicBool,
    mut on_bytes: impl FnMut(u64),
) -> Result<(), String> {
    let response = ureq::get(url).call().map_err(|e| format!("{url} : {e}"))?;
    let mut reader = response.into_body().into_reader();
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("téléchargement annulé".into());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        hasher.update(&buf[..n]);
        written += n as u64;
        on_bytes(written);
    }
    file.flush().map_err(|e| e.to_string())?;
    let got = hex(&hasher.finalize());
    if written != size || got != sha256 {
        let _ = std::fs::remove_file(path);
        return Err(format!(
            "{} : fichier corrompu (taille {written}/{size}, SHA-256 {got})",
            path.display()
        ));
    }
    Ok(())
}

fn file_sha256(path: &PathBuf) -> Result<String, String> {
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
            assert_eq!(pin.files[0].0, "config.toml", "local_dir teste ce fichier");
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
            fetch(&url, &dir.join(name), size, sha256, &cancel, |n| last = n).unwrap();
            assert_eq!(last, size, "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
