//! d3-mini servi sur cette machine par `llama-server` (llama.cpp) pour le tri
//! de l'assistant : voxbridge le lance avec l'assistant quand rien ne répond
//! à son adresse. Réglages mesurés, ceux du garde d'opencode : 32 couches sur
//! la carte, micro-lot de 512 jetons (les répliques du tri en font au plus
//! 247), 3 604 Mio de mémoire graphique, 0,15 s par réplique. Sur le
//! processeur seul : 2,1 à 2,4 s par réplique (médianes mesurées), au-delà
//! des 2 s du tri et 8 cœurs pris à côté de la reconnaissance vocale ; jamais
//! lancé ainsi.

use std::ffi::OsString;
use std::path::Path;

use crate::config::{DecisionEndpoint, TriageProtocol};
use crate::offers::LOCAL_DECISION_MODEL;

/// Fichier du modèle (dépôt `ggml-org/vllm-d3-mini-GGUF`, version du
/// 2026-10-19), sa taille et son SHA-256. La version du 2026-10-12 a les
/// mêmes poids (vérifié octet par octet) sans la normalisation NFC du
/// tokenizer, et 32 octets de moins.
pub const GGUF_NAME: &str = "vllm-d3-mini-Q4_K_M.gguf";
pub const GGUF_SIZE: u64 = 3_707_523_552;
pub const GGUF_SHA256: &str = "ab3d4378c268f7f3238a63607af40c0cb516e4482278b01c2f48e9d0698ce522";
const GGUF_REVISION: &str = "e7230e2309c186c80182fbeed6fef70680b20c64";
/// Tailles des versions publiées : un fichier d'un autre programme à l'une
/// d'elles est réutilisé tel quel.
pub const KNOWN_GGUF_SIZES: [u64; 2] = [GGUF_SIZE, 3_707_523_520];

/// Adresse de téléchargement, à la version épinglée.
pub fn gguf_url() -> String {
    format!("https://huggingface.co/ggml-org/vllm-d3-mini-GGUF/resolve/{GGUF_REVISION}/{GGUF_NAME}")
}

/// Mémoire graphique libre exigée avant le lancement (Mio) : 3 604 mesurés,
/// plus une marge.
pub const VRAM_NEEDED_MIB: u64 = 3_670;

/// Port du serveur que voxbridge peut lancer pour ce serveur du tri : d3-mini
/// en System One, sans service, à `http://127.0.0.1:<port>/v1` (ou
/// `localhost`).
pub fn managed_port(ep: &DecisionEndpoint) -> Option<u16> {
    if ep.service.is_some()
        || ep.protocol != TriageProtocol::SystemOne
        || ep.model.trim() != LOCAL_DECISION_MODEL
    {
        return None;
    }
    let rest = ep.base_url.trim().strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/')?;
    if path.trim_end_matches('/') != "v1" {
        return None;
    }
    let (host, port) = authority.split_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost") {
        return None;
    }
    port.parse().ok().filter(|&p| p != 0)
}

/// Arguments de `llama-server` : ceux du garde d'opencode, sur la carte
/// `device` (`CUDA0`, `Vulkan1`…).
pub fn server_args(gguf: &Path, port: u16, device: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-m".into(), gguf.into(), "--device".into(), device.into()];
    for a in [
        "--alias",
        LOCAL_DECISION_MODEL,
        "--host",
        "127.0.0.1",
        "--port",
        &port.to_string(),
        "-c",
        "8192",
        "-ub",
        "512",
        "-np",
        "1",
        "-ngl",
        "32",
        "--no-webui",
    ] {
        args.push(a.into());
    }
    args
}

/// Mémoire graphique (Mio) d'après `nvidia-smi --query-gpu=memory.free`
/// (ou `memory.total`) `--format=csv,noheader,nounits` : la plus grande des
/// cartes.
pub fn vram_mib(out: &str) -> Option<u64> {
    out.lines().filter_map(|l| l.trim().parse().ok()).max()
}

