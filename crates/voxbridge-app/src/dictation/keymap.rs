//! Table caractère → touches, d'après la disposition active du clavier.
//!
//! La frappe passe par le portail RemoteDesktop en codes de touche evdev :
//! Mutter ne tape correctement un keysym que s'il existe dans la disposition,
//! et seulement aux niveaux 1 et 3 (spike S-h §7 : « ë » sorti en « $ »).
//! On calcule donc soi-même touche, Maj et AltGr (niveau 3), ou une touche
//! morte suivie de la lettre. La table des touches est lue par XKB sur
//! XWayland (x11rb, sans code `unsafe` ; spike S-h §18), pour la disposition
//! que GNOME applique ([`super::gnome_keyboard`]) ; les signes absents sont
//! remplacés (’ → ', — → -), les autres signalés.

use std::collections::HashMap;

use x11rb::protocol::xkb::{ConnectionExt as _, ID, MapPart, NameDetail};
use x11rb::protocol::xproto::ConnectionExt as _;

use super::gnome_keyboard;

/// Masques X des modificateurs : Maj, Verr. Maj, Mod5 (niveau 3 : AltGr
/// pour toutes les dispositions de xkeyboard-config).
const SHIFT_MASK: u16 = 0x01;
const LEVEL3_MASK: u16 = 0x80;
/// Keysyms des touches de modificateur.
const SHIFT_L: u32 = 0xffe1;
const CAPS_LOCK: u32 = 0xffe5;
const ISO_LEVEL3_SHIFT: u32 = 0xfe03;
/// Touche Maj gauche (evdev) si la disposition ne la nomme pas.
const KEY_LEFTSHIFT: u32 = 42;
/// AltGr (evdev), préférée pour le niveau 3 : XKB déclare aussi une touche
/// virtuelle `<LVL3>` (evdev 84) qu'aucun clavier ne porte ; la frappe
/// validée au spike S-h §7 passait par 100.
const KEY_RIGHTALT: u32 = 100;

/// Une touche de la disposition : code evdev, puis par niveau le keysym et
/// les modificateurs qui y mènent (`None` : niveau inaccessible).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyLevels {
    pub code: u32,
    pub levels: Vec<(u32, Option<u16>)>,
}

/// Touche et modificateurs d'un caractère.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stroke {
    code: u32,
    shift: bool,
    level3: bool,
}

impl Stroke {
    fn cost(self) -> u8 {
        u8::from(self.shift) + u8::from(self.level3)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typing {
    Direct(Stroke),
    /// Touche morte puis lettre de base (â = ^ puis a).
    Dead(Stroke, Stroke),
}

/// Disposition lue : comment taper chaque caractère.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    chars: HashMap<char, Typing>,
    shift: u32,
    level3: Option<u32>,
    /// Touche Verr. Maj si le verrouillage est actif (désactivé le temps de
    /// taper, puis remis).
    caps_lock: Option<u32>,
}

/// Événements de touche : (code evdev, enfoncée).
pub type KeyEvents = Vec<(u32, bool)>;

impl Keymap {
    /// Lit la disposition active : la table des touches sur XWayland
    /// (`DISPLAY`), la disposition choisie et le Verr. Maj chez GNOME.
    pub async fn load() -> Result<Self, String> {
        let layout = gnome_keyboard::active_layout().await;
        Self::read(layout.as_deref(), gnome_keyboard::caps_lock())
    }

