//! Applications ouvertes et application active, lues sur le bus
//! d'accessibilité de la session (AT-SPI) : de quoi donner à la dictée le
//! profil de l'application visée. Tout se lit à la demande, dans un temps
//! borné ; une application qui ne s'y annonce pas n'est pas reconnue.

use std::sync::mpsc;
use std::time::Duration;

use zbus::blocking::Connection;
use zbus::blocking::connection::Builder;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

/// Attente à l'appui du raccourci : au-delà, les réglages en cours servent.
pub const AT_PRESS: Duration = Duration::from_millis(150);
/// Attente de la liste demandée depuis la page.
pub const FOR_THE_LIST: Duration = Duration::from_millis(600);
/// Part du temps laissée à une question : une application gelée ne mange
/// que la sienne, les autres sont encore lues.
const ONE_CALL: u32 = 5;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
/// Bit de `ATSPI_STATE_ACTIVE` dans le premier mot de l'état.
const ACTIVE: u32 = 1 << 1;
/// Fenêtres qui ne sont pas des applications où dicter.
const NOT_APPLICATIONS: [&str; 3] = ["gnome-shell", "mutter-x11-frames", "voxbridge"];

/// Une application qui a une fenêtre.
#[derive(Debug, PartialEq)]
struct Seen {
    name: String,
    active: bool,
}

/// L'application active : une seule, sinon aucune.
pub fn active() -> Option<String> {
    bounded(AT_PRESS, |limit| one_active(seen(limit).ok()?))
}

/// Les applications qui ont une fenêtre, triées, chacune une fois.
pub fn open() -> Vec<String> {
    bounded(FOR_THE_LIST, |limit| {
        let mut names: Vec<String> = seen(limit).ok()?.into_iter().map(|s| s.name).collect();
        names.sort_by_key(|n| n.to_lowercase());
        names.dedup();
        Some(names)
    })
    .unwrap_or_default()
}

/// `job` dans son fil : au-delà de `limit`, rien, et il finit seul.
fn bounded<T: Send + 'static>(
    limit: Duration,
    job: impl FnOnce(Duration) -> Option<T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("focus".into())
        .spawn(move || {
            let _ = tx.send(job(limit));
        })
        .ok()?;
    rx.recv_timeout(limit).ok().flatten()
}

fn one_active(seen: Vec<Seen>) -> Option<String> {
    let mut active = seen.into_iter().filter(|s| s.active).map(|s| s.name);
    let first = active.next()?;
    active.all(|other| other == first).then_some(first)
}

/// Nom sous lequel reconnaître une application : le sien, ou celui de son
/// programme quand elle n'en dit pas.
fn identity(name: &str, program: impl FnOnce() -> Option<String>) -> Option<String> {
    let name = name.trim();
    let name = if name.is_empty() || name == "Unnamed" {
        program()?
    } else {
        name.to_owned()
    };
    (!NOT_APPLICATIONS.contains(&name.as_str())).then_some(name)
}

fn accessibility(limit: Duration) -> zbus::Result<Connection> {
    let reply = Connection::session()?.call_method(
        Some("org.a11y.Bus"),
        "/org/a11y/bus",
        Some("org.a11y.Bus"),
        "GetAddress",
        &(),
    )?;
    let address: String = reply.body().deserialize()?;
    Builder::address(address.as_str())?
        .method_timeout(limit)
        .build()
}

/// Ce que le registre annonce. Une application qui ne répond pas est passée.
fn seen(limit: Duration) -> zbus::Result<Vec<Seen>> {
    let bus = accessibility(limit / ONE_CALL)?;
    let children = |name: &str, path: &str| -> zbus::Result<Vec<(String, OwnedObjectPath)>> {
        bus.call_method(Some(name), path, Some(ACCESSIBLE), "GetChildren", &())?
            .body()
            .deserialize()
    };
    let mut out = Vec::new();
    for (app, root) in children("org.a11y.atspi.Registry", ROOT)? {
        let Ok(windows) = children(&app, root.as_str()) else {
            continue;
        };
        if windows.is_empty() {
            continue;
        }
        let name: String = bus
            .call_method(
                Some(app.as_str()),
                root.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(ACCESSIBLE, "Name"),
            )
            .ok()
            .and_then(|r| r.body().deserialize::<OwnedValue>().ok())
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        let Some(name) = identity(&name, || program(&bus, &app)) else {
            continue;
        };
        let active = windows.iter().any(|(owner, window)| {
            bus.call_method(
                Some(owner.as_str()),
                window.as_str(),
                Some(ACCESSIBLE),
                "GetState",
                &(),
            )
            .ok()
            .and_then(|r| r.body().deserialize::<Vec<u32>>().ok())
            .is_some_and(|state| state.first().is_some_and(|s| s & ACTIVE != 0))
        });
        out.push(Seen { name, active });
    }
    Ok(out)
}

/// Nom du programme de la connexion `app`.
fn program(bus: &Connection, app: &str) -> Option<String> {
    let pid: u32 = bus
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixProcessID",
            &app,
        )
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen_as(name: &str, active: bool) -> Seen {
        Seen {
            name: name.into(),
            active,
        }
    }

    #[test]
    fn only_one_active_application_counts() {
        let apps =
            |list: &[(&str, bool)]| one_active(list.iter().map(|&(n, a)| seen_as(n, a)).collect());
        assert_eq!(
            apps(&[("code", false), ("ghostty", true)]).as_deref(),
            Some("ghostty")
        );
        assert_eq!(
            apps(&[("code", true), ("code", true)]).as_deref(),
            Some("code")
        );
        assert_eq!(apps(&[("code", true), ("ghostty", true)]), None);
        assert_eq!(apps(&[("code", false)]), None);
    }

    #[test]
    fn an_unnamed_application_takes_its_programs_name() {
        let program = || Some("ghostty".to_owned());
        assert_eq!(identity("Unnamed", program).as_deref(), Some("ghostty"));
        assert_eq!(
            identity("Google Chrome", program).as_deref(),
            Some("Google Chrome")
        );
        assert_eq!(identity("", || None), None);
        assert_eq!(identity("gnome-shell", program), None);
        assert_eq!(identity("voxbridge", program), None);
    }

    /// Sur la session en cours, à la demande :
    /// `cargo test -p voxbridge-app focus -- --ignored --nocapture`.
    #[test]
    #[ignore = "lit le bureau en cours"]
    fn reads_the_applications_of_this_session() {
        let started = std::time::Instant::now();
        let active = active();
        println!("active : {active:?} en {:?}", started.elapsed());
        println!("ouvertes : {:?}", open());
    }
}
