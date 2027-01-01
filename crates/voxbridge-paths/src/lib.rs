//! Dossiers de voxbridge, écriture sûre d'un fichier et programmes du
//! `PATH`, communs à tous les crates. Les variables XDG et les dossiers du
//! `PATH` vides ou relatifs sont ignorés : rien ne s'écrit sous le dossier
//! courant, et rien n'en est lancé.

use std::ffi::OsStr;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use directories::BaseDirs;

/// Chemin tapé par l'utilisateur : « ~ » est son dossier, et un chemin
/// relatif en part (le dossier courant du processus ne lui dit rien).
pub fn typed_path(typed: &str) -> PathBuf {
    let rest = match typed.strip_prefix('~') {
        Some("") => "",
        Some(rest) if rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => typed,
    };
    match BaseDirs::new() {
        Some(base) => base.home_dir().join(rest),
        None => typed.into(),
    }
}

/// `~/.local/state/voxbridge/<name>` (ou sous `XDG_STATE_HOME`).
pub fn state_file(name: impl AsRef<Path>) -> Option<PathBuf> {
    let base = BaseDirs::new()?;
    Some(base.state_dir()?.join("voxbridge").join(name))
}

/// Données de l'utilisateur : `~/.local/share` (ou `XDG_DATA_HOME`).
pub fn data_home() -> Option<PathBuf> {
    Some(BaseDirs::new()?.data_dir().to_owned())
}

/// `~/.cache/voxbridge/<sub>`. `XDG_CACHE_HOME` n'est pas suivi : les modèles
/// déjà téléchargés à cet endroit seraient à télécharger de nouveau.
pub fn cache_dir(sub: impl AsRef<Path>) -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .home_dir()
            .join(".cache/voxbridge")
            .join(sub),
    )
}

/// `~/.cache/voxbridge/models/<sub>`.
pub fn models_dir(sub: impl AsRef<Path>) -> Option<PathBuf> {
    cache_dir(Path::new("models").join(sub))
}

/// Écriture atomique : fichier temporaire synchronisé puis renommé ; un
/// plantage laisse l'ancienne version ou la nouvelle, jamais un fichier
/// tronqué. Le dossier est créé s'il manque.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::ErrorKind::InvalidFilename.into());
    };
    std::fs::create_dir_all(dir)?;
    let mut name = name.to_owned();
    name.push(".tmp");
    let tmp = dir.join(name);
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()
}

pub fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// `name` dans les dossiers absolus de `path` : un dossier relatif (« . »)
/// ferait lancer un programme du dossier courant.
fn in_folders(path: &OsStr, name: &str) -> impl Iterator<Item = PathBuf> {
    std::env::split_paths(path)
        .filter(|d| d.is_absolute())
        .map(move |d| d.join(name))
}

/// Les programmes `name` du `PATH`, dans son ordre.
pub fn programs(name: &str) -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    in_folders(&path, name).filter(|p| executable(p)).collect()
}

/// Commande du premier programme `name` du `PATH` ([`programs`]) ; absent,
/// son lancement échoue comme celui de tout programme introuvable.
pub fn command(name: &str) -> Command {
    let found = programs(name).into_iter().next();
    Command::new(found.unwrap_or_else(|| Path::new("/nonexistent").join(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_whole_and_no_temporary_is_left() {
        let dir = std::env::temp_dir().join(format!("voxbridge-paths-{}", std::process::id()));
        let path = dir.join("sous/redirect.state");
        write_atomic(&path, b"ancien, plus long").unwrap();
        // Remplacé, pas réécrit sur place : ouvert avant, l'ancien reste entier.
        let old = std::fs::File::open(&path).unwrap();
        write_atomic(&path, b"neuf").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"neuf");
        assert_eq!(std::io::read_to_string(old).unwrap(), "ancien, plus long");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["redirect.state"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_typed_path_starts_from_the_home_folder() {
        let home = BaseDirs::new()
            .expect("dossier personnel")
            .home_dir()
            .to_owned();
        assert_eq!(typed_path("~"), home.join(""));
        assert_eq!(typed_path("~/Sons"), home.join("Sons"));
        assert_eq!(typed_path("Sons"), home.join("Sons"));
        assert_eq!(typed_path("/srv/sons"), PathBuf::from("/srv/sons"));
    }

    #[test]
    fn folders_are_absolute_and_under_voxbridge() {
        let models = models_dir("sherpa").expect("dossier personnel");
        assert!(models.is_absolute());
        assert!(models.ends_with(".cache/voxbridge/models/sherpa"));
        let state = state_file("redirect.state").expect("dossier personnel");
        assert!(state.is_absolute());
        assert!(state.ends_with("voxbridge/redirect.state"));
    }

    /// Un dossier relatif ou vide du `PATH` ne donne aucun programme.
    #[test]
    fn nothing_is_found_in_a_relative_folder() {
        let found: Vec<_> = in_folders(OsStr::new("/opt/a::.:bin:/b"), "outil").collect();
        assert_eq!(found, ["/opt/a/outil", "/b/outil"].map(PathBuf::from));
        assert!(command("voxbridge-introuvable").status().is_err());
        assert!(
            command("sh")
                .args(["-c", "true"])
                .status()
                .unwrap()
                .success()
        );
    }
}
