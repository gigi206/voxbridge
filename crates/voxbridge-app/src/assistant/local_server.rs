//! d3-mini sur cette machine pour le tri (`voxbridge_core::local_decision`) :
//! lancé avec l'assistant quand rien ne répond à son adresse, arrêté avec
//! lui. Les fichiers d'un autre programme servent tels quels (GGUF du garde
//! d'opencode, llama.cpp compilé dans `~/llama.cpp`) : jamais copiés,
//! déplacés ni supprimés. Sinon, voxbridge télécharge les siens (versions
//! épinglées, SHA-256 vérifié) : le modèle et llama.cpp officiel en version
//! Vulkan (35 Mo, sans CUDA ; 0,19 s par réplique mesurées contre 0,15 s
//! pour CUDA, mêmes décisions). Un seul d3-mini à la fois : même port que le garde, et rien
//! n'est lancé si quelque chose y répond. Le serveur meurt avec le fil qui
//! l'a lancé (`setpriv --pdeathsig`), même si voxbridge est tué : ce fil est
//! celui de l'assistant, qui vit autant que lui. Chaque serveur lancé a sa
//! clé ([`super::local_port`]) : ni un autre programme ni une page web ne
//! s'en servent.

use std::collections::HashMap;
use std::fs::File;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use voxbridge_core::card::{code_runs_on, compute_cap, vram_mib};
use voxbridge_core::local_decision::{
    self, GGUF_NAME, GGUF_SHA256, GGUF_SIZE, KNOWN_GGUF_SIZES, VRAM_NEEDED_MIB, gpu_device,
};
use voxbridge_core::sync::LockExt as _;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile};
use voxbridge_paths::{executable, programs};
use voxbridge_sherpa::diarize::Compute;

use super::local_port;
use crate::i18n::tr;
use crate::process::output_within;

/// Attente de `/health` avant de le dire en retard (chargement mesuré :
/// quelques secondes).
const READY_LATE: Duration = Duration::from_secs(180);
/// Intervalle entre deux questions à `/health` pendant le chargement.
const READY_POLL: Duration = Duration::from_millis(500);

/// Modèle téléchargé par voxbridge.
const GGUF_FILES: [PinnedFile; 1] = [(GGUF_NAME, GGUF_SIZE, GGUF_SHA256)];

/// llama.cpp officiel, version Vulkan, épinglé (publication b11815 du
/// 2026-10-22 ; les anciennes restent publiées, b9500 de juin vérifiée).
const SERVER_URL: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b11815/\
                          llama-b11815-bin-ubuntu-vulkan-x64.tar.gz";
const SERVER_ARCHIVE: PinnedArchive = PinnedArchive {
    file: (
        "llama-b11815-bin-ubuntu-vulkan-x64.tar.gz",
        34_975_728,
        "ee639c847dd321f40fec446e9c067e707637c509b5ad1848e32979ac277682c0",
    ),
    root: "llama-b11815",
    // Le serveur, les bibliothèques qu'il charge et la licence.
    check: &[
        ("llama-server", 17_864, ""),
        ("libllama-server-impl.so", 7_823_016, ""),
        ("libllama-common.so.0.7.0", 6_650_904, ""),
        ("libllama.so.0.7.0", 5_180_648, ""),
        ("libmtmd.so.0.7.0", 2_006_688, ""),
        ("libggml.so.0.27.0", 51_040, ""),
        ("libggml-base.so.0.27.0", 906_024, ""),
        ("libggml-vulkan.so", 40_666_336, ""),
        ("libggml-cpu-x64.so", 954_768, ""),
        ("LICENSE", 1_078, ""),
    ],
    installed: 97_208_766,
};

/// Dossier du modèle téléchargé par voxbridge.
pub fn own_gguf_dir() -> Option<PathBuf> {
    voxbridge_paths::models_dir("d3-mini")
}

/// Dossier de llama.cpp téléchargé par voxbridge.
pub fn own_server_dir() -> Option<PathBuf> {
    voxbridge_paths::cache_dir("llama.cpp/b11815-vulkan")
}

/// Modèle téléchargé par voxbridge, complet.
pub fn own_gguf() -> Option<PathBuf> {
    own_gguf_dir()
        .filter(|d| voxbridge_fetch::is_complete(d, &GGUF_FILES))
        .map(|d| d.join(GGUF_NAME))
}

/// llama.cpp téléchargé par voxbridge, complet.
pub fn own_server() -> Option<PathBuf> {
    own_server_dir()
        .filter(|d| voxbridge_fetch::is_complete(d, SERVER_ARCHIVE.check))
        .map(|d| d.join("llama-server"))
}

