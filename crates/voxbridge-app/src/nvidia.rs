//! Bibliothèques CUDA de NVIDIA, sans lesquelles le programme CUDA de
//! l'AppImage ne démarre pas. Elle ne les contient pas (elles ont leur propre
//! licence) : elles se téléchargent comme un modèle, depuis PyPI où NVIDIA les
//! diffuse, et servent au lancement suivant. L'AppImage porte deux programmes
//! côte à côte ; son lanceur (`packaging/AppRun`) prend celui avec CUDA s'il
//! démarre, sinon l'autre. Sans elles, celles du système servent s'il en a.
//!
//! Aucune version ici : celles auxquelles le programme CUDA est lié sont
//! relevées à la construction de l'AppImage (`scripts/liste_nvidia.py`), qui en
//! porte la liste et la licence.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};

use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedZip, Place};

use crate::gpu::{Asked, asked};

use crate::i18n::tr;

/// Dossier des bibliothèques téléchargées, sous celui de voxbridge ; un
/// dossier par version dedans.
const FOLDER: &str = "nvidia";

/// Dans l'AppImage (`scripts/build_appimage.sh`) : ses deux programmes, la
/// liste des bibliothèques et leur licence.
const WITH_CUDA: &str = "voxbridge";
const WITHOUT_CUDA: &str = "voxbridge-sans-cuda";
const LIST: &str = "share/voxbridge/nvidia.txt";
const LICENCE: &str = "share/voxbridge/nvidia-licence.txt";

/// Les bibliothèques d'une version de CUDA.
struct Release {
    /// Leur dossier, que `packaging/AppRun` donne au programme CUDA.
    folder: &'static str,
    wheels: Vec<PinnedZip>,
}

/// Lit la liste : le dossier, puis chaque archive et ce qu'il faut y prendre.
fn read_list(text: &'static str) -> Option<Release> {
    let mut lines = text.lines();
    let folder = lines.next()?;
    let mut wheels: Vec<PinnedZip> = Vec::new();
    for line in lines {
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["roue", name, size, sha256, url] => wheels.push(PinnedZip {
                file: (name, size.parse().ok()?, sha256),
                url,
                take: Vec::new(),
            }),
            ["fichier", name, size, sha256, inside] => {
                let file = (name, size.parse().ok()?, sha256);
                wheels.last_mut()?.take.push((inside, file));
            }
            _ => return None,
        }
    }
    (!wheels.is_empty()).then_some(Release { folder, wheels })
}

/// Celles de cette AppImage ; aucune hors d'elle.
fn release() -> Option<&'static Release> {
    static RELEASE: OnceLock<Option<Release>> = OnceLock::new();
    let read = || {
        let text = std::fs::read_to_string(in_appimage(LIST)?).ok()?;
        // Lue une fois, gardée tant que le programme tourne.
        read_list(text.leak())
    };
    RELEASE.get_or_init(read).as_ref()
}

/// Un fichier de l'AppImage, depuis son dossier `usr`.
fn in_appimage(path: &str) -> Option<PathBuf> {
    Some(neighbour()?.ancestors().nth(2)?.join(path))
}

/// Le texte de leur licence.
pub fn licence() -> Result<String, String> {
    let path = in_appimage(LICENCE).ok_or_else(|| LICENCE.to_owned())?;
    std::fs::read_to_string(path).map_err(|e| crate::i18n::io_reason(&e))
}

/// Leurs dossiers : un par version.
pub fn place() -> Option<Place> {
    let release = release()?;
    let dir = voxbridge_paths::cache_dir(format!("{FOLDER}/{}", release.folder))?;
    let files = voxbridge_fetch::zip_files(&release.wheels);
    Some(Place::alone(dir, files, named))
}

/// Nom et rang d'un dossier : les autres bibliothèques comptent dans son rang.
fn named(folder: &str) -> Option<(String, Vec<u32>)> {
    let rank = voxbridge_fetch::rank(folder)?;
    Some((format!("CUDA {}", version_of(folder)), rank))
}

/// Téléchargées par voxbridge, complètes.
pub fn installed() -> bool {
    place().is_some_and(|p| p.installed().is_some())
}

