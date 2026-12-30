//! Les langues proposées (leurs codes) et leur nom dans la langue de
//! l'interface. L'API ne publie pas la liste de la traduction (ni
//! `models.get` ni son schéma, vérifié le 2026-12-16) : elle est recopiée de
//! <https://aistudio.google.com/docs/live-api/live-translate>.
//!
//! Les noms sont dans les catalogues de `voxbridge-i18n/lang/`.

use voxbridge_core::config::Lang;
use voxbridge_core::text::capitalized;

use crate::i18n::{self, Ui, spoken_name, translated_name};

/// Langues de la traduction (codes BCP-47). Chinois et portugais sans
/// variante (`zh`, `pt`) n'y sont pas : le résultat dépend du modèle (essai
/// du 2026-12-16 : `zh` simplifié avec Gemini 3.5, traditionnel avec
/// Gemini 4).
pub(crate) const LANGUAGES: &[&str] = &[
    "af", "ak", "sq", "de", "am", "en", "ar", "hy", "az", "eu", "bn", "be", "my", "bg", "ca",
    "zh-Hans", "zh-Hant", "si", "ko", "hr", "da", "es", "et", "fil", "fi", "fr", "gl", "ka", "el",
    "gu", "ha", "he", "hi", "hu", "id", "is", "it", "ja", "jv", "kn", "kk", "km", "rw", "lo", "lv",
    "lt", "mk", "ms", "ml", "mr", "mn", "nl", "ne", "no", "ur", "uz", "pa", "fa", "pl", "pt-BR",
    "pt-PT", "ro", "ru", "sr", "sd", "sk", "sl", "su", "sv", "sw", "ta", "cs", "te", "th", "tr",
    "uk", "vi", "zu",
];
/// Langues parlées : codes de la transcription en direct de Gemini, d'après
/// <https://aistudio.google.com/docs/live-api/live-transcribe> (la même liste
/// que Gemini 3.5 Transcribe). `es-ES` n'est que dans ses exemples, mais marche
/// (essayé le 2026-12-17).
pub(crate) const SPEECH: &[&str] = &[
    "af-ZA",
    "de-DE",
    "am-ET",
    "en-US",
    "en-IN",
    "en-GB",
    "ar-EG",
    "hy-AM",
    "rup-BG",
    "as-IN",
    "az-AZ",
    "bn-BD",
    "bn-IN",
    "be-BY",
    "my-MM",
    "bs-BA",
    "bg-BG",
    "yue-Hant-HK",
    "kea-CV",
    "ca-ES",
    "ceb",
    "cmn-Hans-CN",
    "ko-KR",
    "hr-HR",
    "da-DK",
    "es-419",
    "es-ES",
    "es-US",
    "et-EE",
    "fil-PH",
    "fi-FI",
    "fr-FR",
    "gl-ES",
    "ka-GE",
    "el-GR",
    "gu-IN",
    "ha-NG",
    "he-IL",
    "hi-IN",
    "hu-HU",
    "id-ID",
    "is-IS",
    "it-IT",
    "ja-JP",
    "jv-ID",
    "kn-IN",
    "kk-KZ",
    "km-KH",
    "ky-KG",
    "lv-LV",
    "ln-CD",
    "lt-LT",
    "mk-MK",
    "ms-MY",
    "ml-IN",
    "mt-MT",
    "mr-IN",
    "mn-MN",
    "nl-NL",
    "ne-NP",
    "nb-NO",
    "or-IN",
    "uz-UZ",
    "pa-IN",
    "pa-Guru-IN",
    "fa-IR",
    "pl-PL",
    "pt-BR",
    "pt-PT",
    "ro-RO",
    "ru-RU",
    "sr-RS",
    "sd-Arab-IN",
    "sk-SK",
    "sl-SI",
    "sv-SE",
    "sw-KE",
    "tg-TJ",
    "cs-CZ",
    "te-IN",
    "th-TH",
    "tr-TR",
    "uk-UA",
    "vi-VN",
];

/// Les deux listes. Une langue peut se nommer autrement dans l'une et dans
/// l'autre (les catalogues le disent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum List {
    Translated,
    Spoken,
}