/// Tailles du modèle et de llama.cpp : à télécharger, puis sur le disque.
pub const GGUF_SIZES: (u64, u64) = (GGUF_SIZE, GGUF_SIZE);
pub const SERVER_SIZES: (u64, u64) = (SERVER_ARCHIVE.file.1, SERVER_ARCHIVE.installed);

/// Télécharge le modèle (version épinglée, SHA-256 vérifié).
pub fn download_gguf(
    progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let dir = own_gguf_dir().ok_or_else(crate::i18n::no_home)?;
    voxbridge_fetch::install(
        &dir,
        &GGUF_FILES,
        |_| local_decision::gguf_url(),
        Vec::new,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )
}

/// Télécharge llama.cpp (archive épinglée, SHA-256 vérifié, extraite).
pub fn download_server(
    progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let dir = own_server_dir().ok_or_else(crate::i18n::no_home)?;
    voxbridge_fetch::install_archive(
        &dir,
        &SERVER_ARCHIVE,
        SERVER_URL,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )
}

/// GGUF de d3-mini d'un autre programme (dossier du garde d'opencode,
/// `D3_HOME` compris), à la taille d'une version publiée.
pub fn foreign_gguf() -> Option<PathBuf> {
    let mut homes = Vec::new();
    // Absolu : le serveur ne tourne pas dans le dossier de voxbridge.
    if let Some(home) = std::env::var_os("D3_HOME")
        && let Ok(home) = std::path::absolute(home)
    {
        homes.push(home);
    }
    if let Some(data) = voxbridge_paths::data_home() {
        homes.push(data.join("opencode-guard"));
    }
    homes
        .into_iter()
        .map(|h| h.join("models/ggml-org/d3-mini").join(GGUF_NAME))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && KNOWN_GGUF_SIZES.contains(&m.len()))
        })
}

/// GGUF de d3-mini servi : celui de voxbridge, sinon celui d'un autre
/// programme.
pub fn find_gguf() -> Option<PathBuf> {
    own_gguf().or_else(foreign_gguf)
}

/// Commande lançant `program` depuis `/` : llama.cpp charge aussi des
/// bibliothèques du dossier courant, qui serait sinon celui d'où voxbridge a
/// été lancé (téléchargements, dépôt cloné…). Tout chemin passé est absolu.
fn from_root(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir("/");
    command
}

/// `server`, qui meurt avec le fil appelant : `setpriv` pose le signal puis
/// exécute le serveur (même processus).
fn tied_to_caller(server: &Path) -> Command {
    match programs("setpriv").into_iter().next() {
        Some(setpriv) => {
            let mut command = from_root(&setpriv);
            command.args(["--pdeathsig", "TERM", "--"]).arg(server);
            command
        }
        None => from_root(server),
    }
}

/// `llama-server` d'autres programmes : `PATH`, puis la version CUDA
/// compilée dans `~/llama.cpp` (même ordre que le garde d'opencode).
pub fn foreign_servers() -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut candidates = programs("llama-server");
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && home.is_absolute()
    {
        candidates.push(home.join("llama.cpp/build-cuda/bin/llama-server"));
    }
    for c in candidates {
        if executable(&c) && !found.contains(&c) {
            found.push(c);
        }
    }
    found
}

/// `llama-server` dans l'ordre essayé : ceux d'autres programmes (une
/// version CUDA y est plus rapide), puis celui de voxbridge.
pub fn find_servers() -> Vec<PathBuf> {
    let mut found = foreign_servers();
    found.extend(own_server());
    found
}

/// `llama-server` d'un autre programme, vu de l'interface.
pub enum Foreign {
    /// Le premier, dans l'ordre essayé, qui voit la carte NVIDIA.
    Usable(PathBuf),
    /// Vérification en cours (`--list-devices`, en arrière-plan).
    Checking(PathBuf),
    /// Aucun, ou aucun ne voit la carte NVIDIA.
    None,
}

/// Fichier inchangé depuis la vérification : date et taille.
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = path.metadata().ok()?;
    Some((m.modified().ok()?, m.len()))
}

enum Seen {
    Checking,
    Device(Option<String>),
    /// Pas de réponse : redemandé après [`SMI_RETRY`].
    Silent(Instant),
}

