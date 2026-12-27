//! Polices de l'interface : celles du texte et des icônes, puis, à la
//! demande, une police du système par écriture qu'elles n'ont pas
//! ([`Script`]).
//!
//! La demande vient de ce qui est dessiné : [`Watch`] lit le texte de chaque
//! image, d'où qu'il vienne (phrase traduite, nom d'une appli ou d'un
//! fichier, saisie), et la fait redessiner avec la police avant qu'elle se
//! voie.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::epaint::text::VariationCoords;
use eframe::egui::{self, FontData, FontDefinitions, FontFamily, LayerId, Shape};
use voxbridge_core::config::Lang;
use voxbridge_core::sync::LockExt as _;

/// Polices d'interface déjà installées (Warp utilise Roboto, absente ici) :
/// première paire (normale, demi-grasse) lisible. Fichiers statiques : une
/// police variable ne donnerait que sa graisse par défaut.
const UI_FONTS: &[(&str, &str)] = &[
    (
        "/usr/share/fonts/truetype/lato/Lato-Regular.ttf",
        "/usr/share/fonts/truetype/lato/Lato-Semibold.ttf",
    ),
    (
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
        "/usr/share/fonts/truetype/ubuntu/Ubuntu-M.ttf",
    ),
];

/// Famille demi-grasse.
pub(crate) const SEMIBOLD: &str = "demi-gras";

/// Fichiers Noto Sans CJK connus ; ailleurs, fontconfig la trouve.
const CJK_FONTS: &[&str] = &[
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
];

/// Face demandée d'une police CJK : son rang dans les collections
/// `NotoSansCJK` connues et la langue pour fontconfig. Les mêmes caractères
/// s'écrivent autrement en Chine et au Japon.
type CjkFace = (u32, &'static str);

/// Celle que demande la langue de l'interface (catalogue), sinon celle du
/// chinois simplifié.
fn cjk_face() -> CjkFace {
    crate::i18n::ui().cjk().unwrap_or((2, "zh-cn"))
}

// ------------------------------------------------------- écritures

/// Écriture que les polices de l'interface n'ont pas (elles ont le latin, le
/// grec et le cyrillique).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Script {
    Arabic,
    Armenian,
    Bengali,
    /// Chinois, japonais et coréen : la même police.
    Cjk,
    Devanagari,
    Ethiopic,
    Georgian,
    Gujarati,
    Gurmukhi,
    Hebrew,
    Kannada,
    Khmer,
    Lao,
    Malayalam,
    Myanmar,
    Odia,
    Sinhala,
    Tamil,
    Telugu,
    Thai,
}

/// Premier caractère d'une de ces écritures ; en UTF-8, tout ce qui suit
/// commence par un octet d'au moins [`FIRST_BYTE`].
const FIRST: char = '\u{0530}';
const FIRST_BYTE: u8 = 0xD4;

impl Script {
    /// L'écriture de `c`, si elle demande sa police.
    fn of(c: char) -> Option<Self> {
        if c < FIRST {
            return None;
        }
        Some(match c as u32 {
            0x0530..=0x058F => Self::Armenian,
            0x0590..=0x05FF => Self::Hebrew,
            0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFE => Self::Arabic,
            0x0900..=0x097F => Self::Devanagari,
            0x0980..=0x09FF => Self::Bengali,
            0x0A00..=0x0A7F => Self::Gurmukhi,
            0x0A80..=0x0AFF => Self::Gujarati,
            0x0B00..=0x0B7F => Self::Odia,
            0x0B80..=0x0BFF => Self::Tamil,
            0x0C00..=0x0C7F => Self::Telugu,
            0x0C80..=0x0CFF => Self::Kannada,
            0x0D00..=0x0D7F => Self::Malayalam,
            0x0D80..=0x0DFF => Self::Sinhala,
            0x0E00..=0x0E7F => Self::Thai,
            0x0E80..=0x0EFF => Self::Lao,
            0x1000..=0x109F => Self::Myanmar,
            0x10A0..=0x10FF | 0x1C90..=0x1CBF => Self::Georgian,
            0x1200..=0x139F | 0x2D80..=0x2DDF => Self::Ethiopic,
            0x1780..=0x17FF => Self::Khmer,
            0x1100..=0x11FF      // jamo coréens
            | 0x2E80..=0x2FDF    // radicaux
            | 0x3000..=0x30FF    // ponctuation CJK, hiragana, katakana
            | 0x3130..=0x318F    // jamo de compatibilité
            | 0x3400..=0x4DBF    // extension A
            | 0x4E00..=0x9FFF    // idéogrammes unifiés
            | 0xAC00..=0xD7AF    // syllabes hangûl
            | 0xF900..=0xFAFF    // compatibilité
            | 0xFF00..=0xFFEF    // pleine chasse
            | 0x20000..=0x2FA1F  // extensions B et suivantes
                => Self::Cjk,
            _ => return None,
        })
    }