impl List {
    pub(crate) fn codes(self) -> &'static [&'static str] {
        match self {
            Self::Translated => LANGUAGES,
            Self::Spoken => SPEECH,
        }
    }

    /// Son nom dans les catalogues (`[order]`).
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Translated => "translated",
            Self::Spoken => "spoken",
        }
    }

    pub(crate) fn entries(self) -> impl Iterator<Item = Entry> {
        self.codes()
            .iter()
            .map(move |&code| Entry { list: self, code })
    }

    fn entry(self, code: &str) -> Option<Entry> {
        self.entries().find(|e| e.code == code)
    }
}

/// Une langue d'une liste.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry {
    list: List,
    pub(crate) code: &'static str,
}

impl Entry {
    /// Nom en `lang` ; le code si aucun catalogue ne le nomme.
    pub(crate) fn name_in(self, lang: Ui) -> &'static str {
        let name = match self.list {
            List::Translated => translated_name(lang, self.code),
            List::Spoken => spoken_name(lang, self.code),
        };
        name.unwrap_or(self.code)
    }

    /// Nom dans la langue de l'interface.
    pub(crate) fn name(self) -> &'static str {
        self.name_in(i18n::ui())
    }
}

/// Première liste qui connaît ce code, en commençant par `first` (« en »
/// gardé d'une ancienne version parmi les langues parlées, qui ont toutes
/// leur région).
pub(crate) fn find(first: List, value: &Lang) -> Option<Entry> {
    [first, List::Translated, List::Spoken]
        .into_iter()
        .find_map(|list| list.entry(value.as_str()))
}

/// « français » ; un code hors des listes garde le nom que lui donne le
/// catalogue (« pt », sans variante), sinon reste tel quel.
pub(crate) fn lang_name(value: &Lang) -> String {
    find(List::Translated, value)
        .map(Entry::name)
        .or_else(|| translated_name(i18n::ui(), value.as_str()))
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// Nom d'une langue de Pocket, comme dans les listes de langues.
pub(crate) fn pocket_language(language: voxbridge_pocket::Language) -> String {
    lang_name(&Lang::new(language.code()))
}

/// Le même nom en tête de ligne (« Français »).
pub(crate) fn pocket_title(language: voxbridge_pocket::Language) -> String {
    capitalized(&pocket_language(language))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les langues parlées pour lesquelles la traduction préviendra de relire ;
    /// un code parlé nouveau, ou écrit autrement que dans la fiche de Hy-MT3,
    /// change cette liste.
    #[test]
    fn hy_mt3_announces_all_spoken_languages_but_these() {
        use voxbridge_core::local_translation::reads;
        let unannounced: Vec<&str> = SPEECH
            .iter()
            .copied()
            .filter(|c| !reads(&voxbridge_core::config::Lang::new(*c)))
            .collect();
        assert_eq!(unannounced, ["rup-BG", "bs-BA", "kea-CV", "ha-NG", "ln-CD"]);
    }

    /// Sinon la liste s'ouvre sur sa première langue, et Entrée la choisit.
    #[test]
    fn the_first_target_languages_are_in_their_list() {
        let cfg = voxbridge_core::config::AppConfig::default();
        for lang in [
            &cfg.outgoing.flow.target_lang,
            &cfg.incoming.flow.target_lang,
            &cfg.subtitles.translate_language,
            &cfg.analysis.translate_language,
        ] {
            assert!(LANGUAGES.contains(&lang.as_str()), "{lang:?}");
        }
    }

    #[test]
    fn every_code_is_valid_unique_and_named_in_every_language() {
        for (list, count) in [(List::Translated, 78), (List::Spoken, 84)] {
            assert_eq!(list.codes().len(), count);
            let unique: std::collections::HashSet<_> = list.codes().iter().collect();
            assert_eq!(unique.len(), count);
            for entry in list.entries() {
                assert!(Lang::new(entry.code).is_well_formed(), "{}", entry.code);
                for lang in Ui::ALL {
                    assert_ne!(entry.name_in(lang), entry.code, "{lang:?}");
                }
            }
        }
    }

    /// Chaque langue de Pocket a un nom, le portugais compris : sans
    /// variante, il n'est dans aucune des deux listes.
    #[test]
    fn every_pocket_language_is_named() {
        for language in voxbridge_pocket::Language::ALL {
            assert_ne!(pocket_language(language), language.code());
        }
    }
}
