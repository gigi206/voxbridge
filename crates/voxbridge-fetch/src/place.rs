//! Où un modèle s'installe : un dossier par version. Au même endroit, l'ancien
//! fichier passerait pour un téléchargement interrompu, repris par-dessus, ou
//! pour le nouveau s'il a la même taille.
//!
//! Quand l'épingle d'un modèle change, son dossier change donc aussi, et
//! l'ancien se déclare ([`Previous`]), sauf si le nom des dossiers dit leur
//! ordre ([`VersionOf`]). Chaque moteur téléchargé à une adresse écrite dans le
//! code a un essai qui fige ses dossiers et ses empreintes ensemble : il échoue
//! quand l'un change sans l'autre.
//!
//! Une version plus récente que celle attendue vient d'un voxbridge plus
//! récent : elle n'est ni dite ancienne, ni effacée.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::{PinnedFile, is_complete, removable_size, remove_install, sibling};

/// Nom d'une version d'après son dossier (« CUDA 12.4 ») et son rang parmi les
/// autres ([`rank`]). Un dossier dont il ne sait rien dire n'est pas touché.
pub type VersionOf = fn(folder: &str) -> Option<(String, Vec<u32>)>;

/// Rang d'une version, d'après ses nombres (`12.4.127`, `b11815`) ; aucun sans
/// nombre, ou s'il est trop grand.
pub fn rank(version: &str) -> Option<Vec<u32>> {
    let numbers = version.split(|c: char| !c.is_ascii_digit());
    let rank: Option<Vec<u32>> = numbers
        .filter(|n| !n.is_empty())
        .map(|n| n.parse().ok())
        .collect();
    rank.filter(|r| !r.is_empty())
}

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
    /// Le dossier parent n'est qu'à ce modèle : les voisins de rang inférieur.
    Beside(VersionOf),
    /// Celles-ci seulement : parent commun à plusieurs modèles, ou noms de
    /// dossier qui ne disent pas l'ordre.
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
        version_of: VersionOf,
    ) -> Self {
        Self {
            dir,
            files: files.into(),
            older: Older::Beside(version_of),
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
            Older::Beside(version_of) => self.neighbours(version_of),
        }
    }

    /// Dossier de la version attendue, puis des précédentes : ceux où un même
    /// fichier peut se reprendre.
    pub fn dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.dir.clone()];
        dirs.extend(self.older_dirs());
        dirs
    }

    /// Les dossiers du parent de rang inférieur, `<nom>.partial` compté avec
    /// `<nom>`.
    fn neighbours(&self, version_of: VersionOf) -> Vec<PathBuf> {
        let rank = |dir: &Path| Some(version_of(folder(dir)?)?.1);
        let Some(expected) = rank(&self.dir) else {
            return Vec::new();
        };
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
            .filter(|p| rank(p).is_some_and(|r| r < expected))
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
        let (old, new): (Vec<String>, String) = match self.older {
            Older::Beside(version_of) => {
                let name = |dir: &Path| Some(version_of(folder(dir)?)?.0);
                (
                    dirs.iter().filter_map(|d| name(d)).collect(),
                    name(&self.dir)?,
                )
            }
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
        // La version attendue d'abord : son verrou protège l'ancienne qui sert.
        let mut freed = remove_install(&self.dir)?;
        match self.remove_old() {
            Ok(old) => freed += old,
            Err(e) if freed == 0 => return Err(e),
            // L'ancienne reste, et sa ligne le dit.
            Err(_) => {}
        }
        if let Some(parent) = self.dir.parent() {
            // Vide : retiré aussi.
            let _ = std::fs::remove_dir(parent);
        }
        Ok(freed)
    }

    /// Supprime les versions précédentes seulement ; renvoie les octets
    /// libérés, ou pourquoi aucune n'a pu l'être.
    pub fn remove_old(&self) -> Result<u64, String> {
        let (mut freed, mut refused) = (0, None);
        for old in self.older_dirs() {
            match remove_install(&old) {
                Ok(size) => freed += size,
                Err(e) => refused = Some(e),
            }
        }
        refused.filter(|_| freed == 0).map_or(Ok(freed), Err)
    }

    /// La version attendue vient d'être installée : les précédentes ne servent
    /// plus. Un échec laisse seulement un dossier.
    pub fn drop_old(&self) {
        let _ = self.remove_old();
    }
}

