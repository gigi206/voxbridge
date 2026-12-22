//! Langue de l'interface, détectée d'après le système ou forcée dans les
//! Réglages.
//!
//! Les textes sont dans les catalogues de `voxbridge-i18n/lang/`, un fichier
//! par langue ; le code ne contient que leurs repères (`tr!("page.nom")`), et
//! un texte absent d'une langue ne compile pas. Pas de bibliothèque : avec
//! `rust-i18n`, une clé absente s'affiche telle quelle ; avec Fluent
//! (`i18n-embed-fl`), la compilation ne vérifie que la langue de secours.

use voxbridge_core::config::InterfaceLanguage;
pub use voxbridge_core::i18n::{
    Ui, colon, io_reason, language_order, number, seconds, spoken_name, tr, tr_all,
    translated_name, ui,
};

/// Langue choisie (forcée, ou celle du système), mise en service.
pub fn apply(choice: InterfaceLanguage) -> Ui {
    let lang = resolve(choice, |name| std::env::var(name).ok());
    voxbridge_core::i18n::set(lang);
    lang
}

/// Langue forcée, ou celle du système.
pub fn resolve(choice: InterfaceLanguage, env: impl Fn(&str) -> Option<String>) -> Ui {
    match choice {
        InterfaceLanguage::Forced(lang) => lang,
        InterfaceLanguage::Auto => detect(env),
    }
}

/// Langue du système, dans l'ordre de gettext : `LANGUAGE` (liste par
/// ordre de préférence, la première connue l'emporte), puis `LC_ALL`,
/// `LC_MESSAGES`, `LANG`. Aucune des langues de l'interface : l'anglais.
pub fn detect(env: impl Fn(&str) -> Option<String>) -> Ui {
    let known = |tag: &str| {
        let primary = tag
            .split(['_', '-', '.', '@'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ui::from_tag(&primary)
    };
    let set = |name: &str| env(name).filter(|v| !v.is_empty());
    // « C » ou « POSIX » dans une des variables : pas de langue (gettext
    // ignore alors LANGUAGE).
    let posix = |v: &str| v == "C" || v == "POSIX" || v.starts_with("C.");
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| set(name));
    if let Some(list) = set("LANGUAGE")
        && !locale.as_deref().is_some_and(posix)
        && let Some(lang) = list.split(':').find_map(known)
    {
        return lang;
    }
    locale.as_deref().and_then(known).unwrap_or(Ui::En)
}

/// Taille d'un fichier : « 1,3 Go », « 1.3 GB » (celle des messages du
/// téléchargement).
pub fn size(bytes: u64) -> String {
    voxbridge_fetch::human_size(bytes)
}

/// Nombre saisi : virgule ou point décimal, quelle que soit la langue.
pub fn parse_number(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse().ok()
}

/// Le texte contient du chinois, du japonais ou du coréen (idéogrammes,
/// kana, hangûl, ponctuation pleine chasse) : la police CJK doit être
/// chargée pour l'afficher (elle couvre les trois).
/// Caractère d'une écriture sans espaces entre les mots (chinois, japonais) :
/// on peut couper ou joindre un texte avant ou après lui.
pub fn unspaced(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x2FDF      // radicaux
        | 0x3000..=0x30FF    // ponctuation CJK, hiragana, katakana
        | 0x3400..=0x4DBF    // extension A
        | 0x4E00..=0x9FFF    // idéogrammes unifiés
        | 0xF900..=0xFAFF    // compatibilité
        | 0xFF00..=0xFFEF    // pleine chasse
        | 0x20000..=0x2FA1F) // extensions B et suivantes
}

pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c as u32,
            0x1100..=0x11FF      // jamo coréens
            | 0x2E80..=0x2FDF    // radicaux
            | 0x3000..=0x30FF    // ponctuation CJK, hiragana, katakana
            | 0x3130..=0x318F    // jamo de compatibilité
            | 0x3400..=0x4DBF    // extension A
            | 0x4E00..=0x9FFF    // idéogrammes unifiés
            | 0xAC00..=0xD7AF    // syllabes hangûl
            | 0xF900..=0xFAFF    // compatibilité
            | 0xFF00..=0xFFEF    // pleine chasse
            | 0x20000..=0x2FA1F) // extensions B et suivantes
    })
}

/// Une activité entend ou produit une langue CJK : la police doit être
/// prête avant le premier texte.
pub fn config_needs_cjk(cfg: &voxbridge_core::config::AppConfig) -> bool {
    use voxbridge_core::catalog::{Activity, langs};
    Activity::ALL.into_iter().any(|activity| {
        let l = langs(cfg, activity);
        l.spoken
            .iter()
            .chain(l.target.as_ref())
            .any(|lang| cjk_language(lang.as_str()))
    })
}

/// Langue écrite avec la police CJK (code ISO 639-1 ou -3 : chinois,
/// cantonais, japonais, coréen).
pub fn cjk_language(code: &str) -> bool {
    let primary = code.split(['-', '_']).next().unwrap_or_default();
    matches!(primary, "zh" | "yue" | "cmn" | "ja" | "ko")
}

/// Modèle à télécharger avant de servir : « Nemotron : à télécharger dans
/// « Modèles et services » ».
pub fn to_download(what: &str) -> String {
    tr!("i18n.download_it_in_models_and_services")
}

