//! Où un modèle s'installe : un dossier par version. Au même endroit, l'ancien
//! fichier passerait pour un téléchargement interrompu, repris par-dessus, ou
//! pour le nouveau s'il a la même taille.
//!
//! Quand l'épingle d'un modèle change, son dossier change donc aussi, et
//! l'ancien se déclare ([`Previous`]) s'il a d'autres modèles pour voisins.
//! Chaque moteur a un essai qui fige ses dossiers et ses empreintes ensemble :
//! il échoue quand l'un change sans l'autre.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::{PinnedFile, is_complete, removable_size, remove_install, sibling};

/// Nom d'une version d'après son dossier (« CUDA 12.4 ») ; aucun s'il ne dirait
/// rien à personne.
pub type NameOf = fn(folder: &str) -> Option<String>;

/// Une version précédente d'un modèle rangé parmi d'autres.
#[derive(Debug, Clone, Copy)]
pub struct Previous {
    folder: &'static str,
    /// Son nom et celui de la version qui la remplace.
    names: Option<(&'static str, &'static str)>,
    /// Ses fichiers, si voxbridge sait encore s'en servir.
    files: &'static [PinnedFile],
}

impl Previous {
    /// voxbridge ne sait plus s'en servir : seulement à effacer.
    pub const fn retired(folder: &'static str) -> Self {
        Self {
            folder,
            names: None,
            files: &[],
        }
    }

    /// Sert encore tant que la nouvelle n'est pas là. À n'écrire qu'après
    /// l'avoir essayée avec le moteur actuel.
    pub const fn serving(
        folder: &'static str,
        files: &'static [PinnedFile],
        name: &'static str,
        replaced_by: &'static str,
    ) -> Self {
        Self {
            folder,
            names: Some((name, replaced_by)),
            files,
        }
    }
}

/// Comment reconnaître les versions précédentes.
#[derive(Debug, Clone)]
enum Older {
    /// Le dossier parent n'est qu'à ce modèle : tous les voisins en sont.
    Beside(NameOf),
    /// Parent commun à plusieurs modèles : celles-ci seulement.
    Named(&'static [Previous]),
}

/// Versions précédentes encore sur le disque.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Old {
    /// Leur nom et celui de la version attendue, s'ils en ont un.
    pub names: Option<(String, String)>,
    pub size: u64,
    /// L'une d'elles sert, faute de la version attendue.
    pub serves: bool,
}

/// Dossiers d'un modèle sur cet ordinateur.
#[derive(Debug, Clone)]
pub struct Place {
    /// Celui de la version attendue.
    dir: PathBuf,
    /// Ce qu'il contient, complet.
    files: Cow<'static, [PinnedFile]>,
    older: Older,
}

impl Place {
    /// Rangé parmi d'autres modèles, avec ses versions précédentes.
    pub fn among_others(
        dir: PathBuf,
        files: impl Into<Cow<'static, [PinnedFile]>>,
        previous: &'static [Previous],
    ) -> Self {
        Self {
            dir,
            files: files.into(),
            older: Older::Named(previous),
        }
    }

    /// Seul dans le dossier parent de `dir`.
    pub fn alone(
        dir: PathBuf,
        files: impl Into<Cow<'static, [PinnedFile]>>,
        name_of: NameOf,
    ) -> Self {
        Self {
            dir,
            files: files.into(),
            older: Older::Beside(name_of),
        }
    }

