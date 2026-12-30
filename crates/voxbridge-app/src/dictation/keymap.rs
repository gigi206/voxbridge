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

use icu_normalizer::ComposingNormalizerBorrowed;
use x11rb::protocol::xkb::{ConnectionExt as _, ID, KeySymMap, KeyType, MapPart, NameDetail};
use x11rb::protocol::xproto::ConnectionExt as _;
use xkeysym::Keysym;

use super::gnome_keyboard;

/// Masques X des modificateurs : Maj, Verr. Maj, Mod5 (niveau 3 : AltGr
/// pour toutes les dispositions de xkeyboard-config).
const SHIFT_MASK: u16 = 0x01;
const LEVEL3_MASK: u16 = 0x80;
/// Keysyms des touches de modificateur.
const SHIFT_L: u32 = 0xffe1;
const CAPS_LOCK: u32 = 0xffe5;
const ISO_LEVEL3_SHIFT: u32 = 0xfe03;
/// Maj gauche (evdev), à défaut de toute touche nommée.
const KEY_LEFTSHIFT: u32 = 42;
/// Touches (evdev) qui peuvent servir de modificateur, la préférée d'abord :
/// une appli X11 peut aussi changer celles-là, et Maj tenue sur Entrée
/// validerait le texte, AltGr tenu sur Super lancerait un raccourci.
/// Maj gauche, Maj droite.
const SHIFT_KEYS: &[u32] = &[KEY_LEFTSHIFT, 54];
/// AltGr, par où passait la frappe validée au spike S-h §7, puis la touche
/// virtuelle `<LVL3>`, qu'aucun clavier ne porte et que XKB déclare toujours :
/// elle sert quand AltGr est réglé sur une autre touche (Alt gauche, Windows…).
const LEVEL3_KEYS: &[u32] = &[100, 84];
/// Verr. Maj, puis là où les options de GNOME l'échangent : Échap, Ctrl gauche.
const CAPS_KEYS: &[u32] = &[58, 1, 29];

/// Touche où taper un signe : pas une touche de commande (Échap, Retour
/// arrière, Tab, Entrée, modificateurs, F1 à F12, flèches, multimédia), ni un
/// chiffre ou la virgule du pavé numérique, qui déplacent le curseur ou effacent
/// selon Verr. Num. La table vient de XWayland, où toute appli X11 peut la changer (`xmodmap`) : une
/// espace qui y serait posée sur Entrée validerait le texte à chaque mot dicté,
/// GNOME ne connaissant que la vraie table. Parmi les dispositions installées
/// (xkeyboard-config), les signes posés là le sont aussi ailleurs, sauf
/// d'anciens claviers (machine à écrire russe, APL) et des flèches rares du pavé
/// (« ↔ », « ⇒ »).
fn types_signs(code: u32) -> bool {
    match code {
        1 | 14 | 15 | 28 | 29 | 42 | 54 | 56 | 58..=73 | 75..=77 | 79..=83 | 87 | 88 => false,
        // Au-delà du clavier de lettres : le reste du pavé numérique
        // (÷ = ± , ( )) et le yen japonais.
        96.. => matches!(code, 98 | 117 | 118 | 121 | 124 | 179 | 180),
        _ => true,
    }
}

