//! Dossier d'un modèle, et celui de la version qu'il remplace. Chaque version
//! a le sien : au même endroit, l'ancien fichier passerait pour un
//! téléchargement interrompu, repris par-dessus.

use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Folder {
    pub(crate) name: &'static str,
    /// Version précédente, supprimée avec le modèle ou une fois le nouveau
    /// installé.
    old: Option<&'static str>,
}

impl Folder {
    pub(crate) const fn new(name: &'static str) -> Self {
        Self { name, old: None }
    }

    pub(crate) const fn replacing(name: &'static str, old: &'static str) -> Self {
        Self {
            name,
            old: Some(old),
        }
    }

    /// Place libérée en supprimant le modèle. L'ancienne version ne compte
    /// qu'avec la nouvelle installée : seule, elle n'est pas un téléchargement
    /// commencé.
    pub(crate) fn removable_size(self, root: &Path, installed: bool) -> u64 {
        [Some(self.name), self.old.filter(|_| installed)]
            .into_iter()
            .flatten()
            .map(|name| voxbridge_fetch::removable_size(&root.join(name)))
            .sum()
    }

    /// Supprime le modèle, ancienne version comprise (refusé pendant son
    /// téléchargement) ; renvoie les octets libérés.
    pub(crate) fn remove(self, root: &Path) -> Result<u64, String> {
        let freed = voxbridge_fetch::remove_install(&root.join(self.name))?;
        let old = self.old.map(|old| root.join(old));
        Ok(freed + old.map_or(Ok(0), |old| voxbridge_fetch::remove_install(&old))?)
    }

    /// Le nouveau est installé : l'ancien ne sert plus. Un échec laisse
    /// seulement un dossier.
    pub(crate) fn drop_old(self, root: &Path) {
        if let Some(old) = self.old.map(|old| root.join(old)).filter(|d| d.exists()) {
            let _ = voxbridge_fetch::remove_install(&old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// L'ancienne version ne se compte ni ne part qu'avec la nouvelle.
    #[test]
    fn the_old_version_goes_with_the_new_one() {
        let root = std::env::temp_dir().join(format!("voxbridge-folder-{}", std::process::id()));
        let write = |name: &str, size: usize| {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("model.onnx"), vec![0; size]).unwrap();
        };
        let folder = Folder::replacing("new", "old");
        write("old", 3);
        assert_eq!(folder.removable_size(&root, false), 0);
        write("new", 5);
        assert_eq!(folder.removable_size(&root, true), 8);
        folder.drop_old(&root);
        assert!(!root.join("old").exists() && root.join("new").exists());
        write("old", 3);
        assert_eq!(folder.remove(&root), Ok(8));
        assert!(!root.join("old").exists() && !root.join("new").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
