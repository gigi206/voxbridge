//! Ce que `nvidia-smi` dit de la carte NVIDIA et de son pilote, et s'ils
//! peuvent exécuter le code compilé pour une carte.

/// Mémoire graphique (Mio) d'après `nvidia-smi --query-gpu=memory.free`
/// (ou `memory.total`) `--format=csv,noheader,nounits` : la plus grande des
/// cartes.
pub fn vram_mib(out: &str) -> Option<u64> {
    out.lines().filter_map(|l| l.trim().parse().ok()).max()
}

/// Génération d'une carte (`8.6` : majeure, mineure) d'après
/// `--query-gpu=compute_cap`, dans le même format : la plus récente des cartes.
pub fn compute_cap(out: &str) -> Option<(u32, u32)> {
    out.lines().filter_map(major_minor).max()
}

/// Version de CUDA que le pilote accepte (`CUDA Version : 13.0`) d'après
/// `nvidia-smi -q`.
pub fn driver_cuda(out: &str) -> Option<(u32, u32)> {
    let mut lines = out.lines().filter_map(|l| l.split_once(':'));
    let (_, version) = lines.find(|(name, _)| name.trim() == "CUDA Version")?;
    major_minor(version)
}

/// `12.4.127` ou `12.4` : (12, 4).
pub fn major_minor(version: &str) -> Option<(u32, u32)> {
    let mut numbers = version.trim().split('.').map(|n| n.parse().ok());
    Some((numbers.next()??, numbers.next()??))
}

/// Le code compilé pour la génération `built` (`CUDA_COMPUTE_CAP` : `86`,
/// `120`…) tourne sur une carte de génération `card` : la même, ou une plus
/// récente. Une génération illisible ne refuse rien.
pub fn code_runs_on(built: &str, card: (u32, u32)) -> bool {
    built
        .parse::<u32>()
        .ok()
        .is_none_or(|b| card >= (b / 10, b % 10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_of_the_biggest_card() {
        assert_eq!(vram_mib("146\n"), Some(146));
        assert_eq!(vram_mib("146\n3900\n"), Some(3900));
        assert_eq!(vram_mib("No devices were found\n"), None);
    }

    #[test]
    fn generation_of_the_newest_card() {
        assert_eq!(compute_cap("8.6\n"), Some((8, 6)));
        assert_eq!(compute_cap("7.5\n8.9\n"), Some((8, 9)));
        assert_eq!(compute_cap("12.0\n8.6\n"), Some((12, 0)));
        assert_eq!(compute_cap("[N/A]\n"), None);
        assert_eq!(compute_cap("No devices were found\n"), None);
    }

    #[test]
    fn cuda_version_of_the_driver() {
        let log = |version: &str| {
            format!(
                "\n==============NVSMI LOG==============\n\n\
                 Timestamp                 : Sat Dec 26 23:38:08 2026\n\
                 Driver Version            : 580.196.07\n\
                 CUDA Version              : {version}\n\n\
                 Attached GPUs             : 1\n"
            )
        };
        assert_eq!(driver_cuda(&log("13.0")), Some((13, 0)));
        assert_eq!(driver_cuda(&log("12.2")), Some((12, 2)));
        assert_eq!(driver_cuda(&log("N/A")), None);
        assert_eq!(driver_cuda("NVIDIA-SMI has failed\n"), None);
    }

    #[test]
    fn version_cut_to_its_first_two_numbers() {
        assert_eq!(major_minor("12.4.127"), Some((12, 4)));
        assert_eq!(major_minor(" 13.0\n"), Some((13, 0)));
        for bad in ["", "13", "12.x"] {
            assert_eq!(major_minor(bad), None, "{bad}");
        }
    }

    #[test]
    fn code_runs_on_its_generation_and_newer_ones() {
        for card in [(8, 6), (8, 9), (9, 0), (12, 0)] {
            assert!(code_runs_on("86", card), "{card:?}");
        }
        for card in [(7, 5), (8, 0)] {
            assert!(!code_runs_on("86", card), "{card:?}");
        }
        assert!(!code_runs_on("120", (8, 9)));
        assert!(code_runs_on("", (7, 5)));
    }
}