/// Garde la touche `code` d'un modificateur, si elle est de `accepted` et y
/// vient avant celle déjà gardée.
fn prefer(kept: &mut Option<u32>, code: u32, accepted: &[u32]) {
    let rank = |code: u32| accepted.iter().position(|&k| k == code);
    if let Some(new) = rank(code)
        && kept.and_then(rank).is_none_or(|old| new < old)
    {
        *kept = Some(code);
    }
}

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
        let keys = keys_of(reply.first_key_sym, &syms, &types, group);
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
                        SHIFT_L => prefer(&mut shift, key.code, SHIFT_KEYS),
                        ISO_LEVEL3_SHIFT => prefer(&mut level3, key.code, LEVEL3_KEYS),
                        CAPS_LOCK => prefer(&mut caps_lock, key.code, CAPS_KEYS),
                        _ => {}
                    }
                }
                if !types_signs(key.code) {
                    continue;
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
        let letters: Vec<(char, Stroke)> = chars
            .iter()
            .filter_map(|(&c, typing)| match typing {
                Typing::Direct(stroke) if c.is_alphabetic() => Some((c, *stroke)),
                _ => None,
            })
            .collect();
        for &(dead_keysym, accent) in DEAD_KEYS {
            let Some(&d) = dead.get(&dead_keysym) else {
                continue;
            };
            for &(base, b) in &letters {
                if let Some(accented) = with_accent(base, accent) {
                    chars.entry(accented).or_insert(Typing::Dead(d, b));
                }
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

/// Touches de la table XKB (`syms`, la première au code X `first`) pour le
/// groupe actif : une touche qui en a moins le ramène dans les siens.
fn keys_of(first: u8, syms: &[KeySymMap], types: &[KeyType], group: usize) -> Vec<KeyLevels> {
    let key = |(x_code, km): (u32, &KeySymMap)| {
        let groups = usize::from(km.group_info & 0x0f);
        if groups == 0 || km.width == 0 {
            return None;
        }
        // Les codes X commencent à 8.
        let code = x_code.checked_sub(8)?;
        let g = group % groups;
        let kt = types.get(usize::from(km.kt_index[g]))?;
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
        Some(KeyLevels { code, levels })
    };
    (u32::from(first)..).zip(syms).filter_map(key).collect()
}

/// `base` avec `accent`, en une seule lettre si elle existe : « â » et le point
/// souscrit donnent « ậ ».
fn with_accent(base: char, accent: char) -> Option<char> {
    let pair = String::from_iter([base, accent]);
    let one = ComposingNormalizerBorrowed::new_nfc().normalize(&pair);
    let mut chars = one.chars();
    chars.next().filter(|_| chars.next().is_none())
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
/// keysyms de chaque écriture (« ą » du polonais, « а » du russe, « œ »…), que
/// les dispositions emploient encore. Pas ceux des touches (Tab, Entrée, pavé
/// numérique) : un signe du texte n'est pas une commande.
fn keysym_char(keysym: u32) -> Option<char> {
    match keysym {
        0x20..=0x7e | 0xa0..=0xff | 0x01a1..=0x20ff | 0x0100_0100..=0x0110_ffff => {
            Keysym::new(keysym).key_char()
        }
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

/// Touches mortes et l'accent que chacune pose sur la lettre qui la suit.
const DEAD_KEYS: &[(u32, char)] = &[
    (0xfe50, '\u{300}'), // grave
    (0xfe51, '\u{301}'), // aigu
    (0xfe52, '\u{302}'), // circonflexe
    (0xfe53, '\u{303}'), // tilde
    (0xfe54, '\u{304}'), // macron
    (0xfe55, '\u{306}'), // brève
    (0xfe56, '\u{307}'), // point en chef
    (0xfe57, '\u{308}'), // tréma
    (0xfe58, '\u{30a}'), // rond
    (0xfe59, '\u{30b}'), // double aigu
    (0xfe5a, '\u{30c}'), // caron
    (0xfe5b, '\u{327}'), // cédille
    (0xfe5c, '\u{328}'), // ogonek
    (0xfe60, '\u{323}'), // point souscrit
    (0xfe61, '\u{309}'), // crochet en chef
];

#[cfg(test)]
mod tests {
    use x11rb::protocol::xkb::KTMapEntry;
    use x11rb::protocol::xproto::ModMask;

    use super::*;

    /// Table XKB à deux dispositions : le groupe actif donne ses signes et ses
    /// modificateurs, une touche qui n'en a qu'un le garde.
    #[test]
    fn keys_are_read_for_the_active_layout() {
        let entry = |level, mods: u16, active| KTMapEntry {
            active,
            mods_mask: ModMask::from(mods),
            level,
            mods_mods: ModMask::from(mods),
            mods_vmods: 0u16.into(),
        };
        let kind = |num_levels, map| KeyType {
            mods_mask: ModMask::from(0u16),
            mods_mods: ModMask::from(0u16),
            mods_vmods: 0u16.into(),
            num_levels,
            has_preserve: false,
            map,
            preserve: Vec::new(),
        };
        let types = [
            kind(1, Vec::new()),
            // Le plus simple des modificateurs actifs mène au niveau.
            kind(
                3,
                vec![
                    entry(1, SHIFT_MASK | LEVEL3_MASK, true),
                    entry(1, SHIFT_MASK, true),
                    entry(2, LEVEL3_MASK, false),
                ],
            ),
        ];
        let key = |kt_index, group_info, width, syms: &[u32]| KeySymMap {
            kt_index,
            group_info,
            width,
            syms: syms.to_vec(),
        };
        let syms = [
            // Avant la première touche d'un clavier.
            key([0; 4], 1, 1, &[0x20]),
            key([1, 1, 0, 0], 2, 3, &[0x61, 0x41, 0xe6, 0x71, 0x51]),
            key([0; 4], 1, 1, &[0x20]),
            // Sans signe, ou d'un type inconnu.
            key([0; 4], 0, 0, &[]),
            key([9; 4], 1, 1, &[0x62]),
        ];
        let read = |group| {
            let keys = keys_of(7, &syms, &types, group);
            let keys = keys.into_iter().map(|k| (k.code, k.levels));
            keys.collect::<Vec<_>>()
        };
        let space = (1, vec![(0x20, Some(0))]);
        let french = vec![(0x61, Some(0)), (0x41, Some(SHIFT_MASK)), (0xe6, None)];
        assert_eq!(read(0), [(0, french), space.clone()]);
        let other = vec![(0x71, Some(0)), (0x51, Some(SHIFT_MASK)), (0, None)];
        assert_eq!(read(1), [(0, other), space]);
    }

    const DEAD_ACUTE: u32 = 0xfe51;
    const DEAD_CIRCUMFLEX: u32 = 0xfe52;
    const DEAD_DIAERESIS: u32 = 0xfe57;
    const DEAD_CARON: u32 = 0xfe5a;
    const DEAD_BELOWDOT: u32 = 0xfe60;
    const DEAD_HOOK: u32 = 0xfe61;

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

    /// Les lettres du polonais, du russe et du grec sont écrites sous leurs
    /// anciens numéros dans `/usr/share/X11/xkb/symbols` ; celles à accent se
    /// tapent par une touche morte, hors du français aussi.
    #[test]
    fn letters_of_other_languages_are_on_their_keyboard() {
        let key = |code, keysyms: &[u32]| KeyLevels {
            code,
            levels: keysyms.iter().map(|&k| (k, Some(0))).collect(),
        };
        let one_each = |keysyms: &[u32]| -> Vec<KeyLevels> {
            let codes = 16..;
            codes.zip(keysyms).map(|(c, &k)| key(c, &[k])).collect()
        };
        let types = |keysyms: &[u32], text: &str| {
            let (events, missing) = Keymap::from_keys(&one_each(keysyms), false).events(text);
            assert!(missing.is_empty(), "{text} : {missing:?}");
            events.len()
        };
        types(&[0x1b1, 0x1ea, 0x1b3, 0x1bf], "ąęłż");
        // Привет
        types(&[0x6f0, 0x6d2, 0x6c9, 0x6d7, 0x6c5, 0x6d4], "Привет");
        types(&[0x2bb, 0x2b9, 0x1ba], "ğış");
        // Grec : « ά » n'a pas de touche, c'est l'accent puis « α ».
        assert_eq!(types(&[0x7e1, DEAD_ACUTE], "αά"), 2 + 4);
        // Tchèque : « Č » n'a pas de touche non plus.
        assert_eq!(types(&[0x43, DEAD_CARON], "Č"), 4);
        // Vietnamien : « â » et « ơ » ont une touche, pas leurs tons.
        let (a_circumflex, o_horn) = (0xe2, 0x0100_01a1);
        let vietnamese = [0x61, a_circumflex, o_horn, DEAD_BELOWDOT, DEAD_HOOK];
        assert_eq!(types(&vietnamese, "ạậợẩở"), 5 * 4);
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
        // Touches : Tab, Entrée, chiffre du pavé numérique.
        for key in [0xff09, 0xff0d, 0xffb1] {
            assert_eq!(keysym_char(key), None);
        }
    }

    /// Une table changée sur XWayland (`xmodmap`) ne fait pas valider, effacer
    /// ni lancer un raccourci à la place d'un signe.
    #[test]
    fn a_sign_is_never_typed_by_a_command_key() {
        let key = |code, keysym| KeyLevels {
            code,
            levels: vec![(keysym, Some(0))],
        };
        // L'espace posée aussi sur Entrée, Maj et Verr. Maj aussi sur Ctrl.
        let mut keys = azerty();
        keys.insert(0, key(28, 0x20));
        keys.insert(0, key(29, SHIFT_L));
        keys.insert(0, key(29, CAPS_LOCK));
        let changed = Keymap::from_keys(&keys, true);
        let kept = Keymap::from_keys(&azerty(), true);
        assert_eq!(changed.events("A e"), kept.events("A e"));
        // Seulement là : elle manque, et c'est dit.
        for code in [1, 14, 15, 28, 71, 80, 83, 96, 103, 125, 135, 164] {
            keys.retain(|k| k.code != 57);
            keys.insert(0, key(code, 0x20));
            let (events, missing) = Keymap::from_keys(&keys, false).events("e e");
            assert_eq!(missing, [' '], "{code}");
            assert!(events.iter().all(|e| e.0 == 18), "{code}");
        }
        // Le pavé numérique et la touche yen portent bien des signes.
        for code in [55, 57, 74, 78, 86, 89, 98, 124] {
            let map = Keymap::from_keys(&[key(code, 0xf7)], false);
            assert_eq!(map.events("÷").0, [(code, true), (code, false)]);
        }
    }

    /// Un modificateur ôté de sa touche et posé sur une touche qui agit n'y est
    /// pas tenu : Entrée validerait le texte.
    #[test]
    fn a_modifier_is_never_held_on_a_command_key() {
        let moved = |keysym, to: &[u32]| {
            let mut keys = azerty();
            for key in &mut keys {
                key.levels.retain(|(k, _)| *k != keysym);
            }
            keys.extend(to.iter().map(|&code| KeyLevels {
                code,
                levels: vec![(keysym, Some(0))],
            }));
            Keymap::from_keys(&keys, true)
        };
        let usual = Keymap::from_keys(&azerty(), true);
        for code in [14, 15, 28, 56, 96, 97, 103, 111, 125, 126] {
            assert_eq!(
                moved(SHIFT_L, &[code]).events("A").0,
                usual.events("A").0,
                "{code}"
            );
            let (events, missing) = moved(ISO_LEVEL3_SHIFT, &[code]).events("€");
            assert_eq!(missing, ['€'], "{code}");
            assert!(events.iter().all(|e| e.0 == 58), "{code}");
            // Verr. Maj reste allumée.
            let caps = moved(CAPS_LOCK, &[code]).events("a").0;
            assert!(caps.iter().all(|e| e.0 == 16), "{code}");
        }
        // AltGr réglé sur Alt gauche : la touche virtuelle de XKB sert.
        let alt = moved(ISO_LEVEL3_SHIFT, &[56, 84]).events("€").0;
        assert!(alt.contains(&(84, true)) && alt.iter().all(|e| e.0 != 56));
        // Échangée avec Échap par les options de GNOME.
        assert_eq!(moved(CAPS_LOCK, &[1]).events("a").0[0], (1, true));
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
