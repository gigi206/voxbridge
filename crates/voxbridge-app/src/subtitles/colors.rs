//! Couleurs des voix : par voie, et par interlocuteur quand plusieurs sont
//! distingués ; mêmes couleurs dans la fenêtre et à l'écran.

use eframe::egui::Color32;
use voxbridge_core::transcript::{Speaker, Track, Transcript, Voice};

use crate::theme::{self, Pal};

/// Couleurs des interlocuteurs quand plusieurs voix sont distinguées (le
/// vert reste à « Moi »), lisibles sur les fonds de la palette `p`.
pub fn speaker_colors(p: Pal) -> [Color32; 6] {
    let rgb = |h: u32| Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8);
    if p.dark {
        [
            theme::col::accent_of(p),
            rgb(0xB18CFF),
            rgb(0xF0A050),
            rgb(0xE87BB0),
            rgb(0x4FD1C5),
            rgb(0xE8D06A),
        ]
    } else {
        [
            theme::col::accent_of(p),
            rgb(0x6A4ED5),
            rgb(0x9C5200),
            rgb(0xB8326F),
            rgb(0x0B6E67),
            rgb(0x7A6000),
        ]
    }
}

pub fn voice_color(voice: Voice, p: Pal) -> Color32 {
    match voice {
        Voice::Them => theme::col::accent_of(p),
        Voice::Me => p.local,
    }
}

/// Couleur du nom d'un segment : par voie, et par voix quand plusieurs
/// interlocuteurs sont distingués (voix pas encore confirmée : grisée).
pub fn speaker_color(
    t: &Transcript,
    track: impl Into<Track>,
    speaker: Option<Speaker>,
    p: Pal,
) -> Color32 {
    let track = track.into();
    let voice = track.voice();
    match speaker {
        _ if voice == Voice::Me || !t.distinguished(track) => voice_color(voice, p),
        Some(Speaker::Number(n)) => {
            let colors = speaker_colors(p);
            colors[(n - 1) % colors.len()]
        }
        _ => p.sub,
    }
}
