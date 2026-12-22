//! Poids Hibiki : emplacement local à une révision épinglée (pas de « main »
//! mouvant) et téléchargement vérifié (SHA-256) depuis Hugging Face.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use voxbridge_core::config::HibikiWeights;
use voxbridge_core::i18n::tr;
pub use voxbridge_fetch::DownloadProgress;
use voxbridge_fetch::{FetchLimits, PinnedFile};

/// Révision Hugging Face et fichiers attendus (nom, taille, SHA-256), relevés
/// et vérifiés au spike S-b1.
struct Pinned {
    revision: &'static str,
    files: &'static [PinnedFile],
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
    voxbridge_fetch::is_complete(&dir, pinned(weights)?.files).then_some(dir)
}

/// Place libérée en supprimant ces poids : Mimi et le tokenizer, s'ils sont
/// partagés (liens physiques) avec l'autre variante, restent.
pub fn removable_size(weights: HibikiWeights) -> u64 {
    target_dir(weights).map_or(0, |dir| voxbridge_fetch::removable_size(&dir))
}

/// Supprime ces poids (refusé pendant leur téléchargement) ; renvoie les
/// octets libérés. L'autre variante garde ses fichiers communs.
pub fn remove(weights: HibikiWeights) -> Result<u64, String> {
    let dir = target_dir(weights).ok_or_else(no_home)?;
    let freed = voxbridge_fetch::remove_install(&dir)?;
    // Dossier du dépôt (`kyutai/hibiki-1b-rs-q8`) vide : retiré aussi.
    if let Some(repo) = dir.parent() {
        let _ = std::fs::remove_dir(repo);
    }
    Ok(freed)
}

/// Taille totale à télécharger, en octets.
pub fn download_size(weights: HibikiWeights) -> Option<u64> {
    Some(pinned(weights)?.files.iter().map(|(_, size, _)| size).sum())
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
    let dir = target_dir(weights).ok_or_else(no_home)?;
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
    voxbridge_fetch::install(
        &dir,
        pin.files,
        url,
        others,
        on_progress,
        cancel,
        FetchLimits::DEFAULT,
    )?;
    Ok(dir)
}

fn no_home() -> String {
    tr!(
        "dossier personnel introuvable",
        "home folder not found",
        "找不到个人文件夹",
    )
    .to_owned()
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

    /// Vérifie les fichiers locaux contre la table épinglée (2,3 Go lus).
    /// `cargo test -p voxbridge-hibiki -- --ignored local_files`
    #[test]
    #[ignore = "lit les poids locaux (2,3 Go)"]
    fn local_files_match_pinned_hashes() {
        let dir = local_dir(HibikiWeights::Q8).expect("poids absents");
        for (name, size, sha256) in pinned(HibikiWeights::Q8).unwrap().files {
            let path = dir.join(name);
            assert_eq!(path.metadata().unwrap().len(), *size, "{name}");
            assert_eq!(
                voxbridge_fetch::file_sha256(&path).unwrap(),
                *sha256,
                "{name}"
            );
        }
    }

    /// Télécharge deux petits fichiers (≈ 0,9 Mo) pour tester le chemin réseau :
    /// `config.toml` (servi directement) et le tokenizer (LFS, redirection CDN).
    /// `cargo test -p voxbridge-hibiki -- --ignored fetch_small`
    #[test]
    #[ignore = "accès réseau à Hugging Face"]
    fn fetch_small_files_from_hugging_face() {
        let pin = pinned(HibikiWeights::Q8).unwrap();
        let root = std::env::temp_dir().join(format!("voxbridge-test-{}", std::process::id()));
        let dir = root.join(pin.revision);
        let url = |name: &str| {
            format!(
                "https://huggingface.co/{}/resolve/{}/{name}",
                HibikiWeights::Q8.hf_repo(),
                pin.revision
            )
        };
        let files = &pin.files[..2];
        let mut last = 0;
        // Tranches plus petites que le tokenizer : plusieurs `Range`, à
        // travers la redirection vers le CDN.
        let limits = FetchLimits {
            chunk: 256 << 10,
            ..FetchLimits::DEFAULT
        };
        let cancel = AtomicBool::new(false);
        voxbridge_fetch::install(
            &dir,
            files,
            url,
            Vec::new,
            |p| last = p.done,
            &cancel,
            limits,
        )
        .unwrap();
        assert_eq!(last, files.iter().map(|f| f.1).sum::<u64>());
        assert!(voxbridge_fetch::is_complete(&dir, files));
        std::fs::remove_dir_all(root).unwrap();
    }
}
