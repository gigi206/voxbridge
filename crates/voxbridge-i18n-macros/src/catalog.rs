//! Les catalogues, `voxbridge-i18n/lang/` : pour chaque langue, `<code>.toml`
//! (sa description `[meta]`, puis ses textes, une table par page) et
//! `<code>.langues.toml` (les noms des langues de parole). Ajouter une langue,
//! c'est ajouter ces deux fichiers. L'anglais est la référence : ses repères
//! et ses variables s'imposent aux autres.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

pub const REFERENCE: &str = "en";
const NAMES_SUFFIX: &str = ".langues.toml";

#[derive(Debug)]
pub struct Language {
    /// Étiquette : « es », « pt »…
    pub code: String,
    /// Son nom dans cette langue.
    pub name: String,
    /// Place dans la liste des Réglages.
    pub rank: i64,
    /// Séparateur décimal.
    pub decimal: String,
    /// Police d'Asie de l'Est : face de la collection et langue pour
    /// fontconfig.
    pub cjk: Option<(u32, String)>,
    /// « page.nom » → texte.
    pub texts: BTreeMap<String, String>,
    /// Code d'une langue de parole → son nom.
    pub languages: BTreeMap<String, String>,
    /// Ceux qui se nomment autrement dans la liste de la traduction.
    pub translated: BTreeMap<String, String>,
    /// Ordre des listes « translated » et « spoken » ; absent : alphabétique.
    pub orders: BTreeMap<String, Vec<String>>,
}

impl Language {
    /// Variante de `Ui` : « es » → « Es ».
    pub fn variant(&self) -> String {
        let mut letters = self.code.chars();
        letters
            .next()
            .map(|first| first.to_ascii_uppercase().to_string() + letters.as_str())
            .unwrap_or_default()
    }
}

pub fn folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../voxbridge-i18n/lang")
}

/// Toutes les langues, dans l'ordre de la liste ; relues seulement quand un
/// fichier change (un serveur de macros d'éditeur reste en vie d'une
/// compilation à l'autre).
pub fn load() -> Result<Arc<Vec<Language>>, String> {
    static READ: Mutex<Option<(Stamp, Arc<Vec<Language>>)>> = Mutex::new(None);
    let folder = folder();
    let stamp = stamp(&folder)?;
    let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, languages)) = read.as_ref()
        && *at == stamp
    {
        return Ok(languages.clone());
    }
    let languages = Arc::new(read_all(&folder)?);
    *read = Some((stamp, languages.clone()));
    Ok(languages)
}

/// Nombre de fichiers et date du plus récent.
type Stamp = (usize, Option<SystemTime>);

fn files(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let cannot = |e: std::io::Error| format!("{} : {e}", folder.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(cannot)? {
        let path = entry.map_err(cannot)?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

fn stamp(folder: &Path) -> Result<Stamp, String> {
    let files = files(folder)?;
    let latest = files
        .iter()
        .filter_map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
        .max();
    Ok((files.len(), latest))
}

fn read_all(folder: &Path) -> Result<Vec<Language>, String> {
    let read = |path: &Path| {
        std::fs::read_to_string(path).map_err(|e| format!("{} : {e}", path.display()))
    };
    let mut languages = Vec::new();
    for path in files(folder)? {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.ends_with(NAMES_SUFFIX) {
            continue;
        }
        let code = name.trim_end_matches(".toml");
        let names = folder.join(format!("{code}{NAMES_SUFFIX}"));
        let language =
            parse(code, &read(&path)?, &read(&names)?).map_err(|e| format!("lang/{name} : {e}"))?;
        languages.push(language);
    }
    if !languages.iter().any(|l| l.code == REFERENCE) {
        return Err(format!("lang/{REFERENCE}.toml manque"));
    }
    languages.sort_by(|a, b| (a.rank, &a.code).cmp(&(b.rank, &b.code)));
    Ok(languages)
}

/// Écrits aussi dans les fichiers : une espace ordinaire, celle du clavier de
/// qui y cherche « Moi : ».
fn written_in_files(key: &str) -> bool {
    matches!(key, "i18n.colon" | "gui_assistant.quoted_tail") || key.starts_with("core_minutes.")
}

/// Un texte français, ses espaces devant « : ; ? ! » et dans les guillemets
/// rendues insécables : la ligne ne passe pas à la suivante là.
fn glued(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let stuck = c == ' '
            && (out.ends_with('«')
                || chars
                    .peek()
                    .is_some_and(|next| matches!(next, ':' | ';' | '?' | '!' | '»')));
        out.push(if stuck { '\u{a0}' } else { c });
    }
    out
}

pub fn parse(code: &str, texts: &str, names: &str) -> Result<Language, String> {
    let table = |text: &str| -> Result<toml::Table, String> {
        text.parse().map_err(|e: toml::de::Error| e.to_string())
    };
    let string = |value: &toml::Value, what: &str| {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{what} : une chaîne est attendue"))
    };
    let section = |value: toml::Value, what: &str| match value {
        toml::Value::Table(table) => Ok(table),
        _ => Err(format!("[{what}] : une table est attendue")),
    };
    let mut texts = table(texts)?;
    let meta = section(texts.remove("meta").ok_or("[meta] manque")?, "meta")?;
    let get = |key: &str| meta.get(key).ok_or_else(|| format!("[meta] {key} manque"));
    let cjk = match (meta.get("cjk_face"), meta.get("fontconfig")) {
        (None, None) => None,
        (Some(face), Some(language)) => Some((
            face.as_integer()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or("[meta] cjk_face : un rang est attendu")?,
            string(language, "[meta] fontconfig")?,
        )),
        _ => return Err("[meta] : cjk_face et fontconfig vont ensemble".into()),
    };
    let mut language = Language {
        code: code.to_owned(),
        name: string(get("name")?, "[meta] name")?,
        rank: get("rank")?
            .as_integer()
            .ok_or("[meta] rank : un nombre est attendu")?,
        decimal: string(get("decimal")?, "[meta] decimal")?,
        cjk,
        texts: BTreeMap::new(),
        languages: BTreeMap::new(),
        translated: BTreeMap::new(),
        orders: BTreeMap::new(),
    };
    for (page, entries) in texts {
        for (name, text) in section(entries, &page)? {
            let key = format!("{page}.{name}");
            let text = string(&text, &key)?;
            let text = if code == "fr" && !written_in_files(&key) {
                glued(&text)
            } else {
                text
            };
            language.texts.insert(key, text);
        }
    }
    let mut names = table(names)?;
    let listed = |value: toml::Value, what: &str| {
        section(value, what)?
            .into_iter()
            .map(|(code, name)| Ok((code.clone(), string(&name, &code)?)))
            .collect::<Result<BTreeMap<_, _>, String>>()
    };
    language.languages = listed(
        names.remove("languages").ok_or("[languages] manque")?,
        "languages",
    )?;
    if let Some(translated) = names.remove("translated") {
        language.translated = listed(translated, "translated")?;
    }
    if let Some(orders) = names.remove("order") {
        for (list, codes) in section(orders, "order")? {
            let codes = codes
                .as_array()
                .ok_or_else(|| format!("[order] {list} : une liste est attendue"))?
                .iter()
                .map(|c| string(c, &list))
                .collect::<Result<_, _>>()?;
            language.orders.insert(list, codes);
        }
    }
    Ok(language)
}
