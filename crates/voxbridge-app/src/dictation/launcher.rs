//! Lanceur `io.github.voxbridge.desktop` : GNOME ne transmet le raccourci
//! global qu'à une appli connue par son lanceur et ouverte depuis lui (scope
//! systemd `app-gnome-io.github.voxbridge-….scope` ; spike S-h §7).
//! Fichiers écrits (sur demande, depuis la page Dictée ou les Réglages) :
//! `~/.local/share/applications/io.github.voxbridge.desktop` et
//! `~/.local/share/icons/hicolor/scalable/apps/io.github.voxbridge.svg`.

use std::path::{Path, PathBuf};

use crate::i18n::{Ui, io_reason, tr, tr_all};

pub const APP_ID: &str = "io.github.voxbridge";
const ICON: &str = include_str!("../../../../packaging/voxbridge.svg");

pub fn desktop_path() -> Option<PathBuf> {
    Some(voxbridge_paths::data_home()?.join(format!("applications/{APP_ID}.desktop")))
}

fn icon_theme() -> Option<PathBuf> {
    Some(voxbridge_paths::data_home()?.join("icons/hicolor"))
}

fn icon_path() -> Option<PathBuf> {
    Some(icon_theme()?.join(format!("scalable/apps/{APP_ID}.svg")))
}

/// Icône ajoutée ou retirée : si le thème a un cache (`icon-theme.cache`,
/// écrit par d'autres applications), la date du dossier du thème est mise
/// à jour. GTK et GNOME Shell tiennent un cache pour périmé quand le dossier
/// est plus récent, et relisent alors les icônes ; sinon l'icône reste
/// introuvable (vu le 2026-10-20 : cache du 29 septembre sans voxbridge,
/// icône absente du menu des applications).
fn refresh_icon_theme() {
    if let Some(theme) = icon_theme() {
        refresh_theme_dir(&theme);
    }
}

fn refresh_theme_dir(theme: &Path) {
    if theme.join("icon-theme.cache").is_file()
        && let Ok(dir) = std::fs::File::open(theme)
    {
        let _ = dir.set_modified(std::time::SystemTime::now());
    }
}

pub fn installed() -> bool {
    desktop_path().is_some_and(|p| p.is_file())
}

/// Programme lancé : l'AppImage elle-même (variable `APPIMAGE` posée par son
/// moteur), sinon ce binaire. Binaire remplacé depuis le lancement (nouvelle
/// compilation) : Linux ajoute « (deleted) » à son chemin, retiré ici (vu le
/// 2026-10-16 : lanceur écrit avec ce suffixe, donc inutilisable).
pub fn exec_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = without_deleted(exe);
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    // Chemin réel : `current_exe` le donne sans liens symboliques.
    let appdir = var("APPDIR").map(|d| d.canonicalize().unwrap_or(d));
    Ok(own_appimage(var("APPIMAGE"), appdir, &exe).unwrap_or(exe))
}

/// `APPIMAGE` n'est cru que si ce binaire vient de son montage (`APPDIR`) : un
/// programme lancé depuis une autre AppImage hérite de ses variables.
fn own_appimage(appimage: Option<PathBuf>, appdir: Option<PathBuf>, exe: &Path) -> Option<PathBuf> {
    let appdir = appdir.filter(|d| d.is_absolute())?;
    appimage.filter(|a| a.is_absolute() && exe.starts_with(appdir))
}

fn without_deleted(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(original) => PathBuf::from(original),
        None => path,
    }
}

/// Le lanceur installé ouvre bien ce programme-ci, avec l'icône actuelle.
pub fn up_to_date() -> bool {
    let (Some(path), Some(icon)) = (desktop_path(), icon_path()) else {
        return false;
    };
    let (Ok(installed), Ok(target)) = (std::fs::read_to_string(path), exec_target()) else {
        return false;
    };
    // Icône redessinée depuis l'installation : à remplacer aussi.
    desktop_entry(&target).is_ok_and(|expected| installed == expected)
        && std::fs::read_to_string(icon).is_ok_and(|svg| svg == ICON)
}