    fn read(layout: Option<&str>, caps: Option<bool>) -> Result<Self, String> {
        let colon = crate::i18n::colon();
        let (conn, _) = x11rb::connect(None).map_err(|e| format!("XWayland{colon}{e}"))?;
        let err = |e: &dyn std::fmt::Display| format!("XKB{colon}{e}");
        let ext = conn
            .xkb_use_extension(1, 0)
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        if !ext.supported {
            return Err(crate::i18n::tr!("dictation_keymap.xkb_missing_from_xwayland").into());
        }
        let device = ID::USE_CORE_KBD.into();
        let state = conn
            .xkb_get_state(device)
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        let parts = MapPart::KEY_TYPES | MapPart::KEY_SYMS;
        let reply = conn
            .xkb_get_map(
                device,
                parts,
                MapPart::from(0u16),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0u16.into(),
                0,
                0,
                0,
                0,
                0,
                0,
            )
            .map_err(|e| err(&e))?
            .reply()
            .map_err(|e| err(&e))?;
        let types = reply
            .map
            .types_rtrn
            .ok_or(crate::i18n::tr!("dictation_keymap.xkb_key_types_missing"))?;
        let syms = reply
            .map
            .syms_rtrn
            .ok_or(crate::i18n::tr!("dictation_keymap.xkb_symbols_missing"))?;
        // Sans nom de GNOME, ou introuvable ici : le groupe de XWayland.
        let named = layout.and_then(|layout| {
            let names = conn.xkb_get_names(device, NameDetail::SYMBOLS);
            let atom = names.ok()?.reply().ok()?.value_list.symbols_name?;
            let symbols = conn.get_atom_name(atom).ok()?.reply().ok()?.name;
            gnome_keyboard::group_of(&String::from_utf8_lossy(&symbols), layout)
        });
        let group = named.unwrap_or_else(|| usize::from(u8::from(state.group)));
        let mut keys = Vec::new();
        for (i, km) in syms.iter().enumerate() {
            let x_code = u32::from(reply.first_key_sym) + i as u32;
            let groups = usize::from(km.group_info & 0x0f);
            if groups == 0 || km.width == 0 || x_code < 8 {
                continue;
            }
            // Groupe actif, ramené dans ceux de la touche.
            let g = group % groups;
            let Some(kt) = types.get(usize::from(km.kt_index[g])) else {
                continue;
            };
            let width = usize::from(km.width);
            let levels = (0..width.min(usize::from(kt.num_levels)))
                .map(|level| {
                    let keysym = km.syms.get(g * width + level).copied().unwrap_or(0);
                    let mods = if level == 0 {
                        Some(0)
                    } else {
                        kt.map
                            .iter()
                            .filter(|e| e.active && usize::from(e.level) == level)
                            .map(|e| u16::from(e.mods_mask))
                            .min_by_key(|m| m.count_ones())
                    };
                    (keysym, mods)
                })
                .collect();
            keys.push(KeyLevels {
                code: x_code - 8,
                levels,
            });
        }
        let caps_locked = caps.unwrap_or_else(|| u16::from(state.locked_mods) & 0x02 != 0);
        Ok(Self::from_keys(&keys, caps_locked))
    }

    /// Table construite à partir des touches de la disposition.
    pub fn from_keys(keys: &[KeyLevels], caps_locked: bool) -> Self {
        let mut chars: HashMap<char, Typing> = HashMap::new();
        let mut dead: HashMap<u32, Stroke> = HashMap::new();
        let mut shift = None;
        let mut level3 = None;
        let mut caps_lock = None;
        for key in keys {
            for &(keysym, mods) in &key.levels {
                let Some(mods) = mods else { continue };
                // Niveaux qui exigent d'autres modificateurs (Verr. Num…) : écartés.
                if mods & !(SHIFT_MASK | LEVEL3_MASK) != 0 {
                    continue;
                }
                let stroke = Stroke {
                    code: key.code,
                    shift: mods & SHIFT_MASK != 0,
                    level3: mods & LEVEL3_MASK != 0,
                };
                if mods == 0 {
                    match keysym {
                        SHIFT_L => {
                            shift.get_or_insert(key.code);
                        }
                        ISO_LEVEL3_SHIFT if level3 != Some(KEY_RIGHTALT) => {
                            if level3.is_none() || key.code == KEY_RIGHTALT {
                                level3 = Some(key.code);
                            }
                        }
                        CAPS_LOCK => {
                            caps_lock.get_or_insert(key.code);
                        }
                        _ => {}
                    }
                }
                if (0xfe50..=0xfe8f).contains(&keysym) {
                    keep_simplest(dead.entry(keysym), stroke);
                } else if let Some(c) = keysym_char(keysym) {
                    match chars.get(&c) {
                        Some(Typing::Direct(old)) if old.cost() <= stroke.cost() => {}
                        _ => {
                            chars.insert(c, Typing::Direct(stroke));
                        }
                    }
                }
            }
        }
        if level3.is_none() {
            // Sans touche AltGr, le niveau 3 est inaccessible.
            chars.retain(|_, t| !matches!(t, Typing::Direct(s) if s.level3));
            dead.retain(|_, s| !s.level3);
        }
        // Lettres accentuées absentes : touche morte + lettre.
        for &(accented, dead_keysym, base) in DEAD_COMPOSE {
            if chars.contains_key(&accented) {
                continue;
            }
            if let (Some(&d), Some(Typing::Direct(b))) = (dead.get(&dead_keysym), chars.get(&base))
            {
                chars.insert(accented, Typing::Dead(d, *b));
            }
        }
        Self {
            chars,
            shift: shift.unwrap_or(KEY_LEFTSHIFT),
            level3,
            caps_lock: caps_lock.filter(|_| caps_locked),
        }
    }