/// Carte vue par chaque `llama-server`, gardée tant que le fichier ne change
/// pas : `--list-devices` prend de 0,3 à 1,8 s (premier appel, CUDA).
fn seen() -> &'static Mutex<HashMap<PathBuf, (Stamp, Seen)>> {
    static SEEN: OnceLock<Mutex<HashMap<PathBuf, (Stamp, Seen)>>> = OnceLock::new();
    SEEN.get_or_init(Mutex::default)
}

/// Compte les réponses arrivées (carte, serveurs).
static FACTS: AtomicU64 = AtomicU64::new(0);

/// Change quand la machine a répondu à une question posée en arrière-plan : ce
/// qui en a été déduit est à refaire.
pub fn facts() -> u64 {
    FACTS.load(Ordering::Relaxed)
}

fn checked() {
    FACTS.fetch_add(1, Ordering::Relaxed);
    if let Some(notify) = ON_CHECKED.get() {
        notify();
    }
}

/// Appelé quand une vérification lancée par l'interface se termine.
static ON_CHECKED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Redessine l'interface après une vérification (posé une fois).
pub fn on_checked(notify: impl Fn() + Send + Sync + 'static) {
    let _ = ON_CHECKED.set(Box::new(notify));
}

/// Carte NVIDIA vue par `server`, en attendant la vérification si besoin
/// (jamais dans le fil de l'interface). `retry` : un « non » gardé est
/// revérifié (carte pas encore prête au retour de veille, par exemple).
fn device_of(server: &Path, retry: bool) -> Option<String> {
    let stamp = stamp(server)?;
    if let Some((s, Seen::Device(d))) = seen().lock().ok()?.get(server)
        && *s == stamp
        && (d.is_some() || !retry)
    {
        return d.clone();
    }
    let answer = nvidia_device(server);
    if let Ok(mut map) = seen().lock() {
        map.insert(server.to_owned(), (stamp, seen_as(answer.clone())));
    }
    answer.flatten()
}

/// Ce qu'on garde d'une vérification.
fn seen_as(answer: Option<Option<String>>) -> Seen {
    answer.map_or_else(|| Seen::Silent(Instant::now()), Seen::Device)
}

/// `llama-server` d'un autre programme qui voit la carte, sans attendre :
/// une vérification manquante part en arrière-plan.
pub fn foreign_server_now() -> Foreign {
    first_usable_now(foreign_servers())
}

fn first_usable_now(servers: Vec<PathBuf>) -> Foreign {
    for server in servers {
        let Some(stamp) = stamp(&server) else {
            continue;
        };
        let Ok(mut map) = seen().lock() else {
            return Foreign::None;
        };
        match map.get(&server) {
            Some((s, Seen::Device(Some(_)))) if *s == stamp => return Foreign::Usable(server),
            Some((s, Seen::Device(None))) if *s == stamp => continue,
            Some((s, Seen::Checking)) if *s == stamp => return Foreign::Checking(server),
            Some((s, Seen::Silent(at))) if *s == stamp && at.elapsed() < SMI_RETRY => continue,
            _ => {}
        }
        map.insert(server.clone(), (stamp, Seen::Checking));
        drop(map);
        let path = server.clone();
        std::thread::spawn(move || {
            let answer = nvidia_device(&path);
            if let Ok(mut map) = seen().lock() {
                map.insert(path, (stamp, seen_as(answer)));
            }
            checked();
        });
        return Foreign::Checking(server);
    }
    Foreign::None
}

/// Un `llama-server` voit la carte NVIDIA, en attendant la vérification si
/// besoin (jamais dans le fil de l'interface).
pub fn usable_server_exists() -> bool {
    find_servers().iter().any(|s| device_of(s, false).is_some())
}

/// La même question vue de l'interface, sans attendre : une vérification en
/// cours, lancée en arrière-plan, ne dit pas encore non.
pub fn usable_server_now() -> bool {
    !matches!(first_usable_now(find_servers()), Foreign::None)
}

/// Quelque chose écoute déjà sur ce port.
fn answering(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Ce que `nvidia-smi` répond à `--query-gpu=<query>`.
fn nvidia_smi(query: &str) -> Result<String, String> {
    let missing = || tr!("assistant_local_server.no_nvidia_card_seen_nvidia_smi").to_owned();
    let program = programs("nvidia-smi")
        .into_iter()
        .next()
        .ok_or_else(missing)?;
    let mut smi = from_root(&program);
    smi.args([
        &format!("--query-gpu={query}"),
        "--format=csv,noheader,nounits",
    ]);
    let out = output_within(&mut smi, SMI_LIMIT).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => missing(),
        _ => format!("nvidia-smi{}{e}", crate::i18n::colon()),
    })?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Mémoire graphique (Mio) : `memory.free` ou `memory.total`.