/// Nom d'un modèle d'écoute local dans les messages.
pub fn asr_model(model: voxbridge_sherpa::asr::AsrModel) -> &'static str {
    use voxbridge_sherpa::asr::AsrModel;
    match model {
        AsrModel::Nemotron => "Nemotron",
        AsrModel::Cohere => "Cohere",
        AsrModel::CohereNano => "Cohere Nano",
        AsrModel::Silero => tr!("i18n.silero_speech_detector"),
        AsrModel::Speakers => tr!("i18n.titanet_voiceprint_model"),
        AsrModel::Diarizer => tr!("i18n.nemotron_3_diarization_speaker_tracking_model"),
    }
}

/// Le modèle de traduction locale, dans les messages.
pub fn hy_mt3_model() -> &'static str {
    tr!("i18n.hy_mt3_translation_model")
}

/// Erreur : pas de dossier personnel où ranger un modèle ou un fichier.
pub fn no_home() -> String {
    tr!("common.home_folder_not_found").to_owned()
}

/// « (relais) » après le nom du moteur qui a pris le relais.
pub fn as_relay(engine: &str) -> String {
    tr!("i18n.backup")
}

/// Deux raisons à la suite : « a ; b ».
pub fn then() -> &'static str {
    tr!("common.semicolon")
}

pub fn no_mic() -> &'static str {
    tr!("i18n.no_microphone_found")
}

pub fn no_gemini_key() -> &'static str {
    tr!("i18n.gemini_key_missing")
}

/// Nom d'une langue de Pocket, comme dans les listes de langues.
pub fn pocket_language(language: voxbridge_pocket::Language) -> String {
    crate::gui::lang_name(&voxbridge_core::config::Lang::new(language.code()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            vars.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn the_system_language_is_detected_like_gettext() {
        assert_eq!(detect(env(&[("LANG", "fr_FR.UTF-8")])), Ui::Fr);
        assert_eq!(detect(env(&[("LANG", "zh_CN.UTF-8")])), Ui::Zh);
        assert_eq!(detect(env(&[("LANG", "zh_TW.UTF-8")])), Ui::Zh);
        assert_eq!(detect(env(&[("LANG", "en_US.UTF-8")])), Ui::En);
        for (locale, lang) in [
            ("es_ES.UTF-8", Ui::Es),
            ("de_DE.UTF-8", Ui::De),
            ("it_IT.UTF-8", Ui::It),
            ("pt_BR.UTF-8", Ui::Pt),
            ("ja_JP.UTF-8", Ui::Ja),
            // Pas une langue de l'interface : l'anglais.
            ("ko_KR.UTF-8", Ui::En),
        ] {
            assert_eq!(detect(env(&[("LANG", locale)])), lang);
        }
        assert_eq!(detect(env(&[])), Ui::En);
        // LANGUAGE passe devant, première langue connue de la liste.
        let vars = [("LANGUAGE", "ko:zh_CN:fr"), ("LANG", "fr_FR.UTF-8")];
        assert_eq!(detect(env(&vars)), Ui::Zh);
        // LC_ALL passe devant LANG, LC_MESSAGES aussi.
        let vars = [("LC_ALL", "fr_CA.UTF-8"), ("LANG", "en_US.UTF-8")];
        assert_eq!(detect(env(&vars)), Ui::Fr);
        let vars = [("LC_MESSAGES", "zh_CN.UTF-8"), ("LANG", "fr_FR.UTF-8")];
        assert_eq!(detect(env(&vars)), Ui::Zh);
        // Locale C : LANGUAGE ignoré, comme gettext.
        let vars = [("LANGUAGE", "fr"), ("LC_ALL", "C")];
        assert_eq!(detect(env(&vars)), Ui::En);
        // Variables vides : ignorées.
        let vars = [("LANGUAGE", ""), ("LC_ALL", ""), ("LANG", "fr_FR.UTF-8")];
        assert_eq!(detect(env(&vars)), Ui::Fr);
    }

    #[test]
    fn a_forced_language_wins_over_the_system() {
        let system = env(&[("LANG", "fr_FR.UTF-8")]);
        assert_eq!(resolve(InterfaceLanguage::Forced(Ui::Zh), &system), Ui::Zh);
        assert_eq!(resolve(InterfaceLanguage::Forced(Ui::En), &system), Ui::En);
        assert_eq!(resolve(InterfaceLanguage::Auto, &system), Ui::Fr);
    }

    #[test]
    fn typed_numbers_take_both_separators() {
        assert_eq!(parse_number(" 2,5 "), Some(2.5));
        assert_eq!(parse_number("2.5"), Some(2.5));
        assert_eq!(parse_number("deux"), None);
    }

    #[test]
    fn chinese_text_is_recognised() {
        assert!(has_cjk("你好"));
        assert!(has_cjk("Bonjour，"));
        assert!(!has_cjk("Bonjour, ça va ? Ünïcödé"));
        assert!(!has_cjk("Привет"));
        assert!(has_cjk("こんにちは"));
        assert!(has_cjk("안녕하세요"));
        assert!(cjk_language("zh-CN") && cjk_language("ja") && cjk_language("ko"));
        assert!(!cjk_language("fr") && !cjk_language("auto"));
    }
}
