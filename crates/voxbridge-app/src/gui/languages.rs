//! Langues de la traduction (Gemini Live Translate) et de la parole (dictée,
//! sous-titres) : les listes, et leur
//! sélecteur avec recherche. L'API ne publie pas cette liste (ni `models.get`
//! ni son schéma, vérifié le 2026-12-16) : elle est recopiée de
//! <https://aistudio.google.com/docs/live-api/live-translate>. Une langue
//! absente se choisit en tapant son code dans le champ de recherche.

use eframe::egui;
use voxbridge_core::config::{Lang, LocalAsr};

use super::text_models::{Rows, fold, step};
use crate::i18n::{self, Ui, tr};
use crate::theme;

/// Code BCP-47, puis le nom en français, en anglais et en chinois. Les noms
/// anglais et chinois sont ceux du CLDR (données de `python-babel-localedata`),
/// « chinois mandarin » excepté (absent du CLDR : `iso-codes`).
type Row = (&'static str, &'static str, &'static str, &'static str);

/// Codes BCP-47 et noms, par ordre alphabétique des noms français. Chinois et
/// portugais sans variante (`zh`, `pt`) n'y sont pas : le résultat dépend du
/// modèle (essai du 2026-12-16 : `zh` simplifié avec Gemini 3.5, traditionnel
/// avec Gemini 4).
const LANGUAGES: &[Row] = &[
    ("af", "afrikaans", "Afrikaans", "南非荷兰语"),
    ("ak", "akan", "Akan", "阿肯语"),
    ("sq", "albanais", "Albanian", "阿尔巴尼亚语"),
    ("de", "allemand", "German", "德语"),
    ("am", "amharique", "Amharic", "阿姆哈拉语"),
    ("en", "anglais", "English", "英语"),
    ("ar", "arabe", "Arabic", "阿拉伯语"),
    ("hy", "arménien", "Armenian", "亚美尼亚语"),
    ("az", "azerbaïdjanais", "Azerbaijani", "阿塞拜疆语"),
    ("eu", "basque", "Basque", "巴斯克语"),
    ("bn", "bengali", "Bengali", "孟加拉语"),
    ("be", "biélorusse", "Belarusian", "白俄罗斯语"),
    ("my", "birman", "Burmese", "缅甸语"),
    ("bg", "bulgare", "Bulgarian", "保加利亚语"),
    ("ca", "catalan", "Catalan", "加泰罗尼亚语"),
    (
        "zh-Hans",
        "chinois simplifié",
        "Simplified Chinese",
        "简体中文",
    ),
    (
        "zh-Hant",
        "chinois traditionnel",
        "Traditional Chinese",
        "繁体中文",
    ),
    ("si", "cingalais", "Sinhala", "僧伽罗语"),
    ("ko", "coréen", "Korean", "韩语"),
    ("hr", "croate", "Croatian", "克罗地亚语"),
    ("da", "danois", "Danish", "丹麦语"),
    ("es", "espagnol", "Spanish", "西班牙语"),
    ("et", "estonien", "Estonian", "爱沙尼亚语"),
    ("fil", "filipino", "Filipino", "菲律宾语"),
    ("fi", "finnois", "Finnish", "芬兰语"),
    ("fr", "français", "French", "法语"),
    ("gl", "galicien", "Galician", "加利西亚语"),
    ("ka", "géorgien", "Georgian", "格鲁吉亚语"),
    ("el", "grec", "Greek", "希腊语"),
    ("gu", "gujarati", "Gujarati", "古吉拉特语"),
    ("ha", "haoussa", "Hausa", "豪萨语"),
    ("he", "hébreu", "Hebrew", "希伯来语"),
    ("hi", "hindi", "Hindi", "印地语"),
    ("hu", "hongrois", "Hungarian", "匈牙利语"),
    ("id", "indonésien", "Indonesian", "印度尼西亚语"),
    ("is", "islandais", "Icelandic", "冰岛语"),
    ("it", "italien", "Italian", "意大利语"),
    ("ja", "japonais", "Japanese", "日语"),
    ("jv", "javanais", "Javanese", "爪哇语"),
    ("kn", "kannada", "Kannada", "卡纳达语"),
    ("kk", "kazakh", "Kazakh", "哈萨克语"),
    ("km", "khmer", "Khmer", "高棉语"),
    ("rw", "kinyarwanda", "Kinyarwanda", "卢旺达语"),
    ("lo", "lao", "Lao", "老挝语"),
    ("lv", "letton", "Latvian", "拉脱维亚语"),
    ("lt", "lituanien", "Lithuanian", "立陶宛语"),
    ("mk", "macédonien", "Macedonian", "马其顿语"),
    ("ms", "malais", "Malay", "马来语"),
    ("ml", "malayalam", "Malayalam", "马拉雅拉姆语"),
    ("mr", "marathi", "Marathi", "马拉地语"),
    ("mn", "mongol", "Mongolian", "蒙古语"),
    ("nl", "néerlandais", "Dutch", "荷兰语"),
    ("ne", "népalais", "Nepali", "尼泊尔语"),
    ("no", "norvégien", "Norwegian", "挪威语"),
    ("ur", "ourdou", "Urdu", "乌尔都语"),
    ("uz", "ouzbek", "Uzbek", "乌兹别克语"),
    ("pa", "pendjabi", "Punjabi", "旁遮普语"),
    ("fa", "persan", "Persian", "波斯语"),
    ("pl", "polonais", "Polish", "波兰语"),
    (
        "pt-BR",
        "portugais du Brésil",
        "Brazilian Portuguese",
        "巴西葡萄牙语",
    ),
    (
        "pt-PT",
        "portugais du Portugal",
        "European Portuguese",
        "欧洲葡萄牙语",
    ),
    ("ro", "roumain", "Romanian", "罗马尼亚语"),
    ("ru", "russe", "Russian", "俄语"),
    ("sr", "serbe", "Serbian", "塞尔维亚语"),
    ("sd", "sindhi", "Sindhi", "信德语"),
    ("sk", "slovaque", "Slovak", "斯洛伐克语"),
    ("sl", "slovène", "Slovenian", "斯洛文尼亚语"),
    ("su", "soundanais", "Sundanese", "巽他语"),
    ("sv", "suédois", "Swedish", "瑞典语"),
    ("sw", "swahili", "Swahili", "斯瓦希里语"),
    ("ta", "tamoul", "Tamil", "泰米尔语"),
    ("cs", "tchèque", "Czech", "捷克语"),
    ("te", "télougou", "Telugu", "泰卢固语"),
    ("th", "thaï", "Thai", "泰语"),
    ("tr", "turc", "Turkish", "土耳其语"),
    ("uk", "ukrainien", "Ukrainian", "乌克兰语"),
    ("vi", "vietnamien", "Vietnamese", "越南语"),
    ("zu", "zoulou", "Zulu", "祖鲁语"),
];
/// Langues parlées : codes de la transcription en direct de Gemini, d'après
/// <https://aistudio.google.com/docs/live-api/live-transcribe> (la même liste
/// que Gemini 3.5 Transcribe). `es-ES` n'est que dans ses exemples, mais marche
/// (essayé le 2026-12-17).
const SPEECH: &[Row] = &[
    ("af-ZA", "afrikaans", "Afrikaans", "南非荷兰语"),
    ("de-DE", "allemand", "German", "德语"),
    ("am-ET", "amharique", "Amharic", "阿姆哈拉语"),
    (
        "en-US",
        "anglais (États-Unis)",
        "English (United States)",
        "英语（美国）",
    ),
    ("en-IN", "anglais (Inde)", "English (India)", "英语（印度）"),
    (
        "en-GB",
        "anglais (Royaume-Uni)",
        "English (United Kingdom)",
        "英语（英国）",
    ),
    ("ar-EG", "arabe", "Arabic", "阿拉伯语"),
    ("hy-AM", "arménien", "Armenian", "亚美尼亚语"),
    ("rup-BG", "aroumain", "Aromanian", "阿罗马尼亚语"),
    ("as-IN", "assamais", "Assamese", "阿萨姆语"),
    ("az-AZ", "azerbaïdjanais", "Azerbaijani", "阿塞拜疆语"),
    (
        "bn-BD",
        "bengali (Bangladesh)",
        "Bengali (Bangladesh)",
        "孟加拉语（孟加拉国）",
    ),
    (
        "bn-IN",
        "bengali (Inde)",
        "Bengali (India)",
        "孟加拉语（印度）",
    ),
    ("be-BY", "biélorusse", "Belarusian", "白俄罗斯语"),
    ("my-MM", "birman", "Burmese", "缅甸语"),
    ("bs-BA", "bosniaque", "Bosnian", "波斯尼亚语"),
    ("bg-BG", "bulgare", "Bulgarian", "保加利亚语"),
    ("yue-Hant-HK", "cantonais", "Cantonese", "粤语"),
    ("kea-CV", "cap-verdien", "Kabuverdianu", "卡布佛得鲁语"),
    ("ca-ES", "catalan", "Catalan", "加泰罗尼亚语"),
    ("ceb", "cebuano", "Cebuano", "宿务语"),
    (
        "cmn-Hans-CN",
        "chinois mandarin",
        "Mandarin Chinese",
        "汉语（官话）",
    ),
    ("ko-KR", "coréen", "Korean", "韩语"),
    ("hr-HR", "croate", "Croatian", "克罗地亚语"),
    ("da-DK", "danois", "Danish", "丹麦语"),
    (
        "es-419",
        "espagnol (Amérique latine)",
        "Spanish (Latin America)",
        "西班牙语（拉丁美洲）",
    ),
    (
        "es-ES",
        "espagnol (Espagne)",
        "Spanish (Spain)",
        "西班牙语（西班牙）",
    ),
    (
        "es-US",
        "espagnol (États-Unis)",
        "Spanish (United States)",
        "西班牙语（美国）",
    ),
    ("et-EE", "estonien", "Estonian", "爱沙尼亚语"),
    ("fil-PH", "filipino", "Filipino", "菲律宾语"),
    ("fi-FI", "finnois", "Finnish", "芬兰语"),
    ("fr-FR", "français", "French", "法语"),
    ("gl-ES", "galicien", "Galician", "加利西亚语"),
    ("ka-GE", "géorgien", "Georgian", "格鲁吉亚语"),
    ("el-GR", "grec", "Greek", "希腊语"),
    ("gu-IN", "gujarati", "Gujarati", "古吉拉特语"),
    ("ha-NG", "haoussa", "Hausa", "豪萨语"),
    ("he-IL", "hébreu", "Hebrew", "希伯来语"),
    ("hi-IN", "hindi", "Hindi", "印地语"),
    ("hu-HU", "hongrois", "Hungarian", "匈牙利语"),
    ("id-ID", "indonésien", "Indonesian", "印度尼西亚语"),
    ("is-IS", "islandais", "Icelandic", "冰岛语"),
    ("it-IT", "italien", "Italian", "意大利语"),
    ("ja-JP", "japonais", "Japanese", "日语"),
    ("jv-ID", "javanais", "Javanese", "爪哇语"),
    ("kn-IN", "kannada", "Kannada", "卡纳达语"),
    ("kk-KZ", "kazakh", "Kazakh", "哈萨克语"),
    ("km-KH", "khmer", "Khmer", "高棉语"),
    ("ky-KG", "kirghize", "Kyrgyz", "柯尔克孜语"),
    ("lv-LV", "letton", "Latvian", "拉脱维亚语"),
    ("ln-CD", "lingala", "Lingala", "林加拉语"),
    ("lt-LT", "lituanien", "Lithuanian", "立陶宛语"),
    ("mk-MK", "macédonien", "Macedonian", "马其顿语"),
    ("ms-MY", "malais", "Malay", "马来语"),
    ("ml-IN", "malayalam", "Malayalam", "马拉雅拉姆语"),
    ("mt-MT", "maltais", "Maltese", "马耳他语"),
    ("mr-IN", "marathi", "Marathi", "马拉地语"),
    ("mn-MN", "mongol", "Mongolian", "蒙古语"),
    ("nl-NL", "néerlandais", "Dutch", "荷兰语"),
    ("ne-NP", "népalais", "Nepali", "尼泊尔语"),
    ("nb-NO", "norvégien", "Norwegian Bokmål", "书面挪威语"),
    ("or-IN", "odia", "Odia", "奥里亚语"),
    ("uz-UZ", "ouzbek", "Uzbek", "乌兹别克语"),
    ("pa-IN", "pendjabi", "Punjabi", "旁遮普语"),
    (
        "pa-Guru-IN",
        "pendjabi (gourmoukhi)",
        "Punjabi (Gurmukhi)",
        "旁遮普语（果鲁穆奇文）",
    ),
    ("fa-IR", "persan", "Persian", "波斯语"),
    ("pl-PL", "polonais", "Polish", "波兰语"),
    (
        "pt-BR",
        "portugais (Brésil)",
        "Portuguese (Brazil)",
        "葡萄牙语（巴西）",
    ),
    (
        "pt-PT",
        "portugais (Portugal)",
        "Portuguese (Portugal)",
        "葡萄牙语（葡萄牙）",
    ),
    ("ro-RO", "roumain", "Romanian", "罗马尼亚语"),
    ("ru-RU", "russe", "Russian", "俄语"),
    ("sr-RS", "serbe", "Serbian", "塞尔维亚语"),
    ("sd-Arab-IN", "sindhi", "Sindhi", "信德语"),
    ("sk-SK", "slovaque", "Slovak", "斯洛伐克语"),
    ("sl-SI", "slovène", "Slovenian", "斯洛文尼亚语"),
    ("sv-SE", "suédois", "Swedish", "瑞典语"),
    ("sw-KE", "swahili", "Swahili", "斯瓦希里语"),
    ("tg-TJ", "tadjik", "Tajik", "塔吉克语"),
    ("cs-CZ", "tchèque", "Czech", "捷克语"),
    ("te-IN", "télougou", "Telugu", "泰卢固语"),
    ("th-TH", "thaï", "Thai", "泰语"),
    ("tr-TR", "turc", "Turkish", "土耳其语"),
    ("uk-UA", "ukrainien", "Ukrainian", "乌克兰语"),
    ("vi-VN", "vietnamien", "Vietnamese", "越南语"),
];
/// Ordre des listes en chinois : pinyin (`Unicode::Collate::Locale`,
/// `zh__pinyin`), calculé une fois pour toutes ; une langue ajoutée aux
/// listes doit y être placée (vérifié par les tests).
const ZH_LANGUAGES: &[&str] = &[
    "sq", "ak", "ar", "am", "az", "et", "eu", "pt-BR", "be", "bg", "is", "pl", "fa", "da", "de",
    "ru", "fr", "zh-Hant", "fil", "fi", "km", "ka", "gu", "kk", "ko", "ha", "nl", "gl", "ca",
    "zh-Hans", "cs", "kn", "hr", "lv", "lo", "lt", "rw", "ro", "mr", "ml", "ms", "mk", "mn", "bn",
    "my", "af", "ne", "no", "pt-PT", "pa", "ja", "sv", "sr", "si", "sk", "sl", "sw", "te", "ta",
    "th", "tr", "ur", "uk", "uz", "he", "el", "es", "sd", "hu", "su", "hy", "it", "hi", "id", "en",
    "vi", "jv", "zu",
];
const ZH_SPEECH: &[&str] = &[
    "ar-EG",
    "rup-BG",
    "am-ET",
    "as-IN",
    "az-AZ",
    "et-EE",
    "or-IN",
    "be-BY",
    "bg-BG",
    "is-IS",
    "pl-PL",
    "bs-BA",
    "fa-IR",
    "da-DK",
    "de-DE",
    "ru-RU",
    "fr-FR",
    "fil-PH",
    "fi-FI",
    "km-KH",
    "ka-GE",
    "gu-IN",
    "kk-KZ",
    "ko-KR",
    "cmn-Hans-CN",
    "ha-NG",
    "nl-NL",
    "gl-ES",
    "ca-ES",
    "cs-CZ",
    "kea-CV",
    "kn-IN",
    "ky-KG",
    "hr-HR",
    "lv-LV",
    "lt-LT",
    "ln-CD",
    "ro-RO",
    "mt-MT",
    "mr-IN",
    "ml-IN",
    "ms-MY",
    "mk-MK",
    "mn-MN",
    "bn-BD",
    "bn-IN",
    "my-MM",
    "af-ZA",
    "ne-NP",
    "pa-IN",
    "pa-Guru-IN",
    "pt-BR",
    "pt-PT",
    "ja-JP",
    "sv-SE",
    "sr-RS",
    "nb-NO",
    "sk-SK",
    "sl-SI",
    "sw-KE",
    "ceb",
    "tg-TJ",
    "te-IN",
    "th-TH",
    "tr-TR",
    "uk-UA",
    "uz-UZ",
    "he-IL",
    "el-GR",
    "es-419",
    "es-US",
    "es-ES",
    "sd-Arab-IN",
    "hu-HU",
    "hy-AM",
    "it-IT",
    "hi-IN",
    "id-ID",
    "en-US",
    "en-IN",
    "en-GB",
    "yue-Hant-HK",
    "vi-VN",
    "jv-ID",
];
/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 240.0;