    /// L'écriture de `language`, si elle demande sa police.
    pub(crate) fn of_language(language: &Lang) -> Option<Self> {
        Some(match language.primary().as_str() {
            "ar" | "fa" | "ur" | "sd" => Self::Arabic,
            "hy" => Self::Armenian,
            "bn" | "as" => Self::Bengali,
            "zh" | "cmn" | "yue" | "ja" | "ko" => Self::Cjk,
            "hi" | "mr" | "ne" => Self::Devanagari,
            "am" => Self::Ethiopic,
            "ka" => Self::Georgian,
            "gu" => Self::Gujarati,
            "pa" => Self::Gurmukhi,
            "he" => Self::Hebrew,
            "kn" => Self::Kannada,
            "km" => Self::Khmer,
            "lo" => Self::Lao,
            "ml" => Self::Malayalam,
            "my" => Self::Myanmar,
            "or" => Self::Odia,
            "si" => Self::Sinhala,
            "ta" => Self::Tamil,
            "te" => Self::Telugu,
            "th" => Self::Thai,
            _ => return None,
        })
    }

    /// Langues à demander à fontconfig, celle qui a le plus de lettres
    /// d'abord : un mot écrit avec deux polices ne se lie pas.
    fn asked(self) -> &'static [&'static str] {
        match self {
            Self::Arabic => &["ur", "fa", "ar"],
            Self::Armenian => &["hy"],
            Self::Bengali => &["as", "bn"],
            Self::Cjk => &["zh-cn", "ja", "ko"],
            Self::Devanagari => &["ne", "hi"],
            Self::Ethiopic => &["am"],
            Self::Georgian => &["ka"],
            Self::Gujarati => &["gu"],
            Self::Gurmukhi => &["pa"],
            Self::Hebrew => &["he"],
            Self::Kannada => &["kn"],
            Self::Khmer => &["km"],
            Self::Lao => &["lo"],
            Self::Malayalam => &["ml"],
            Self::Myanmar => &["my"],
            Self::Odia => &["or"],
            Self::Sinhala => &["si"],
            Self::Tamil => &["ta"],
            Self::Telugu => &["te"],
            Self::Thai => &["th"],
        }
    }

    /// Écriture de droite à gauche : egui dessine bien chaque mot, mais les
    /// range de gauche à droite.
    pub(crate) fn right_to_left(self) -> bool {
        matches!(self, Self::Arabic | Self::Hebrew)
    }

    /// Aucune police de ce système ne l'écrit.
    pub(crate) fn missing(self) -> bool {
        system_font(self, cjk_face()).is_none()
    }
}

// ------------------------------------------------------- fichiers

/// Un fichier de police et le rang de la face voulue dans ce fichier.
type Located = (PathBuf, u32);
/// Ce qui a été cherché, par écriture (et face, pour le CJK).
type Searched = BTreeMap<(Script, Option<u32>), Option<Located>>;

/// Police du système pour `script`, cherchée une seule fois ; `None` : il n'en
/// a pas. `face` ne sert qu'au CJK.
fn system_font(script: Script, face: CjkFace) -> Option<Located> {
    static SEARCHED: Mutex<Searched> = Mutex::new(BTreeMap::new());
    let cjk = (script == Script::Cjk).then_some(face);
    let key = (script, cjk.map(|(rank, _)| rank));
    let find = || {
        if let Some((rank, _)) = cjk
            && let Some(known) = CJK_FONTS.iter().find(|path| opens(path, rank))
        {
            return Some((known.into(), rank));
        }
        let first = cjk.map(|(_, language)| language);
        first
            .iter()
            .chain(script.asked())
            .filter_map(|language| matched(language))
            .find(|(path, face)| opens(path, *face))
    };
    SEARCHED.locked().entry(key).or_insert_with(find).clone()
}

/// Police que fontconfig donne pour `language`, si elle l'écrit : il en rend
/// toujours une.
fn matched(language: &str) -> Option<Located> {
    let out = voxbridge_paths::command("fc-match")
        .args(["-f", "%{file}\n%{index}\n%{lang}"])
        .arg(format!("sans-serif:lang={language}"))
        .output()
        .ok()?;
    let (file, index) = chosen(std::str::from_utf8(&out.stdout).ok()?, language)?;
    Some((file.into(), index))
}