/// À télécharger, puis sur le disque (octets).
pub fn sizes() -> Option<(u64, u64)> {
    let wheels = &release()?.wheels;
    let files = voxbridge_fetch::zip_files(wheels);
    Some((
        wheels.iter().map(|wheel| wheel.file.1).sum(),
        files.iter().map(|(_, size, _)| size).sum(),
    ))
}

pub fn download(
    progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let (place, release) = place().zip(release()).ok_or_else(crate::i18n::no_home)?;
    voxbridge_fetch::install_zips(
        place.dir(),
        &release.wheels,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )?;
    place.drop_old();
    Ok(())
}

/// Version de CUDA d'un dossier, suivie dans son nom de celles des autres
/// bibliothèques : `cuda-12.4.127+12.4.5.8+10.3.5.147`.
fn version_of(folder: &str) -> &str {
    let versions = folder.strip_prefix("cuda-").unwrap_or(folder);
    versions.split('+').next().unwrap_or(versions)
}

/// Version de CUDA que le programme de cette AppImage attend.
pub fn version() -> &'static str {
    release().map_or("", |r| version_of(r.folder))
}

/// Leur nom, avec la version de CUDA.
pub fn title() -> String {
    let version = version();
    tr!("nvidia.libraries")
}

/// Où en sont ces bibliothèques pour le programme en cours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Libraries {
    /// Rien à en dire : programme hors de l'AppImage, ou la version sans CUDA
    /// demandée exprès.
    Apart,
    /// Le programme en cours s'en sert.
    InUse,
    Missing,
    /// Téléchargées depuis le lancement : elles serviront au prochain.
    NextLaunch,
    /// Là au lancement, et le programme CUDA n'a pourtant pas démarré : il lui
    /// manque le pilote.
    Unusable,
}

/// Retient si elles sont là, avant qu'un téléchargement puisse finir : à
/// appeler au lancement de la fenêtre.
pub fn at_launch() -> bool {
    static AT_LAUNCH: OnceLock<bool> = OnceLock::new();
    *AT_LAUNCH.get_or_init(installed)
}

pub fn libraries() -> Libraries {
    if release().is_none() {
        Libraries::Apart
    } else if cfg!(feature = "cuda") {
        Libraries::InUse
    } else {
        awaited(at_launch(), installed())
    }
}

/// Programme sans CUDA de l'AppImage : ce que l'autre attend.
fn awaited(at_launch: bool, now: bool) -> Libraries {
    match (at_launch, now) {
        (_, false) => Libraries::Missing,
        (false, true) => Libraries::NextLaunch,
        (true, true) => Libraries::Unusable,
    }
}

/// L'autre programme de l'AppImage, à côté de celui-ci ; aucun hors d'elle, ni
/// quand `VOXBRIDGE_SANS_CUDA` écarte CUDA.
fn neighbour() -> Option<&'static Path> {
    static NEIGHBOUR: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        if std::env::var_os("VOXBRIDGE_SANS_CUDA").is_some_and(|v| !v.is_empty()) {
            return None;
        }
        let name = if cfg!(feature = "cuda") {
            WITHOUT_CUDA
        } else {
            WITH_CUDA
        };
        let own = std::env::current_exe().ok()?;
        let other = own.with_file_name(name);
        // Un programme compilé sans CUDA porte le nom de l'autre hors de
        // l'AppImage : il n'est pas son propre voisin.
        (other != own && voxbridge_paths::executable(&other)).then_some(other)
    };
    NEIGHBOUR.get_or_init(find).as_deref()
}

/// Programme des fenêtres d'appoint (bulle, superposition), qui n'ont rien à
/// calculer : celui sans CUDA quand l'AppImage en a un. Il démarre même si les
/// bibliothèques ont été supprimées depuis le lancement.
pub fn window_program() -> PathBuf {
    let light = neighbour().filter(|_| cfg!(feature = "cuda"));
    light.unwrap_or(Path::new("/proc/self/exe")).to_owned()
}

/// Copie d'un autre programme (le CUDA du système) dont le programme en cours
/// se sert.
pub fn foreign() -> Option<&'static Path> {
    static FOREIGN: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
        loaded_elsewhere(&maps, &real(place()?.dir()))
    };
    if libraries() != Libraries::InUse {
        return None;
    }
    FOREIGN.get_or_init(find).as_deref()
}