/// Une langue des listes.
type Entry = &'static Row;

/// Nom dans la langue de l'interface.
fn name(row: &Row) -> &'static str {
    match i18n::ui() {
        Ui::Fr => row.1,
        Ui::En => row.2,
        Ui::Zh => row.3,
    }
}

/// Les langues de `list` dans l'ordre alphabétique de l'interface.
fn ordered(list: &'static [Row], zh_order: &[&str]) -> Vec<Entry> {
    ordered_in(i18n::ui(), list, zh_order)
}

fn ordered_in(lang: Ui, list: &'static [Row], zh_order: &[&str]) -> Vec<Entry> {
    let mut rows: Vec<Entry> = list.iter().collect();
    match lang {
        Ui::Fr => {}
        Ui::En => rows.sort_by_cached_key(|r| fold(r.2)),
        Ui::Zh => rows.sort_by_key(|r| {
            zh_order
                .iter()
                .position(|c| *c == r.0)
                .unwrap_or(usize::MAX)
        }),
    }
    rows
}

/// « français » ; le code pour une langue absente de la liste.
pub(crate) fn lang_name(value: &Lang) -> String {
    LANGUAGES
        .iter()
        .chain(SPEECH)
        .find(|r| r.0 == value.as_str())
        .map_or_else(|| value.to_string(), |r| name(r).to_owned())
}

