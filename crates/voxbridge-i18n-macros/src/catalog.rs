//! Les fichiers de traduction, `voxbridge-i18n/lang/<code>.toml` : une entrée
//! `[[t]]` par texte, avec `fr`, `en` (la clé) et la traduction sous le code de
//! la langue.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// Langues lues dans `lang/` : (variante de `Ui`, code du fichier).
pub const EXTRA: &[(&str, &str)] = &[];

/// Traductions d'une langue, par (français, anglais).
pub type Catalog = HashMap<(String, String), String>;

pub fn path(code: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../voxbridge-i18n/lang")
        .join(format!("{code}.toml"))
}

/// Catalogues déjà lus, avec la date de leur fichier.
type Read = HashMap<&'static str, (SystemTime, Arc<Catalog>)>;

/// Le catalogue d'une langue, relu seulement quand son fichier change (un
/// serveur de macros d'éditeur reste en vie d'une compilation à l'autre).
pub fn load(code: &'static str) -> Result<Arc<Catalog>, String> {
    static READ: Mutex<Option<Read>> = Mutex::new(None);
    let path = path(code);
    let cannot = |e: &dyn std::fmt::Display| format!("{} : {e}", path.display());
    let changed = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .map_err(|e| cannot(&e))?;
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    let read = read.get_or_insert_default();
    if let Some((at, catalog)) = read.get(code)
        && *at == changed
    {
        return Ok(catalog.clone());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| cannot(&e))?;
    let catalog = Arc::new(parse(code, &text).map_err(|e| cannot(&e))?);
    read.insert(code, (changed, catalog.clone()));
    Ok(catalog)
}

pub fn parse(code: &str, text: &str) -> Result<Catalog, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let entries = match table.get("t") {
        Some(toml::Value::Array(entries)) => entries.as_slice(),
        None => &[],
        Some(_) => return Err("« t » doit être une liste d'entrées [[t]]".into()),
    };
    let mut catalog = Catalog::new();
    for entry in entries {
        let field = |name: &str| {
            entry
                .get(name)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("entrée sans « {name} » : {entry}"))
        };
        let key = (field("fr")?, field("en")?);
        if catalog.insert(key.clone(), field(code)?).is_some() {
            return Err(format!("entrée en double : {key:?}"));
        }
    }
    Ok(catalog)
}
