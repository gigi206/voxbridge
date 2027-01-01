//! Fichiers écrits pour l'utilisateur : leur dossier, un nom libre, et
//! l'erreur dite dans sa langue.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use voxbridge_media::{Format, Writer};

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

/// Nom du fichier, sans son dossier.
pub(crate) fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// « chemin : pourquoi ».
pub(crate) fn file_error(path: &Path, e: &std::io::Error) -> String {
    format!("{}{}{}", path.display(), colon(), io_reason(e))
}

/// Écrit `content` dans `dir` sous un nom libre (`stem`.`ext`, `stem`-2.…) :
/// jamais par-dessus un fichier existant ; un fichier écrit à moitié est
/// retiré. Attend le disque : un dossier du réseau plein ne refuse qu'à ce
/// moment-là.
pub(crate) fn save_new(
    dir: &Path,
    stem: &str,
    ext: &str,
    content: &str,
) -> Result<PathBuf, String> {
    let (mut file, path) = create_free(dir, stem, ext)?;
    let written = file.write_all(content.as_bytes());
    match written.and_then(|()| file.sync_all()) {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(file_error(&path, &e))
        }
    }
}

/// Fichier son neuf dans `dir`, sous un nom libre, prêt à recevoir la voix ;
/// rien ne reste d'un fichier qui n'a pas pu commencer.
pub(crate) fn create_sound(
    dir: &Path,
    stem: &str,
    format: Format,
) -> Result<(Writer, PathBuf), String> {
    let (file, path) = create_free(dir, stem, format.extension())?;
    match Writer::create(file, format) {
        Ok(writer) => Ok((writer, path)),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(file_error(&path, &e))
        }
    }
}

/// Vérifie qu'on pourra écrire dans `dir`, créé s'il manque : avant un long
/// traitement, pas après.
pub(crate) fn writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".voxbridge-{}", std::process::id()));
    std::fs::create_dir_all(dir)
        .and_then(|()| File::create_new(&probe))
        .and_then(|_| std::fs::remove_file(&probe))
        .map_err(|e| file_error(dir, &e))
}

/// Crée dans `dir`, créé s'il manque, un fichier vide sous un nom libre
/// (`stem`.`ext`, `stem`-2.`ext`…) : jamais par-dessus un fichier existant.
pub(crate) fn create_free(dir: &Path, stem: &str, ext: &str) -> Result<(File, PathBuf), String> {
    std::fs::create_dir_all(dir).map_err(|e| file_error(dir, &e))?;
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
    Err(tr!("files.too_many_files_in"))
}
