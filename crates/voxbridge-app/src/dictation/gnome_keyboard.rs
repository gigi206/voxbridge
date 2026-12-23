//! Ce que GNOME applique au clavier. XWayland ne l'apprend que quand une
//! fenêtre X a le clavier : sinon il garde l'ancienne disposition et l'ancien
//! Verr. Maj. La disposition active vient des réglages de GNOME (portail), le
//! Verr. Maj de la lampe des claviers, que GNOME allume.

use std::path::Path;
use std::time::Duration;

use ashpd::desktop::settings::Settings;

const INPUT_SOURCES: &str = "org.gnome.desktop.input-sources";
const LEDS: &str = "/sys/class/leds";
/// Sans réponse du portail d'ici là, la frappe se passe de lui.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(1);

/// Source d'entrée de GNOME : son genre (« xkb », « ibus ») et son nom.
type Source = (String, String);

/// Disposition en cours (« fr+latin9 ») ; `None` : autre bureau, portail absent
/// ou méthode de saisie. En « disposition par fenêtre », GNOME ne l'écrit pas
/// quand on change de fenêtre : c'est alors la dernière choisie à la main.
pub async fn active_layout() -> Option<String> {
    tokio::time::timeout(PORTAL_TIMEOUT, async {
        let settings = Settings::new().await.ok()?;
        let read = |key| settings.read::<Vec<Source>>(INPUT_SOURCES, key);
        let sources = read("sources").await.ok()?;
        let recent = read("mru-sources").await.unwrap_or_default();
        current_layout(&sources, &recent).map(str::to_owned)
    })
    .await
    .ok()?
}

/// La dernière source choisie qui est encore dans la liste ; sinon la première.
fn current_layout<'a>(sources: &'a [Source], recent: &[Source]) -> Option<&'a str> {
    let (kind, name) = recent
        .iter()
        .find_map(|r| sources.iter().find(|s| *s == r))
        .or_else(|| sources.first())?;
    (kind == "xkb").then_some(name)
}

/// Groupe XKB de la disposition `layout` d'après le nom des symboles d'une
/// carte, « pc_fr(latin9)_us_2_inet(evdev) » : seul le premier n'a pas de
/// numéro.
pub fn group_of(symbols: &str, layout: &str) -> Option<usize> {
    let wanted = match layout.split_once('+') {
        Some((name, variant)) => format!("{name}({variant})"),
        None => layout.to_owned(),
    };
    let parts = format!("_{}_", symbols.replace(['+', ':'], "_"));
    let (_, after) = parts.split_once(&format!("_{wanted}_"))?;
    let number = after
        .split('_')
        .next()
        .and_then(|n| n.parse::<usize>().ok());
    Some(number.map_or(0, |n| n.saturating_sub(1)))
}

/// Verr. Maj d'après les lampes ; `None` : aucun clavier n'en a.
pub fn caps_lock() -> Option<bool> {
    caps_lock_in(Path::new(LEDS))
}

fn caps_lock_in(leds: &Path) -> Option<bool> {
    std::fs::read_dir(leds)
        .ok()?
        .flatten()
        .filter(|led| led.file_name().to_string_lossy().ends_with("::capslock"))
        .filter_map(|led| std::fs::read_to_string(led.path().join("brightness")).ok())
        .map(|brightness| brightness.trim() != "0")
        .reduce(|a, b| a || b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(list: &[(&str, &str)]) -> Vec<Source> {
        list.iter()
            .map(|&(kind, name)| (kind.to_owned(), name.to_owned()))
            .collect()
    }

    #[test]
    fn the_current_source_is_the_last_one_chosen() {
        let all = sources(&[("xkb", "fr+latin9"), ("xkb", "us"), ("ibus", "libpinyin")]);
        assert_eq!(current_layout(&all, &[]), Some("fr+latin9"));
        let recent = sources(&[("xkb", "de"), ("xkb", "us"), ("xkb", "fr+latin9")]);
        // « de » n'est plus dans la liste.
        assert_eq!(current_layout(&all, &recent), Some("us"));
        // Méthode de saisie : pas une disposition.
        assert_eq!(
            current_layout(&all, &sources(&[("ibus", "libpinyin")])),
            None
        );
        assert_eq!(current_layout(&[], &recent), None);
    }

    /// Noms relevés sur XWayland avec une à cinq dispositions.
    #[test]
    fn a_layout_is_found_by_its_name_among_the_groups() {
        let two = "pc_fr(latin9)_us_2_fr(oss)_3_inet(evdev)";
        assert_eq!(group_of(two, "fr+latin9"), Some(0));
        assert_eq!(group_of(two, "us"), Some(1));
        assert_eq!(group_of(two, "fr+oss"), Some(2));
        assert_eq!(group_of(two, "fr"), None);
        assert_eq!(group_of("pc_es_ru_2_fr(oss)_3_inet(evdev)", "es"), Some(0));
        let underscore = "pc_us(colemak_dh)_us_2_inet(evdev)";
        assert_eq!(group_of(underscore, "us+colemak_dh"), Some(0));
        assert_eq!(group_of(underscore, "us"), Some(1));
        assert_eq!(group_of("pc+us+ru:2+inet(evdev)", "ru"), Some(1));
    }

    #[test]
    fn caps_lock_is_read_from_the_keyboard_lights() {
        let dir = std::env::temp_dir().join(format!("voxbridge-leds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("input3::numlock")).unwrap();
        std::fs::write(dir.join("input3::numlock/brightness"), "1\n").unwrap();
        assert_eq!(caps_lock_in(&dir), None);
        for (led, on) in [("input3::capslock", "0\n"), ("input9::capslock", "0\n")] {
            std::fs::create_dir_all(dir.join(led)).unwrap();
            std::fs::write(dir.join(led).join("brightness"), on).unwrap();
        }
        assert_eq!(caps_lock_in(&dir), Some(false));
        std::fs::write(dir.join("input9::capslock/brightness"), "1\n").unwrap();
        assert_eq!(caps_lock_in(&dir), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
