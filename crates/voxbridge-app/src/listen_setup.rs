//! Ce que les écoutes (dictée, sous-titres, flux entrant, terminal) partagent :
//! le dossier d'un modèle local et la langue annoncée à un moteur.

use std::path::PathBuf;

use voxbridge_core::config::{Lang, LocalAsr};
use voxbridge_sherpa::asr::AsrModel;

use crate::i18n::{self, tr};

/// Dossier du modèle, ou le message qui dit de le télécharger.
pub(crate) fn installed(model: AsrModel) -> Result<PathBuf, String> {
    model
        .local_dir()
        .ok_or_else(|| i18n::to_download(i18n::asr_model(model)))
}

/// Code de `lang` pour ce moteur, ou pourquoi il ne peut pas la transcrire.
pub(crate) fn language(kind: LocalAsr, lang: &Lang) -> Result<String, String> {
    kind.language(lang).ok_or_else(|| {
        let name = kind.name();
        if lang.is_auto() {
            tr!("dictation_local.doesnt_detect_the_language_pick_one")
        } else {
            tr!("dictation_local.doesnt_know_the_chosen_language")
        }
    })
}

/// Langues annoncées à Gemini : aucune pour la détection automatique.
pub(crate) fn gemini_languages(lang: &Lang) -> Vec<String> {
    if lang.is_auto() {
        Vec::new()
    } else {
        vec![lang.as_str().to_owned()]
    }
}