    /// Dossier de la version attendue, là ou non.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn is_current(&self) -> bool {
        is_complete(&self.dir, &self.files)
    }

    /// Dossier dont se servir : la version attendue si elle est complète, sinon
    /// une précédente qui sert encore.
    pub fn installed(&self) -> Option<PathBuf> {
        if self.is_current() {
            return Some(self.dir.clone());
        }
        let Older::Named(previous) = self.older else {
            return None;
        };
        previous
            .iter()
            .filter(|p| !p.files.is_empty())
            .map(|p| (self.dir.with_file_name(p.folder), p.files))
            .find_map(|(dir, files)| is_complete(&dir, files).then_some(dir))
    }

    /// Dossiers des versions précédentes, téléchargement commencé compris.
    fn older_dirs(&self) -> Vec<PathBuf> {
        match self.older {
            Older::Named(previous) => previous
                .iter()
                .map(|p| self.dir.with_file_name(p.folder))
                .filter(|d| d.is_dir() || sibling(d, "partial").is_dir())
                .collect(),
            Older::Beside(_) => self.neighbours(),
        }
    }

    /// Les autres dossiers du parent, `<nom>.partial` compté avec `<nom>`.
    fn neighbours(&self) -> Vec<PathBuf> {
        let entries = self.dir.parent().and_then(|p| std::fs::read_dir(p).ok());
        let mut dirs: Vec<PathBuf> = entries
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .map(|p| match p.extension() {
                Some(e) if e == "partial" => p.with_extension(""),
                _ => p,
            })
            .filter(|p| *p != self.dir)
            .collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }

    /// Versions précédentes encore là.
    pub fn old(&self) -> Option<Old> {
        let sized = self
            .older_dirs()
            .into_iter()
            .map(|d| (removable_size(&d), d));
        let (sizes, dirs): (Vec<u64>, Vec<PathBuf>) = sized.filter(|(size, _)| *size > 0).unzip();
        if dirs.is_empty() {
            return None;
        }
        Some(Old {
            names: self.names(&dirs),
            size: sizes.iter().sum(),
            serves: !self.is_current() && self.installed().is_some(),
        })
    }

    /// Noms de ces versions précédentes, puis de la version attendue.
    fn names(&self, dirs: &[PathBuf]) -> Option<(String, String)> {
        let folder = |d: &Path| d.file_name().and_then(|n| n.to_str()).map(str::to_owned);
        let (old, new): (Vec<String>, String) = match self.older {
            Older::Beside(name_of) => (
                dirs.iter().filter_map(|d| name_of(&folder(d)?)).collect(),
                name_of(&folder(&self.dir)?)?,
            ),
            Older::Named(previous) => {
                let named: Vec<_> = previous
                    .iter()
                    .filter(|p| dirs.iter().any(|d| d.ends_with(p.folder)))
                    .filter_map(|p| p.names)
                    .collect();
                let new = named.first()?.1.to_owned();
                (named.iter().map(|n| n.0.to_owned()).collect(), new)
            }
        };
        (!old.is_empty()).then(|| (old.join(", "), new))
    }

    /// Place que prend la version attendue, téléchargement commencé compris.
    pub fn size(&self) -> u64 {
        removable_size(&self.dir)
    }

    /// Supprime le modèle, versions précédentes comprises (refusé pendant son
    /// téléchargement) ; renvoie les octets libérés.
    pub fn remove(&self) -> Result<u64, String> {
        let mut freed = remove_install(&self.dir)?;
        for old in self.older_dirs() {
            freed += remove_install(&old)?;
        }
        if let (Older::Beside(_), Some(parent)) = (&self.older, self.dir.parent()) {
            // Vide : retiré aussi.
            let _ = std::fs::remove_dir(parent);
        }
        Ok(freed)
    }

    /// La version attendue vient d'être installée : les précédentes ne servent
    /// plus. Un échec laisse seulement un dossier.
    pub fn drop_old(&self) {
        for old in self.older_dirs() {
            let _ = remove_install(&old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW: &[PinnedFile] = &[("model.onnx", 5, "")];
    const OLD: &[PinnedFile] = &[("model.onnx", 3, "")];

    struct Root(PathBuf);

    impl Root {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("voxbridge-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn write(&self, folder: &str, size: usize) {
            let dir = self.0.join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("model.onnx"), vec![0; size]).unwrap();
        }

        fn left(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Une ancienne version essayée sert jusqu'à l'arrivée de la nouvelle, puis
    /// s'en va ; un voisin d'un autre modèle n'est jamais touché.
    #[test]
    fn a_serving_version_is_used_until_the_new_one_is_there() {
        const PREVIOUS: &[Previous] = &[Previous::serving("old", OLD, "Modèle 4", "Modèle 6.3")];
        let root = Root::new("place-serving");
        let place = Place::among_others(root.0.join("new"), NEW, PREVIOUS);
        root.write("another", 9);
        assert_eq!((place.installed(), place.old()), (None, None));

        root.write("old", 3);
        assert_eq!(place.installed(), Some(root.0.join("old")));
        let old = place.old().unwrap();
        let names = ("Modèle 4".to_owned(), "Modèle 6.3".to_owned());
        assert_eq!((old.names, old.size, old.serves), (Some(names), 3, true));
        // Pas un téléchargement commencé du nouveau.
        assert_eq!(place.size(), 0);

        // Nouvelle version en chemin : l'ancienne sert toujours.
        root.write("new.partial", 2);
        assert_eq!(place.installed(), Some(root.0.join("old")));
        assert_eq!(place.size(), 2);
        std::fs::rename(root.0.join("new.partial"), root.0.join("new")).unwrap();
        assert_eq!(place.installed(), Some(root.0.join("old")));

        root.write("new", 5);
        assert_eq!(place.installed(), Some(root.0.join("new")));
        assert!(!place.old().unwrap().serves);
        place.drop_old();
        assert_eq!(place.old(), None);
        assert_eq!(root.left(), ["another", "new"]);
    }

    /// Un fichier d'une autre taille n'est pas l'ancienne version épinglée ; une
    /// version retirée ne sert jamais, mais s'efface avec le modèle.
    #[test]
    fn a_retired_or_unknown_version_never_serves() {
        const PREVIOUS: &[Previous] = &[
            Previous::serving("old", OLD, "Modèle 4", "Modèle 6.3"),
            Previous::retired("older"),
        ];
        let root = Root::new("place-retired");
        let place = Place::among_others(root.0.join("new"), NEW, PREVIOUS);
        root.write("older", 3);
        assert_eq!(place.installed(), None);
        let old = place.old().unwrap();
        assert_eq!((old.names, old.size, old.serves), (None, 3, false));
        root.write("old", 4);
        assert_eq!(place.installed(), None);
        assert_eq!(place.old().unwrap().size, 7);
        assert_eq!(place.remove(), Ok(7));
        assert_eq!(root.left(), [""; 0]);
    }

    /// Seul dans son dossier parent : tout voisin est une version précédente,
    /// avec son verrou et son téléchargement commencé.
    #[test]
    fn neighbours_are_older_versions_when_the_parent_is_its_own() {
        let root = Root::new("place-alone");
        let name_of: NameOf = |folder| Some(format!("V {}", folder.strip_prefix("v-")?));
        for folder in ["v-2", "v-1.5", "v-1.5.partial", "v-0.partial"] {
            root.write(folder, 5);
        }
        for lock in ["v-2.lock", "v-1.5.lock"] {
            std::fs::write(root.0.join(lock), "").unwrap();
        }
        let place = Place::alone(root.0.join("v-2"), NEW, name_of);
        assert_eq!(place.installed(), Some(root.0.join("v-2")));
        let old = place.old().unwrap();
        assert_eq!(old.names, Some(("V 0, V 1.5".into(), "V 2".into())));
        assert_eq!((old.size, old.serves), (15, false));
        place.drop_old();
        assert_eq!(place.old(), None);
        assert_eq!(root.left(), ["v-2", "v-2.lock"]);
        // Le dernier parti, le dossier parent vide part aussi.
        assert_eq!(place.remove(), Ok(5));
        assert!(!root.0.exists());
    }
}