/// « français (fr) » ; le code seul pour une langue absente de la liste.
pub(super) fn lang_label(value: &Lang) -> String {
    label_in(LANGUAGES, value)
}

/// Nom dans `list`, sinon dans toutes les listes (« en » gardé d'une
/// ancienne version parmi les langues parlées, qui ont toutes leur région),
/// sinon le code seul.
fn label_in(list: &[Row], value: &Lang) -> String {
    list.iter()
        .chain(LANGUAGES)
        .chain(SPEECH)
        .find(|r| r.0 == value.as_str())
        .map_or_else(|| value.to_string(), |r| format!("{} ({})", name(r), r.0))
}

/// Langues dont un nom (français, anglais ou chinois, quelle que soit la
/// langue de l'interface) ou le code contient chaque mot de `query`.
fn matching(list: &[Entry], query: &str) -> Vec<Entry> {
    let query = fold(query);
    list.iter()
        .filter(|(code, fr, en, zh)| {
            let haystack = format!("{} {} {zh} {}", fold(fr), fold(en), fold(code));
            query.split_whitespace().all(|w| haystack.contains(w))
        })
        .copied()
        .collect()
}

/// Code tapé dans la recherche et absent de la liste, avec la casse d'usage
/// (`ZH-hant-tw` → `zh-Hant-TW`).
fn typed_code(query: &str) -> Option<Lang> {
    let query = query.trim();
    if !Lang::new(query).is_well_formed() {
        return None;
    }
    let parts: Vec<String> = query
        .split('-')
        .enumerate()
        .map(|(i, p)| match p.len() {
            2 if i > 0 => p.to_ascii_uppercase(),
            4 if i > 0 => p[..1].to_ascii_uppercase() + &p[1..].to_ascii_lowercase(),
            _ => p.to_ascii_lowercase(),
        })
        .collect();
    let code = parts.join("-");
    (!LANGUAGES.iter().any(|r| r.0 == code)).then(|| Lang::new(code))
}