    /// Frappe arrêtée après `sent` (des [`Self::events`]) : de quoi rallumer
    /// Verr. Maj, resté éteint.
    pub fn restore_caps(&self, sent: &[(u32, bool)]) -> KeyEvents {
        match self.caps_lock {
            Some(caps) if sent.iter().filter(|&&e| e == (caps, true)).count() % 2 == 1 => {
                vec![(caps, true), (caps, false)]
            }
            _ => Vec::new(),
        }
    }

    /// Événements de touche pour taper `text`, et les caractères que la
    /// disposition ne permet pas de taper (laissés de côté).
    pub fn events(&self, text: &str) -> (KeyEvents, Vec<char>) {
        let mut events = Vec::new();
        let mut missing = Vec::new();
        if let Some(caps) = self.caps_lock {
            events.extend([(caps, true), (caps, false)]);
        }
        for c in text.chars() {
            if let Some(typing) = self.chars.get(&c) {
                self.push(&mut events, *typing);
                continue;
            }
            match replacement(c) {
                Some(subst) if subst.chars().all(|s| self.chars.contains_key(&s)) => {
                    for s in subst.chars() {
                        self.push(&mut events, self.chars[&s]);
                    }
                }
                _ => missing.push(c),
            }
        }
        if let Some(caps) = self.caps_lock {
            events.extend([(caps, true), (caps, false)]);
        }
        (events, missing)
    }

    fn push(&self, events: &mut KeyEvents, typing: Typing) {
        match typing {
            Typing::Direct(s) => self.push_stroke(events, s),
            Typing::Dead(d, b) => {
                self.push_stroke(events, d);
                self.push_stroke(events, b);
            }
        }
    }

    fn push_stroke(&self, events: &mut KeyEvents, s: Stroke) {
        let level3 = self.level3.filter(|_| s.level3);
        let shift = s.shift.then_some(self.shift);
        events.extend(level3.map(|k| (k, true)));
        events.extend(shift.map(|k| (k, true)));
        events.extend([(s.code, true), (s.code, false)]);
        events.extend(shift.map(|k| (k, false)));
        events.extend(level3.map(|k| (k, false)));
    }
}

fn keep_simplest(entry: std::collections::hash_map::Entry<'_, u32, Stroke>, stroke: Stroke) {
    use std::collections::hash_map::Entry;
    match entry {
        Entry::Occupied(mut e) => {
            if stroke.cost() < e.get().cost() {
                e.insert(stroke);
            }
        }
        Entry::Vacant(e) => {
            e.insert(stroke);
        }
    }
}

/// Keysym → caractère : Latin-1 tel quel, keysyms Unicode, et les anciens
/// keysyms des signes du français absents de Latin-1.
fn keysym_char(keysym: u32) -> Option<char> {
    match keysym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(keysym),
        0x0100_0100..=0x0110_ffff => char::from_u32(keysym - 0x0100_0000),
        0x13bc => Some('Œ'),
        0x13bd => Some('œ'),
        0x13be => Some('Ÿ'),
        0x20ac => Some('€'),
        _ => None,
    }
}

