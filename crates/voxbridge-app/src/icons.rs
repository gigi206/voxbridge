//! Icônes de l'interface : police Phosphor (egui-phosphor), toutes ici pour
//! qu'un changement de jeu d'icônes ne touche qu'un fichier.

pub use egui_phosphor::regular::{
    APP_WINDOW, ARROW_RIGHT, ARROW_SQUARE_OUT, ARROWS_CLOCKWISE, ARROWS_DOWN_UP, CARDS, CARET_DOWN,
    CARET_RIGHT, CARET_UP_DOWN, CHAT_TEXT, CHATS, CHECK, CHECK_CIRCLE, CLIPBOARD, CLOCK, CLOUD,
    CUBE, CURSOR_TEXT, DESKTOP, DOWNLOAD_SIMPLE, EAR, ERASER, EYE, EYE_SLASH, FILE_AUDIO,
    FLOPPY_DISK, FLOW_ARROW, FUNNEL, GEAR_SIX, GLOBE_SIMPLE, HARD_DRIVES, HEADPHONES, KEY,
    KEYBOARD, LIGHTBULB, MICROPHONE, MOON, NOTE, PENCIL_SIMPLE, PLAY, PLUS, POWER, RECORD,
    SHIELD_CHECK, SIDEBAR_SIMPLE, SLIDERS_HORIZONTAL, SPEAKER_HIGH, SPEAKER_SIMPLE_HIGH, STOP,
    SUBTITLES, SUN, TEXT_AA, TRANSLATE, TRASH, USER_SOUND, USERS, WARNING, WARNING_CIRCLE,
    WAVEFORM, X,
};

/// La police d'icônes, à ajouter derrière les polices de texte.
pub fn font() -> eframe::egui::FontData {
    eframe::egui::FontData::from_static(egui_phosphor::bytes::regular::FONT)
}
