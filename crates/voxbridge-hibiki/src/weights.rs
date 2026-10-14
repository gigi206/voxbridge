//! Emplacement local des poids, à une révision épinglée (pas de « main » mouvant).

use std::path::PathBuf;

use voxbridge_core::config::HibikiWeights;

/// Révision Hugging Face vérifiée (SHA-256 contrôlés au spike S-b1).
fn pinned_revision(weights: HibikiWeights) -> Option<&'static str> {
    match weights {
        HibikiWeights::Q8 => Some("f1773534bf30050b3a372b14c3f62603d9f1fbfd"),
        // Pas encore téléchargée ni vérifiée.
        HibikiWeights::Q6k => None,
    }
}

/// `~/.cache/voxbridge/models/<dépôt>/<révision>`, s'il existe et contient `config.toml`.
pub fn local_dir(weights: HibikiWeights) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home)
        .join(".cache/voxbridge/models")
        .join(weights.hf_repo())
        .join(pinned_revision(weights)?);
    dir.join("config.toml").is_file().then_some(dir)
}
