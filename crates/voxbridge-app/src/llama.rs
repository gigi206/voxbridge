//! `llama-server` de llama.cpp : trouver celui qui voit la carte (d'un autre
//! programme, tel quel, sinon celui que voxbridge télécharge), le lancer et le
//! joindre ([`port`]). Le serveur meurt avec le fil qui l'a lancé
//! (`setpriv --pdeathsig`), même si voxbridge est tué. Chaque serveur lancé a
//! sa clé : ni un autre programme ni une page web ne s'en servent.

pub mod port;

use std::collections::HashMap;
use std::fs::File;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use voxbridge_core::local_decision::gpu_device;
use voxbridge_core::sync::LockExt as _;
use voxbridge_fetch::{DownloadProgress, FetchLimits, PinnedArchive, PinnedFile, Place};
use voxbridge_paths::{executable, programs};

use crate::gpu::{self, SMI_RETRY, free_vram};
use crate::i18n::tr;
use crate::process::{from_root, output_within};

/// llama.cpp officiel, version Vulkan (35 Mo, sans CUDA ; d3-mini juge une
/// réplique en 0,19 s contre 0,15 s pour CUDA, mêmes décisions), épinglé
/// (publication b11815 du 2026-10-22 ; les anciennes restent publiées, b9500 de
/// juin vérifiée).
const SERVER_URL: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b11815/\
                          llama-b11815-bin-ubuntu-vulkan-x64.tar.gz";

/// Son dossier, au nom de la publication.
const OWN_SERVER: &str = "llama.cpp/b11815-vulkan";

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

/// Dossiers de llama.cpp téléchargé par voxbridge : un par publication.
pub fn place() -> Option<Place> {
    let dir = voxbridge_paths::cache_dir(OWN_SERVER)?;
    Some(Place::alone(dir, SERVER_ARCHIVE.check, version_of))
}

/// `b11815-vulkan` : « llama.cpp b11815 », et son rang.
fn version_of(folder: &str) -> Option<(String, Vec<u32>)> {
    let version = folder.strip_suffix("-vulkan")?;
    Some((
        format!("llama.cpp {version}"),
        voxbridge_fetch::rank(version)?,
    ))
}

/// llama.cpp téléchargé par voxbridge, complet.
pub fn own_server() -> Option<PathBuf> {
    Some(place()?.installed()?.join("llama-server"))
}

/// Publication de llama.cpp que voxbridge télécharge (« b11815 »).
pub fn version() -> &'static str {
    let root = SERVER_ARCHIVE.root;
    root.strip_prefix("llama-").unwrap_or(root)
}

/// Tailles de llama.cpp : à télécharger, puis sur le disque.
pub const SERVER_SIZES: (u64, u64) = (SERVER_ARCHIVE.file.1, SERVER_ARCHIVE.installed);

/// Télécharge llama.cpp (archive épinglée, SHA-256 vérifié, extraite).
pub fn download_server(
    progress: &mut dyn FnMut(&DownloadProgress),
    cancel: &AtomicBool,
) -> Result<(), String> {
    let place = place().ok_or_else(crate::i18n::no_home)?;
    voxbridge_fetch::install_archive(
        place.dir(),
        &SERVER_ARCHIVE,
        SERVER_URL,
        progress,
        cancel,
        FetchLimits::DEFAULT,
    )?;
    place.drop_old();
    Ok(())
}

/// Modèle que voxbridge télécharge pour `llama-server` : un seul fichier, à une
/// version épinglée.
pub struct OwnGguf {
    /// Son dossier, parmi ceux des modèles. Une autre version en prend un
    /// autre : l'ancien se déclare dans [`OwnGguf::place`].
    pub folder: &'static str,
    pub file: &'static [PinnedFile; 1],
    pub url: fn() -> String,
}

impl OwnGguf {
    pub fn place(&self) -> Option<Place> {
        let dir = voxbridge_paths::models_dir(self.folder)?;
        Some(Place::among_others(dir, self.file, &[]))
    }

