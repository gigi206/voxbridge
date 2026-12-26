//! Bibliothèques CUDA de NVIDIA, sans lesquelles le programme CUDA de
//! l'AppImage ne démarre pas. Elle ne les contient pas (elles ont leur propre
//! licence) : elles se téléchargent comme un modèle, depuis PyPI où NVIDIA les
//! diffuse, et servent au lancement suivant. L'AppImage porte deux programmes
//! côte à côte ; son lanceur (`packaging/AppRun`) prend celui avec CUDA s'il
//! démarre, sinon l'autre.
//!
//! Aucune version ici : celles auxquelles le programme CUDA est lié sont
//! relevées à la construction de l'AppImage (`scripts/liste_nvidia.py`), qui en
//! porte la liste et la licence.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;

use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedZip};

use crate::i18n::tr;

/// Dossier des bibliothèques téléchargées, sous celui de voxbridge ; un
/// dossier par version de CUDA dedans.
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

pub fn dir() -> Option<PathBuf> {
    voxbridge_paths::cache_dir(format!("{FOLDER}/{}", release()?.folder))
}

/// Téléchargées par voxbridge, complètes.
pub fn installed() -> bool {
    let files = release().map(|r| voxbridge_fetch::zip_files(&r.wheels));
    dir()
        .zip(files)
        .is_some_and(|(d, files)| voxbridge_fetch::is_complete(&d, &files))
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
    let (dir, release) = dir().zip(release()).ok_or_else(crate::i18n::no_home)?;
    voxbridge_fetch::install_zips(
        &dir,
        &release.wheels,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )?;
    remove_others(&dir);
    Ok(())
}

/// Celles d'une autre version de CUDA, laissées par une autre version de
/// voxbridge : leurs dossiers à côté de `dir`.
fn others(dir: &Path) -> Vec<PathBuf> {
    let entries = dir.parent().and_then(|p| std::fs::read_dir(p).ok());
    let mut others: Vec<PathBuf> = entries
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .map(|p| {
            let name = p.to_string_lossy();
            PathBuf::from(name.strip_suffix(".partial").unwrap_or(&name))
        })
        .filter(|p| p != dir)
        .collect();
    others.sort();
    others.dedup();
    others
}

/// Retire celles d'une autre version, que `dir` remplace ; pas grave si elles
/// restent.
fn remove_others(dir: &Path) {
    for other in others(dir) {
        let _ = voxbridge_fetch::remove_install(&other);
    }
}

/// Place qu'elles prennent, téléchargement commencé compris.
pub fn removable_size() -> u64 {
    dir().map_or(0, |d| voxbridge_fetch::removable_size(&d))
}

/// Les supprime, autres versions comprises ; renvoie les octets libérés.
pub fn remove() -> Result<u64, String> {
    let dir = dir().ok_or_else(crate::i18n::no_home)?;
    let mut freed = voxbridge_fetch::remove_install(&dir)?;
    for other in others(&dir) {
        freed += voxbridge_fetch::remove_install(&other)?;
    }
    Ok(freed)
}

/// Celles d'une autre version, encore sur le disque.
#[derive(Clone, Debug)]
pub struct Old {
    pub version: String,
    pub size: u64,
}

pub fn old() -> Option<Old> {
    old_beside(&dir()?)
}

fn old_beside(dir: &Path) -> Option<Old> {
    let others = others(dir);
    let size = others
        .iter()
        .map(|d| voxbridge_fetch::removable_size(d))
        .sum();
    let versions: Vec<_> = others
        .iter()
        .filter_map(|d| Some(version_of(d.file_name()?.to_str()?)))
        .collect();
    let version = versions.join(", ");
    (size > 0).then_some(Old { version, size })
}

/// `cuda-12.4.127` : sa version.
fn version_of(folder: &str) -> &str {
    folder.strip_prefix("cuda-").unwrap_or(folder)
}

/// Version de CUDA que le programme de cette AppImage attend.
pub fn version() -> &'static str {
    release().map_or("", |r| version_of(r.folder))
}

/// Leur nom, avec la version de CUDA.
pub fn title(version: &str) -> String {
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
        loaded_elsewhere(&maps, &dir()?)
    };
    if libraries() != Libraries::InUse {
        return None;
    }
    FOREIGN.get_or_init(find).as_deref()
}

/// La plus grosse de ces bibliothèques, si elle est chargée (`maps` : la
/// mémoire du programme) d'ailleurs que de `own`.
fn loaded_elsewhere(maps: &str, own: &Path) -> Option<PathBuf> {
    let mut paths = maps.lines().filter_map(|l| l.find('/').map(|at| &l[at..]));
    let path = Path::new(paths.find(|p| p.contains("/libcublasLt.so"))?);
    (!path.starts_with(own)).then(|| path.to_owned())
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

    /// Seules celles de cette version restent, avec leur verrou.
    #[test]
    fn a_new_version_replaces_the_old_ones() {
        let root = std::env::temp_dir().join(format!("voxbridge-nvidia-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in ["cuda-2", "cuda-1", "cuda-1.partial", "cuda-0.partial"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("lib.so"), "x").unwrap();
        }
        for name in ["cuda-2.lock", "cuda-1.lock"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        let new = root.join("cuda-2");
        assert_eq!(others(&new), [root.join("cuda-0"), root.join("cuda-1")]);
        let old = old_beside(&new).unwrap();
        assert_eq!((old.version.as_str(), old.size), ("0, 1", 3));
        remove_others(&new);
        assert!(old_beside(&new).is_none());
        let mut left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["cuda-2", "cuda-2.lock"]);
        std::fs::remove_dir_all(root).unwrap();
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