fn vram(query: &str) -> Result<u64, String> {
    vram_mib(&nvidia_smi(query)?).ok_or_else(|| {
        tr!("assistant_local_server.graphics_memory_unreadable_nvidia_smi").to_owned()
    })
}

/// Génération de la carte.
fn generation() -> Result<(u32, u32), String> {
    compute_cap(&nvidia_smi("compute_cap")?).ok_or_else(|| "compute_cap".to_owned())
}

/// Mémoire graphique libre (Mio).
fn free_vram() -> Result<u64, String> {
    vram("memory.free")
}

/// Une carte NVIDIA a au moins `needed` Mio de mémoire en tout. Tant qu'elle
/// n'est pas lue, rien n'est refusé : le lancement vérifie la mémoire libre.
pub fn card_fits_for(needed: u64) -> Result<(), String> {
    // Taille annoncée des cartes : 3 670 Mio → 4 Go, 1 800 Mio → 2 Go.
    let gb = needed.div_ceil(1024);
    // Ce qui est dit : ce qu'il faut, sans les chiffres de cette machine.
    match total_memory() {
        Some(Err(why)) => Err(tr!("assistant_local_server.needs_an_nvidia_card_with_at")),
        Some(Ok(total)) if total < needed => {
            Err(tr!("assistant_local_server.needs_an_nvidia_card_with_at_2"))
        }
        Some(Ok(_)) | None => Ok(()),
    }
}

/// Réponse de `nvidia-smi` attendue au plus (quelques secondes au premier
/// appel quand le pilote s'éveille).
const SMI_LIMIT: Duration = Duration::from_secs(20);
/// Réponse de `llama-server --list-devices` attendue au plus : CUDA peut
/// mettre longtemps à démarrer la première fois.
const DEVICES_LIMIT: Duration = Duration::from_secs(60);
/// `nvidia-smi` redemandé après ce délai quand il a échoué.
const SMI_RETRY: Duration = Duration::from_secs(30);

/// Mémoire totale de la carte, sans attendre.
fn total_memory() -> Option<Result<u64, String>> {
    static TOTAL: OnceLock<Mutex<Asked<u64>>> = OnceLock::new();
    asked(&TOTAL, || vram("memory.total"))
}

/// Génération pour laquelle le code de ce programme destiné à la carte est
/// compilé (mise.toml) ; rien sans CUDA.
const BUILT_FOR: Option<&str> = if cfg!(feature = "cuda") {
    option_env!("CUDA_COMPUTE_CAP")
} else {
    None
};

static GENERATION: OnceLock<Mutex<Asked<(u32, u32)>>> = OnceLock::new();

/// Refus d'une carte plus ancienne que celle pour laquelle ce programme est
/// compilé. Tant que rien ne le dit (pas encore lu, illisible), rien n'est
/// refusé.
fn code_fits(built: Option<&str>, card: Option<Result<(u32, u32), String>>) -> Result<(), String> {
    match (built, card) {
        (Some(built), Some(Ok(card))) if !code_runs_on(built, card) => {
            Err(tr!("assistant_local_server.this_nvidia_card_is_too_old").to_owned())
        }
        _ => Ok(()),
    }
}

/// La carte peut exécuter le code de ce programme, sans attendre.
pub fn card_code() -> Result<(), String> {
    code_fits(
        BUILT_FOR,
        BUILT_FOR.and_then(|_| asked(&GENERATION, generation)),
    )
}

/// Comme [`card_code`], en attendant `nvidia-smi` au besoin (jamais dans le fil
/// de la fenêtre).
pub fn card_code_now() -> Result<(), String> {
    let known = || {
        let read = GENERATION.get()?.locked().read.clone()?;
        read.1.ok()
    };
    code_fits(
        BUILT_FOR,
        BUILT_FOR.map(|_| known().map_or_else(generation, Ok)),
    )
}

/// Où calculer le suivi des voix ; `wanted` : la carte graphique est demandée.
/// Peut attendre `nvidia-smi` (jamais dans le fil de la fenêtre).
pub fn voices_compute(wanted: bool) -> Compute {
    match wanted.then(card_code_now) {
        None => Compute::Processor,
        Some(Ok(())) => Compute::Card,
        Some(Err(why)) => Compute::Unfit(why),
    }
}