/// `dir` tel que le système le voit, sans les liens qui mènent à lui (cache
/// déplacé sur un autre disque) ; lui-même peut avoir été supprimé.
fn real(dir: &Path) -> PathBuf {
    let parent = dir.parent().and_then(|p| p.canonicalize().ok());
    let found = parent.zip(dir.file_name()).map(|(p, name)| p.join(name));
    found.unwrap_or_else(|| dir.to_owned())
}

/// La plus grosse de ces bibliothèques, si elle est chargée (`maps` : la
/// mémoire du programme) d'ailleurs que de `own`.
fn loaded_elsewhere(maps: &str, own: &Path) -> Option<PathBuf> {
    let mut paths = maps.lines().filter_map(|l| l.find('/').map(|at| &l[at..]));
    let path = Path::new(paths.find(|p| p.contains("/libcublasLt.so"))?);
    (!path.starts_with(own)).then(|| path.to_owned())
}

/// Les deux copies possibles quand le programme en cours se sert de CUDA :
/// celle de voxbridge, prise d'abord, et celle du système.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copies {
    /// Pas de choix : l'une des deux manque et ne se propose pas.
    One,
    /// Celle du système sert ; celle de voxbridge peut se télécharger.
    System,
    /// Celle du système sert, et passerait devant celle de voxbridge.
    SystemFirst,
    /// Celle du système sert encore ; celle de voxbridge, téléchargée depuis,
    /// au prochain lancement.
    OursNext,
    /// Celle de voxbridge sert ; supprimée, celle du système la remplace.
    OursThenSystem,
    /// Celle de voxbridge vient d'être supprimée : celle du système au
    /// prochain lancement.
    SystemNext,
}

pub fn copies() -> Copies {
    if libraries() != Libraries::InUse {
        return Copies::One;
    }
    let system = foreign().is_some();
    // Celle de voxbridge, là au lancement, n'a pas été prise : elle ne le
    // serait pas davantage au prochain.
    let first = || at_launch() || system_is_first();
    present(system, installed(), first, system_is_enough)
}

/// `system` : celle du système est chargée ; `ours` : celle de voxbridge est
/// sur le disque ; `first` : celle du système passe devant ; `spare` : elle
/// suffirait.
fn present(system: bool, ours: bool, first: impl Fn() -> bool, spare: impl Fn() -> bool) -> Copies {
    match (system, ours) {
        (true, _) if first() => Copies::SystemFirst,
        (true, false) => Copies::System,
        (true, true) => Copies::OursNext,
        (false, true) if spare() => Copies::OursThenSystem,
        (false, false) if spare() => Copies::SystemNext,
        _ => Copies::One,
    }
}

/// Celle du système sert, ou servira au prochain lancement, faute de celle de
/// voxbridge.
pub fn system_chosen() -> bool {
    matches!(copies(), Copies::System | Copies::SystemNext)
}

/// Le programme en cours a chargé celle de voxbridge.
pub fn ours_in_use() -> bool {
    libraries() == Libraries::InUse && foreign().is_none()
}

/// Supprimer celle de voxbridge laisse celle du système servir.
pub fn system_takes_over() -> bool {
    foreign().is_some() || copies() == Copies::OursThenSystem
}

/// `LD_LIBRARY_PATH` mène à la copie du système : le chargeur le lit avant le
/// dossier de voxbridge.
fn system_is_first() -> bool {
    static FIRST: OnceLock<bool> = OnceLock::new();
    let dirs = || std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
    foreign().is_some_and(|library| *FIRST.get_or_init(|| in_one_of(library, &dirs())))
}

/// `library` est dans un de ces dossiers (séparés par « : »), liens suivis.
fn in_one_of(library: &Path, dirs: &OsStr) -> bool {
    let folder = library.parent().and_then(|dir| dir.canonicalize().ok());
    folder.is_some() && std::env::split_paths(dirs).any(|dir| dir.canonicalize().ok() == folder)
}

