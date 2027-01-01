//! Téléchargement vérifié de fichiers épinglés (nom, taille, SHA-256) : lecture
//! par tranches (`Range`) avec reprise, dossier `.partial` renommé une fois
//! complet, un seul téléchargement à la fois par dossier. Les archives
//! `.tar.bz2` et `.tar.gz` épinglées sont vérifiées puis extraites (chemins
//! contrôlés) ; d'une archive `.zip`, seuls les fichiers épinglés sont pris.

mod place;

use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use voxbridge_i18n::{colon, io_reason, net_reason, number, tr};

pub use place::{Old, Place, Previous, VersionOf, rank};

/// Fichier attendu : nom (relatif au dossier), taille en octets, SHA-256.
pub type PinnedFile = (&'static str, u64, &'static str);

/// Fichier identique (même nom, taille et SHA-256) déjà présent dans un de
/// ces dossiers (fichier commun à plusieurs variantes d'un modèle).
fn find_identical(
    dirs: impl IntoIterator<Item = PathBuf>,
    name: &str,
    size: u64,
    sha256: &str,
) -> Result<Option<PathBuf>, String> {
    for dir in dirs {
        let path = dir.join(name);
        if path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256 {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Octets d'un essai précédent que [`fetch`] reprendra : un fichier commencé,
/// sans autre lien physique (écrire dedans toucherait l'autre).
fn resumable(path: &Path, size: u64) -> u64 {
    use std::os::unix::fs::MetadataExt;

    path.symlink_metadata()
        .ok()
        .filter(|m| m.is_file() && m.nlink() == 1 && m.len() < size)
        .map_or(0, |m| m.len())
}

/// Tous les fichiers de `files` sont dans `dir`, à la bonne taille (le
/// SHA-256 n'est vérifié qu'au téléchargement).
pub fn is_complete(dir: &Path, files: &[PinnedFile]) -> bool {
    files.iter().all(|&(name, size, _)| {
        dir.join(name)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == size)
    })
}

/// Les fichiers de `files` dont l'empreinte est donnée ont bien ce contenu.
/// Pour les petits fichiers que leur lecteur ne sait pas refuser (il arrête
/// le programme) : à vérifier avant de les lui donner.
pub fn is_intact(dir: &Path, files: &[PinnedFile]) -> bool {
    files
        .iter()
        .filter(|(_, _, sha256)| !sha256.is_empty())
        .all(|&(name, _, sha256)| file_sha256(&dir.join(name)).is_ok_and(|s| s == sha256))
}

/// Marge laissée libre sur le disque en plus de ce qu'une installation écrit.
pub const SPACE_MARGIN: u64 = 200_000_000;

/// « 4,6 Go », « 475 Mo », « 12 ko » (unités décimales), dans la langue de
/// l'interface.
pub fn human_size(bytes: u64) -> String {
    let (giga, mega, kilo) = (tr!("fetch.gb"), tr!("fetch.mb"), tr!("fetch.kb"));
    if bytes >= 1_000_000_000 {
        format!("{} {giga}", number(bytes as f64 / 1e9, 1))
    } else if bytes >= 1_000_000 {
        format!("{} {mega}", bytes / 1_000_000)
    } else {
        format!("{} {kilo}", bytes.div_ceil(1_000))
    }
}

/// Un téléchargement tient le verrou : rien n'est supprimé.
fn busy_here() -> String {
    tr!("fetch.download_in_progress_cancel_it_first").to_owned()
}

/// Un autre voxbridge télécharge déjà dans ce dossier.
fn busy_elsewhere() -> String {
    tr!("fetch.download_already_running_in_another_voxbridge").to_owned()
}

/// Pourquoi un verrou n'est pas pris : tenu (`busy`), ou refusé par le disque
/// (partage réseau qui ne les connaît pas).
fn refused(e: TryLockError, busy: fn() -> String) -> String {
    match e {
        TryLockError::WouldBlock => busy(),
        TryLockError::Error(e) => disk(e),
    }
}

fn bad_destination() -> String {
    tr!("fetch.invalid_destination_folder").to_owned()
}

/// `path`, ou son plus proche dossier existant.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.exists())
}

/// Le disque où `path` s'écrira ; à comparer à un autre.
pub fn disk_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(existing(path)?.metadata().ok()?.dev())
}

/// Octets disponibles sur le disque de `path`.
pub fn free_space(path: &Path) -> Result<u64, String> {
    let existing = existing(path).ok_or_else(|| tr!("fetch.no_existing_folder"))?;
    let stat = rustix::fs::statvfs(existing).map_err(|e| disk(e.into()))?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Pourquoi le disque refuse, dans la langue en service.
fn disk(e: io::Error) -> String {
    io_reason(&e)
}

/// Pourquoi une requête n'a pas abouti, en clair (le texte du système pour
/// les causes rares).
pub fn network_cause(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Io(e) => net_reason(e),
        ureq::Error::Timeout(_) => tr!("i18n.no_answer").into(),
        ureq::Error::HostNotFound => tr!("i18n.host_not_found").into(),
        ureq::Error::ConnectionFailed => tr!("i18n.connection_refused").into(),
        ureq::Error::BodyExceedsLimit(_) => tr!("i18n.answer_too_large").into(),
        ureq::Error::StatusCode(code) => tr!("fetch.http_refusal"),
        e => tr!("i18n.network_error"),
    }
}

/// Comme [`network_cause`], pour une erreur de lecture du corps : celle de
/// la bibliothèque HTTP y arrive enveloppée.
pub fn read_cause(e: &io::Error) -> String {
    match e.get_ref().and_then(|i| i.downcast_ref::<ureq::Error>()) {
        Some(inner) => network_cause(inner),
        None => net_reason(e),
    }
}

/// Refuse une installation qui écrirait `needed` octets dans `dir` sans
/// laisser [`SPACE_MARGIN`] libres.
pub fn check_space(dir: &Path, needed: u64) -> Result<(), String> {
    enough(free_space(dir)?, needed)
}

fn enough(free: u64, needed: u64) -> Result<(), String> {
    let wanted = needed.saturating_add(SPACE_MARGIN);
    if wanted > free {
        let (wanted, free) = (human_size(wanted), human_size(free));
        return Err(tr!("fetch.not_enough_disk_space_needed_margin"));
    }
    Ok(())
}

/// Octets que [`remove_install`] libérerait : l'installation et ce qu'un
/// téléchargement commencé a laissé à côté.
pub fn removable_size(dir: &Path) -> u64 {
    unshared_size(dir) + unshared_size(&sibling(dir, "partial"))
}

/// Seuls les fichiers sans autre lien physique comptent (un fichier partagé
/// avec une autre variante reste).
fn unshared_size(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;

    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        // `DirEntry::metadata` ne suit pas les liens symboliques.
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => unshared_size(&e.path()),
            Ok(m) if m.is_file() && m.nlink() == 1 => m.len(),
            _ => 0,
        })
        .sum()
}

/// `<dir>.<suffixe>` à côté du dossier, nom complet gardé : `with_extension`
/// coupait au dernier point (« …-streaming-0.6b-560ms… » → « …-streaming-0.lock »,
/// vu sur Nemotron le 2026-10-16).
fn sibling(dir: &Path, suffix: &str) -> PathBuf {
    let mut name = dir.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    dir.with_file_name(name)
}

/// Supprime une installation (dossier final et dossier partiel) sous le
/// verrou des téléchargements ; renvoie les octets libérés.
pub fn remove_install(dir: &Path) -> Result<u64, String> {
    let lock_path = sibling(dir, "lock");
    let lock = match File::create(&lock_path) {
        Ok(lock) => lock,
        // Dossier parent absent : rien d'installé.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(disk(e)),
    };
    lock.try_lock().map_err(|e| refused(e, busy_here))?;
    let partial = sibling(dir, "partial");
    let freed = removable_size(dir);
    for d in [dir, partial.as_path()] {
        if d.exists() {
            std::fs::remove_dir_all(d).map_err(disk)?;
        }
    }
    drop(lock);
    let _ = std::fs::remove_file(lock_path);
    // Verrou vide laissé sous l'ancien nom (avant `sibling`).
    let legacy = dir.with_extension("lock");
    if legacy != sibling(dir, "lock")
        && std::fs::metadata(&legacy).is_ok_and(|m| m.is_file() && m.len() == 0)
    {
        let _ = std::fs::remove_file(legacy);
    }
    Ok(freed)
}