/// Fichier et face dans la réponse de `fc-match`, si `language` est parmi les
/// langues de la police. D'une police variable, `%{index}` dit aussi la
/// graisse, dans ses 16 bits du haut.
fn chosen<'a>(answer: &'a str, language: &str) -> Option<(&'a str, u32)> {
    let mut lines = answer.lines();
    let (file, index, languages) = (lines.next()?, lines.next()?, lines.next()?);
    if languages.split('|').all(|l| l != language) {
        return None;
    }
    let index: u32 = index.trim().parse().ok()?;
    Some((file, index & 0xFFFF))
}

/// egui sait-il lire la face `face` de ce fichier ? Il s'arrête sur une
/// police d'un autre format, comme sur une face que le fichier n'a pas.
fn opens(path: impl AsRef<Path>, face: u32) -> bool {
    let read = |file: File| {
        let word = |at: u64| {
            let mut bytes = [0; 4];
            file.read_exact_at(&mut bytes, at).ok()?;
            Some(bytes)
        };
        let number = |at| word(at).map(|b| u64::from(u32::from_be_bytes(b)));
        let face = u64::from(face);
        // Plusieurs faces dans un fichier : leur nombre, puis où est chacune.
        let (count, start) = match word(0)? {
            [b't', b't', b'c', b'f'] => (number(8)?, number(12 + 4 * face)),
            _ => (1, Some(0)),
        };
        let start = start.filter(|_| face < count)?;
        // L'en-tête d'une face fait douze octets.
        word(start + 8)?;
        Some([[0, 1, 0, 0], *b"OTTO", *b"true"].contains(&word(start)?))
    };
    File::open(path).ok().and_then(read).unwrap_or_default()
}

/// Un fichier lu une fois et gardé jusqu'à la fermeture (une police peut
/// servir à plusieurs écritures) : egui copie les octets d'une police qu'il ne
/// sait pas permanente.
fn font_file(path: impl AsRef<Path>) -> Option<&'static [u8]> {
    static FILES: Mutex<BTreeMap<PathBuf, &'static [u8]>> = Mutex::new(BTreeMap::new());
    let path = path.as_ref();
    let mut files = FILES.locked();
    if let Some(bytes) = files.get(path) {
        return Some(bytes);
    }
    let bytes: &'static [u8] = std::fs::read(path).ok()?.leak();
    files.insert(path.to_owned(), bytes);
    Some(bytes)
}

/// Polices choisies en tête, celles d'egui derrière en secours : elles seules
/// ont les symboles (▶ ⏹ ✔ ⚠) ; puis celles des écritures `scripts`.
/// Monospace : Hack, comme Warp (déjà dans egui).
fn definitions(scripts: &[Script], face: CjkFace) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut regular = fonts
        .families
        .remove(&FontFamily::Proportional)
        .unwrap_or_default();
    let mut semibold = regular.clone();
    let mut add = |name: &str, data: FontData| {
        fonts.font_data.insert(name.to_owned(), Arc::new(data));
    };
    // Icônes Phosphor derrière les polices de texte, avant celles d'egui
    // (qui ont d'autres symboles dans la même zone privée).
    add("icones", crate::icons::font());
    for family in [&mut regular, &mut semibold] {
        family.insert(0, "icones".into());
    }
    let pair = UI_FONTS
        .iter()
        .filter(|(regular, bold)| opens(regular, 0) && opens(bold, 0))
        .find_map(|(regular, bold)| Some((font_file(regular)?, font_file(bold)?)));
    if let Some((plain, bold)) = pair {
        add("ui", FontData::from_static(plain));
        add("ui-demi-gras", FontData::from_static(bold));
        regular.insert(0, "ui".into());
        semibold.insert(0, "ui-demi-gras".into());
    }
    for &script in scripts {
        let Some((bytes, index)) =
            system_font(script, face).and_then(|(path, index)| Some((font_file(path)?, index)))
        else {
            continue;
        };
        let mut data = FontData::from_static(bytes);
        data.index = index;
        // Une police variable s'ouvre à sa graisse par défaut, parfois la plus
        // fine ; sans effet sur les autres.
        data.tweak.coords = VariationCoords::new([(b"wght", 400.0)]);
        let name = format!("{script:?}");
        add(&name, data);
        for family in [&mut regular, &mut semibold] {
            let at = match script {
                Script::Cjk => before_emoji(family),
                _ => family.len(),
            };
            family.insert(at, name.clone());
        }
    }
    fonts.families.insert(FontFamily::Proportional, regular);
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    fonts
}