/// Carte NVIDIA vue par `llama-server --list-devices` (`CUDA0`, `Vulkan1`…) :
/// celle dont `nvidia-smi` donne la mémoire libre. Avec Vulkan, la puce
/// graphique du processeur est aussi listée (mesurée : 2,8 s par réplique,
/// plus lente que le processeur seul) ; la version pour le processeur seul
/// n'en liste aucune.
pub fn gpu_device(list_devices: &str) -> Option<String> {
    list_devices.lines().find_map(|l| {
        let (id, description) = l.trim().split_once(':')?;
        let gpu = id.starts_with("CUDA") || id.starts_with("Vulkan");
        (gpu && description.contains("NVIDIA")).then(|| id.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(url: &str) -> DecisionEndpoint {
        DecisionEndpoint {
            protocol: TriageProtocol::SystemOne,
            base_url: url.into(),
            model: "d3-mini".into(),
            threshold: 30,
            service: None,
            keyless: false,
        }
    }

    #[test]
    fn only_d3_mini_on_a_local_address_is_managed() {
        assert_eq!(managed_port(&ep("http://127.0.0.1:8899/v1")), Some(8899));
        assert_eq!(managed_port(&ep(" http://localhost:8898/v1/ ")), Some(8898));
        // Port implicite, autre chemin, autre hôte, https : pas lancé.
        assert_eq!(managed_port(&ep("http://127.0.0.1/v1")), None);
        assert_eq!(managed_port(&ep("http://127.0.0.1:8899/api")), None);
        assert_eq!(managed_port(&ep("http://192.168.1.5:8899/v1")), None);
        assert_eq!(managed_port(&ep("https://127.0.0.1:8899/v1")), None);
        let mut other = ep("http://127.0.0.1:8899/v1");
        other.model = "d3-edge".into();
        assert_eq!(managed_port(&other), None);
        let mut chat = ep("http://127.0.0.1:8899/v1");
        chat.protocol = TriageProtocol::Chat;
        assert_eq!(managed_port(&chat), None);
        let mut service = ep("http://127.0.0.1:8899/v1");
        service.service = Some("maison".into());
        assert_eq!(managed_port(&service), None);
    }

    #[test]
    fn the_server_runs_like_the_opencode_guard() {
        let args: Vec<String> = server_args(Path::new("/m/d3.gguf"), 8899, "Vulkan1")
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        assert_eq!(
            args.join(" "),
            "-m /m/d3.gguf --device Vulkan1 --alias d3-mini --host 127.0.0.1 --port 8899 -c 8192 \
             -ub 512 -np 1 -ngl 32 --no-webui"
        );
        assert!(gguf_url().ends_with(
            "/resolve/e7230e2309c186c80182fbeed6fef70680b20c64/vllm-d3-mini-Q4_K_M.gguf"
        ));
    }

    #[test]
    fn free_memory_and_devices_are_read() {
        assert_eq!(vram_mib("146\n"), Some(146));
        assert_eq!(vram_mib("146\n3900\n"), Some(3900));
        assert_eq!(vram_mib("No devices were found\n"), None);
        assert_eq!(
            gpu_device(
                "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3050 Ti Laptop GPU (3770 MiB, 58 MiB free)\n"
            )
            .as_deref(),
            Some("CUDA0")
        );
        // Vulkan : la puce du processeur est listée d'abord.
        assert_eq!(
            gpu_device(
                "Available devices:\n  Vulkan0: Intel(R) UHD Graphics (TGL GT1) (47056 MiB, 18445 MiB free)\n  \
                 Vulkan1: NVIDIA GeForce RTX 3050 Ti Laptop GPU (4096 MiB, 149 MiB free)\n"
            )
            .as_deref(),
            Some("Vulkan1")
        );
        assert_eq!(gpu_device("Available devices:\n  (none)\n"), None);
        assert_eq!(
            gpu_device("Available devices:\n  Vulkan0: Intel(R) UHD Graphics (47056 MiB)\n"),
            None
        );
    }
}