/// Signes remplacés quand la disposition ne les a pas.
fn replacement(c: char) -> Option<&'static str> {
    Some(match c {
        '’' | '‘' | '‛' | '′' => "'",
        '“' | '”' | '„' | '″' => "\"",
        '«' => "\"",
        '»' => "\"",
        '—' | '–' | '‐' | '‑' | '−' => "-",
        '…' => "...",
        '\u{a0}' | '\u{202f}' | '\u{2009}' | '\n' | '\t' => " ",
        'œ' => "oe",
        'Œ' => "OE",
        _ => return None,
    })
}

/// Plus d'une lettre ou d'un chiffre de `text` sur cinq manque au clavier
/// (`missing`, rendu par [`Keymap::events`]) : ce qui serait tapé ne serait pas
/// le texte dicté (autre écriture). En dessous, il est tapé, puis signalé.
pub fn mostly_missing(text: &str, missing: &[char]) -> bool {
    let wanted = text.chars().filter(|c| c.is_alphanumeric()).count();
    let lost = missing.iter().filter(|c| c.is_alphanumeric()).count();
    lost * 5 > wanted
}

const DEAD_GRAVE: u32 = 0xfe50;
const DEAD_ACUTE: u32 = 0xfe51;
const DEAD_CIRCUMFLEX: u32 = 0xfe52;
const DEAD_TILDE: u32 = 0xfe53;
const DEAD_DIAERESIS: u32 = 0xfe57;