/// Place de la police CJK : avant celle des emoji d'egui, qui dessine aussi
/// des « ！（）？ » et des chiffres pleine largeur et passerait sinon devant
/// ceux du chinois. Les symboles des autres polices gardent leur place.
fn before_emoji(family: &[String]) -> usize {
    let at = family.iter().position(|f| f == "emoji-icon-font");
    at.unwrap_or(family.len())
}

// ------------------------------------------------------- à la demande

/// Met les polices en service sur `ctx`, et ce qui charge les autres (une
/// seule fois, quel que soit le nombre d'appels).
pub(crate) fn install(ctx: &egui::Context) {
    ctx.add_plugin(Watch {
        face: cjk_face(),
        scripts: Vec::new(),
    });
}

/// Charge la police d'une écriture à son premier caractère dessiné, et la
/// garde. Celle du chinois, du japonais et du coréen pèse à elle seule des
/// dizaines de mégaoctets : aucune n'est chargée d'avance.
struct Watch {
    face: CjkFace,
    scripts: Vec<Script>,
}

impl Watch {
    /// Écritures de `text` pas encore demandées, ajoutées à `new`.
    fn note(&self, text: &str, new: &mut Vec<Script>) {
        if text.bytes().all(|b| b < FIRST_BYTE) {
            return;
        }
        for script in text.chars().filter_map(Script::of) {
            if !self.scripts.contains(&script) && !new.contains(&script) {
                new.push(script);
            }
        }
    }

    fn look(&self, shape: &Shape, new: &mut Vec<Script>) {
        match shape {
            Shape::Text(text) => self.note(&text.galley.job.text, new),
            Shape::Vec(shapes) => shapes.iter().for_each(|s| self.look(s, new)),
            _ => {}
        }
    }
}