    /// Le fichier, s'il est là et complet.
    pub fn path(&self) -> Option<PathBuf> {
        Some(self.place()?.installed()?.join(self.file[0].0))
    }

    /// À télécharger, puis sur le disque.
    pub const fn sizes(&self) -> (u64, u64) {
        (self.file[0].1, self.file[0].1)
    }

    /// Télécharge le modèle (SHA-256 vérifié).
    pub fn download(
        &self,
        progress: &mut dyn FnMut(&DownloadProgress),
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let place = self.place().ok_or_else(crate::i18n::no_home)?;
        voxbridge_fetch::install(
            place.dir(),
            self.file,
            |_| (self.url)(),
            Vec::new,
            progress,
            cancel,
            FetchLimits::DEFAULT,
        )?;
        place.drop_old();
        Ok(())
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

/// Fichier inchangé depuis la vérification : date et taille.
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = path.metadata().ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Un serveur lancé pour un modèle, à juger sur ce qu'il en fait.
#[derive(Clone)]
pub struct Trial {
    /// Le modèle : `name` de [`launch`].
    model: &'static str,
    server: PathBuf,
}

/// Serveurs qui voient la carte, mais n'ont pas su servir ce modèle depuis le
/// lancement de voxbridge : trop anciens pour lui, ou la carte prise un moment.
/// Dans le doute, ils passent derrière les autres sans être écartés.
static ASIDE: Mutex<Vec<(&'static str, PathBuf, Stamp)>> = Mutex::new(Vec::new());

impl Trial {
    pub fn new(model: &'static str, server: PathBuf) -> Self {
        Self { model, server }
    }

    pub fn is_aside(&self) -> bool {
        is_aside(Some(self.model), &self.server)
    }

    /// Le serveur a su servir le modèle (`well`), ou non.
    pub fn judged(&self, well: bool) {
        if self.is_aside() != well {
            return;
        }
        let mut aside = ASIDE.locked();
        aside.retain(|(model, server, _)| *model != self.model || *server != self.server);
        if !well && let Some(stamp) = stamp(&self.server) {
            aside.push((self.model, self.server.clone(), stamp));
        }
        drop(aside);
        gpu::checked();
    }

    /// Sorti avant d'avoir servi : en erreur ou planté, il est mis de côté ;
    /// arrêté du dehors (SIGHUP, SIGINT, SIGKILL, SIGTERM), il n'y est pour
    /// rien.
    pub fn exited(&self, status: ExitStatus) {
        if !status.success() && !matches!(status.signal(), Some(1 | 2 | 9 | 15)) {
            self.judged(false);
        }
    }

    /// Mis de côté, et un autre serveur, qui voit la carte et n'a pas échoué,
    /// prendrait sa place.
    pub fn has_successor(&self) -> bool {
        self.replaced_among(find_servers(self.model))
    }

    fn replaced_among(&self, servers: Vec<PathBuf>) -> bool {
        let next = servers.iter().find(|s| device_of(s, false).is_some());
        self.is_aside() && next.is_some_and(|server| !is_aside(Some(self.model), server))
    }
}

/// `server` n'a pas su servir `model` (aucun : l'un d'eux).
fn is_aside(model: Option<&str>, server: &Path) -> bool {
    let known = |stamp| {
        let aside = ASIDE.locked();
        aside.iter().any(|(of, path, s)| {
            model.is_none_or(|model| model == *of) && path == server && *s == stamp
        })
    };
    stamp(server).is_some_and(known)
}

/// `llama-server` dans l'ordre essayé pour `model` : ceux d'autres programmes
/// (une version CUDA y est plus rapide), celui de voxbridge, puis ceux mis de
/// côté.
fn find_servers(model: &str) -> Vec<PathBuf> {
    in_order(Some(model), all_servers())
}

fn in_order(model: Option<&str>, mut servers: Vec<PathBuf>) -> Vec<PathBuf> {
    servers.sort_by_key(|server| is_aside(model, server));
    servers
}

/// `llama-server` d'un autre programme, vu de l'interface.
pub enum Foreign {
    /// Le premier, dans l'ordre essayé, qui voit la carte NVIDIA.
    Usable(PathBuf),
    /// Le même, mais il n'a pas su servir un modèle ([`Trial`]) : celui de
    /// voxbridge serait pris avant lui.
    Aside(PathBuf),
    /// Vérification en cours (`--list-devices`, en arrière-plan).
    Checking(PathBuf),
    /// Aucun, ou aucun ne voit la carte NVIDIA.
    None,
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
    first_usable_now(in_order(None, foreign_servers()))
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
            Some((s, Seen::Device(Some(_)))) if *s == stamp => {
                let aside = is_aside(None, &server);
                return if aside {
                    Foreign::Aside(server)
                } else {
                    Foreign::Usable(server)
                };
            }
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
            gpu::checked();
        });
        return Foreign::Checking(server);
    }
    Foreign::None
}

