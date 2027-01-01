//! La carte graphique de cette machine : sa mémoire, sa génération, et ce
//! qu'elle peut faire tourner. `nvidia-smi` répond en 1 à 2 s : le fil de la
//! fenêtre pose ses questions en arrière-plan ([`card_code`],
//! [`card_fits_for`]) et relit la réponse gardée.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use voxbridge_core::card::{code_runs_on, compute_cap, driver_cuda, major_minor, vram_mib};
use voxbridge_core::sync::LockExt as _;
use voxbridge_paths::programs;
use voxbridge_sherpa::diarize::Compute;

use crate::i18n::tr;
use crate::nvidia::{self, Libraries};
use crate::process::{from_root, output_within};

/// Réponse de `nvidia-smi` attendue au plus (quelques secondes au premier
/// appel quand le pilote s'éveille).
const SMI_LIMIT: Duration = Duration::from_secs(20);

/// `nvidia-smi` redemandé après ce délai quand il a échoué.
pub const SMI_RETRY: Duration = Duration::from_secs(30);

/// Fin de `nvidia-smi` quand le pilote a été mis à jour et que le noyau garde
/// l'ancien (`NVML_ERROR_LIB_RM_VERSION_MISMATCH`) : la carte ne répond plus
/// à personne.
const DRIVER_REPLACED: i32 = 18;

/// Ce qu'il faut alors faire.
pub fn restart() -> &'static str {
    tr!("nvidia.driver_just_updated")
}

/// Ce que `nvidia-smi` répond à `--query-gpu=<query>`.
fn query_gpu(query: &str) -> Result<String, String> {
    nvidia_smi(&[
        &format!("--query-gpu={query}"),
        "--format=csv,noheader,nounits",
    ])
}

fn nvidia_smi(args: &[&str]) -> Result<String, String> {
    let missing = || tr!("assistant_local_server.no_nvidia_card_seen_nvidia_smi").to_owned();
    let program = programs("nvidia-smi")
        .into_iter()
        .next()
        .ok_or_else(missing)?;
    let mut smi = from_root(&program);
    smi.args(args);
    let out = output_within(&mut smi, SMI_LIMIT).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => missing(),
        _ => format!("nvidia-smi{}{e}", crate::i18n::colon()),
    })?;
    answer(out.status.code(), &out.stdout)
}

fn answer(code: Option<i32>, said: &[u8]) -> Result<String, String> {
    if code == Some(DRIVER_REPLACED) {
        return Err(restart().to_owned());
    }
    Ok(String::from_utf8_lossy(said).into_owned())
}

/// Mémoire graphique (Mio) : `memory.free` ou `memory.total`.
fn vram(query: &str) -> Result<u64, String> {
    vram_mib(&query_gpu(query)?).ok_or_else(|| {
        tr!("assistant_local_server.graphics_memory_unreadable_nvidia_smi").to_owned()
    })
}

/// Génération de la carte.
fn generation() -> Result<(u32, u32), String> {
    compute_cap(&query_gpu("compute_cap")?).ok_or_else(|| "compute_cap".to_owned())
}

/// Version de CUDA que le pilote accepte.
fn driver() -> Result<(u32, u32), String> {
    driver_cuda(&nvidia_smi(&["-q", "-d", "COMPUTE"])?).ok_or_else(|| "CUDA Version".to_owned())
}

/// Mémoire graphique libre (Mio).
pub fn free_vram() -> Result<u64, String> {
    vram("memory.free")
}

/// Mémoire totale de la carte, sans attendre.
fn total_memory() -> Option<Result<u64, String>> {
    static TOTAL: OnceLock<Mutex<Asked<u64>>> = OnceLock::new();
    asked(&TOTAL, || vram("memory.total"))
}

/// Une carte NVIDIA est là. Tant qu'elle n'est pas lue, rien n'est refusé.
pub fn card_here() -> Result<(), String> {
    total_memory().unwrap_or(Ok(0)).map(|_| ())
}

/// La carte ne répondra qu'après un redémarrage de l'ordinateur.
pub fn restart_awaited() -> bool {
    matches!(total_memory(), Some(Err(why)) if why == restart())
}

/// Une carte NVIDIA a au moins `needed` Mio de mémoire en tout. Tant qu'elle
/// n'est pas lue, rien n'est refusé : le lancement vérifie la mémoire libre.
pub fn card_fits_for(needed: u64) -> Result<(), String> {
    memory_fits(needed, total_memory())
}

fn memory_fits(needed: u64, total: Option<Result<u64, String>>) -> Result<(), String> {
    // Taille annoncée des cartes : 3 670 Mio → 4 Go, 1 800 Mio → 2 Go.
    let gb = needed.div_ceil(1024);
    // Ce qui est dit : ce qu'il faut, sans les chiffres de cette machine.
    match total {
        Some(Err(why)) if why == restart() => Err(why),
        Some(Err(why)) => Err(tr!("assistant_local_server.needs_an_nvidia_card_with_at")),
        Some(Ok(total)) if total < needed => {
            Err(tr!("assistant_local_server.needs_an_nvidia_card_with_at_2"))
        }
        Some(Ok(_)) | None => Ok(()),
    }
}

