//! Enchaînements enregistrés : `workflows.toml`, à côté des réglages. Un
//! fichier illisible, ou d'une version plus récente, n'est jamais réécrit.

use std::path::PathBuf;

use voxbridge_core::workflow::Workflows;

use crate::i18n::tr;

const NAME: &str = "workflows.toml";

/// Les enchaînements lus, et pourquoi rien ne doit s'écrire, le cas échéant.
#[derive(Debug, Default)]
pub(crate) struct Store {
    pub workflows: Workflows,
    pub read_only: Option<String>,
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
        read_only: Some(tr(
            format!("{NAME} illisible ({why}) : laissé tel quel, rien ne s'y enregistre"),
            format!("{NAME} unreadable ({why}): left as is, nothing is saved to it"),
            format!("无法读取 {NAME}（{why}）：保持原样，不会向其中保存"),
        )),
    };
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
        Err(e) => failed(crate::i18n::io_reason(&e)),
        Ok(text) => match Workflows::from_text(&text) {
            Ok(workflows) => Store {
                read_only: workflows.newer().then(|| {
                    tr(
                        "Workflows écrits par une version plus récente de voxbridge : rien ne \
                         s'enregistre.",
                        "Workflows written by a newer version of voxbridge: nothing is saved.",
                        "工作流由较新版本的 voxbridge 写入：不会保存任何更改。",
                    )
                    .to_owned()
                }),
                workflows,
            },
            Err(why) => failed(why),
        },
    }
}