fn all_servers() -> Vec<PathBuf> {
    foreign_servers().into_iter().chain(own_server()).collect()
}

/// Un `llama-server` voit la carte NVIDIA, en attendant la vérification si
/// besoin (jamais dans le fil de l'interface).
pub fn usable_server_exists() -> bool {
    all_servers().iter().any(|s| device_of(s, false).is_some())
}

/// La même question vue de l'interface, sans attendre : une vérification en
/// cours, lancée en arrière-plan, ne dit pas encore non.
pub fn usable_server_now() -> bool {
    !matches!(first_usable_now(all_servers()), Foreign::None)
}

/// Réponse de `llama-server --list-devices` attendue au plus : CUDA peut
/// mettre longtemps à démarrer la première fois.
const DEVICES_LIMIT: Duration = Duration::from_secs(60);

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

/// Modèles en chargement, qui n'ont pas fini de prendre leur mémoire sur la
/// carte : ce qu'elle aura de libre ensuite (Mio), par numéro.
static LOADING: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Mémoire promise à un modèle en chargement ; lâché quand il est prêt, ou
/// s'arrête.
pub struct Loading(u64);

impl Loading {
    /// Réserve `needed` Mio, s'ils sont libres une fois les autres modèles
    /// chargés. `nvidia-smi` est lu sous le verrou : deux lancements ne
    /// comptent pas la même mémoire.
    fn reserve(needed: u64) -> Result<Self, String> {
        let mut loading = LOADING.locked();
        let free = left_for_another(free_vram()?, &loading);
        if free < needed {
            return Err(no_room(needed));
        }
        Ok(Self::hold(&mut loading, free - needed))
    }

    /// Note que `needed` Mio vont être pris par un modèle chargé dans
    /// voxbridge même (Hibiki), pour les serveurs lancés entre-temps. Jamais
    /// refusé, `needed` compte large ; en second, ce qui expliquerait son
    /// échec. Rien si la carte ne se lit pas.
    pub fn note(needed: u64) -> Option<(Self, Option<String>)> {
        let mut loading = LOADING.locked();
        Some(Self::noted(&mut loading, free_vram().ok()?, needed))
    }

    /// Le même, d'une carte où `free` Mio sont libres.
    fn noted(loading: &mut Vec<(u64, u64)>, free: u64, needed: u64) -> (Self, Option<String>) {
        let free = left_for_another(free, loading);
        let short = (free < needed).then(|| no_room(needed));
        (Self::hold(loading, free.saturating_sub(needed)), short)
    }

    /// Note qu'il restera `left` Mio.
    fn hold(loading: &mut Vec<(u64, u64)>, left: u64) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        loading.push((id, left));
        Self(id)
    }
}

impl Drop for Loading {
    fn drop(&mut self) {
        LOADING.locked().retain(|(id, _)| *id != self.0);
    }
}

#[cfg(test)]
impl Loading {
    /// Réservation d'essai, qui ne prend rien aux autres.
    pub fn for_test() -> Self {
        Self::hold(&mut LOADING.locked(), u64::MAX)
    }