/// Génération pour laquelle le code destiné à la carte est compilé
/// (mise.toml), dans ce programme ou dans celui avec CUDA de la même
/// AppImage ; rien sans CUDA.
fn built_for() -> Option<&'static str> {
    option_env!("CUDA_COMPUTE_CAP")
        .filter(|_| cfg!(feature = "cuda") || nvidia::libraries() != Libraries::Apart)
}

static GENERATION: OnceLock<Mutex<Asked<(u32, u32)>>> = OnceLock::new();

/// Refus d'une carte plus ancienne que celle pour laquelle ce programme est
/// compilé, ou qui attend un redémarrage. Tant que rien ne le dit (pas encore
/// lu, illisible), rien n'est refusé.
fn code_fits(built: Option<&str>, card: Option<Result<(u32, u32), String>>) -> Result<(), String> {
    match (built, card) {
        (Some(built), Some(Ok(card))) if !code_runs_on(built, card) => {
            Err(tr!("assistant_local_server.this_nvidia_card_is_too_old").to_owned())
        }
        (Some(_), Some(Err(why))) if why == restart() => Err(why),
        _ => Ok(()),
    }
}

/// La carte peut exécuter le code de ce programme, sans attendre.
pub fn card_code() -> Result<(), String> {
    let built = built_for();
    code_fits(built, built.and_then(|_| asked(&GENERATION, generation)))
}

/// Comme [`card_code`], en attendant `nvidia-smi` au besoin (jamais dans le fil
/// de la fenêtre).
pub fn card_code_now() -> Result<(), String> {
    let built = built_for();
    code_fits(built, built.map(|_| waited(&GENERATION, generation)))
}

static DRIVER: OnceLock<Mutex<Asked<(u32, u32)>>> = OnceLock::new();

/// Version de CUDA avec laquelle le programme CUDA de cette AppImage est
/// compilé ; rien hors d'elle.
fn built_with() -> Option<(u32, u32)> {
    major_minor(nvidia::version())
}

/// Refus d'un pilote qui s'arrête avant le CUDA `built`. Tant que rien ne le
/// dit, rien n'est refusé.
fn driver_fits(
    built: Option<(u32, u32)>,
    driver: Option<Result<(u32, u32), String>>,
) -> Result<(), String> {
    match (built, driver) {
        (Some(built), Some(Ok(driver))) if driver < built => {
            let [needed, accepted] =
                [built, driver].map(|(major, minor)| format!("{major}.{minor}"));
            Err(tr!("nvidia.driver_too_old"))
        }
        _ => Ok(()),
    }
}

/// Le CUDA qu'il faut au suivi des voix, compilé d'avance : une bibliothèque
/// CUDA marche avec tout pilote de la même version majeure.
fn any_minor(built: (u32, u32)) -> (u32, u32) {
    (built.0, 0)
}

/// Le pilote peut servir au suivi des voix, sans attendre.
pub fn voices_driver() -> Result<(), String> {
    let built = built_with().map(any_minor);
    driver_fits(built, built.and_then(|_| asked(&DRIVER, driver)))
}

/// Comme [`voices_driver`], en attendant `nvidia-smi` au besoin.
fn voices_driver_now() -> Result<(), String> {
    let built = built_with().map(any_minor);
    driver_fits(built, built.map(|_| waited(&DRIVER, driver)))
}

/// Le pilote peut lire le code d'Hibiki, sans attendre : c'est lui qui finit
/// de le compiler pour la carte (PTX), et il ne lit pas celui d'un CUDA plus
/// récent que lui.
pub fn hibiki_driver() -> Result<(), String> {
    let built = built_with();
    driver_fits(built, built.and_then(|_| asked(&DRIVER, driver)))
}

/// Comme [`hibiki_driver`], en attendant `nvidia-smi` au besoin (jamais dans le
/// fil de la fenêtre).
#[cfg(feature = "hibiki")]
pub fn hibiki_driver_now() -> Result<(), String> {
    let built = built_with();
    driver_fits(built, built.map(|_| waited(&DRIVER, driver)))
}

/// Où calculer le suivi des voix ; `wanted` : la carte graphique est demandée.
/// Peut attendre `nvidia-smi` (jamais dans le fil de la fenêtre).
pub fn voices_compute(wanted: bool) -> Compute {
    match wanted.then(|| card_code_now().and_then(|()| voices_driver_now())) {
        None => Compute::Processor,
        Some(Ok(())) => Compute::Card,
        Some(Err(why)) => Compute::Unfit(why),
    }
}

/// Une question posée à un autre programme (`nvidia-smi`, l'essai à blanc de
/// `nvidia.rs`), en arrière-plan.
pub(crate) struct Asked<T> {
    read: Option<(Instant, Result<T, String>)>,
    reading: bool,
}