/// Texte cherché et ligne en surbrillance, tant que la liste est ouverte.
#[derive(Clone, Default)]
struct Search {
    query: String,
    /// Aucune : à placer.
    cursor: Option<usize>,
}

/// Liste des langues avec un champ de recherche ; ↑ et ↓ passent d'une langue
/// à l'autre, Entrée ou un clic choisit. `none` : libellé d'une entrée en tête
/// qui vaut `None`, cachée pendant une recherche. `typed` : un code hors de
/// `list` peut être tapé. `selected` : libellé de la liste fermée.
fn combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut Option<Lang>,
    none: Option<&str>,
    (list, typed): (&[Entry], bool),
    selected: String,
) -> egui::Response {
    let search_id = ui.make_persistent_id((id_salt, "recherche"));
    let width = theme::field_width(ui);
    let open = egui::ComboBox::from_id_salt(id_salt)
        .width(width)
        // Plus haute que son contenu : seule la liste défile, pas le champ.
        .height(LIST_HEIGHT + 200.0)
        // Un clic dans le champ ne ferme pas la liste ; un choix la ferme.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            crate::kit::list_look(ui);
            let search = ui.data(|d| d.get_temp::<Search>(search_id));
            let opening = search.is_none();
            let mut search = search.unwrap_or_default();
            // Avant le champ : il garderait les flèches pour son curseur, et
            // perdrait le focus sur Entrée.
            let (down, up, enter) = ui.input_mut(|i| {
                (
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            });
            let field = ui.add(
                theme::field(&mut search.query)
                    .hint_text(if typed {
                        tr!(
                            "rechercher une langue, ou taper un code",
                            "search for a language, or type a code",
                            "搜索语言，或输入代码",
                        )
                    } else {
                        tr!("rechercher une langue", "search for a language", "搜索语言")
                    })
                    .desired_width(width),
            );
            if opening {
                field.request_focus();
            }
            if field.changed() {
                search.cursor = None;
            }
            let searching = !search.query.trim().is_empty();
            let none = none.filter(|_| !searching);
            let found = matching(list, &search.query);
            let typed = typed.then(|| typed_code(&search.query)).flatten();
            let mut all: Vec<Option<Lang>> = Vec::new();
            all.extend(none.map(|_| None));
            all.extend(found.iter().map(|r| Some(Lang::new(r.0))));
            all.extend(typed.iter().cloned().map(Some));
            let cursor = search.cursor.unwrap_or_else(|| {
                let current = all.iter().position(|l| l == value);
                current.filter(|_| !searching).unwrap_or(0)
            });
            let cursor = step(cursor, all.len(), down, up);
            search.cursor = Some(cursor);
            let mut rows = Rows::new(cursor, opening || field.changed() || down + up > 0);
            ui.data_mut(|d| d.insert_temp(search_id, search));
            if let Some(label) = none {
                rows.row(ui, label, None);
            }
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    for row in &found {
                        rows.row(ui, format!("{} ({})", name(row), row.0), None);
                    }
                    if let Some(code) = &typed {
                        rows.row(
                            ui,
                            tr!(
                                format!("utiliser le code « {code} »"),
                                format!("use the code “{code}”"),
                                format!("使用代码“{code}”"),
                            ),
                            Some(tr!(
                                "Langue absente de la liste : le traducteur (Gemini ou Hy-MT3) \
                                 peut la refuser.",
                                "Not in the list: the translator (Gemini or Hy-MT3) may refuse it.",
                                "不在列表中：翻译器（Gemini 或 Hy-MT3）可能不接受。",
                            )),
                        );
                    }
                    if all.is_empty() {
                        ui.label(theme::hint(tr!(
                            "aucune langue trouvée",
                            "no language found",
                            "未找到语言",
                        )));
                    }
                });
            let picked = rows.clicked().or(enter.then_some(cursor));
            if let Some(choice) = picked.and_then(|i| all.get(i)) {
                value.clone_from(choice);
                ui.close();
            }
        });
    if open.inner.is_none() {
        ui.data_mut(|d| d.remove::<Search>(search_id));
    }
    open.response
}

