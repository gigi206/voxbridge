//! Langue de l'interface : français, anglais ou chinois (simplifié), détectée
//! d'après le système ou forcée dans les Réglages.
//!
//! Chaque texte est écrit à l'endroit où il sert, dans les trois langues à la
//! fois (`tr("…", "…", "…")`) : une langue oubliée ne compile pas. Pas de
//! bibliothèque : avec `rust-i18n`, une clé absente s'affiche telle quelle
//! (aucune vérification à la compilation) ; avec Fluent (`i18n-embed-fl`),
//! la compilation ne vérifie que la langue de secours, une traduction
//! manquante ailleurs passe inaperçue.

use voxbridge_core::config::InterfaceLanguage;
pub use voxbridge_core::i18n::{Ui, tr, ui};

/// Langue choisie (forcée, ou celle du système), mise en service.
pub fn apply(choice: InterfaceLanguage) -> Ui {
    let lang = resolve(choice, |name| std::env::var(name).ok());
    voxbridge_core::i18n::set(lang);
    lang
}

/// Langue forcée, ou celle du système.
pub fn resolve(choice: InterfaceLanguage, env: impl Fn(&str) -> Option<String>) -> Ui {
    match choice {
        InterfaceLanguage::Fr => Ui::Fr,
        InterfaceLanguage::En => Ui::En,
        InterfaceLanguage::Zh => Ui::Zh,
        InterfaceLanguage::Auto => detect(env),
    }
}

/// Langue du système, dans l'ordre de gettext : `LANGUAGE` (liste par
/// ordre de préférence, la première connue l'emporte), puis `LC_ALL`,
/// `LC_MESSAGES`, `LANG`. Ni français ni chinois : l'anglais.
pub fn detect(env: impl Fn(&str) -> Option<String>) -> Ui {
    let known = |tag: &str| {
        let primary = tag
            .split(['_', '-', '.', '@'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match primary.as_str() {
            "fr" => Some(Ui::Fr),
            "zh" => Some(Ui::Zh),
            "en" => Some(Ui::En),
            _ => None,
        }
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

/// Nombre écrit dans la langue en service : virgule décimale en français,
/// point ailleurs.
pub fn number(value: f64, decimals: usize) -> String {
    number_in(ui(), value, decimals)
}

pub fn number_in(lang: Ui, value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    match lang {
        Ui::Fr => text.replace('.', ","),
        Ui::En | Ui::Zh => text,
    }
}

/// Taille d'un fichier : « 1,3 Go », « 1.3 GB ».
pub fn size(bytes: u64) -> String {
    let (giga, mega, kilo) = tr(("Go", "Mo", "Ko"), ("GB", "MB", "kB"), ("GB", "MB", "KB"));
    if bytes >= 1_000_000_000 {
        format!("{} {giga}", number(bytes as f64 / 1e9, 1))
    } else if bytes >= 1_000_000 {
        format!("{} {mega}", bytes / 1_000_000)
    } else {
        format!("{} {kilo}", bytes.div_ceil(1_000))
    }
}

/// Nombre saisi : virgule ou point décimal, quelle que soit la langue.
pub fn parse_number(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse().ok()
}

/// Durée en secondes (« 2,5 s », « 2.5 s », « 2.5 秒 »).
pub fn seconds(value: f64, decimals: usize) -> String {
    let n = number(value, decimals);
    tr(format!("{n} s"), format!("{n} s"), format!("{n} 秒"))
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
    tr(
        format!("{what} : à télécharger dans « Modèles et services »"),
        format!("{what}: download it in “Models and services”"),
        format!("{what}：请在“模型与服务”中下载"),
    )
}

/// Nom d'un modèle d'écoute local dans les messages.
pub fn asr_model(model: voxbridge_sherpa::asr::AsrModel) -> &'static str {
    use voxbridge_sherpa::asr::AsrModel;
    match model {
        AsrModel::Nemotron => "Nemotron",
        AsrModel::Cohere => "Cohere",
        AsrModel::CohereNano => "Cohere Nano",
        AsrModel::Silero => tr(
            "Détecteur de parole Silero",
            "Silero speech detector",
            "Silero 语音检测器",
        ),
        AsrModel::Speakers => tr(
            "Modèle d'empreinte de voix TitaNet",
            "TitaNet voiceprint model",
            "TitaNet 声纹模型",
        ),
        AsrModel::Diarizer => tr(
            "Modèle de suivi des voix Nemotron 3 Diarization",
            "Nemotron 3 Diarization speaker-tracking model",
            "Nemotron 3 Diarization 说话人跟踪模型",
        ),
    }
}

/// Le modèle de traduction locale, dans les messages.
pub fn hy_mt3_model() -> &'static str {
    tr(
        "Modèle de traduction Hy-MT3",
        "Hy-MT3 translation model",
        "Hy-MT3 翻译模型",
    )
}

pub fn no_mic() -> &'static str {
    tr("aucun micro trouvé", "no microphone found", "未找到麦克风")
}

pub fn no_gemini_key() -> &'static str {
    tr(
        "clé Gemini absente",
        "Gemini key missing",
        "缺少 Gemini 密钥",
    )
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
        assert_eq!(detect(env(&[("LANG", "de_DE.UTF-8")])), Ui::En);
        assert_eq!(detect(env(&[])), Ui::En);
        // LANGUAGE passe devant, première langue connue de la liste.
        let vars = [("LANGUAGE", "de:zh_CN:fr"), ("LANG", "fr_FR.UTF-8")];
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
        assert_eq!(resolve(InterfaceLanguage::Zh, &system), Ui::Zh);
        assert_eq!(resolve(InterfaceLanguage::En, &system), Ui::En);
        assert_eq!(resolve(InterfaceLanguage::Auto, &system), Ui::Fr);
    }

    #[test]
    fn numbers_follow_the_language_and_read_both_separators() {
        assert_eq!(number_in(Ui::Fr, 2.5, 1), "2,5");
        assert_eq!(number_in(Ui::En, 2.5, 1), "2.5");
        assert_eq!(number_in(Ui::Zh, 0.125, 2), "0.12");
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