/// Contenu du lanceur. Les chemins qui exigeraient des échappements (`"`,
/// `` ` ``, `$`, `\`, `%`, saut de ligne) sont refusés ; une espace est
/// permise (chemin entre guillemets).
pub fn desktop_entry(exec: &Path) -> Result<String, String> {
    let path = exec
        .to_str()
        .ok_or(tr!("dictation_launcher.program_path_isnt_utf_8"))?;
    if path
        .chars()
        .any(|c| matches!(c, '"' | '`' | '$' | '\\' | '%' | '\n' | '\r'))
    {
        return Err(tr!("dictation_launcher.program_path_not_supported"));
    }
    // Caractères réservés par la spécification : entre guillemets.
    let reserved = |c| {
        matches!(
            c,
            ' ' | '\t' | '\'' | '>' | '<' | '~' | '|' | '&' | ';' | '*' | '?' | '#' | '(' | ')'
        )
    };
    let exec = if path.contains(reserved) {
        format!("\"{path}\"")
    } else {
        path.to_owned()
    };
    let descriptions = descriptions();
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=voxbridge\n\
         {descriptions}\
         Exec={exec}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=AudioVideo;Audio;Utility;\n\
         StartupWMClass=voxbridge\n"
    ))
}

/// Nom générique et description, en anglais puis dans chaque langue : le menu
/// des applications prend ceux de la langue du système, et le fichier ne
/// change pas avec la langue choisie dans voxbridge.
fn descriptions() -> String {
    [
        (
            "GenericName",
            tr_all!("dictation_launcher.desktop_generic_name"),
        ),
        ("Comment", tr_all!("dictation_launcher.desktop_comment")),
    ]
    .iter()
    .map(|(key, texts)| {
        let localized = |(lang, text): (Ui, &&str)| match lang {
            Ui::En => String::new(),
            _ => format!("{key}[{}]={text}\n", lang.tag()),
        };
        let english = texts[Ui::En as usize];
        let others: String = Ui::ALL.into_iter().zip(texts).map(localized).collect();
        format!("{key}={english}\n{others}")
    })
    .collect()
}

/// Un fichier du lanceur, et ce qui l'a empêché.
fn failed(path: &Path, e: &std::io::Error) -> String {
    let (colon, why) = (crate::i18n::colon(), io_reason(e));
    format!("{}{colon}{why}", path.display())
}

/// Écrit le lanceur et son icône ; renvoie le chemin du lanceur.
pub fn install() -> Result<PathBuf, String> {
    let (desktop, icon) = desktop_path()
        .zip(icon_path())
        .ok_or_else(crate::i18n::no_home)?;
    let entry = desktop_entry(&exec_target()?)?;
    for (path, content) in [(&icon, ICON), (&desktop, entry.as_str())] {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| failed(dir, &e))?;
        }
        std::fs::write(path, content).map_err(|e| failed(path, &e))?;
    }
    refresh_icon_theme();
    Ok(desktop)
}

/// Retire le lanceur et son icône.
pub fn remove() -> Result<(), String> {
    for path in [desktop_path(), icon_path()].into_iter().flatten() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(&path, &e)),
        }
    }
    refresh_icon_theme();
    Ok(())
}

/// Vrai si ce processus a été lancé depuis le lanceur (scope de GNOME).
pub fn in_app_scope() -> bool {
    std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| scope_matches(&c))
}