impl egui::Plugin for Watch {
    fn debug_name(&self) -> &'static str {
        "polices_a_la_demande"
    }

    fn setup(&mut self, ctx: &egui::Context) {
        ctx.set_fonts(definitions(&self.scripts, self.face));
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx();
        let mut layers: Vec<LayerId> = ctx.memory(|m| m.layer_ids().collect());
        layers.push(LayerId::background());
        let mut new = Vec::new();
        ctx.graphics(|drawn| {
            for list in layers.into_iter().filter_map(|layer| drawn.get(layer)) {
                for clipped in list.all_entries() {
                    self.look(&clipped.shape, &mut new);
                }
            }
        });
        // La face du CJK suit la langue de l'interface.
        let face = cjk_face();
        let turned = self.face != face && self.scripts.contains(&Script::Cjk);
        self.face = face;
        if new.is_empty() && !turned {
            return;
        }
        self.scripts.append(&mut new);
        ctx.set_fonts(definitions(&self.scripts, face));
        // Cette image est refaite avant de se voir ; sinon la suivante.
        ctx.request_discard("police d'une écriture");
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_names::{LANGUAGES, SPEECH};

    /// Langues proposées que les polices de l'interface écrivent : latin,
    /// grec, cyrillique.
    const WRITTEN: &[&str] = &[
        "af", "ak", "az", "be", "bg", "bs", "ca", "ceb", "cs", "da", "de", "el", "en", "es", "et",
        "eu", "fi", "fil", "fr", "gl", "ha", "hr", "hu", "id", "is", "it", "jv", "kea", "kk", "ky",
        "ln", "lt", "lv", "mk", "mn", "ms", "mt", "nb", "nl", "no", "pl", "pt", "ro", "ru", "rup",
        "rw", "sk", "sl", "sq", "sr", "su", "sv", "sw", "tg", "tr", "uk", "uz", "vi", "zu",
    ];

    /// Une langue ajoutée aux listes dit ici comment elle s'écrit.
    #[test]
    fn every_offered_language_has_its_script() {
        for code in LANGUAGES.iter().chain(SPEECH) {
            let language = Lang::new(*code);
            let written = WRITTEN.contains(&language.primary().as_str());
            assert_ne!(
                written,
                Script::of_language(&language).is_some(),
                "{code} : à classer, dans `WRITTEN` ou dans `Script::of_language`"
            );
        }
    }

    #[test]
    fn a_text_names_its_scripts() {
        let watch = Watch {
            face: cjk_face(),
            scripts: vec![Script::Thai],
        };
        let new = |text: &str| {
            let mut new = Vec::new();
            watch.note(text, &mut new);
            new
        };
        assert_eq!(new("Bonjour, ça va ? Ünïcödé « … » — ’"), []);
        assert_eq!(new("Привет, Γειά, Việt Nam ▶ ⏹ ✔ ⚠ 🙂"), []);
        for text in ["你好", "Bonjour，", "こんにちは", "안녕하세요"] {
            assert_eq!(new(text), [Script::Cjk], "{text}");
        }
        // Une fois chacune, et pas celle déjà demandée.
        assert_eq!(
            new("नमस्ते สวัสดี مرحبا नमस्ते"),
            [Script::Devanagari, Script::Arabic]
        );
        assert_eq!(FIRST.to_string().as_bytes()[0], FIRST_BYTE);
    }

    #[test]
    fn a_font_that_does_not_write_the_language_is_refused() {
        let answer = "/polices/a.ttf\n1\nar|fa|ur";
        assert_eq!(chosen(answer, "fa"), Some(("/polices/a.ttf", 1)));
        assert_eq!(chosen(answer, "hi"), None);
        assert_eq!(chosen("", "hi"), None);
    }

    /// Police variable : fontconfig joint au rang de la face celui de sa
    /// graisse, et egui s'arrête sur un rang que le fichier n'a pas.
    #[test]
    fn a_variable_font_gives_its_face_without_its_weight() {
        let bold = "/polices/a[wght].ttf\n458752\nhi";
        assert_eq!(chosen(bold, "hi"), Some(("/polices/a[wght].ttf", 0)));
        let third = "/polices/a-VF.ttc\n262146\nzh-cn";
        assert_eq!(chosen(third, "zh-cn"), Some(("/polices/a-VF.ttc", 2)));
    }

    /// Une police qu'egui ne lit pas est une police absente.
    #[test]
    fn only_a_face_egui_can_read_is_kept() {
        let dir = std::env::temp_dir().join(format!("voxbridge-polices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dossier d'essai");
        let font = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).expect("écriture");
            path
        };
        let directory = [&[0, 1, 0, 0][..], &[0; 8]].concat();
        let single = font("seule.ttf", &directory);
        assert!(opens(&single, 0) && !opens(&single, 1));

        // Deux faces, la seconde d'un format inconnu.
        let head = [*b"ttcf", [0, 1, 0, 0], [0, 0, 0, 2]].concat();
        let faces = [&head[..], &[0, 0, 0, 20], &[0, 0, 0, 0], &directory].concat();
        let several = font("plusieurs.ttc", &faces);
        assert!(opens(&several, 0) && !opens(&several, 1) && !opens(&several, 2));

        assert!(!opens(font("autre.woff2", b"wOF2 et la suite"), 0));
        assert!(!opens(font("coupee.ttf", &directory[..6]), 0));
        assert!(!opens(dir.join("absente.ttf"), 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La ponctuation chinoise ne vient pas de la police des emoji, et les
    /// symboles des polices d'egui gardent leur place.
    #[test]
    fn the_cjk_face_comes_before_the_emoji_font() {
        let mut list = FontDefinitions::default().families[&FontFamily::Proportional].clone();
        list.insert(before_emoji(&list), "cjk".into());
        let at = |name: &str| list.iter().position(|f| f == name).expect(name);
        assert!(at("Ubuntu-Light") < at("cjk") && at("NotoEmoji-Regular") < at("cjk"));
        assert!(at("cjk") < at("emoji-icon-font"));
    }

    /// Un texte jamais annoncé (nom d'une appli, d'un fichier) a sa police dès
    /// la première image où il se voit, dans une fenêtre comme dans une bulle.
    #[test]
    fn a_drawn_text_gets_its_font_before_it_shows() {
        let texts = [
            ("नमस्ते", Script::Devanagari),
            ("สวัสดี", Script::Thai),
            ("你好", Script::Cjk),
        ];
        for (text, script) in texts {
            if script.missing() {
                eprintln!("pas de police pour {script:?} : rien à essayer");
                continue;
            }
            for in_area in [false, true] {
                let ctx = egui::Context::default();
                install(&ctx);
                // Le nombre de passes d'une image.
                let frame = || {
                    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                        if in_area {
                            egui::Area::new("bulle".into()).show(ui.ctx(), |ui| ui.label(text));
                        } else {
                            ui.label(text);
                        }
                    });
                    output.textures_delta.clear();
                    output.platform_output.num_completed_passes
                };
                // À sa première image, une bulle se mesure sans se dessiner.
                if in_area {
                    assert_eq!(frame(), 1);
                }
                assert_eq!(frame(), 2, "{text}, bulle : {in_area}");
                let c = text.chars().next().expect("un caractère");
                let written = ctx.fonts_mut(|f| f.has_glyph(&egui::FontId::default(), c));
                assert!(written, "{text}, bulle : {in_area}");
                // Chargée une fois : l'image suivante n'est pas refaite.
                assert_eq!(frame(), 1);
            }
        }
    }
}