/// Ajoute `file` à `dir`, installation déjà complète pour `base` (une voix
/// de plus à côté d'un modèle) : téléchargé à côté (`<nom>.partial`), vérifié,
/// puis mis en place. Contrairement à [`install`], le dossier ne repasse
/// jamais en partiel : ce qu'il contient reste utilisable pendant le
/// téléchargement et après une annulation.
pub fn add_file(
    dir: &Path,
    base: &[PinnedFile],
    file: PinnedFile,
    url: &str,
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    let (name, size, sha256) = file;
    if is_complete(dir, &[file]) {
        return Ok(());
    }
    if !is_complete(dir, base) {
        let dir = dir.display();
        return Err(tr!("fetch.incomplete"));
    }
    let lock = File::create(sibling(dir, "lock")).map_err(disk)?;
    lock.try_lock().map_err(|e| refused(e, busy_elsewhere))?;
    if is_complete(dir, &[file]) {
        return Ok(());
    }
    check_space(dir, size)?;
    let target = dir.join(name);
    let partial = sibling(&target, "partial");
    fetch(url, &partial, size, sha256, cancel, limits, |n| {
        on_progress(&DownloadProgress {
            file: name.to_owned(),
            done: n,
            total: size,
        })
    })
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })?;
    std::fs::rename(&partial, &target).map_err(disk)?;
    File::open(dir).and_then(|d| d.sync_all()).map_err(disk)
}

/// Retire un fichier ajouté par [`add_file`], sous le verrou des
/// téléchargements ; renvoie les octets libérés.
pub fn remove_file(dir: &Path, name: &str) -> Result<u64, String> {
    let lock = match File::create(sibling(dir, "lock")) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(disk(e)),
    };
    lock.try_lock().map_err(|e| refused(e, busy_here))?;
    let path = dir.join(name);
    let size = path.metadata().map(|m| m.len()).unwrap_or(0);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(size),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(disk(e)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub file: String,
    pub done: u64,
    pub total: u64,
}

/// Octets que [`install`] écrirait : les fichiers ni déjà là (dossier final ou
/// partiel), ni réutilisables d'un des dossiers `others` (même nom et même
/// taille), moins ce qu'un essai précédent en a déjà écrit.
pub fn to_write(dir: &Path, files: &[PinnedFile], others: &[PathBuf]) -> u64 {
    let partial = sibling(dir, "partial");
    let started = if dir.exists() { dir } else { &partial };
    files
        .iter()
        .filter(|&&(name, size, _)| {
            let here = |d: &Path| d.join(name).metadata().is_ok_and(|m| m.len() == size);
            !here(dir) && !here(&partial) && !others.iter().any(|o| here(o))
        })
        .map(|&(name, size, _)| size - resumable(&started.join(name), size))
        .sum()
}

/// Rend `dir` complet : télécharge dans `<dir>.partial` les fichiers absents
/// (ou identiques dans un des dossiers `others`, liés ou copiés), vérifie chacun
/// (taille et SHA-256) puis renomme le dossier : `dir` n'est jamais vu comme
/// complet s'il ne l'est pas.
pub fn install(
    dir: &Path,
    files: &[PinnedFile],
    url: impl Fn(&str) -> String,
    others: impl Fn() -> Vec<PathBuf>,
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    if is_complete(dir, files) {
        return Ok(());
    }
    let parent = dir.parent().ok_or_else(bad_destination)?;
    std::fs::create_dir_all(parent).map_err(disk)?;
    // Un seul téléchargement à la fois (interface et `download-weights`) :
    // verrou libéré à la fin de cette fonction, même en cas d'erreur.
    let lock = File::create(sibling(dir, "lock")).map_err(disk)?;
    lock.try_lock().map_err(|e| refused(e, busy_elsewhere))?;
    if is_complete(dir, files) {
        return Ok(());
    }
    let partial = sibling(dir, "partial");
    check_space(parent, to_write(dir, files, &others()))?;
    // Dossier final incomplet (fichier tronqué ou disparu) : il redevient un
    // dossier partiel, dont les fichiers intacts ne sont pas retéléchargés.
    if dir.exists() {
        if partial.exists() {
            let (dir, partial) = (dir.display(), partial.display());
            return Err(tr!("fetch.incomplete_and_present_delete_one_of"));
        }
        std::fs::rename(dir, &partial).map_err(disk)?;
    }
    std::fs::create_dir_all(&partial).map_err(disk)?;
    let total: u64 = files.iter().map(|(_, size, _)| size).sum();
    let mut done_before = 0u64;
    for &(name, size, sha256) in files {
        let path = partial.join(name);
        // Reprise : un fichier déjà complet et vérifié n'est pas retéléchargé.
        let already =
            path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256;
        let reused = !already
            && match find_identical(others(), name, size, sha256)? {
                // Lien physique (même disque), sinon copie.
                Some(src) => {
                    // Un reste d'essai à ce nom gênerait le lien.
                    let _ = std::fs::remove_file(&path);
                    std::fs::hard_link(&src, &path)
                        .or_else(|_| std::fs::copy(&src, &path).map(|_| ()))
                        .is_ok()
                }
                None => false,
            };
        if !already && !reused {
            fetch(&url(name), &path, size, sha256, cancel, limits, |n| {
                on_progress(&DownloadProgress {
                    file: name.to_owned(),
                    done: done_before + n,
                    total,
                })
            })?;
        }
        done_before += size;
        on_progress(&DownloadProgress {
            file: name.to_owned(),
            done: done_before,
            total,
        });
    }
    std::fs::rename(&partial, dir).map_err(disk)?;
    // Le renommage lui-même doit survivre à une coupure de courant.
    File::open(parent).and_then(|d| d.sync_all()).map_err(disk)
}

/// Archive `.tar.bz2` (ou `.tar.gz`, d'après son nom) épinglée, extraite
/// dans un dossier.
#[derive(Debug, Clone, Copy)]
pub struct PinnedArchive {
    /// Nom du fichier, taille et SHA-256 de l'archive.
    pub file: PinnedFile,
    /// Dossier racine de l'archive : son contenu est extrait directement dans
    /// le dossier cible.
    pub root: &'static str,
    /// Fichiers attendus après extraction (nom relatif, taille) : le dossier
    /// est complet s'ils sont tous là. Un SHA-256 donné n'est lu que par
    /// [`is_intact`], avant le chargement.
    pub check: &'static [PinnedFile],
    /// Place occupée une fois extraite (octets) : l'archive et son contenu
    /// coexistent pendant l'extraction.
    pub installed: u64,
}

/// Étape affichée pendant l'extraction (après le téléchargement).
pub const EXTRACTING: &str = "extraction";

/// Rend `dir` complet pour `archive` : téléchargement vérifié dans
/// `<dir>.partial`, extraction à côté, archive supprimée, puis renommage.
/// Une extraction interrompue est reprise depuis l'archive (gardée tant que
/// le dossier n'est pas complet).
pub fn install_archive(
    dir: &Path,
    archive: &PinnedArchive,
    url: &str,
    on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    install_archive_with(
        dir,
        archive,
        url,
        on_progress,
        cancel,
        limits,
        |_, _| Ok(()),
    )
}

/// Comme [`install_archive`], avec une étape `finish` après l'extraction : elle
/// complète le dossier partiel reçu (autre fichier à télécharger, conversion)
/// avant que `archive.check` soit contrôlé et le dossier mis en place.
/// `archive.installed` compte aussi ce qu'elle écrit.
pub fn install_archive_with(
    dir: &Path,
    archive: &PinnedArchive,
    url: &str,
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
    finish: impl FnOnce(&Path, &mut dyn FnMut(&DownloadProgress)) -> Result<(), String>,
) -> Result<(), String> {
    let (archives, installed) = ([(archive.file, url)], archive.installed);
    assemble(dir, archive.check, &archives, installed, |partial| {
        fetch_archives(partial, &archives, &mut on_progress, cancel, limits)?;
        extract(&partial.join(archive.file.0), archive.root, partial, cancel)?;
        finish(partial, &mut on_progress)
    })
}