    /// Dit ensuite si elle est encore tenue.
    pub fn held(&self) -> impl Fn() -> bool + use<> {
        let id = self.0;
        move || LOADING.locked().iter().any(|(held, _)| *held == id)
    }
}

/// Ce qu'il faut, sans les chiffres de cette machine.
fn no_room(needed: u64) -> String {
    let needed = crate::i18n::size(needed * 1024 * 1024);
    tr!("assistant_local_server.not_enough_free_memory_on_the")
}

/// Mémoire libre pour un serveur de plus : celle de la carte maintenant, ou
/// ce qu'en laisseront ceux qui se chargent (la leur est peut-être déjà
/// prise en partie : elle n'est pas comptée deux fois).
fn left_for_another(free: u64, loading: &[(u64, u64)]) -> u64 {
    loading.iter().map(|(_, left)| *left).fold(free, u64::min)
}

/// Serveur lancé par [`launch`].
pub struct Launched {
    pub trial: Trial,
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
    name: &'static str,
    vram_needed: u64,
    purpose: &str,
    args: impl FnOnce(&str) -> Vec<std::ffi::OsString>,
) -> Result<Launched, String> {
    let servers = find_servers(name);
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
    let key = port::random_key().map_err(|e| e.to_string())?;
    let mut cmd = tied_to_caller(&server);
    let spawned = cmd
        .args(args(&device))
        // Pas en argument : `ps` les montre à tous.
        .env("LLAMA_API_KEY", &key)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn();
    match spawned {
        Ok(child) => Ok(Launched {
            trial: Trial::new(name, server),
            child,
            log,
            key,
            loading,
        }),
        Err(e) => {
            let server = server.display();
            Err(tr!("assistant_local_server.starting"))
        }
    }
}

/// `server`, qui meurt avec le fil appelant : `setpriv` pose le signal puis
/// exécute le serveur (même processus). SIGKILL, comme à l'arrêt ordinaire :
/// llama-server prend un verrou dans son gestionnaire de SIGTERM et peut s'y
/// bloquer, sa mémoire gardée sur la carte (vu une fois, le 2026-12-25).
fn tied_to_caller(server: &Path) -> Command {
    match programs("setpriv").into_iter().next() {
        Some(setpriv) => {
            let mut command = from_root(&setpriv);
            command.args(["--pdeathsig", "KILL", "--"]).arg(server);
            command
        }
        None => from_root(server),
    }
}

/// Journal du serveur lancé, `~/.local/state/voxbridge/<nom>.log`
/// (remplacé à chaque lancement).
fn log_path(name: &str) -> Option<PathBuf> {
    voxbridge_paths::state_file(format!("{name}.log"))
}

