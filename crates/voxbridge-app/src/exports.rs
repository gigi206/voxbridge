//! Fichiers demandés à une commande (`--srt`, `--out`…) : leur dossier regardé
//! avant de commencer, et tous essayés à la fin.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use anyhow::{Result, anyhow, ensure};

use crate::files::writable;

/// Refuse un dossier, un chemin dont le dossier n'existe pas, et ce qu'on n'a
/// pas le droit d'écrire, sans créer le fichier (un ancien reste intact).
pub fn check(path: &Path) -> Result<()> {
    ensure!(
        named(path) && !path.is_dir(),
        "{} : un nom de fichier est attendu, pas un dossier",
        path.display()
    );
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    ensure!(
        folder.is_none_or(Path::is_dir),
        "{} : ce dossier n'existe pas",
        folder.unwrap_or(path).display()
    );
    match std::fs::metadata(path) {
        Ok(old) if old.is_file() => {
            let opened = OpenOptions::new().append(true).open(path);
            opened.map_err(|e| anyhow!("{} : {e}", path.display()))?;
        }
        // `/dev/stdout`, un tube : l'ouvrir pourrait attendre un lecteur.
        Ok(_) => {}
        Err(_) => writable(folder.unwrap_or(Path::new("."))).map_err(|e| anyhow!(e))?,
    }
    Ok(())
}

/// `out` finit par un nom, que `<out>.srt` prolonge ; « sorties/ » donnerait un
/// fichier caché.
pub fn named(out: &Path) -> bool {
    out.file_name().is_some() && !out.as_os_str().as_encoded_bytes().ends_with(b"/")
}

/// Écrit chaque fichier, même si l'un d'eux échoue ; les échecs, réunis.
pub fn write(exports: impl IntoIterator<Item = (impl AsRef<Path>, String)>) -> Result<()> {
    let failed: Vec<String> = exports
        .into_iter()
        .filter_map(|(path, text)| {
            let error = write_one(path.as_ref(), &text).err()?;
            Some(format!("{} : {error}", path.as_ref().display()))
        })
        .collect();
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}

/// Attend le disque, comme [`crate::files::save_new`] ; un tube n'en a pas.
fn write_one(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(text.as_bytes())?;
    if file.metadata()?.is_file() {
        file.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn a_bad_path_is_refused_first_and_does_not_lose_the_others() {
        let dir = std::env::temp_dir().join(format!("voxbridge-exports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (bad, good) = (dir.join("absent/a.srt"), dir.join("b.txt"));
        assert!(check(&bad).unwrap_err().to_string().contains("absent"));
        check(&good).unwrap();
        check(Path::new("seul.txt")).unwrap();
        for folder in [dir.as_path(), Path::new("sorties/")] {
            let refused = check(folder).unwrap_err().to_string();
            assert!(refused.contains("pas un dossier"), "{refused}");
        }
        assert!(!good.exists());
        // Dossier ou ancien fichier protégés : refusés avant le travail.
        let (closed, old) = (dir.join("protégé"), dir.join("ancien.srt"));
        std::fs::create_dir(&closed).unwrap();
        std::fs::write(&old, "gardé").unwrap();
        check(&old).unwrap();
        for (path, mode) in [(&closed, 0o500), (&old, 0o400)] {
            std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        }
        // Pour l'administrateur, rien n'est protégé.
        if std::fs::File::create_new(closed.join("b.srt")).is_err() {
            assert!(check(&closed.join("a.srt")).is_err() && check(&old).is_err());
        }
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "gardé");
        std::fs::set_permissions(&closed, Permissions::from_mode(0o700)).unwrap();
        let failed = write([(&bad, "un".to_owned()), (&good, "deux".to_owned())]);
        assert!(failed.unwrap_err().to_string().contains("a.srt"));
        assert_eq!(std::fs::read_to_string(good).unwrap(), "deux");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
