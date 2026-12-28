//! voxbridge : phonèmes d'un texte par espeak-ng (`phonemes/phonemes.cc`), pour
//! les voix Piper, à qui sherpa-onnx ne les prépare plus depuis la 2.0.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;

extern "C" {
    fn VoxbridgePhonemes(
        data_dir: *const c_char,
        voice: *const c_char,
        text: *const c_char,
        len: *mut i32,
    ) -> *mut i32;
    fn VoxbridgeFreePhonemes(phonemes: *mut i32);
}

/// Phonèmes (points de code) de chaque phrase de `text`, lu par la voix
/// d'espeak-ng `voice`. `data_dir` : dossier de ses données, ouvert une seule
/// fois par programme. `None` si espeak-ng ne lit pas ce dossier ou cette voix.
pub fn phonemes(data_dir: &CStr, voice: &CStr, text: &str) -> Option<Vec<Vec<i32>>> {
    let text = CString::new(text).ok()?;
    let mut len = 0;
    // SAFETY : trois chaînes C valides pendant l'appel ; le tableau rendu porte
    // `len` nombres et n'est lu qu'avant d'être libéré.
    let flat = unsafe {
        let found = VoxbridgePhonemes(data_dir.as_ptr(), voice.as_ptr(), text.as_ptr(), &mut len);
        if found.is_null() {
            return None;
        }
        let flat = std::slice::from_raw_parts(found, len as usize).to_vec();
        VoxbridgeFreePhonemes(found);
        flat
    };
    // Un zéro après chaque phrase, retiré ici.
    let sentences = flat.split_inclusive(|&p| p == 0);
    Some(sentences.map(|s| s[..s.len() - 1].to_vec()).collect())
}
