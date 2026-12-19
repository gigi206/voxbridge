//! Sous-titres en superposition pendant une session : un fil lit la
//! transcription à intervalles courts et envoie les dernières phrases à la
//! superposition de la session ([`SharedOverlay`], partagée avec la réponse
//! de l'assistant). Indépendant de la fenêtre de voxbridge (cachée dans la
//! barre du haut, elle n'est plus redessinée) et utilisable par la commande.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui::Color32;
use voxbridge_core::transcript::{Speaker, Track, Transcript, Voice, display_label};

use super::SubtitleEvent;
use crate::overlay::{Line, Order, OverlayError, SharedOverlay};
use crate::seance::{SharedTranscript, lock_transcript};
use crate::theme::{self, Pal};

/// Lecture de la transcription.
const PERIOD: Duration = Duration::from_millis(150);
/// Phrase précédente montrée seulement si elle est arrivée au plus tant
/// avant la plus récente.
const RECENT: f64 = 10.0;
/// Phrases définitives examinées, depuis la fin (rangées par début de
/// parole, pas par arrivée).
const SCAN: usize = 20;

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

/// Les deux dernières phrases arrivées (texte provisoire compris), la plus
/// récente en dernier ; la précédente seulement si elle est récente. Le nom
/// de la voix est donné quand la session a deux voies ou que plusieurs
/// interlocuteurs sont distingués.
pub fn select(t: &Transcript, two_voices: bool) -> Vec<Line> {
    // La superposition reste sombre, quel que soit le thème de la fenêtre.
    let dark = theme::col::overlay();
    let named = two_voices || t.distinguished(Voice::Them);
    let mut items: Vec<(f64, Line)> = Vec::new();
    // Les flux traduits ont encore leur propre superposition (F3).
    let lines = t
        .entries()
        .iter()
        .rev()
        .filter(|e| matches!(e.track, Track::Conversation(_)));
    for e in lines.take(SCAN) {
        if e.text.is_empty() {
            continue;
        }
        items.push((
            e.arrived,
            Line {
                label: named.then(|| display_label(&t.label(e), true)),
                color: speaker_color(t, e.track, t.speaker(e), dark),
                text: e.text.clone(),
            },
        ));
    }
    for voice in Voice::ALL {
        if let Some(p) = t.partial(voice)
            && !p.text.is_empty()
        {
            items.push((
                p.arrived,
                Line {
                    label: named.then(|| display_label(&t.partial_label(voice), true)),
                    color: speaker_color(t, voice, t.partial_speaker(voice), dark),
                    text: p.text.clone(),
                },
            ));
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    let from = items.len().saturating_sub(2);
    let mut last: Vec<(f64, Line)> = items.drain(from..).collect();
    if last.len() == 2 && last[1].0 - last[0].0 > RECENT {
        last.remove(0);
    }
    last.into_iter().map(|(_, l)| l).collect()
}

/// Fil des sous-titres en superposition : nourrit `overlay` jusqu'à
/// `stop`, puis efface les sous-titres (la réponse de l'assistant peut
/// rester). Un échec (pas de XWayland, processus arrêté) est signalé une
/// fois ; les sous-titres continuent sans elle.
pub fn spawn_feed(
    transcript: SharedTranscript,
    overlay: SharedOverlay,
    stop: Arc<AtomicBool>,
    two_voices: bool,
    events: mpsc::Sender<SubtitleEvent>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("sous-titres-superposition".into())
        .spawn(move || {
            let _held = crate::overlay::ConversationShown::hold();
            let mut shown: Option<Vec<Line>> = None;
            while !stop.load(Ordering::Relaxed) {
                let lines = select(&lock_transcript(&transcript), two_voices);
                if shown.as_ref() != Some(&lines) {
                    match overlay.send(&Order::Lines(lines.clone())) {
                        Ok(()) => {}
                        Err(OverlayError::Closed) => return,
                        Err(OverlayError::Failed(e)) => {
                            let _ = events.send(SubtitleEvent::Overlay(crate::i18n::tr(
                                format!("sous-titres en superposition : {e}"),
                                format!("subtitle overlay: {e}"),
                                format!("悬浮字幕：{e}"),
                            )));
                            return;
                        }
                    }
                    shown = Some(lines);
                }
                std::thread::sleep(PERIOD);
            }
            let _ = overlay.send(&Order::Hide);
        })
}

#[cfg(test)]
mod tests {
    use voxbridge_core::stt::SttEvent;

    use super::*;

    fn final_text(t: &mut Transcript, voice: Voice, id: u64, text: &str, at: f64) {
        let event = SttEvent::Final {
            id,
            text: text.into(),
            start: Some(at - 2.0),
            end: Some(at - 1.0),
            provisional: false,
        };
        t.apply(voice, &event, at);
    }

    fn texts(lines: &[Line]) -> Vec<&str> {
        lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn the_two_latest_arrivals_are_shown_oldest_first() {
        let mut t = Transcript::new();
        assert!(select(&t, false).is_empty());
        final_text(&mut t, Voice::Them, 1, "un", 3.0);
        final_text(&mut t, Voice::Them, 2, "deux", 5.0);
        final_text(&mut t, Voice::Them, 3, "trois", 7.0);
        assert_eq!(texts(&select(&t, false)), ["deux", "trois"]);
        // Texte provisoire de l'autre voie, plus récent.
        let partial = SttEvent::Partial {
            id: 9,
            text: "en cours".into(),
        };
        t.apply(Voice::Me, &partial, 8.0);
        let lines = select(&t, true);
        assert_eq!(texts(&lines), ["trois", "en cours"]);
        // Deux voies : noms donnés, tels qu'à l'écran (« Vous »).
        assert_eq!(lines[0].label.as_deref(), Some("Interlocuteur"));
        assert_eq!(lines[1].label.as_deref(), Some("Vous"));
        assert_eq!(lines[1].color, voice_color(Voice::Me, theme::DARK));
        // Une voie : pas de nom.
        assert_eq!(select(&t, false)[0].label, None);
    }

    #[test]
    fn an_old_sentence_is_not_shown_with_a_new_one() {
        let mut t = Transcript::new();
        final_text(&mut t, Voice::Them, 1, "ancienne", 3.0);
        final_text(&mut t, Voice::Them, 2, "nouvelle", 3.0 + RECENT + 1.0);
        assert_eq!(texts(&select(&t, false)), ["nouvelle"]);
    }

    #[test]
    fn a_final_text_replaces_its_partial() {
        let mut t = Transcript::new();
        let partial = SttEvent::Partial {
            id: 4,
            text: "bonjour à".into(),
        };
        t.apply(Voice::Them, &partial, 2.0);
        assert_eq!(texts(&select(&t, false)), ["bonjour à"]);
        final_text(&mut t, Voice::Them, 4, "Bonjour à tous.", 3.0);
        assert_eq!(texts(&select(&t, false)), ["Bonjour à tous."]);
    }
}