/// Dernière ligne du journal d'un serveur lancé par [`launch`] : la cause de
/// son arrêt.
pub fn last_log_line(path: Option<&Path>) -> Option<String> {
    let text = std::fs::read_to_string(path?).ok()?;
    let line = text.lines().rev().find(|l| !l.trim().is_empty())?;
    Some(line.trim().chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::assistant::local_server;
    use crate::subtitles::local_translation as hy_mt3;

    /// Une autre version prend un autre dossier (`voxbridge_fetch::Place`).
    #[test]
    fn each_version_has_its_own_folder() {
        let release = version();
        assert!(release.starts_with('b'));
        assert_eq!(OWN_SERVER, format!("llama.cpp/{release}-vulkan"));
        assert!(SERVER_URL.contains(&format!("/{release}/")));
        let folder = |release: &str| version_of(&format!("{release}-vulkan")).unwrap();
        assert_eq!(folder(release).0, format!("llama.cpp {release}"));
        assert!(folder("b9999").1 < folder(release).1);
        let pinned = [local_server::GGUF, hy_mt3::GGUF].map(|m| (m.folder, &m.file[0].2[..8]));
        assert_eq!(pinned, [("d3-mini", "ab3d4378"), ("hy-mt3", "bae6e591")]);
    }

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
        // Hibiki, chargé dans voxbridge même, compte aussi ; jamais refusé, il
        // dit seulement que la place manquait.
        let mut loading = Vec::new();
        let (_first, short) = Loading::noted(&mut loading, 6000, 3500);
        assert_eq!((short, left_for_another(6000, &loading)), (None, 2500));
        let (_second, short) = Loading::noted(&mut loading, 6000, 3500);
        assert!(short.is_some() && left_for_another(6000, &loading) == 0);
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

    /// Même sourd à SIGTERM, un serveur ne survit pas au fil qui l'a lancé.
    #[test]
    fn a_server_dies_with_its_thread() {
        if programs("setpriv").is_empty() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("voxbridge-lié-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = dir.join("llama-server");
        std::fs::write(&server, "#!/bin/sh\ntrap '' TERM\necho\nexec sleep 20\n").unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = || {
            let mut child = tied_to_caller(&server)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // Le signal est ignoré à partir de là.
            let mut line = [0];
            child.stdout.take().unwrap().read_exact(&mut line).unwrap();
            child
        };
        let mut child = std::thread::scope(|s| s.spawn(start).join().unwrap());
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(started.elapsed() < Duration::from_secs(5), "toujours là");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_dir_all(dir).unwrap();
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

    /// Un serveur qui voit la carte, mais n'a pas su servir un modèle, passe
    /// derrière les autres pour lui seul ; seul, il est encore essayé.
    #[test]
    fn a_server_that_failed_a_model_comes_after_the_others() {
        let dir = std::env::temp_dir().join(format!("voxbridge-côté-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let card = "  CUDA0: NVIDIA GeForce\\n";
        let (first, _) = fake_server(&dir, "ancien", card);
        let (second, _) = fake_server(&dir, "suivant", card);
        let (blind, _) = fake_server(&dir, "aveugle", "  CPU: processeur\\n");
        for server in [&first, &second, &blind] {
            device_of(server, false);
        }
        let both = || vec![first.clone(), second.clone()];
        let order = |model| in_order(Some(model), both());
        let shown = |servers| match first_usable_now(servers) {
            Foreign::Usable(_) => "sert",
            Foreign::Aside(_) => "a échoué",
            Foreign::Checking(_) | Foreign::None => "rien",
        };
        let trial = Trial::new("essai-a", first.clone());
        let code = |code: i32| ExitStatus::from_raw(code << 8);
        // Sorti sans erreur, ou arrêté du dehors : rien ne change.
        for status in [code(0), ExitStatus::from_raw(9), ExitStatus::from_raw(15)] {
            trial.exited(status);
            assert_eq!(order("essai-a"), both());
        }
        assert!(!trial.replaced_among(order("essai-a")));
        assert_eq!(shown(both()), "sert");
        for status in [code(1), ExitStatus::from_raw(6)] {
            trial.exited(status);
            assert_eq!(order("essai-a"), [second.clone(), first.clone()]);
            assert_eq!(order("essai-b"), both());
            assert_eq!(shown(both()), "a échoué");
            assert_eq!(shown(in_order(None, both())), "sert");
            // Un autre prend sa place, s'il voit la carte.
            assert!(trial.replaced_among(order("essai-a")));
            assert!(!trial.replaced_among(vec![blind.clone(), first.clone()]));
            // Il a servi un autre modèle, puis celui-ci.
            Trial::new("essai-b", first.clone()).judged(true);
            assert_eq!(shown(both()), "a échoué");
            trial.judged(true);
            assert_eq!(order("essai-a"), both());
        }
        // Les deux ont échoué : le premier est encore essayé, sans fin non plus.
        trial.judged(false);
        let other = Trial::new("essai-a", second.clone());
        other.judged(false);
        assert_eq!(order("essai-a"), both());
        assert!(!trial.replaced_among(both()) && !other.replaced_among(both()));
        // Mis à jour, il n'est plus celui qui a échoué.
        std::fs::write(&first, "#!/bin/sh\n").unwrap();
        assert!(!trial.is_aside() && other.is_aside());
        std::fs::remove_dir_all(&dir).unwrap();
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
}
