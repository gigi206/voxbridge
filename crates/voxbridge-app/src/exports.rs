//! Fichiers demandés à une commande (`--srt`, `--out`…) : leur dossier regardé
//! avant de commencer, et tous essayés à la fin.

use std::path::Path;

use anyhow::{Result, ensure};

/// Refuse un dossier, et un chemin dont le dossier n'existe pas, sans créer le
/// fichier (un ancien reste intact).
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
            let error = std::fs::write(&path, text).err()?;
            Some(format!("{} : {error}", path.as_ref().display()))
        })
        .collect();
    ensure!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}

#[cfg(test)]
mod tests {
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
        let failed = write([(&bad, "un".to_owned()), (&good, "deux".to_owned())]);
        assert!(failed.unwrap_err().to_string().contains("a.srt"));
        assert_eq!(std::fs::read_to_string(good).unwrap(), "deux");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