/// Archive `.zip` épinglée (une roue de PyPI en est une), dont seuls certains
/// fichiers servent.
#[derive(Debug, Clone)]
pub struct PinnedZip {
    /// Nom du fichier, taille et SHA-256 de l'archive.
    pub file: PinnedFile,
    pub url: &'static str,
    /// Chemin dans l'archive, et le fichier qu'il devient.
    pub take: Vec<(&'static str, PinnedFile)>,
}

/// Les fichiers que `zips` laissent dans leur dossier commun.
pub fn zip_files(zips: &[PinnedZip]) -> Vec<PinnedFile> {
    let files = zips.iter().flat_map(|zip| &zip.take);
    files.map(|&(_, file)| file).collect()
}

/// Rend `dir` complet des fichiers de `zips` ([`zip_files`]), comme
/// [`install_archive`] pour une archive : toutes téléchargées, puis ouvertes.
pub fn install_zips(
    dir: &Path,
    zips: &[PinnedZip],
    mut on_progress: impl FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    let archives: Vec<_> = zips.iter().map(|zip| (zip.file, zip.url)).collect();
    let files = zip_files(zips);
    let installed = files.iter().map(|(_, size, _)| size).sum();
    assemble(dir, &files, &archives, installed, |partial| {
        fetch_archives(partial, &archives, &mut on_progress, cancel, limits)?;
        for zip in zips {
            extract_zip(&partial.join(zip.file.0), &zip.take, partial, cancel)?;
        }
        Ok(())
    })
}

/// Rend `dir` complet (`check`) : `fill` en remplit la copie partielle, où les
/// `archives` d'un essai précédent (entières ou commencées) sont gardées, puis
/// elles sont retirées et la copie mise en place. `installed` : octets que
/// `fill` écrit en plus des archives.
fn assemble(
    dir: &Path,
    check: &[PinnedFile],
    archives: &[(PinnedFile, &str)],
    installed: u64,
    fill: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    if is_complete(dir, check) {
        return Ok(());
    }
    let parent = dir.parent().ok_or_else(bad_destination)?;
    std::fs::create_dir_all(parent).map_err(disk)?;
    let lock = File::create(sibling(dir, "lock")).map_err(disk)?;
    lock.try_lock().map_err(|e| refused(e, busy_elsewhere))?;
    if is_complete(dir, check) {
        return Ok(());
    }
    // Contenu extrait incomplet : on l'extrait de nouveau.
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(disk)?;
    }
    let partial = sibling(dir, "partial");
    let kept: Vec<PathBuf> = archives.iter().map(|(f, _)| partial.join(f.0)).collect();
    if partial.exists() {
        for entry in std::fs::read_dir(&partial).map_err(disk)? {
            let path = entry.map_err(disk)?.path();
            if !kept.contains(&path) {
                let removed = if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                removed.map_err(disk)?;
            }
        }
    }
    // Pic : les archives (sauf ce qui en est déjà là, vérifié plus tard) et
    // leur contenu.
    let to_fetch = |(&((_, size, _), _), path): (&(PinnedFile, &str), &PathBuf)| {
        if path.metadata().is_ok_and(|m| m.len() == size) {
            0
        } else {
            size - resumable(path, size)
        }
    };
    let to_fetch: u64 = archives.iter().zip(&kept).map(to_fetch).sum();
    check_space(parent, to_fetch + installed)?;
    std::fs::create_dir_all(&partial).map_err(disk)?;
    fill(&partial)?;
    // Écrits pour de bon avant de retirer les archives dont ils viennent.
    let written = File::open(&partial).map_err(disk)?;
    rustix::fs::syncfs(written).map_err(|e| disk(e.into()))?;
    for archive in &kept {
        std::fs::remove_file(archive).map_err(disk)?;
    }
    if !is_complete(&partial, check) {
        let names: Vec<&str> = archives.iter().map(|(f, _)| f.0).collect();
        let name = names.join(", ");
        return Err(tr!("fetch.expected_files_missing_after_extraction"));
    }
    std::fs::rename(&partial, dir).map_err(disk)?;
    File::open(parent).and_then(|d| d.sync_all()).map_err(disk)
}

/// Télécharge dans `partial` les `archives` qui n'y sont pas déjà entières, puis
/// annonce l'extraction.
fn fetch_archives(
    partial: &Path,
    archives: &[(PinnedFile, &str)],
    on_progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
    limits: FetchLimits,
) -> Result<(), String> {
    let total = archives.iter().map(|((_, size, _), _)| size).sum();
    let mut before = 0;
    for &((name, size, sha256), url) in archives {
        let path = partial.join(name);
        let present =
            path.metadata().is_ok_and(|m| m.len() == size) && file_sha256(&path)? == sha256;
        if !present {
            fetch(url, &path, size, sha256, cancel, limits, |n| {
                on_progress(&DownloadProgress {
                    file: name.to_owned(),
                    done: before + n,
                    total,
                })
            })?;
        }
        before += size;
    }
    on_progress(&DownloadProgress {
        file: EXTRACTING.to_owned(),
        done: total,
        total,
    });
    Ok(())
}

/// Tire de l'archive `.zip` les fichiers `take`, à la taille et à l'empreinte
/// attendues.
fn extract_zip(
    archive: &Path,
    take: &[(&str, PinnedFile)],
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    fn unreadable(e: impl std::fmt::Display) -> String {
        tr!("fetch.unreadable_archive")
    }
    let file = io::BufReader::new(File::open(archive).map_err(disk)?);
    let mut zip = zip::ZipArchive::new(file).map_err(unreadable)?;
    let mut buf = vec![0u8; 1 << 20];
    for &(inside, (name, size, sha256)) in take {
        check_space(dest, size)?;
        // Un octet de plus suffit à démentir l'empreinte.
        let mut entry = zip.by_name(inside).map_err(unreadable)?.take(size + 1);
        let target = dest.join(name);
        let mut out = File::create(&target).map_err(disk)?;
        let mut hasher = Sha256::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            let n = entry.read(&mut buf).map_err(unreadable)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(disk)?;
            hasher.update(&buf[..n]);
        }
        let got = hex(&hasher.finalize());
        if got != sha256 {
            let path = target.display();
            return Err(tr!("fetch.corrupted_file_sha_256"));
        }
    }
    Ok(())
}

/// Extrait le contenu du dossier `root` de l'archive dans `dest`. Seuls les
/// dossiers, fichiers ordinaires et liens vers un fichier du même dossier
/// sont acceptés, sous `root` et sans `..` ; un fichier exécutable dans
/// l'archive le reste.
fn extract(archive: &Path, root: &str, dest: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let file = io::BufReader::new(File::open(archive).map_err(disk)?);
    let decoder: Box<dyn Read> = if archive.to_string_lossy().ends_with(".tar.gz") {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(bzip2::read::BzDecoder::new(file))
    };
    let mut tar = tar::Archive::new(decoder);
    let entries = tar.entries().map_err(disk)?;
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let mut entry = entry.map_err(|e| tr!("fetch.unreadable_archive"))?;
        let path = entry.path().map_err(disk)?.into_owned();
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            continue;
        }
        let Some(relative) = relative_to_root(&path, root)? else {
            continue;
        };
        let target = dest.join(&relative);
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(disk)?;
        } else if kind.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(disk)?;
            }
            check_space(dest, entry.size())?;
            let mut out = File::create(&target).map_err(disk)?;
            io::copy(&mut entry, &mut out).map_err(disk)?;
            if entry.header().mode().is_ok_and(|m| m & 0o111 != 0) {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                    .map_err(disk)?;
            }
        } else if kind.is_symlink() {
            // `libllama.so.0` → `libllama.so.0.7.0` : jamais hors du dossier.
            let link = entry
                .link_name()
                .map_err(disk)?
                .filter(|l| plain_name(l))
                .ok_or_else(|| {
                    let path = path.display();
                    tr!("fetch.link_refused_in_the_archive")
                })?
                .into_owned();
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(disk)?;
            }
            if target.symlink_metadata().is_ok() {
                std::fs::remove_file(&target).map_err(disk)?;
            }
            std::os::unix::fs::symlink(&link, &target).map_err(disk)?;
        } else {
            let path = path.display();
            return Err(tr!("fetch.entry_type_refused_in_the_archive"));
        }
    }
    Ok(())
}

