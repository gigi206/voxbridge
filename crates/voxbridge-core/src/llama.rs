//! Arguments communs des `llama-server` que voxbridge lance.

use std::ffi::OsString;
use std::path::Path;

/// Le modèle `gguf` sur la carte `device`, sous le nom `alias`, écouté sur
/// cette machine seulement ; `settings` : ses réglages de contexte, de places
/// et de couches.
pub(crate) fn server_args(
    gguf: &Path,
    port: u16,
    device: &str,
    alias: &str,
    settings: &[&str],
) -> Vec<OsString> {
    let port = port.to_string();
    let mut args: Vec<OsString> = vec!["-m".into(), gguf.into()];
    let named = ["--device", device, "--alias", alias];
    let here = ["--host", "127.0.0.1", "--port", &port];
    let all = named.iter().chain(&here).chain(settings);
    args.extend(all.chain(&["--no-webui"]).map(OsString::from));
    args
}