/// Langue imposée.
pub(super) fn lang_combo(ui: &mut egui::Ui, id: &str, value: &mut Lang) {
    let mut choice = Some(value.clone());
    let label = lang_label(value);
    let list = ordered(LANGUAGES, ZH_LANGUAGES);
    combo(ui, id, &mut choice, None, (&list, true), label);
    if let Some(lang) = choice {
        *value = lang;
    }
}

/// Langue parmi celles dont le code primaire est dans `codes` (« pt » :
/// portugais du Brésil et du Portugal).
pub(super) fn lang_combo_among(ui: &mut egui::Ui, id: &str, value: &mut Lang, codes: &[&str]) {
    let list: Vec<Entry> = ordered(LANGUAGES, ZH_LANGUAGES)
        .into_iter()
        .filter(|r| codes.contains(&Lang::new(r.0).primary().as_str()))
        .collect();
    let mut choice = Some(value.clone());
    let label = lang_label(value);
    combo(ui, id, &mut choice, None, (&list, false), label);
    if let Some(lang) = choice {
        *value = lang;
    }
}

/// Langue, ou l'entrée `none` (`None`).
pub(super) fn optional_lang_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Option<Lang>,
    none: &str,
) -> egui::Response {
    let label = value.as_ref().map_or_else(|| none.to_owned(), lang_label);
    let list = ordered(LANGUAGES, ZH_LANGUAGES);
    combo(ui, id, value, Some(none), (&list, true), label)
}

