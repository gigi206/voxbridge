//! Enchaînements enregistrés : `workflows.toml`, à côté des réglages. Un
//! fichier illisible, ou d'une version plus récente, n'est jamais réécrit.

use std::path::PathBuf;

use voxbridge_core::workflow::Workflows;
use voxbridge_paths::write_atomic;

use crate::files::file_error;
use crate::i18n::tr;

const NAME: &str = "workflows.toml";

/// Les enchaînements lus, et pourquoi rien ne doit s'écrire, le cas échéant.
#[derive(Debug, Default)]
pub(crate) struct Store {
    pub workflows: Workflows,
    pub read_only: Option<String>,
}

impl Store {
    /// Écrit le fichier ; rien quand il ne doit pas l'être.
    pub(crate) fn save(&self) -> Result<(), String> {
        if self.read_only.is_some() {
            return Ok(());
        }
        let path =
            path().ok_or_else(|| tr!("workflow_store.no_configuration_folder").to_owned())?;
        let text = self.workflows.to_text()?;
        write_atomic(&path, text.as_bytes()).map_err(|e| file_error(&path, &e))
    }
}

fn path() -> Option<PathBuf> {
    Some(crate::settings::settings_path()?.with_file_name(NAME))
}

pub(crate) fn load() -> Store {
    let Some(path) = path() else {
        return Store::default();
    };
    let failed = |why: String| Store {
        workflows: Workflows::default(),
        read_only: Some(tr!("workflow_store.unreadable_left_as_is_nothing_is")),
    };
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
        Err(e) => failed(crate::i18n::io_reason(&e)),
        Ok(text) => match Workflows::from_text(&text) {
            Ok(workflows) => Store {
                read_only: workflows
                    .newer()
                    .then(|| tr!("workflow_store.workflows_written_by_a_newer_version").to_owned()),
                workflows,
            },
            Err(why) => failed(why),
        },
    }
}