/// Lettres accentuées tapées par touche morte : (lettre, touche morte, base).
const DEAD_COMPOSE: &[(char, u32, char)] = &[
    ('à', DEAD_GRAVE, 'a'),
    ('è', DEAD_GRAVE, 'e'),
    ('ì', DEAD_GRAVE, 'i'),
    ('ò', DEAD_GRAVE, 'o'),
    ('ù', DEAD_GRAVE, 'u'),
    ('À', DEAD_GRAVE, 'A'),
    ('È', DEAD_GRAVE, 'E'),
    ('Ì', DEAD_GRAVE, 'I'),
    ('Ò', DEAD_GRAVE, 'O'),
    ('Ù', DEAD_GRAVE, 'U'),
    ('á', DEAD_ACUTE, 'a'),
    ('é', DEAD_ACUTE, 'e'),
    ('í', DEAD_ACUTE, 'i'),
    ('ó', DEAD_ACUTE, 'o'),
    ('ú', DEAD_ACUTE, 'u'),
    ('ý', DEAD_ACUTE, 'y'),
    ('Á', DEAD_ACUTE, 'A'),
    ('É', DEAD_ACUTE, 'E'),
    ('Í', DEAD_ACUTE, 'I'),
    ('Ó', DEAD_ACUTE, 'O'),
    ('Ú', DEAD_ACUTE, 'U'),
    ('Ý', DEAD_ACUTE, 'Y'),
    ('â', DEAD_CIRCUMFLEX, 'a'),
    ('ê', DEAD_CIRCUMFLEX, 'e'),
    ('î', DEAD_CIRCUMFLEX, 'i'),
    ('ô', DEAD_CIRCUMFLEX, 'o'),
    ('û', DEAD_CIRCUMFLEX, 'u'),
    ('Â', DEAD_CIRCUMFLEX, 'A'),
    ('Ê', DEAD_CIRCUMFLEX, 'E'),
    ('Î', DEAD_CIRCUMFLEX, 'I'),
    ('Ô', DEAD_CIRCUMFLEX, 'O'),
    ('Û', DEAD_CIRCUMFLEX, 'U'),
    ('ã', DEAD_TILDE, 'a'),
    ('ñ', DEAD_TILDE, 'n'),
    ('õ', DEAD_TILDE, 'o'),
    ('Ã', DEAD_TILDE, 'A'),
    ('Ñ', DEAD_TILDE, 'N'),
    ('Õ', DEAD_TILDE, 'O'),
    ('ä', DEAD_DIAERESIS, 'a'),
    ('ë', DEAD_DIAERESIS, 'e'),
    ('ï', DEAD_DIAERESIS, 'i'),
    ('ö', DEAD_DIAERESIS, 'o'),
    ('ü', DEAD_DIAERESIS, 'u'),
    ('ÿ', DEAD_DIAERESIS, 'y'),
    ('Ä', DEAD_DIAERESIS, 'A'),
    ('Ë', DEAD_DIAERESIS, 'E'),
    ('Ï', DEAD_DIAERESIS, 'I'),
    ('Ö', DEAD_DIAERESIS, 'O'),
    ('Ü', DEAD_DIAERESIS, 'U'),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Extrait d'une disposition AZERTY (fr latin9), codes evdev du spike
    /// S-h §7 et §18 : niveaux (keysym, modificateurs).
    fn azerty() -> Vec<KeyLevels> {
        let key = |code, levels: &[(u32, u16)]| KeyLevels {
            code,
            levels: levels.iter().map(|&(k, m)| (k, Some(m))).collect(),
        };
        vec![
            key(16, &[(0x61, 0), (0x41, 1), (0xe6, 0x80), (0xc6, 0x81)]), // a A æ Æ
            key(18, &[(0x65, 0), (0x45, 1), (0x20ac, 0x80)]),             // e E €
            key(23, &[(0x69, 0), (0x49, 1)]),                             // i I
            key(24, &[(0x6f, 0), (0x4f, 1), (0x13bd, 0x80), (0x13bc, 0x81)]), // o O œ Œ
            key(3, &[(0xe9, 0), (0x32, 1), (0x7e, 0x80), (0xc9, 0x81)]),  // é 2 ~ É
            key(10, &[(0xe7, 0), (0x39, 1), (0x5e, 0x80), (0xc7, 0x81)]), // ç 9 ^ Ç
            key(5, &[(0x27, 0), (0x34, 1), (0x7b, 0x80)]),                // ' 4 {
            key(7, &[(0x2d, 0), (0x36, 1), (0x7c, 0x80)]),                // - 6 |
            key(52, &[(0x3b, 0), (0x2e, 1)]),                             // ; .
            key(26, &[(DEAD_CIRCUMFLEX, 0), (DEAD_DIAERESIS, 1)]),        // ^ ¨ (mortes)
            key(57, &[(0x20, 0)]),                                        // espace
            key(42, &[(SHIFT_L, 0)]),
            key(58, &[(CAPS_LOCK, 0)]),
            // Touche virtuelle <LVL3> puis AltGr : AltGr retenue.
            key(84, &[(ISO_LEVEL3_SHIFT, 0)]),
            key(100, &[(ISO_LEVEL3_SHIFT, 0)]),
            // Pavé numérique : niveau 2 sous Verr. Num (masque 0x10), écarté.
            key(79, &[(0xff9c, 0), (0x31, 0x10)]),
        ]
    }

    #[test]
    fn letters_take_shift_and_altgr_from_the_layout() {
        let map = Keymap::from_keys(&azerty(), false);
        let (events, missing) = map.events("eÉ€");
        assert!(missing.is_empty());
        assert_eq!(
            events,
            [
                (18, true),
                (18, false),
                // É : Maj + AltGr (niveau 4), comme l'essai réussi du spike.
                (100, true),
                (42, true),
                (3, true),
                (3, false),
                (42, false),
                (100, false),
                // € : AltGr.
                (100, true),
                (18, true),
                (18, false),
                (100, false),
            ]
        );
    }

    #[test]
    fn absent_accents_use_the_dead_key() {
        let map = Keymap::from_keys(&azerty(), false);
        let (events, missing) = map.events("âï");
        assert!(missing.is_empty());
        assert_eq!(
            events,
            [
                (26, true),
                (26, false),
                (16, true),
                (16, false),
                (42, true),
                (26, true),
                (26, false),
                (42, false),
                (23, true),
                (23, false),
            ]
        );
    }

    #[test]
    fn missing_signs_are_replaced_or_reported() {
        let map = Keymap::from_keys(&azerty(), false);
        let (events, missing) = map.events("l’—\u{a0}漢");
        // « l » n'est pas dans l'extrait ; ’ → ', — → -, espace insécable → espace.
        assert_eq!(missing, ['l', '漢']);
        assert_eq!(
            events,
            [
                (5, true),
                (5, false),
                (7, true),
                (7, false),
                (57, true),
                (57, false)
            ]
        );
        // Œ existe dans la disposition : tapé tel quel.
        assert!(map.events("Œ").1.is_empty());
    }

    #[test]
    fn caps_lock_is_released_while_typing() {
        let map = Keymap::from_keys(&azerty(), true);
        let (events, _) = map.events("a");
        assert_eq!(
            events,
            [
                (58, true),
                (58, false),
                (16, true),
                (16, false),
                (58, true),
                (58, false)
            ]
        );
        // Frappe arrêtée en route : Verr. Maj, éteint au début, est rallumé.
        assert_eq!(map.restore_caps(&events[..3]), [(58, true), (58, false)]);
        assert_eq!(map.restore_caps(&events[..5]), []);
        assert_eq!(map.restore_caps(&events), []);
        assert_eq!(map.restore_caps(&[]), []);
        assert_eq!(Keymap::from_keys(&azerty(), false).events("a").0.len(), 2);
    }

    #[test]
    fn keypad_and_level3_without_altgr_are_left_out() {
        let mut keys = azerty();
        let map = Keymap::from_keys(&keys, false);
        // « 1 » n'existe qu'au pavé numérique sous Verr. Num.
        assert_eq!(map.events("1").1, ['1']);
        keys.retain(|k| k.code != 100 && k.code != 84);
        let map = Keymap::from_keys(&keys, false);
        assert_eq!(map.events("€~").1, ['€', '~']);
        assert!(map.events("2É").1 == ['É']);
    }

    #[test]
    fn simplest_stroke_wins() {
        // ^ direct (niveau 3 de la touche 10) et ^ mort (touche 26) : le
        // caractère direct « ^ » garde la touche 10, les accents la touche morte.
        let map = Keymap::from_keys(&azerty(), false);
        let (events, _) = map.events("^");
        assert_eq!(events, [(100, true), (10, true), (10, false), (100, false)]);
    }

    #[test]
    fn keysyms_to_chars() {
        assert_eq!(keysym_char(0x41), Some('A'));
        assert_eq!(keysym_char(0xe9), Some('é'));
        assert_eq!(keysym_char(0x0100_2019), Some('’'));
        assert_eq!(keysym_char(0x13bd), Some('œ'));
        assert_eq!(keysym_char(0x20ac), Some('€'));
        assert_eq!(keysym_char(ISO_LEVEL3_SHIFT), None);
        assert_eq!(keysym_char(0x7f), None);
    }

    /// Une autre écriture n'est pas tapée en morceaux ; une lettre absente dans
    /// une phrase ne la bloque pas.
    #[test]
    fn another_script_is_not_typed_in_pieces() {
        let lost = |text: &str, absent: fn(char) -> bool| {
            let missing: Vec<char> = text.chars().filter(|&c| absent(c)).collect();
            mostly_missing(text, &missing)
        };
        let not_latin = |c: char| !c.is_ascii();
        assert!(lost("Привет, как дела?", not_latin));
        assert!(lost("你好，世界。", not_latin));
        assert!(lost("Открой Google", not_latin));
        assert!(!lost("El niño duerme en la casa.", not_latin));
        assert!(!lost("Bonjour à tous — merci.", not_latin));
        assert!(!lost("…", not_latin));
    }
}