/// Une question posée à `nvidia-smi` en arrière-plan.
struct Asked<T> {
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

/// Réponse gardée dans `cell`, sans attendre : rien tant que `nvidia-smi` (1 à
/// 2 s au premier appel) n'a pas répondu, la question venant du fil de la
/// fenêtre. Lue une fois ; un échec, peut-être passager, est redemandé plus
/// tard, la dernière réponse servant en attendant.
fn asked<T: Clone + Send + 'static>(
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

/// Carte NVIDIA vue par ce `llama-server` (`CUDA0`, `Vulkan1`…) ; rien : il
/// n'a pas répondu à temps, sa carte reste inconnue.
fn nvidia_device(server: &Path) -> Option<Option<String>> {
    let mut command = from_root(server);
    command.arg("--list-devices");
    let out = match output_within(&mut command, DEVICES_LIMIT) {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return None,
        Err(_) => return Some(None),
    };
    Some(
        gpu_device(&String::from_utf8_lossy(&out.stdout))
            .or_else(|| gpu_device(&String::from_utf8_lossy(&out.stderr))),
    )
}

/// Journal du serveur lancé, `~/.local/state/voxbridge/<nom>.log`
/// (remplacé à chaque lancement).
fn log_path(name: &str) -> Option<PathBuf> {
    voxbridge_paths::state_file(format!("{name}.log"))
}

/// Dernière ligne écrite par le serveur (cause d'un arrêt).
fn last_log_line(path: Option<&Path>) -> Option<String> {
    let text = std::fs::read_to_string(path?).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    Some(line.trim().chars().take(200).collect())
}

pub enum Start {
    Running(LocalServer),
    /// Quelque chose répond déjà sur le port (le garde, par exemple) : rien
    /// n'est lancé.
    Answering,
    Failed(String),
}

/// Lance d3-mini sur `127.0.0.1:<port>`, sauf si quelque chose y répond.
pub fn start(port: u16) -> Start {
    if answering(port) {
        return Start::Answering;
    }
    let Some(gguf) = find_gguf() else {
        return Start::Failed(tr!("assistant_local_server.it_isnt_downloaded").into());
    };
    let what = tr!("assistant_local_server.triage");
    let launched = launch("d3-mini", VRAM_NEEDED_MIB, what, |device| {
        local_decision::server_args(&gguf, port, device)
    });
    match launched {
        Ok(server) => {
            local_port::launched(port, server.child.id(), server.key.clone());
            Start::Running(LocalServer::watch(server, port))
        }
        Err(why) => Start::Failed(why),
    }
}

/// Serveurs en chargement, qui n'ont pas fini de prendre leur mémoire sur la
/// carte : ce qu'elle aura de libre ensuite (Mio), par numéro.
static LOADING: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Mémoire promise à un serveur en chargement ; lâché quand il répond, ou
/// s'arrête.
pub struct Loading(u64);

impl Loading {
    /// Réserve `needed` Mio, s'ils sont libres une fois les autres serveurs
    /// chargés. `nvidia-smi` est lu sous le verrou : deux lancements ne
    /// comptent pas la même mémoire.
    fn reserve(needed: u64) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut loading = LOADING.locked();
        let free = left_for_another(free_vram()?, &loading);
        if free < needed {
            // Ce qu'il faut, sans les chiffres de cette machine.
            let needed = crate::i18n::size(needed * 1024 * 1024);
            return Err(tr!("assistant_local_server.not_enough_free_memory_on_the"));
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        loading.push((id, free - needed));
        Ok(Self(id))
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        LOADING.locked().retain(|(id, _)| *id != self.0);
    }
}

/// Mémoire libre pour un serveur de plus : celle de la carte maintenant, ou
/// ce qu'en laisseront ceux qui se chargent (la leur est peut-être déjà
/// prise en partie : elle n'est pas comptée deux fois).
fn left_for_another(free: u64, loading: &[(u64, u64)]) -> u64 {
    loading.iter().map(|(_, left)| *left).fold(free, u64::min)
}

/// Serveur lancé par [`launch`].
pub struct Launched {
    pub child: Child,
    pub log: Option<PathBuf>,
    /// Clé sans laquelle il ne répond pas.
    pub key: String,
    pub loading: Loading,
}

/// Lance `llama-server` (le premier qui voit la carte NVIDIA) avec les
/// arguments de `args(carte)`, si la carte a `vram_needed` Mio libres.
/// Journal : `~/.local/state/voxbridge/<name>.log`. Le serveur meurt avec le
/// fil appelant (`setpriv --pdeathsig`) et n'accepte que la clé rendue.
pub fn launch(
    name: &str,
    vram_needed: u64,
    purpose: &str,
    args: impl FnOnce(&str) -> Vec<std::ffi::OsString>,
) -> Result<Launched, String> {
    let servers = find_servers();
    if servers.is_empty() {
        return Err(tr!("assistant_local_server.llama_cpp_llama_server_not_found").into());
    }
    let loading = Loading::reserve(vram_needed)?;
    let Some((server, device)) = servers
        .into_iter()
        .find_map(|s| device_of(&s, true).map(|d| (s, d)))
    else {
        return Err(tr!(
            "assistant_local_server.llama_server_doesnt_see_the_nvidia"
        ));
    };
    let log = log_path(name);
    let output = log.as_ref().and_then(|p| {
        std::fs::create_dir_all(p.parent()?).ok()?;
        File::create(p).ok()
    });
    let (stdout, stderr) = match output.and_then(|f| Some((f.try_clone().ok()?, f))) {
        Some((a, b)) => (Stdio::from(a), Stdio::from(b)),
        None => (Stdio::null(), Stdio::null()),
    };
    let key = local_port::random_key().map_err(|e| e.to_string())?;
    let mut cmd = tied_to_caller(&server);
    cmd.args(args(&device))
        // Pas en argument : `ps` les montre à tous.
        .env("LLAMA_API_KEY", &key)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .map(|child| Launched {
            child,
            log,
            key,
            loading,
        })
        .map_err(|e| {
            let server = server.display();
            tr!("assistant_local_server.starting")
        })
}

/// Dernière ligne du journal d'un serveur lancé par [`launch`].
pub fn last_line(log: Option<&Path>) -> Option<String> {
    last_log_line(log)
}

/// d3-mini lancé par voxbridge ; arrêté quand il est lâché.
pub struct LocalServer {
    child: Child,
    port: u16,
    /// `/health` a répondu : le serveur peut juger.
    ready: Arc<AtomicBool>,
    /// Fin de l'attente de `/health`.
    done: Arc<AtomicBool>,
    log: Option<PathBuf>,
    started: Instant,
    ended: bool,
    announced: bool,
    late: bool,
}

impl LocalServer {
    fn watch(server: Launched, port: u16) -> Self {
        let Launched {
            child,
            log,
            loading,
            ..
        } = server;
        let ready = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (r, d) = (ready.clone(), done.clone());
        let spawned = std::thread::Builder::new()
            .name("d3-mini-pret".into())
            .spawn(move || {
                // Sa mémoire n'est plus à prendre dès qu'il répond.
                let _loading = loading;
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(1)))
                    .http_status_as_error(false)
                    .max_redirects(0)
                    .proxy(None)
                    .build()
                    .into();
                let url = format!("http://127.0.0.1:{port}/health");
                while !d.load(Ordering::Relaxed) {
                    if agent.get(&url).call().is_ok_and(|r| r.status() == 200) {
                        r.store(true, Ordering::Relaxed);
                        return;
                    }
                    std::thread::sleep(READY_POLL);
                }
            });
        if spawned.is_err() {
            // Sans attente : jugé tout de suite (échecs comptés comme ailleurs).
            ready.store(true, Ordering::Relaxed);
        }
        Self {
            child,
            port,
            ready,
            done,
            log,
            started: Instant::now(),
            ended: false,
            announced: false,
            late: false,
        }
    }

    /// Prêt à juger ; d'ici là, le tri le saute.
    pub fn ready(&self) -> Arc<AtomicBool> {
        self.ready.clone()
    }

    /// Ce qui a changé depuis le dernier appel : prêt, en retard, arrêté.
    pub fn poll(&mut self) -> Option<String> {
        if self.ended {
            return None;
        }
        if let Ok(Some(status)) = self.child.try_wait() {
            self.ended = true;
            self.done.store(true, Ordering::Relaxed);
            // Plus d'attente : jugé comme un autre serveur (pause après trois
            // échecs ; un autre serveur qui prend le port sert).
            self.ready.store(true, Ordering::Relaxed);
            return Some(self.ended_message(status));
        }
        if !self.announced && self.ready.load(Ordering::Relaxed) {
            self.announced = true;
            let time = crate::i18n::seconds(self.started.elapsed().as_secs_f64(), 0);
            return Some(tr!("assistant_local_server.d3_mini_ready"));
        }
        if !self.announced && !self.late && self.started.elapsed() >= READY_LATE {
            self.late = true;
            let min = READY_LATE.as_secs() / 60;
            return Some(tr!("assistant_local_server.d3_mini_still_not_ready_after"));
        }
        None
    }

    fn ended_message(&self, status: ExitStatus) -> String {
        match status.signal() {
            Some(signal) => {
                let port = self.port;
                tr!("assistant_local_server.d3_mini_stopped_from_outside")
            }
            None => {
                let why = last_log_line(self.log.as_deref()).map_or(String::new(), |line| {
                    format!("{}{line}", crate::i18n::colon())
                });
                tr!("assistant_local_server.d3_mini_stopped_lines_kept_without")
            }
        }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if !self.ended && matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn two_servers_do_not_count_the_same_free_memory() {
        // 6 000 Mio libres, 3 670 promis : il en restera 2 330.
        let loading = [(0, 2330)];
        assert_eq!(left_for_another(6000, &loading), 2330);
        // Le premier a déjà pris la sienne : elle n'est pas ôtée deux fois.
        assert_eq!(left_for_another(2500, &loading), 2330);
        // Un autre programme en a pris davantage.
        assert_eq!(left_for_another(500, &loading), 500);
        assert_eq!(left_for_another(6000, &[]), 6000);
    }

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

    /// Faux `llama-server` : écrit `devices` et compte ses appels.
    fn fake_server(dir: &Path, name: &str, devices: &str) -> (PathBuf, PathBuf) {
        let path = dir.join(name);
        let calls = dir.join(format!("{name}.calls"));
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho x >> '{}'\nprintf 'Available devices:\\n{devices}'\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (path, calls)
    }

    fn calls(file: &Path) -> usize {
        std::fs::read_to_string(file).map_or(0, |t| t.lines().count())
    }

    /// Rien n'est cherché ni chargé dans le dossier d'où voxbridge est lancé.
    #[test]
    fn nothing_comes_from_the_folder_voxbridge_started_in() {
        let dir = std::env::temp_dir().join(format!("voxbridge-cwd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Un serveur qui note son dossier courant.
        let server = dir.join("llama-server");
        let note = dir.join("cwd");
        std::fs::write(&server, format!("#!/bin/sh\npwd > '{}'\n", note.display())).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        nvidia_device(&server);
        assert_eq!(
            std::fs::read_to_string(&note).unwrap(),
            "/\n",
            "vérification"
        );
        std::fs::remove_file(&note).unwrap();
        tied_to_caller(&server).status().unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "/\n", "lancement");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_server_blind_to_the_card_is_skipped_and_checked_once() {
        let dir = std::env::temp_dir().join(format!("voxbridge-srv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cpu, cpu_calls) = fake_server(&dir, "cpu", "  CPU: processeur\\n");
        let (gpu, gpu_calls) = fake_server(
            &dir,
            "gpu",
            "  Vulkan0: Intel(R) UHD\\n  Vulkan1: NVIDIA GeForce\\n",
        );
        let servers = vec![cpu.clone(), gpu.clone()];
        // Premier regard : vérification en arrière-plan, sans attendre.
        assert!(matches!(first_usable_now(servers.clone()), Foreign::Checking(p) if p == cpu));
        let deadline = Instant::now() + Duration::from_secs(10);
        let found = loop {
            match first_usable_now(servers.clone()) {
                Foreign::Checking(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                other => break other,
            }
        };
        assert!(matches!(found, Foreign::Usable(p) if p == gpu));
        assert_eq!(device_of(&gpu, true).as_deref(), Some("Vulkan1"));
        assert_eq!(device_of(&cpu, false), None);
        // Chaque fichier n'est lancé qu'une fois tant qu'il ne change pas.
        assert_eq!((calls(&cpu_calls), calls(&gpu_calls)), (1, 1));
        // Au lancement, un « non » est revérifié.
        assert_eq!(device_of(&cpu, true), None);
        assert_eq!(calls(&cpu_calls), 2);
        // Seul le serveur aveugle : rien d'utilisable, le téléchargement s'offre.
        assert!(matches!(first_usable_now(vec![cpu.clone()]), Foreign::None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_last_written_line_tells_why_it_stopped() {
        let dir = std::env::temp_dir().join(format!("voxbridge-d3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("d3-mini.log");
        std::fs::write(&log, "chargement\nE cudaMalloc failed: out of memory\n\n").unwrap();
        assert_eq!(
            last_log_line(Some(&log)).as_deref(),
            Some("E cudaMalloc failed: out of memory")
        );
        assert_eq!(last_log_line(Some(&dir.join("absent.log"))), None);
        assert_eq!(last_log_line(None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Essai réel des boutons Télécharger : `VOXBRIDGE_TEST_D3_DOWNLOAD=
    /// modele,serveur` (ou l'un des deux).
    #[test]
    #[ignore = "télécharge d3-mini (3,7 Go) et llama.cpp (35 Mo) dans ~/.cache/voxbridge"]
    fn download_on_this_machine() {
        let what = std::env::var("VOXBRIDGE_TEST_D3_DOWNLOAD").expect("modele,serveur");
        let cancel = AtomicBool::new(false);
        for item in what.split(',') {
            let t0 = Instant::now();
            let mut tenth = u64::MAX;
            let mut progress = |p: &DownloadProgress| {
                let percent = p.done * 100 / p.total.max(1);
                if percent / 10 != tenth {
                    tenth = percent / 10;
                    println!("{item} : {percent} % ({})", p.file);
                }
            };
            let result = match item {
                "modele" => download_gguf(&mut progress, &cancel),
                "serveur" => download_server(&mut progress, &cancel),
                other => panic!("{other} : modele ou serveur"),
            };
            println!("{item} : {result:?} en {:.0} s", t0.elapsed().as_secs_f64());
            result.unwrap();
        }
        println!("modèle : {:?}\nserveur : {:?}", own_gguf(), own_server());
    }

    /// Essai réel de Supprimer (même appel que le bouton) : copies de
    /// voxbridge retirées, fichiers d'autres programmes intacts.
    #[test]
    #[ignore = "supprime d3-mini et llama.cpp de ~/.cache/voxbridge"]
    fn remove_on_this_machine() {
        // Demandé explicitement : `cargo test -- --ignored` ne supprime rien.
        if std::env::var("VOXBRIDGE_TEST_D3_REMOVE").as_deref() != Ok("1") {
            return println!("VOXBRIDGE_TEST_D3_REMOVE=1 pour supprimer");
        }
        let foreign = foreign_gguf();
        for dir in [own_gguf_dir(), own_server_dir()].into_iter().flatten() {
            let freed = voxbridge_fetch::remove_install(&dir).unwrap();
            println!("{} : {freed} octets libérés", dir.display());
        }
        assert!(own_gguf().is_none() && own_server().is_none());
        assert_eq!(foreign_gguf(), foreign);
    }

    /// Essai réel : `VOXBRIDGE_TEST_D3_PORT=8899` (garde en marche : « répond
    /// déjà ») ; port libre, carte libre : lancé, une réplique jugée, puis
    /// arrêté. `VOXBRIDGE_TEST_D3_HOLD` : secondes à garder le serveur
    /// (essai de `kill -9` du test).
    #[test]
    #[ignore = "lance llama-server sur cette machine"]
    fn start_on_this_machine() {
        use voxbridge_core::config::{DecisionEndpoint, TriageProtocol};

        let port: u16 = std::env::var("VOXBRIDGE_TEST_D3_PORT")
            .expect("port")
            .parse()
            .unwrap();
        let ep = DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            model: voxbridge_core::offers::LOCAL_DECISION_MODEL.into(),
            threshold: 30,
            service: None,
            keyless: false,
        };
        let mut server = match start(port) {
            Start::Answering => {
                // Serveur d'un autre : jugé après la question neutre.
                let client = super::super::triage::TriageClient::new(&ep, None);
                return println!("répond déjà sur {port} : {:?}", client.judge("x"));
            }
            Start::Failed(why) => return println!("impossible : {why}"),
            Start::Running(server) => server,
        };
        let t0 = Instant::now();
        while !server.ready().load(Ordering::Relaxed) {
            if let Some(m) = server.poll() {
                println!("{m}");
            }
            assert!(t0.elapsed() < Duration::from_secs(120), "pas prêt en 2 min");
            std::thread::sleep(Duration::from_millis(100));
        }
        println!("{}", server.poll().unwrap_or_default());
        let client = super::super::triage::TriageClient::new(&ep, None);
        let state = voxbridge_core::assistant::triage_text(
            &[],
            "Inter",
            "Au fait, c'est quoi la capitale de l'Australie ?",
        );
        for _ in 0..3 {
            let t = Instant::now();
            let p = client.judge(&state).unwrap();
            println!("jugée : {p:.2} en {} ms", t.elapsed().as_millis());
        }
        if let Ok(hold) = std::env::var("VOXBRIDGE_TEST_D3_HOLD") {
            println!("gardé {hold} s (PID {})", server.child.id());
            std::thread::sleep(Duration::from_secs(hold.parse().unwrap()));
        }
        let pid = server.child.id();
        drop(server);
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "toujours là");
        println!("arrêté (PID {pid})");
    }
}