/// Simple nom de fichier : ni dossier, ni `..`, ni chemin absolu.
fn plain_name(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Chemin relatif à `root` d'une entrée d'archive ; `None` pour `root` lui-même.
/// Refuse ce qui sort de `root` (autre racine, `..`, chemin absolu).
fn relative_to_root(path: &Path, root: &str) -> Result<Option<PathBuf>, String> {
    let refused = || {
        let path = path.display();
        tr!("fetch.path_refused_in_the_archive")
    };
    let mut components = path.components().filter(|c| *c != Component::CurDir);
    match components.next() {
        Some(Component::Normal(first)) if first == root => {}
        _ => return Err(refused()),
    }
    let mut relative = PathBuf::new();
    for component in components {
        match component {
            Component::Normal(part) => relative.push(part),
            _ => return Err(refused()),
        }
    }
    Ok((!relative.as_os_str().is_empty()).then_some(relative))
}

/// Délais du téléchargement. ureq 3 n'a pas de délai d'inactivité, seulement
/// une durée maximale par étape : le fichier est lu par tranches (`Range`)
/// bornées dans le temps, pour qu'une connexion figée au milieu d'un fichier
/// de plusieurs Go soit détectée (et l'annulation prise en compte).
#[derive(Debug, Clone, Copy)]
pub struct FetchLimits {
    pub chunk: u64,
    pub connect: Duration,
    pub response: Duration,
    /// Durée maximale de réception d'une tranche ; une tranche inachevée
    /// (connexion lente ou figée) reprend où elle s'est arrêtée.
    pub body: Duration,
    /// Essais consécutifs sans aucun octet reçu avant d'abandonner.
    pub max_stalls: u32,
    /// Pause avant un nouvel essai sans aucun octet reçu, doublée à chacun.
    pub stall_pause: Duration,
    /// Place libre, regardée avant chaque tranche : d'autres téléchargements
    /// (ou programmes) remplissent le même disque.
    pub free: fn(&Path) -> Result<u64, String>,
}

impl FetchLimits {
    pub const DEFAULT: Self = Self {
        chunk: 16 << 20,
        connect: Duration::from_secs(15),
        response: Duration::from_secs(20),
        body: Duration::from_secs(20),
        // Une coupure du réseau d'une demi-minute passe.
        max_stalls: 5,
        stall_pause: Duration::from_secs(2),
        free: free_space,
    };
}

/// Erreur rendue quand le téléchargement est annulé.
pub fn cancelled() -> String {
    tr!("fetch.download_cancelled").to_owned()
}

enum RangeError {
    Cancelled,
    /// Le serveur refuse : inutile de réessayer.
    Fatal(String),
    /// Le disque refuse.
    Disk(String),
    /// Délai dépassé, connexion coupée : on reprend où on en est.
    Transient(String),
}

/// Télécharge `url` dans `path`, taille et SHA-256 vérifiés ; `on_bytes`
/// reçoit le nombre d'octets déjà écrits. Un fichier commencé par un essai
/// précédent (annulé, coupé, fenêtre fermée) est continué ; s'il se révèle
/// faux à la fin, tout est repris depuis le début.
pub fn fetch(
    url: &str,
    path: &Path,
    size: u64,
    sha256: &str,
    cancel: &AtomicBool,
    limits: FetchLimits,
    mut on_bytes: impl FnMut(u64),
) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(limits.connect))
        .timeout_recv_response(Some(limits.response))
        .timeout_recv_body(Some(limits.body))
        .build()
        .into();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let kept = resumable(path, size);
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut file = if kept > 0 {
            written = hash_into(path, &mut hasher, &mut buf, cancel)?;
            on_bytes(written);
            File::options().append(true).open(path)
        } else {
            // Jamais d'écriture à travers un lien physique (fichier partagé
            // avec une autre variante) : nouveau fichier.
            let _ = std::fs::remove_file(path);
            File::create(path)
        }
        .map_err(disk)?;
        let mut stalls = 0;
        while written < size {
            let start = written;
            enough((limits.free)(path)?, size - start)?;
            let end = size.min(start + limits.chunk);
            let mut sink = |data: &[u8]| -> io::Result<()> {
                file.write_all(data)?;
                hasher.update(data);
                written += data.len() as u64;
                on_bytes(written);
                Ok(())
            };
            match read_range(&agent, url, start..end, size, cancel, &mut buf, &mut sink) {
                Ok(()) => stalls = 0,
                Err(RangeError::Cancelled) => return Err(cancelled()),
                Err(RangeError::Fatal(e)) => return Err(format!("{url}{}{e}", colon())),
                Err(RangeError::Disk(e)) => return Err(e),
                // Progrès malgré l'interruption : reprise immédiate.
                Err(RangeError::Transient(_)) if written > start => stalls = 0,
                Err(RangeError::Transient(e)) => {
                    stalls += 1;
                    if stalls >= limits.max_stalls {
                        return Err(tr!("fetch.attempts_without_an_answer"));
                    }
                    pause(limits.stall_pause * 2u32.pow((stalls - 1).min(4)), cancel);
                }
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
        }
        file.sync_all().map_err(disk)?;
        let got = hex(&hasher.finalize());
        if got == sha256 {
            return Ok(());
        }
        let _ = std::fs::remove_file(path);
        if kept == 0 {
            let path = path.display();
            return Err(tr!("fetch.corrupted_file_sha_256"));
        }
    }
}

/// Attend `duration`, moins si l'annulation est demandée.
fn pause(duration: Duration, cancel: &AtomicBool) {
    let until = Instant::now() + duration;
    while !cancel.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// Ajoute à `hasher` le contenu de `path` ; sa longueur.
fn hash_into(
    path: &Path,
    hasher: &mut Sha256,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> Result<u64, String> {
    let mut file = File::open(path).map_err(disk)?;
    let mut read = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let n = file.read(buf).map_err(disk)?;
        if n == 0 {
            return Ok(read);
        }
        hasher.update(&buf[..n]);
        read += n as u64;
    }
}

/// Lit les octets `range` du fichier distant (de taille `size`) vers `sink`.
fn read_range(
    agent: &ureq::Agent,
    url: &str,
    range: Range<u64>,
    size: u64,
    cancel: &AtomicBool,
    buf: &mut [u8],
    sink: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), RangeError> {
    let (start, end) = (range.start, range.end);
    let last = end - 1;
    let response = match agent
        .get(url)
        .header("Range", format!("bytes={start}-{last}"))
        .call()
    {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(code))
            if (400..500).contains(&code) && !matches!(code, 408 | 429) =>
        {
            return Err(RangeError::Fatal(tr!("fetch.http_refusal")));
        }
        Err(e) => return Err(RangeError::Transient(network_cause(&e))),
    };
    if response.status() != 206 {
        let status = response.status().as_u16();
        return Err(RangeError::Fatal(tr!("fetch.range_requests_refused_http")));
    }
    let expected = format!("bytes {start}-{last}/{size}");
    let content_range = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if content_range != expected {
        return Err(RangeError::Fatal(tr!("fetch.range_received_instead_of")));
    }
    let wanted = end - start;
    // Un octet de plus que la tranche : la lecture suivante, qui n'en rend
    // aucun, est celle où `ureq` voit la fin et garde la connexion.
    let mut reader = response.into_body().into_reader().take(wanted + 1);
    let mut received = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(RangeError::Cancelled);
        }
        let n = reader
            .read(buf)
            .map_err(|e| RangeError::Transient(read_cause(&e)))?;
        if n == 0 {
            break;
        }
        let n = n.min((wanted - received) as usize);
        sink(&buf[..n]).map_err(|e| RangeError::Disk(disk(e)))?;
        received += n as u64;
    }
    // Corps plus court qu'annoncé : une connexion coupée, dite comme telle.
    if received < wanted {
        let cut = io::ErrorKind::UnexpectedEof.into();
        return Err(RangeError::Transient(net_reason(&cut)));
    }
    Ok(())
}

pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    hash_into(path, &mut hasher, &mut buf, &AtomicBool::new(false))?;
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_file_with_the_wrong_content_is_seen() {
        let dir = std::env::temp_dir().join(format!("voxbridge-intact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tokens.txt"), b"abc").unwrap();
        // SHA-256 de « abc » ; un fichier sans empreinte n'est pas lu.
        let files: &[PinnedFile] = &[
            (
                "tokens.txt",
                3,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            ("model.onnx", 9, ""),
        ];
        assert!(is_intact(&dir, files));
        std::fs::write(dir.join("tokens.txt"), b"abd").unwrap();
        assert!(is_complete(&dir, &files[..1]) && !is_intact(&dir, files));
        std::fs::remove_file(dir.join("tokens.txt")).unwrap();
        assert!(!is_intact(&dir, files));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identical_file_is_found_by_name_size_and_hash() {
        let root = std::env::temp_dir().join(format!("voxbridge-same-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("f"), b"abd").unwrap();
        std::fs::write(b.join("f"), b"abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let dirs = || [root.join("absent"), a.clone(), b.clone()];
        assert_eq!(
            find_identical(dirs(), "f", 3, abc).unwrap(),
            Some(b.join("f"))
        );
        assert_eq!(find_identical(dirs(), "f", 4, abc).unwrap(), None);
        assert_eq!(find_identical(dirs(), "g", 3, abc).unwrap(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    // ---------------------------------------------- téléchargement (local)

    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicU32;
    use std::sync::{Arc, Mutex};

    /// Comportement du serveur de test.
    #[derive(Clone, Copy)]
    enum Serve {
        Ranges,
        /// La réponse se fige après cet octet, `n` fois.
        Stall {
            at: u64,
            times: u32,
        },
        /// Fichier entier (HTTP 200) même si une tranche est demandée.
        NoRanges,
        /// Bonne tranche annoncée, corps vide.
        Empty,
        /// Tranches, sur une connexion gardée ouverte.
        KeepAlive,
    }

    struct Server {
        base: String,
        /// Requêtes reçues : (fichier, en-tête Range).
        requests: Arc<Mutex<Vec<(String, String)>>>,
        connections: Arc<AtomicU32>,
    }

    /// Serveur HTTP local (une connexion par requête, sauf
    /// [`Serve::KeepAlive`]) qui sert `files`.
    fn serve(files: Vec<(&'static str, Vec<u8>)>, mode: Serve) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let (files, log) = (Arc::new(files), requests.clone());
        let stalls_left = Arc::new(AtomicU32::new(match mode {
            Serve::Stall { times, .. } => times,
            _ => 0,
        }));
        let connections: Arc<AtomicU32> = Arc::default();
        let opened = connections.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                opened.fetch_add(1, Ordering::Relaxed);
                let (mut stream, files, log, stalls_left) = (
                    stream.unwrap(),
                    files.clone(),
                    log.clone(),
                    stalls_left.clone(),
                );
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    // Une requête par tour, tant que la connexion est gardée.
                    while let Some(Ok(first)) = lines.next() {
                        let name = first.split(' ').nth(1).unwrap().trim_start_matches('/');
                        let mut range = String::new();
                        for line in lines.by_ref().map(Result::unwrap) {
                            if line.is_empty() {
                                break;
                            }
                            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: ") {
                                range = v.to_owned();
                            }
                        }
                        log.lock().unwrap().push((name.to_owned(), range.clone()));
                        let data = &files.iter().find(|(n, _)| *n == name).unwrap().1;
                        let len = data.len() as u64;
                        let (first, last) = match range.strip_prefix("bytes=") {
                            Some(r) if !matches!(mode, Serve::NoRanges) => {
                                let (a, b) = r.split_once('-').unwrap();
                                (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap())
                            }
                            _ => {
                                let head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(head.as_bytes());
                                let _ = stream.write_all(data);
                                return;
                            }
                        };
                        let announced = match mode {
                            Serve::Empty => 0,
                            _ => last - first + 1,
                        };
                        let kept = matches!(mode, Serve::KeepAlive);
                        let then = if kept { "keep-alive" } else { "close" };
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {announced}\r\n\
                         Content-Range: bytes {first}-{last}/{len}\r\nConnection: {then}\r\n\r\n",
                        );
                        let _ = stream.write_all(head.as_bytes());
                        if announced == 0 {
                            return;
                        }
                        let mut body = &data[first as usize..=last as usize];
                        if let Serve::Stall { at, .. } = mode
                            && (first..=last).contains(&at)
                            && stalls_left
                                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                                    n.checked_sub(1)
                                })
                                .is_ok()
                        {
                            body = &body[..(at - first) as usize];
                            let _ = stream.write_all(body);
                            // Connexion figée : ni données ni fermeture.
                            std::thread::sleep(Duration::from_secs(5));
                            return;
                        }
                        let _ = stream.write_all(body);
                        if !kept {
                            return;
                        }
                    }
                });
            }
        });
        Server {
            base,
            requests,
            connections,
        }
    }

    const TEST_LIMITS: FetchLimits = FetchLimits {
        chunk: 16 << 10,
        connect: Duration::from_secs(2),
        response: Duration::from_secs(2),
        body: Duration::from_millis(300),
        max_stalls: 3,
        stall_pause: Duration::ZERO,
        free: |_| Ok(u64::MAX),
    };

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("voxbridge-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Télécharge `data` depuis `server` ; renvoie le résultat et la durée.
    fn fetch_from(
        server: &Server,
        data: &[u8],
        path: &Path,
        cancel: &AtomicBool,
    ) -> (Result<(), String>, Duration, u64) {
        let sha = hex(&Sha256::digest(data));
        let mut last = 0;
        let t = Instant::now();
        let result = fetch(
            &format!("{}/f", server.base),
            path,
            data.len() as u64,
            &sha,
            cancel,
            TEST_LIMITS,
            |n| last = n,
        );
        (result, t.elapsed(), last)
    }

    #[test]
    fn added_file_never_makes_the_install_partial() {
        let dir = test_dir("ajout").join("langue");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("modele"), b"abc").unwrap();
        std::fs::write(dir.join("autre_voix"), b"xy").unwrap();
        let base: &[PinnedFile] = &[("modele", 3, "")];
        let data = pattern(100_000);
        let sha: &'static str = Box::leak(hex(&Sha256::digest(&data)).into_boxed_str());
        let voice: PinnedFile = ("voix", 100_000, sha);
        // Coupure : rien en place, le reste intact et toujours complet.
        let server = serve(
            vec![("voix", data.clone())],
            Serve::Stall { at: 0, times: 99 },
        );
        let url = format!("{}/voix", server.base);
        let cut = add_file(
            &dir,
            base,
            voice,
            &url,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        );
        assert!(cut.is_err());
        assert!(is_complete(&dir, base));
        assert!(!dir.join("voix").exists() && !dir.join("voix.partial").exists());
        // Réussite : la voix est là, les autres fichiers aussi.
        let server = serve(vec![("voix", data.clone())], Serve::Ranges);
        let url = format!("{}/voix", server.base);
        let mut last = 0;
        add_file(
            &dir,
            base,
            voice,
            &url,
            |p| last = p.done,
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        assert_eq!(last, 100_000);
        assert_eq!(std::fs::read(dir.join("voix")).unwrap(), data);
        assert_eq!(std::fs::read(dir.join("autre_voix")).unwrap(), b"xy");
        assert!(is_complete(&dir, base));
        // Retrait : seule la voix part.
        assert_eq!(remove_file(&dir, "voix").unwrap(), 100_000);
        assert!(!dir.join("voix").exists() && dir.join("modele").exists());
        // Sans le modèle, rien n'est téléchargé.
        let empty = dir.with_file_name("vide");
        let error = add_file(
            &empty,
            base,
            voice,
            &url,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap_err();
        assert!(error.contains("incomplet"), "{error}");
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn fetch_reads_in_ranges_and_checks_the_hash() {
        let dir = test_dir("tranches");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let (result, _, last) = fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        result.unwrap();
        assert_eq!(last, 100_000);
        assert_eq!(std::fs::read(dir.join("f")).unwrap(), data);
        let ranges: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(ranges.len(), 7, "{ranges:?}");
        assert_eq!(ranges[0], "bytes=0-16383");
        assert_eq!(ranges[6], "bytes=98304-99999");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Une connexion neuve par tranche referait la mise en route à chacune.
    #[test]
    fn every_range_comes_over_the_same_connection() {
        let dir = test_dir("connexion");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::KeepAlive);
        let (result, ..) = fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        result.unwrap();
        assert_eq!(std::fs::read(dir.join("f")).unwrap(), data);
        assert_eq!(server.requests.lock().unwrap().len(), 7);
        assert_eq!(server.connections.load(Ordering::Relaxed), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Mise à jour : ce que la version d'avant a déjà ne se retélécharge pas,
    /// même si elle est incomplète.
    #[test]
    fn an_update_takes_unchanged_files_from_the_old_version() {
        const PREVIOUS: &[Previous] = &[Previous::retired("ancienne")];
        let root = test_dir("reprise-ancienne");
        let (common, changed) = (pattern(5000), pattern(300));
        let sha = |data: &[u8]| -> &'static str { hex(&Sha256::digest(data)).leak() };
        let files: &'static [PinnedFile] = Vec::leak(vec![
            ("commun", 5000, sha(&common)),
            ("modele", 300, sha(&changed)),
        ]);
        let place = Place::among_others(root.join("nouvelle"), files, PREVIOUS);
        std::fs::create_dir_all(root.join("ancienne")).unwrap();
        std::fs::write(root.join("ancienne/commun"), &common).unwrap();
        std::fs::write(root.join("ancienne/modele"), b"abc").unwrap();
        let server = serve(
            vec![("commun", common.clone()), ("modele", changed)],
            Serve::Ranges,
        );
        // La place demandée est celle de ce qui manque.
        assert_eq!(to_write(place.dir(), files, &[]), 5300);
        assert_eq!(to_write(place.dir(), files, &place.dirs()), 300);
        install(
            place.dir(),
            files,
            |name| format!("{}/{name}", server.base),
            || place.dirs(),
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        place.drop_old();
        let asked = server.requests.lock().unwrap();
        assert_eq!(*asked, [("modele".to_owned(), "bytes=0-299".to_owned())]);
        assert_eq!(std::fs::read(place.dir().join("commun")).unwrap(), common);
        assert!(!root.join("ancienne").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stalled_transfer_resumes_where_it_stopped() {
        let dir = test_dir("reprise");
        let data = pattern(100_000);
        let server = serve(
            vec![("f", data.clone())],
            Serve::Stall {
                at: 40_000,
                times: 1,
            },
        );
        let (result, elapsed, _) =
            fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        result.unwrap();
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        assert_eq!(std::fs::read(dir.join("f")).unwrap(), data);
        // La tranche figée reprend à l'octet où elle s'est arrêtée.
        let ranges: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.1.clone())
            .collect();
        assert_eq!(ranges[3], "bytes=40000-56383", "{ranges:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dead_connection_gives_up_after_a_few_attempts() {
        let dir = test_dir("abandon");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::Stall { at: 0, times: 99 });
        let (result, elapsed, _) =
            fetch_from(&server, &data, &dir.join("f"), &AtomicBool::new(false));
        let error = result.unwrap_err();
        assert!(error.contains("3 essais sans réponse"), "{error}");
        assert!(error.contains(tr!("i18n.no_answer")), "{error}");
        assert!(!error.contains("timeout"), "{error}");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Le disque se remplit pendant le téléchargement : il s'arrête, le dit,
    /// et garde ce qui est écrit.
    #[test]
    fn a_disk_filling_up_stops_the_download() {
        /// Large tant que le fichier est vide, puis juste sous la marge.
        fn filling(path: &Path) -> Result<u64, String> {
            let written = path.metadata().map_or(0, |m| m.len());
            Ok(if written == 0 {
                SPACE_MARGIN * 2
            } else {
                SPACE_MARGIN
            })
        }
        let dir = test_dir("disque plein");
        let path = dir.join("f");
        let data = pattern(100_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let limits = FetchLimits {
            free: filling,
            ..TEST_LIMITS
        };
        let url = format!("{}/f", server.base);
        let sha = hex(&Sha256::digest(&data));
        let go = AtomicBool::new(false);
        let said = fetch(&url, &path, 100_000, &sha, &go, limits, |_| {}).unwrap_err();
        assert!(said.contains("place insuffisante"), "{said}");
        assert_eq!(path.metadata().unwrap().len(), TEST_LIMITS.chunk);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_range_is_told_as_a_lost_connection() {
        let data = pattern(1000);
        let server = serve(vec![("f", data.clone())], Serve::Empty);
        let dir = test_dir("vide");
        let path = dir.join("f");
        let (result, ..) = fetch_from(&server, &data, &path, &AtomicBool::new(false));
        let lost = net_reason(&io::ErrorKind::UnexpectedEof.into());
        let said = result.unwrap_err();
        assert!(said.contains(&lost), "{said}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_is_honoured_during_a_stall() {
        let dir = test_dir("annulation");
        let data = pattern(100_000);
        let server = serve(
            vec![("f", data.clone())],
            Serve::Stall {
                at: 20_000,
                times: 99,
            },
        );
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.store(true, Ordering::Relaxed);
        });
        let (result, elapsed, _) = fetch_from(&server, &data, &dir.join("f"), &cancel);
        assert_eq!(result.unwrap_err(), cancelled());
        assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Un essai précédent coupé : la suite seule est demandée ; un reste faux
    /// fait tout reprendre ; un fichier lié ailleurs n'est pas touché.
    #[test]
    fn a_started_file_is_continued() {
        let data = pattern(50_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let dir = test_dir("resume");
        let path = dir.join("f");
        let cancel = AtomicBool::new(false);
        let asked = |server: &Server| {
            let ranges: Vec<String> = server
                .requests
                .lock()
                .unwrap()
                .drain(..)
                .map(|(_, range)| range)
                .collect();
            ranges
        };
        std::fs::write(&path, &data[..20_000]).unwrap();
        let (result, _, last) = fetch_from(&server, &data, &path, &cancel);
        assert_eq!((result, last), (Ok(()), 50_000));
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(asked(&server)[0].starts_with("bytes=20000-"));

        std::fs::write(&path, vec![0u8; 20_000]).unwrap();
        let (result, _, _) = fetch_from(&server, &data, &path, &cancel);
        assert_eq!(result, Ok(()));
        assert_eq!(std::fs::read(&path).unwrap(), data);
        let ranges = asked(&server);
        assert!(
            ranges.iter().any(|r| r.starts_with("bytes=0-")),
            "{ranges:?}"
        );

        std::fs::remove_file(&path).unwrap();
        std::fs::write(dir.join("autre"), &data[..20_000]).unwrap();
        std::fs::hard_link(dir.join("autre"), &path).unwrap();
        let (result, _, _) = fetch_from(&server, &data, &path, &cancel);
        assert_eq!(result, Ok(()));
        assert_eq!(std::fs::read(dir.join("autre")).unwrap(), data[..20_000]);
        assert!(asked(&server)[0].starts_with("bytes=0-"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wrong_hash_or_missing_range_support_is_an_error() {
        let dir = test_dir("refus");
        let data = pattern(50_000);
        let server = serve(vec![("f", data.clone())], Serve::Ranges);
        let path = dir.join("f");
        let error = fetch(
            &format!("{}/f", server.base),
            &path,
            50_000,
            &"0".repeat(64),
            &AtomicBool::new(false),
            TEST_LIMITS,
            |_| {},
        )
        .unwrap_err();
        assert!(error.contains("fichier corrompu"), "{error}");
        assert!(!path.exists());
        let server = serve(vec![("f", data.clone())], Serve::NoRanges);
        let (result, _, _) = fetch_from(&server, &data, &path, &AtomicBool::new(false));
        let error = result.unwrap_err();
        assert!(error.contains("tranches refusée (HTTP 200)"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Table épinglée de test : deux petits fichiers servis par `server`.
    fn test_pin(a: &[u8], b: &[u8]) -> &'static [PinnedFile] {
        let entry = |name, data: &[u8]| {
            let sha: &'static str = Box::leak(hex(&Sha256::digest(data)).into_boxed_str());
            (name, data.len() as u64, sha)
        };
        Box::leak(vec![entry("a", a), entry("b", b)].into_boxed_slice())
    }

    #[test]
    fn install_repairs_an_incomplete_directory() {
        let root = test_dir("reparation");
        let (a, b) = (pattern(30_000), pattern(70_000));
        let pin = test_pin(&a, &b);
        let dir = root.join("rev");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), &a).unwrap();
        std::fs::write(dir.join("b"), &b[..1_000]).unwrap();
        assert!(!is_complete(&dir, pin));
        let server = serve(vec![("a", a.clone()), ("b", b.clone())], Serve::Ranges);
        let url = |name: &str| format!("{}/{name}", server.base);
        install(
            &dir,
            pin,
            url,
            Vec::new,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        assert!(is_complete(&dir, pin));
        assert_eq!(std::fs::read(dir.join("b")).unwrap(), b);
        assert!(!root.join("rev.partial").exists());
        // Le fichier intact n'est pas retéléchargé.
        let names: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.0.clone())
            .collect();
        assert!(names.iter().all(|n| n == "b"), "{names:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_download_is_refused_while_one_runs() {
        let root = test_dir("verrou");
        let pin = test_pin(b"abc", b"de");
        let dir = root.join("rev");
        // Un disque sans verrous (`ENOLCK`) n'est pas un autre voxbridge.
        let no_locks = TryLockError::Error(io::Error::from_raw_os_error(37));
        assert!(!refused(no_locks, busy_elsewhere).contains("en cours"));
        let held = File::create(sibling(&dir, "lock")).unwrap();
        held.try_lock().unwrap();
        let error = install(
            &dir,
            pin,
            |_| unreachable!(),
            Vec::new,
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap_err();
        assert!(error.contains("déjà en cours"), "{error}");
        drop(held);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sizes_read_in_french() {
        assert_eq!(human_size(4_600_000_000), "4,6 Go");
        assert_eq!(human_size(475_271_763), "475 Mo");
        assert_eq!(human_size(643_854), "644 ko");
    }

    #[test]
    fn space_check_refuses_more_than_the_disk_holds() {
        let root = test_dir("place");
        let free = free_space(&root.join("pas/encore/créé")).unwrap();
        assert!(free > 0);
        check_space(&root, 0).unwrap();
        let error = check_space(&root, free).unwrap_err();
        assert!(error.contains("place insuffisante"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removal_frees_only_unshared_files_and_respects_the_lock() {
        let root = test_dir("suppression");
        let (a, b) = (root.join("variante-a"), root.join("variante-b"));
        std::fs::create_dir_all(a.join("sous")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("propre.bin"), [0u8; 1000]).unwrap();
        std::fs::write(a.join("sous/aussi.bin"), [0u8; 10]).unwrap();
        std::fs::write(a.join("commun.bin"), [0u8; 500]).unwrap();
        std::fs::hard_link(a.join("commun.bin"), b.join("commun.bin")).unwrap();
        assert_eq!(removable_size(&a), 1010);
        assert_eq!(removable_size(&root.join("absent")), 0);

        // Téléchargement en cours : refusé, rien n'est touché.
        let held = File::create(sibling(&a, "lock")).unwrap();
        held.try_lock().unwrap();
        assert!(remove_install(&a).unwrap_err().contains("en cours"));
        assert!(a.join("propre.bin").exists());
        drop(held);

        std::fs::create_dir_all(sibling(&a, "partial")).unwrap();
        std::fs::write(sibling(&a, "partial").join("x"), [0u8; 7]).unwrap();
        assert_eq!(removable_size(&a), 1017, "le reste compte aussi");
        assert_eq!(remove_install(&a).unwrap(), 1017);
        assert!(!a.exists() && !sibling(&a, "partial").exists());
        assert!(!sibling(&a, "lock").exists());
        // Le fichier partagé reste entier dans l'autre variante.
        assert_eq!(std::fs::read(b.join("commun.bin")).unwrap().len(), 500);
        assert_eq!(removable_size(&b), 500);
        assert_eq!(remove_install(&root.join("jamais/installé")).unwrap(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dotted_names_keep_their_own_lock_and_partial() {
        let root = test_dir("points");
        let dir = root.join("modele-3.5-0.6b-int8");
        assert_eq!(
            sibling(&dir, "lock"),
            root.join("modele-3.5-0.6b-int8.lock")
        );
        assert_eq!(
            sibling(&dir, "partial"),
            root.join("modele-3.5-0.6b-int8.partial")
        );
        // Verrou vide laissé sous l'ancien nom (coupé au dernier point) : retiré.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), [0u8; 3]).unwrap();
        std::fs::write(root.join("modele-3.5-0.lock"), b"").unwrap();
        assert_eq!(remove_install(&dir).unwrap(), 3);
        assert!(!root.join("modele-3.5-0.lock").exists());
        assert!(!sibling(&dir, "lock").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Archive `.tar.bz2` de test : `entries` sous `root/`.
    fn tar_bz2(root: &str, entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        builder
            .append_data(&mut header, format!("{root}/"), io::empty())
            .unwrap();
        for (name, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(&mut header, format!("{root}/{name}"), *data)
                .unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn archive_is_checked_extracted_and_removed() {
        let root_dir = test_dir("archive");
        let model = pattern(40_000);
        let data = tar_bz2(
            "voix",
            &[("model.onnx", &model), ("data/fr_dict", b"bonjour")],
        );
        let sha: &'static str = Box::leak(hex(&Sha256::digest(&data)).into_boxed_str());
        let check: &'static [PinnedFile] =
            Box::leak(vec![("model.onnx", 40_000, ""), ("data/fr_dict", 7, "")].into_boxed_slice());
        let archive = PinnedArchive {
            file: ("voix.tar.bz2", data.len() as u64, sha),
            root: "voix",
            check,
            installed: 100,
        };
        let server = serve(vec![("voix.tar.bz2", data.clone())], Serve::Ranges);
        let dir = root_dir.join("voix");
        let mut steps = Vec::new();
        install_archive(
            &dir,
            &archive,
            &format!("{}/voix.tar.bz2", server.base),
            |p| steps.push(p.file.clone()),
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), model);
        assert_eq!(std::fs::read(dir.join("data/fr_dict")).unwrap(), b"bonjour");
        assert!(!dir.join("voix.tar.bz2").exists());
        assert!(!root_dir.join("voix.partial").exists());
        assert_eq!(steps.last().map(String::as_str), Some(EXTRACTING));
        // Déjà complet : rien n'est redemandé.
        let before = server.requests.lock().unwrap().len();
        install_archive(
            &dir,
            &archive,
            &format!("{}/voix.tar.bz2", server.base),
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap();
        assert_eq!(server.requests.lock().unwrap().len(), before);
        // Archive altérée : refusée avant toute extraction.
        let bad = PinnedArchive {
            file: ("voix.tar.bz2", data.len() as u64, "0".repeat(64).leak()),
            ..archive
        };
        let other = root_dir.join("autre");
        let error = install_archive(
            &other,
            &bad,
            &format!("{}/voix.tar.bz2", server.base),
            |_| {},
            &AtomicBool::new(false),
            TEST_LIMITS,
        )
        .unwrap_err();
        assert!(error.contains("fichier corrompu"), "{error}");
        assert!(!other.exists());
        std::fs::remove_dir_all(root_dir).unwrap();
    }

    #[test]
    fn finishing_step_completes_the_folder_or_leaves_it_absent() {
        let root_dir = test_dir("finish");
        let data = tar_bz2("voix", &[("fr_dict", b"bonjour")]);
        let sha: &'static str = Box::leak(hex(&Sha256::digest(&data)).into_boxed_str());
        let archive = PinnedArchive {
            file: ("voix.tar.bz2", data.len() as u64, sha),
            root: "voix",
            check: &[("fr_dict", 7, ""), ("model.onnx", 3, "")],
            installed: 10,
        };
        let server = serve(vec![("voix.tar.bz2", data)], Serve::Ranges);
        let url = format!("{}/voix.tar.bz2", server.base);
        let dir = root_dir.join("voix");
        let run = |finish: &dyn Fn(&Path) -> Result<(), String>| {
            install_archive_with(
                &dir,
                &archive,
                &url,
                |_| {},
                &AtomicBool::new(false),
                TEST_LIMITS,
                |partial, _| finish(partial),
            )
        };
        assert_eq!(run(&|_| Err("coupure".into())), Err("coupure".into()));
        assert!(!dir.exists());
        // Étape oubliée : dossier refusé.
        assert!(run(&|_| Ok(())).is_err());
        assert!(!dir.exists());
        run(&|partial| std::fs::write(partial.join("model.onnx"), b"abc").map_err(disk)).unwrap();
        assert!(is_complete(&dir, archive.check));
        std::fs::remove_dir_all(root_dir).unwrap();
    }

    /// Archive `.zip` compressée de test.
    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// Deux archives, un dossier : seuls les fichiers épinglés y arrivent, à
    /// leur nouveau nom ; une archive déjà là n'est pas redemandée ; un
    /// contenu inattendu ou absent laisse le dossier absent.
    #[test]
    fn zips_leave_only_their_pinned_files_in_one_folder() {
        fn pin(name: &'static str, data: &[u8]) -> PinnedFile {
            let sha = hex(&Sha256::digest(data)).leak();
            (name, data.len() as u64, sha)
        }
        let root = test_dir("zips");
        let lib = pattern(3_000_000);
        let one = zip_of(&[("pkg/lib/libun.so.1", &lib), ("../piege", b"non")]);
        let two = zip_of(&[("pkg/lib/libdeux.so.1", b"deux"), ("pkg/entete.h", b"h")]);
        let served = vec![("un.whl", one.clone()), ("deux.whl", two.clone())];
        let server = serve(served, Serve::Ranges);
        let zips = |lib: PinnedFile, inside: &'static str| {
            let url = |name| &*format!("{}/{name}", server.base).leak();
            [
                PinnedZip {
                    file: pin("un.whl", &one),
                    url: url("un.whl"),
                    take: vec![("pkg/lib/libun.so.1", lib)],
                },
                PinnedZip {
                    file: pin("deux.whl", &two),
                    url: url("deux.whl"),
                    take: vec![(inside, pin("libdeux.so.1", b"deux"))],
                },
            ]
        };
        let dir = root.join("nvidia");
        let run = |zips: &[PinnedZip], steps: &mut Vec<(String, u64, u64)>| {
            let step = |p: &DownloadProgress| steps.push((p.file.clone(), p.done, p.total));
            install_zips(&dir, zips, step, &AtomicBool::new(false), TEST_LIMITS)
        };
        let good = zips(pin("libun.so.1", &lib), "pkg/lib/libdeux.so.1");

        let other = zips(pin("libun.so.1", b"autre"), "pkg/lib/libdeux.so.1");
        let error = run(&other, &mut Vec::new()).unwrap_err();
        assert!(error.contains("fichier corrompu"), "{error}");
        let missing = zips(pin("libun.so.1", &lib), "pkg/lib/absent.so.1");
        let error = run(&missing, &mut Vec::new()).unwrap_err();
        assert!(error.contains("archive illisible"), "{error}");
        assert!(!dir.exists());

        // Les archives de ces essais servent encore.
        let asked = server.requests.lock().unwrap().len();
        let mut steps = Vec::new();
        run(&good, &mut steps).unwrap();
        assert_eq!(server.requests.lock().unwrap().len(), asked);
        let total = (one.len() + two.len()) as u64;
        assert_eq!(steps, [(EXTRACTING.to_owned(), total, total)]);
        assert!(is_complete(&dir, &zip_files(&good)));
        assert_eq!(std::fs::read(dir.join("libun.so.1")).unwrap(), lib);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2, "et le verrou");

        // Depuis le début : la progression court sur les deux archives.
        remove_install(&dir).unwrap();
        steps.clear();
        run(&good, &mut steps).unwrap();
        assert!(steps.is_sorted_by_key(|(_, done, _)| *done));
        assert!(steps.iter().all(|(_, _, t)| *t == total));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Archive `.tar.gz` de test sous `root/` : un programme (exécutable) et
    /// un lien `name` → `target` (cible écrite telle quelle, même refusable).
    fn tar_gz_with_link(root: &str, name: &str, target: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o755);
        builder
            .append_data(&mut header, format!("{root}/prog.so.1.0"), &b"\x7fELF!"[..])
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name_literal(target).unwrap();
        builder
            .append_data(&mut header, format!("{root}/{name}"), io::empty())
            .unwrap();
        let tar = builder.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn gzip_archives_keep_programs_and_links_inside_their_folder() {
        use std::os::unix::fs::PermissionsExt;

        let root_dir = test_dir("archive-gz");
        let install = |data: Vec<u8>, dir: &Path| {
            let sha: &'static str = Box::leak(hex(&Sha256::digest(&data)).into_boxed_str());
            let archive = PinnedArchive {
                file: ("llama.tar.gz", data.len() as u64, sha),
                root: "llama",
                check: &[("prog.so.1.0", 5, "")],
                installed: 100,
            };
            let server = serve(vec![("llama.tar.gz", data)], Serve::Ranges);
            install_archive(
                dir,
                &archive,
                &format!("{}/llama.tar.gz", server.base),
                |_| {},
                &AtomicBool::new(false),
                TEST_LIMITS,
            )
        };
        let dir = root_dir.join("llama");
        install(tar_gz_with_link("llama", "prog.so.1", "prog.so.1.0"), &dir).unwrap();
        let program = dir.join("prog.so.1.0");
        assert_eq!(std::fs::read(&program).unwrap(), b"\x7fELF!");
        assert_eq!(
            program.metadata().unwrap().permissions().mode() & 0o777,
            0o755
        );
        let link = dir.join("prog.so.1");
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            PathBuf::from("prog.so.1.0")
        );
        assert_eq!(std::fs::read(&link).unwrap(), b"\x7fELF!");
        // Lien qui sortirait du dossier : refusé, rien d'installé.
        for target in ["../x", "/etc/passwd", "a/b"] {
            let other = root_dir.join("refus");
            let error = install(tar_gz_with_link("llama", "lien", target), &other).unwrap_err();
            assert!(error.contains("lien refusé"), "{target} : {error}");
            assert!(!other.exists(), "{target}");
        }
        std::fs::remove_dir_all(root_dir).unwrap();
    }

    #[test]
    fn archive_paths_stay_under_the_root() {
        let ok = |p: &str| relative_to_root(Path::new(p), "voix");
        assert_eq!(ok("voix/a/b.txt").unwrap(), Some(PathBuf::from("a/b.txt")));
        assert_eq!(ok("./voix/a").unwrap(), Some(PathBuf::from("a")));
        assert_eq!(ok("voix/").unwrap(), None);
        assert!(ok("voix/../evil").is_err());
        assert!(ok("autre/a").is_err());
        assert!(ok("/voix/a").is_err());
        assert!(ok("voix//a/../../b").is_err());
    }

    #[test]
    fn sha256_hex_of_known_input() {
        // Vecteur de test FIPS 180-2 : "abc".
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