/// Celle du système suffirait au programme en cours ; faux tant que ce n'est
/// pas su.
fn system_is_enough() -> bool {
    static ENOUGH: OnceLock<Mutex<Asked<bool>>> = OnceLock::new();
    asked(&ENOUGH, starts_without_ours) == Some(Ok(true))
}

/// L'essai à blanc de `packaging/AppRun`, sans le dossier de voxbridge.
fn starts_without_ours() -> Result<bool, String> {
    let own = std::env::current_exe().map_err(|e| crate::i18n::io_reason(&e))?;
    Command::new("/bin/sh")
        .args(["-c", r#"exec 9<&-; exec "$0" --help"#])
        .arg(own)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .map_err(|e| crate::i18n::io_reason(&e))
}

/// Ce qui empêche encore, de leur fait, de calculer sur la carte graphique.
pub fn trouble() -> Option<&'static str> {
    match libraries() {
        Libraries::Apart | Libraries::InUse => None,
        Libraries::Missing => Some(tr!("nvidia.to_download")),
        Libraries::NextLaunch => Some(tr!("nvidia.next_launch")),
        Libraries::Unusable => Some(tr!("nvidia.unusable")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloaded_libraries_wait_for_the_next_launch() {
        assert_eq!(awaited(false, false), Libraries::Missing);
        assert_eq!(awaited(false, true), Libraries::NextLaunch);
        assert_eq!(awaited(true, true), Libraries::Unusable);
        // Supprimées depuis le lancement.
        assert_eq!(awaited(true, false), Libraries::Missing);
    }

    /// Celle de voxbridge passe devant au lancement ; celle du système reste
    /// le recours.
    #[test]
    fn ours_and_the_system_copy_take_over_from_each_other() {
        let never = || panic!("rien à demander au système");
        let (yes, no) = (|| true, || false);
        assert_eq!(present(true, false, no, never), Copies::System);
        assert_eq!(present(true, true, no, never), Copies::OursNext);
        // Télécharger celle de voxbridge, ou relancer, n'y changera rien.
        assert_eq!(present(true, false, yes, never), Copies::SystemFirst);
        assert_eq!(present(true, true, yes, never), Copies::SystemFirst);
        assert_eq!(present(false, true, never, yes), Copies::OursThenSystem);
        assert_eq!(present(false, true, never, no), Copies::One);
        assert_eq!(present(false, false, never, yes), Copies::SystemNext);
        assert_eq!(present(false, false, never, no), Copies::One);
    }

    /// Le dossier de la variable peut être un lien (`/usr/local/cuda`).
    #[test]
    fn a_library_is_found_in_the_searched_folders() {
        let root = std::env::temp_dir().join(format!("voxbridge-chemin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cuda-12.4/lib64")).unwrap();
        std::fs::create_dir_all(root.join("autre")).unwrap();
        std::os::unix::fs::symlink(root.join("cuda-12.4"), root.join("cuda")).unwrap();
        let library = root.join("cuda-12.4/lib64/libcublasLt.so.12.4.5.8");
        let found = |dirs: &str| {
            let dirs = dirs.replace('@', root.to_str().unwrap());
            in_one_of(&library, OsStr::new(&dirs))
        };
        let there = found("@/autre:@/cuda/lib64");
        let elsewhere = found("@/autre::@/absent") || found("");
        std::fs::remove_dir_all(&root).unwrap();
        assert!(there && !elsewhere);
    }

    #[test]
    fn the_copy_of_another_program_is_told_from_ours() {
        let own = Path::new("/home/a/.cache/voxbridge/nvidia/cuda-12.4");
        let maps = |path: &str| {
            format!(
                "55e0-55e1 r--p 00000000 00:2f 12   /tmp/.mount/usr/bin/voxbridge\n\
                 7f00-7f01 rw-p 00000000 00:00 0 \n\
                 7f02-7f03 r-xp 00001000 fd:01 99   {path}\n"
            )
        };
        let system = "/usr/lib/x86_64-linux-gnu/libcublasLt.so.12.4.5.8";
        assert_eq!(
            loaded_elsewhere(&maps(system), own),
            Some(PathBuf::from(system))
        );
        let ours = own.join("libcublasLt.so.12").display().to_string();
        assert_eq!(loaded_elsewhere(&maps(&ours), own), None);
        // Supprimées pendant que le programme tourne.
        assert_eq!(
            loaded_elsewhere(&maps(&format!("{ours} (deleted)")), own),
            None
        );
        assert_eq!(loaded_elsewhere(&maps("/usr/lib/libc.so.6"), own), None);
    }

    /// Cache déplacé, un lien à sa place : le système nomme le vrai dossier.
    #[test]
    fn a_moved_cache_is_still_ours() {
        let root = std::env::temp_dir().join(format!("voxbridge-cache-lie-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let moved = root.join("disque/nvidia/cuda-12.4");
        std::fs::create_dir_all(&moved).unwrap();
        std::os::unix::fs::symlink(root.join("disque"), root.join("cache")).unwrap();
        let own = root.join("cache/nvidia/cuda-12.4");
        let truth = moved.canonicalize().unwrap();
        let there = real(&own);
        std::fs::remove_dir(&moved).unwrap();
        let deleted = real(&own);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!([there, deleted], [truth.clone(), truth]);
        assert_eq!(real(&own), own);
    }

    /// Une autre bibliothèque change sans CUDA : un autre dossier, et le premier
    /// est l'ancien.
    #[test]
    fn a_folder_counts_every_library() {
        let folder = "cuda-12.4.127+12.4.5.8+10.3.5.147";
        let (name, rank) = named(folder).unwrap();
        assert_eq!(name, "CUDA 12.4.127");
        for older in [
            "cuda-12.4.127",
            "cuda-12.4.127+12.4.5.8+10.3.5.119",
            "cuda-12.3.99+12.9.1.4+10.4.0.1",
        ] {
            assert!(named(older).unwrap().1 < rank, "{older}");
        }
        assert!(named("autre").is_none());
    }

    #[test]
    fn the_list_gives_each_archive_its_files() {
        let list = "cuda-1.2.3\n\
            roue un.whl 30 aa https://exemple.test/un.whl\n\
            fichier libun.so.1 40 bb pkg/lib/libun.so.1\n\
            fichier License.txt 5 cc un.dist-info/License.txt\n\
            roue deux.whl 20 dd https://exemple.test/deux.whl\n\
            fichier libdeux.so.1 25 ee pkg/lib/libdeux.so.1\n";
        let release = read_list(list).unwrap();
        assert_eq!(release.folder, "cuda-1.2.3");
        let [one, two] = &release.wheels[..] else {
            panic!("{} archives", release.wheels.len());
        };
        assert_eq!(one.file, ("un.whl", 30, "aa"));
        assert_eq!(one.url, "https://exemple.test/un.whl");
        let library = ("pkg/lib/libun.so.1", ("libun.so.1", 40, "bb"));
        let licence = ("un.dist-info/License.txt", ("License.txt", 5, "cc"));
        assert_eq!(one.take, [library, licence]);
        assert_eq!(
            two.take,
            [("pkg/lib/libdeux.so.1", ("libdeux.so.1", 25, "ee"))]
        );

        // Abîmée ou vide : rien n'est proposé.
        for bad in [
            "",
            "cuda-1.2.3\n",
            "cuda-1.2.3\nfichier libun.so.1 40 bb pkg/lib/libun.so.1\n",
            "cuda-1.2.3\nroue un.whl trente aa https://exemple.test/un.whl\n",
            "cuda-1.2.3\nroue un.whl 30 aa\n",
        ] {
            assert!(read_list(bad).is_none(), "{bad}");
        }
    }

    /// Le lanceur lit la même liste et ouvre le même dossier.
    #[test]
    fn the_launcher_opens_the_same_folder() {
        let launcher = include_str!("../../../packaging/AppRun");
        for part in [
            format!("read -r CUDA <\"$HERE/usr/{LIST}\""),
            format!("NVIDIA=$HOME/.cache/voxbridge/{FOLDER}/$CUDA\n"),
        ] {
            assert!(launcher.contains(&part), "{part}");
        }
        let cache = voxbridge_paths::cache_dir(FOLDER).unwrap();
        assert!(cache.ends_with(format!(".cache/voxbridge/{FOLDER}")));
    }
}