/// Scope systemd d'une appli lancée par GNOME : `app-gnome-<id>-<pid>.scope`
/// (ou `app-<id>-….scope` selon le lanceur).
fn scope_matches(cgroup: &str) -> bool {
    cgroup.lines().any(|line| {
        line.rsplit('/').next().is_some_and(|unit| {
            unit.ends_with(".scope")
                && (unit.starts_with(&format!("app-{APP_ID}-"))
                    || unit.starts_with(&format!("app-gnome-{APP_ID}-")))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_points_to_the_program() {
        let entry =
            desktop_entry(Path::new("/home/g/Applications/voxbridge-x86_64.AppImage")).unwrap();
        assert!(entry.starts_with("[Desktop Entry]\n"));
        assert!(entry.contains("\nExec=/home/g/Applications/voxbridge-x86_64.AppImage\n"));
        assert!(entry.contains("\nIcon=io.github.voxbridge\n"));
        assert!(entry.contains("\nGenericName=Voice translation and dictation\n"));
        assert!(entry.contains("\nGenericName[fr]=Traduction vocale et dictée\n"));
        assert!(!entry.contains("[en]"));
        let spaced = desktop_entry(Path::new("/home/g/Mes Applis/voxbridge")).unwrap();
        assert!(spaced.contains("\nExec=\"/home/g/Mes Applis/voxbridge\"\n"));
        let quoted = desktop_entry(Path::new("/home/g/L'atelier/voxbridge")).unwrap();
        assert!(quoted.contains("\nExec=\"/home/g/L'atelier/voxbridge\"\n"));
        assert!(desktop_entry(Path::new("/tmp/100%/voxbridge")).is_err());
        assert!(desktop_entry(Path::new("/tmp/$HOME/voxbridge")).is_err());
    }

    /// Le fichier de l'AppImage ne se fabrique pas : il suit les catalogues.
    #[test]
    fn the_packaged_entry_has_the_descriptions_of_the_catalogues() {
        let packaged = include_str!("../../../../packaging/voxbridge.desktop");
        assert!(packaged.contains(&descriptions()), "{}", descriptions());
    }

    #[test]
    fn a_theme_with_a_cache_is_marked_newer_than_its_cache() {
        use std::time::{Duration, SystemTime};
        let theme = std::env::temp_dir().join(format!("voxbridge-icones-{}", std::process::id()));
        std::fs::create_dir_all(&theme).unwrap();
        let cache = theme.join("icon-theme.cache");
        std::fs::write(&cache, b"").unwrap();
        // Cache et dossier du même âge (comme chez l'utilisateur) : cache cru à jour.
        let old = SystemTime::now() - Duration::from_secs(3600);
        for path in [&cache, &theme] {
            std::fs::File::open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        refresh_theme_dir(&theme);
        let modified = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
        assert!(modified(&theme) > modified(&cache) + Duration::from_secs(60));
        // Sans cache : rien n'est touché.
        std::fs::remove_file(&cache).unwrap();
        std::fs::File::open(&theme)
            .unwrap()
            .set_modified(old)
            .unwrap();
        refresh_theme_dir(&theme);
        assert_eq!(modified(&theme), old);
        std::fs::remove_dir_all(&theme).unwrap();
    }

    #[test]
    fn replaced_binary_keeps_its_path() {
        assert_eq!(
            without_deleted(PathBuf::from(
                "/home/g/test/target/release/voxbridge (deleted)"
            )),
            PathBuf::from("/home/g/test/target/release/voxbridge")
        );
        assert_eq!(
            without_deleted(PathBuf::from("/usr/bin/voxbridge")),
            PathBuf::from("/usr/bin/voxbridge")
        );
    }

    #[test]
    fn gnome_scope_is_recognized() {
        let gnome = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/\
                     app-gnome-io.github.voxbridge-41235.scope\n";
        assert!(scope_matches(gnome));
        let other = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/\
                     app-org.gnome.Terminal.slice/vte-spawn-1234.scope\n";
        assert!(!scope_matches(other));
        let lookalike = "0::/user.slice/app-gnome-io.github.voxbridgeX-1.scope\n";
        assert!(!scope_matches(lookalike));
        assert!(scope_matches(
            "0::/app.slice/app-io.github.voxbridge-abc.scope"
        ));
    }

    #[test]
    fn icon_is_an_svg() {
        assert!(ICON.contains("<svg"));
    }

    #[test]
    fn an_inherited_appimage_is_not_ours() {
        let path = |p: &str| Some(PathBuf::from(p));
        let ours = Path::new("/tmp/.mount_vox/usr/bin/voxbridge");
        let image = path("/home/x/voxbridge.AppImage");
        assert_eq!(
            own_appimage(image.clone(), path("/tmp/.mount_vox"), ours),
            image
        );
        // Variables d'un autre programme, ou sans son dossier de montage.
        let built = Path::new("/home/x/target/debug/voxbridge");
        let other = path("/opt/editeur.AppImage");
        assert_eq!(
            own_appimage(other.clone(), path("/tmp/.mount_ed"), built),
            None
        );
        assert_eq!(own_appimage(other, None, built), None);
        assert_eq!(own_appimage(image, path(""), ours), None);
    }
}
