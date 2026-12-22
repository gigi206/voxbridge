//! Fichiers écrits pour l'utilisateur : leur dossier, un nom libre, et
//! l'erreur dite dans sa langue.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::i18n::{colon, io_reason, tr};

/// Dossier Documents, à défaut le dossier personnel.
pub(crate) fn documents() -> Option<PathBuf> {
    let dirs = directories::UserDirs::new()?;
    Some(
        dirs.document_dir()
            .filter(|d| d.is_dir())
            .unwrap_or(dirs.home_dir())
            .to_path_buf(),
    )
}

/// « chemin : pourquoi ».
pub(crate) fn file_error(path: &Path, e: &std::io::Error) -> String {
    format!("{}{}{}", path.display(), colon(), io_reason(e))
}

/// Écrit `content` dans `dir` sous un nom libre (`stem`.`ext`, `stem`-2.…) :
/// jamais par-dessus un fichier existant ; un fichier écrit à moitié est
/// retiré.
pub(crate) fn save_new(
    dir: &Path,
    stem: &str,
    ext: &str,
    content: &str,
) -> Result<PathBuf, String> {
    let (mut file, path) = create_free(dir, stem, ext)?;
    match file.write_all(content.as_bytes()) {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(file_error(&path, &e))
        }
    }
}

/// Crée dans `dir` un fichier vide sous un nom libre (`stem`.`ext`,
/// `stem`-2.`ext`…) : jamais par-dessus un fichier existant.
pub(crate) fn create_free(dir: &Path, stem: &str, ext: &str) -> Result<(File, PathBuf), String> {
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-{n}.{ext}")
        };
        let path = dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(file_error(&path, &e)),
        }
    }
    let dir = dir.display();
    Err(tr!(
        format!("trop de fichiers « {stem} » dans {dir}"),
        format!("too many “{stem}” files in {dir}"),
        format!("{dir} 中的“{stem}”文件过多"),
    ))
}