impl<T> Default for Asked<T> {
    fn default() -> Self {
        Self {
            read: None,
            reading: false,
        }
    }
}

/// Réponse gardée dans `cell`, sans attendre : rien tant que le programme
/// interrogé (`nvidia-smi` : 1 à 2 s au premier appel) n'a pas répondu, la
/// question venant du fil de la fenêtre. Lue une fois ; un échec, peut-être
/// passager, est redemandé plus tard, la dernière réponse servant en attendant.
pub(crate) fn asked<T: Clone + Send + 'static>(
    cell: &'static OnceLock<Mutex<Asked<T>>>,
    ask: fn() -> Result<T, String>,
) -> Option<Result<T, String>> {
    let kept = cell.get_or_init(Mutex::default);
    let mut now = kept.locked();
    let stale = now
        .read
        .as_ref()
        .is_none_or(|(at, read)| read.is_err() && at.elapsed() >= SMI_RETRY);
    if stale && !now.reading {
        now.reading = true;
        std::thread::spawn(move || {
            let read = ask();
            *kept.locked() = Asked {
                read: Some((Instant::now(), read)),
                reading: false,
            };
            checked();
        });
    }
    now.read.as_ref().map(|(_, read)| read.clone())
}

/// La réponse gardée dans `cell`, sinon celle de `ask`, attendue.
fn waited<T: Clone>(
    cell: &OnceLock<Mutex<Asked<T>>>,
    ask: fn() -> Result<T, String>,
) -> Result<T, String> {
    let known = || cell.get()?.locked().read.clone()?.1.ok();
    known().map_or_else(ask, Ok)
}

/// Compte les réponses arrivées (carte, serveurs).
static FACTS: AtomicU64 = AtomicU64::new(0);

/// Change quand la machine a répondu à une question posée en arrière-plan : ce
/// qui en a été déduit est à refaire.
pub fn facts() -> u64 {
    FACTS.load(Ordering::Relaxed)
}

/// Appelé quand une vérification lancée par l'interface se termine.
static ON_CHECKED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Redessine l'interface après une vérification (posé une fois).
pub fn on_checked(notify: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CHECKED.set(Box::new(notify));
}

pub fn checked() {
    FACTS.fetch_add(1, Ordering::Relaxed);
    if let Some(notify) = ON_CHECKED.get() {
        notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_older_than_the_code_is_refused_and_doubt_is_not() {
        let card = |major, minor| Some(Ok((major, minor)));
        assert!(code_fits(Some("86"), card(7, 5)).is_err());
        assert!(code_fits(Some("86"), card(8, 6)).is_ok());
        assert!(code_fits(Some("86"), card(12, 0)).is_ok());
        // Sans CUDA, pas encore lue, illisible : rien n'est refusé.
        assert!(code_fits(None, card(7, 5)).is_ok());
        assert!(code_fits(Some("86"), None).is_ok());
        assert!(code_fits(Some("86"), Some(Err("?".into()))).is_ok());
    }

    /// Le pilote vient d'être mis à jour : ce n'est pas une autre carte qu'il
    /// faut.
    #[test]
    fn a_replaced_driver_asks_for_a_restart() {
        let said = b"Failed to initialize NVML: Driver/library version mismatch";
        let why = answer(Some(18), said).unwrap_err();
        assert_eq!(why, restart());
        assert_eq!(memory_fits(4_000, Some(Err(why.clone()))), Err(why.clone()));
        assert_eq!(code_fits(Some("86"), Some(Err(why.clone()))), Err(why));
        // Toute autre panne : ce qu'il faut, et ce qui a été lu.
        assert_eq!(answer(Some(9), said).unwrap().as_bytes(), said);
        let other = memory_fits(4_000, Some(Err("?".into()))).unwrap_err();
        assert!(other.contains("4 ") && other.contains('?'), "{other}");
    }

    #[test]
    fn a_driver_older_than_the_cuda_of_the_code_is_refused_and_doubt_is_not() {
        let driver = |major, minor| Some(Ok((major, minor)));
        let why = driver_fits(Some((12, 4)), driver(12, 3)).unwrap_err();
        assert!(why.contains("12.4") && why.contains("12.3"), "{why}");
        // Même version majeure : suffit au suivi des voix, pas à Hibiki.
        let voices = Some(any_minor((12, 4)));
        assert!(driver_fits(voices, driver(12, 0)).is_ok());
        assert!(driver_fits(voices, driver(11, 8)).is_err());
        assert!(driver_fits(Some((13, 3)), driver(13, 0)).is_err());
        assert!(driver_fits(Some((12, 4)), driver(12, 4)).is_ok());
        assert!(driver_fits(Some((12, 4)), driver(13, 0)).is_ok());
        // Hors de l'AppImage, pas encore lu, illisible : rien n'est refusé.
        assert!(driver_fits(None, driver(12, 3)).is_ok());
        assert!(driver_fits(Some((12, 4)), None).is_ok());
        assert!(driver_fits(Some((12, 4)), Some(Err("?".into()))).is_ok());
    }
}