fn folder(dir: &Path) -> Option<&str> {
    dir.file_name()?.to_str()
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
        // Le dernier parti, le dossier parent vide part aussi.
        assert!(!root.0.exists());
    }

    /// Une version prise par un autre voxbridge reste, sans cacher ce qui a été
    /// libéré.
    #[test]
    fn a_busy_old_version_does_not_hide_what_was_freed() {
        const PREVIOUS: &[Previous] = &[Previous::retired("old")];
        let root = Root::new("place-busy");
        let place = Place::among_others(root.0.join("new"), NEW, PREVIOUS);
        root.write("old", 3);
        root.write("new", 5);
        let lock = std::fs::File::create(root.0.join("old.lock")).unwrap();
        lock.try_lock().unwrap();
        assert!(place.remove_old().is_err());
        place.drop_old();
        assert_eq!(place.remove(), Ok(5));
        assert_eq!(root.left(), ["old", "old.lock"]);
        // Rien n'a pu partir : la raison est rendue.
        assert!(place.remove().is_err());
        drop(lock);
        assert_eq!(place.remove(), Ok(3));
    }

    fn v(folder: &str) -> Option<(String, Vec<u32>)> {
        let version = folder.strip_prefix("v-")?;
        Some((format!("V {version}"), rank(version)?))
    }

    #[test]
    fn versions_rank_by_their_numbers() {
        assert!(rank("b9999") < rank("b11815"));
        assert!(rank("12.4.127") < rank("12.10.1"));
        assert!(rank("12.4") < rank("12.4.127"));
        for unknown in ["", "main", "b99999999999"] {
            assert_eq!(rank(unknown), None, "{unknown}");
        }
    }

    /// Téléchargée par un voxbridge plus récent, une version n'est pas « à
    /// remplacer » par celle-ci : ni dite, ni effacée. Un dossier de même rang
    /// ou au nom inconnu non plus.
    #[test]
    fn a_newer_version_is_never_touched() {
        let root = Root::new("place-newer");
        let place = Place::alone(root.0.join("v-2"), NEW, v);
        for folder in ["v-3", "v-10.partial", "v-2-bis", "autre"] {
            root.write(folder, 5);
        }
        assert_eq!((place.installed(), place.old()), (None, None));
        root.write("v-2", 5);
        root.write("v-1", 5);
        assert_eq!(
            place.old().unwrap().names,
            Some(("V 1".into(), "V 2".into()))
        );
        place.drop_old();
        assert_eq!(place.remove(), Ok(5));
        assert_eq!(root.left(), ["autre", "v-10.partial", "v-2-bis", "v-3"]);
    }

    /// Seul dans son dossier parent : les voisins de rang inférieur sont des
    /// versions précédentes, avec leur verrou et leur téléchargement commencé.
    #[test]
    fn neighbours_are_older_versions_when_the_parent_is_its_own() {
        let root = Root::new("place-alone");
        for folder in ["v-2", "v-1.5", "v-1.5.partial", "v-0.partial"] {
            root.write(folder, 5);
        }
        for lock in ["v-2.lock", "v-1.5.lock"] {
            std::fs::write(root.0.join(lock), "").unwrap();
        }
        let place = Place::alone(root.0.join("v-2"), NEW, v);
        assert_eq!(place.installed(), Some(root.0.join("v-2")));
        let old = place.old().unwrap();
        assert_eq!(old.names, Some(("V 0, V 1.5".into(), "V 2".into())));
        assert_eq!((old.size, old.serves), (15, false));
        let dirs = ["v-2", "v-0", "v-1.5"].map(|d| root.0.join(d));
        assert_eq!(place.dirs(), dirs);
        // Sans la version attendue, aucune ne sert à sa place.
        let next = Place::alone(root.0.join("v-3"), NEW, v);
        assert_eq!(next.installed(), None);
        let old = next.old().unwrap();
        assert_eq!((old.size, old.serves), (20, false));
        place.drop_old();
        assert_eq!(place.old(), None);
        assert_eq!(root.left(), ["v-2", "v-2.lock"]);
        assert_eq!(place.remove(), Ok(5));
        assert!(!root.0.exists());
    }
}
