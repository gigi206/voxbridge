//! Icônes de l'interface : police Phosphor (egui-phosphor), toutes ici pour
//! qu'un changement de jeu d'icônes ne touche qu'un fichier.

pub use egui_phosphor::regular::{
    CHATS, CUBE, GEAR_SIX, HEADPHONES, KEYBOARD, MICROPHONE, MOON, SPEAKER_HIGH, SUN, TRANSLATE,
    WARNING, WAVEFORM,
};

/// La police d'icônes, à ajouter derrière les polices de texte.
pub fn font() -> eframe::egui::FontData {
    eframe::egui::FontData::from_static(egui_phosphor::bytes::regular::FONT)
}