/// Langue parlée : celles que tous les moteurs locaux `engines` connaissent
/// (toutes pour Gemini, sans moteur local), et « automatique » s'ils la
/// détectent.
pub(super) fn speech_lang_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Lang,
    engines: &[LocalAsr],
) {
    let list = speech_languages(engines);
    let automatic = Lang::new(Lang::AUTO);
    let detects = knows(engines, &automatic);
    let mut choice = (!value.is_auto()).then(|| value.clone());
    let automatic_label = tr!("automatique", "Automatic", "自动");
    let label = if value.is_auto() {
        automatic_label.to_owned()
    } else {
        label_in(SPEECH, value)
    };
    let none = detects.then_some(automatic_label);
    combo(ui, id, &mut choice, none, (&list, false), label);
    *value = choice.unwrap_or(automatic);
}

fn knows(engines: &[LocalAsr], lang: &Lang) -> bool {
    engines.iter().all(|e| e.language(lang).is_some())
}

fn speech_languages(engines: &[LocalAsr]) -> Vec<Entry> {
    ordered(SPEECH, ZH_SPEECH)
        .into_iter()
        .filter(|r| knows(engines, &Lang::new(r.0)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(query: &str) -> Vec<&'static str> {
        let all: Vec<Entry> = LANGUAGES.iter().collect();
        matching(&all, query).into_iter().map(|r| r.0).collect()
    }

    #[test]
    fn the_list_is_sorted_and_every_code_is_valid_and_unique() {
        for (list, count) in [(LANGUAGES, 78), (SPEECH, 84)] {
            assert_eq!(list.len(), count);
            let names: Vec<_> = list.iter().map(|r| fold(r.1)).collect();
            assert!(names.is_sorted(), "{names:?}");
            let unique: std::collections::HashSet<_> = list.iter().map(|r| r.0).collect();
            assert_eq!(unique.len(), list.len());
            for r in list {
                assert!(Lang::new(r.0).is_well_formed(), "{}", r.0);
            }
        }
    }

    #[test]
    fn each_interface_language_has_its_own_order() {
        for (list, zh) in [(LANGUAGES, ZH_LANGUAGES), (SPEECH, ZH_SPEECH)] {
            // L'ordre chinois place chaque langue, une seule fois.
            let mut placed: Vec<_> = zh.to_vec();
            placed.sort_unstable();
            let mut codes: Vec<_> = list.iter().map(|r| r.0).collect();
            codes.sort_unstable();
            assert_eq!(placed, codes);
            let first = |lang| ordered_in(lang, list, zh)[0].0;
            assert_eq!(first(Ui::Fr), list[0].0);
            let english: Vec<_> = ordered_in(Ui::En, list, zh)
                .iter()
                .map(|r| fold(r.2))
                .collect();
            assert!(english.is_sorted(), "{english:?}");
        }
        let first = |lang| ordered_in(lang, LANGUAGES, ZH_LANGUAGES)[0].0;
        // Albanais : « Albanian », « 阿尔巴尼亚语 » (ā).
        assert_eq!((first(Ui::En), first(Ui::Zh)), ("af", "sq"));
    }

    #[test]
    fn spoken_languages_depend_on_the_engine() {
        let codes = |engines: &[LocalAsr]| -> Vec<&str> {
            speech_languages(engines).iter().map(|r| r.0).collect()
        };
        assert_eq!(codes(&[]).len(), SPEECH.len());
        let cohere = codes(&[LocalAsr::Cohere]);
        assert!(cohere.contains(&"cmn-Hans-CN") && cohere.contains(&"el-GR"));
        assert!(!cohere.contains(&"uk-UA") && !cohere.contains(&"yue-Hant-HK"));
        assert!(codes(&[LocalAsr::Nemotron]).contains(&"uk-UA"));
    }

    #[test]
    fn the_search_reads_names_and_codes() {
        assert_eq!(codes("").len(), LANGUAGES.len());
        // Accents et majuscules ignorés.
        assert_eq!(codes("SUEDOIS"), ["sv"]);
        assert_eq!(codes("chinois"), ["zh-Hans", "zh-Hant"]);
        assert_eq!(codes("portugais bresil"), ["pt-BR"]);
        assert_eq!(codes("pt-pt"), ["pt-PT"]);
        assert!(codes("klingon").is_empty());
        // Les noms des trois langues, quelle que soit celle de l'interface.
        assert_eq!(codes("swedish"), ["sv"]);
        assert_eq!(codes("瑞典"), ["sv"]);
        assert_eq!(codes("brazilian"), ["pt-BR"]);
    }

    #[test]
    fn an_unlisted_code_can_be_typed() {
        assert_eq!(typed_code(" CY "), Some(Lang::new("cy")));
        assert_eq!(typed_code("ZH-hant-tw"), Some(Lang::new("zh-Hant-TW")));
        // Déjà dans la liste, ou pas un code.
        assert_eq!(typed_code("zh-hans"), None);
        assert_eq!(typed_code("gallois"), None);
        assert_eq!(typed_code(""), None);
    }

    #[test]
    fn labels() {
        assert_eq!(lang_label(&Lang::new("sv")), "suédois (sv)");
        assert_eq!(lang_label(&Lang::new("cy")), "cy");
    }

    fn drive(value: &mut Option<Lang>, frames: Vec<Vec<egui::Event>>) {
        drive_ui(frames, |ui| {
            optional_lang_combo(ui, "essai", value, "aucune");
        });
    }

    /// Sélecteur dans une fenêtre sans écran : `events` par image.
    fn drive_ui(frames: Vec<Vec<egui::Event>>, mut show: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        for events in frames {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, &mut show);
            output.textures_delta.clear();
        }
    }

    fn click() -> Vec<Vec<egui::Event>> {
        let pos = egui::pos2(60.0, 12.0);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![
            vec![],
            vec![egui::Event::PointerMoved(pos)],
            vec![button(true)],
            vec![button(false)],
            vec![],
        ]
    }

    fn key(key: egui::Key) -> Vec<egui::Event> {
        vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    #[test]
    fn a_spoken_language_is_searched_among_those_of_the_engine() {
        let pick = |start: &str, text: &str, engines: &[LocalAsr]| {
            let mut value = Lang::new(start);
            let mut frames = click();
            if !text.is_empty() {
                frames.push(vec![egui::Event::Text(text.to_owned())]);
            }
            frames.push(key(egui::Key::Enter));
            frames.push(vec![]);
            drive_ui(frames, |ui| {
                speech_lang_combo(ui, "parole", &mut value, engines);
            });
            value.to_string()
        };
        assert_eq!(pick("fr-FR", "ukrainien", &[]), "uk-UA");
        assert_eq!(pick("auto", "", &[]), "auto");
        assert_eq!(pick("auto", "francais", &[]), "fr-FR");
        // Inconnue de Cohere ; code hors liste refusé : rien ne change.
        assert_eq!(pick("fr-FR", "ukrainien", &[LocalAsr::Cohere]), "fr-FR");
        assert_eq!(pick("fr-FR", "cy", &[]), "fr-FR");
        // « automatique » gardé par Gemini reste affiché avec Cohere.
        assert_eq!(pick("auto", "klingon", &[LocalAsr::Cohere]), "auto");
    }

    #[test]
    fn typing_then_enter_chooses_and_typing_alone_changes_nothing() {
        let start = Some(Lang::new("fr"));
        let pick = |text: &str, down: usize, enter: bool| {
            let mut value = start.clone();
            let mut frames = click();
            if !text.is_empty() {
                frames.push(vec![egui::Event::Text(text.to_owned())]);
            }
            frames.extend((0..down).map(|_| key(egui::Key::ArrowDown)));
            if enter {
                frames.push(key(egui::Key::Enter));
            }
            frames.push(vec![]);
            drive(&mut value, frames);
            value.map(|l| l.to_string())
        };
        assert_eq!(pick("suédois", 0, true).as_deref(), Some("sv"));
        assert_eq!(pick("chinois", 1, true).as_deref(), Some("zh-Hant"));
        // Langue hors liste, par son code.
        assert_eq!(pick("cy", 0, true).as_deref(), Some("cy"));
        // Rien n'est appliqué avant le choix ; recherche sans résultat.
        assert_eq!(pick("suédois", 0, false).as_deref(), Some("fr"));
        assert_eq!(pick("klingon", 0, true).as_deref(), Some("fr"));
        // Entrée sans recherche : le choix actuel est gardé.
        assert_eq!(pick("", 0, true).as_deref(), Some("fr"));
    }
}
