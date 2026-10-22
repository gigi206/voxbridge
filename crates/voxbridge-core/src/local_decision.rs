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

/// Fichier du modèle (dépôt `ggml-org/vllm-d3-mini-GGUF`) et sa taille.
pub const GGUF_NAME: &str = "vllm-d3-mini-Q4_K_M.gguf";
pub const GGUF_SIZE: u64 = 3_707_523_552;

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

/// Arguments de `llama-server` : ceux du garde d'opencode.
pub fn server_args(gguf: &Path, port: u16) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-m".into(), gguf.into()];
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

/// Mémoire graphique libre (Mio), d'après
/// `nvidia-smi --query-gpu=memory.free --format=csv,noheader,nounits` : la
/// plus grande des cartes.
pub fn free_vram_mib(out: &str) -> Option<u64> {
    out.lines().filter_map(|l| l.trim().parse().ok()).max()
}

/// `llama-server --list-devices` cite une carte graphique (version CUDA ou
/// Vulkan, pas celle du processeur seul).
pub fn has_gpu_device(list_devices: &str) -> bool {
    list_devices.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("CUDA") || l.starts_with("Vulkan")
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
        let args: Vec<String> = server_args(Path::new("/m/d3.gguf"), 8899)
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect();
        assert_eq!(
            args.join(" "),
            "-m /m/d3.gguf --alias d3-mini --host 127.0.0.1 --port 8899 -c 8192 -ub 512 \
             -np 1 -ngl 32 --no-webui"
        );
    }

    #[test]
    fn free_memory_and_devices_are_read() {
        assert_eq!(free_vram_mib("146\n"), Some(146));
        assert_eq!(free_vram_mib("146\n3900\n"), Some(3900));
        assert_eq!(free_vram_mib("No devices were found\n"), None);
        assert!(has_gpu_device(
            "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3050 Ti Laptop GPU (3770 MiB, 58 MiB free)\n"
        ));
        assert!(!has_gpu_device("Available devices:\n"));
    }
}
