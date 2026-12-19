//! Essai : changer la langue, les limites des phrases et la coupe par voix
//! en pleine écoute (écoute partagée : la voix du casque ou la Conversation
//! arrive ou repart). Le fichier est reconnu quatre fois par
//! [`LocalSubtitles`] (Nemotron) : en fr, en auto, en basculant aux instants
//! donnés entre « fr + limites des sous-titres » et « auto + limites de la
//! voix », et en coupant par voix entre deux instants (voix connues avec 1 s
//! de retard, une autre voix toutes les 7 s). Sort les textes définitifs de
//! chaque passe, un par ligne (`passe<TAB>id<TAB>début<TAB>fin<TAB>texte`).
//!
//! Usage : spike_bascule <dossier nemotron> <silero.onnx> <fichier.wav> <s1,s2,…>

use std::ops::Range;

use voxbridge_core::stt::SttEvent;
use voxbridge_sherpa::asr::{Nemotron, Vad, read_wav_16k};
use voxbridge_sherpa::stt::{
    LIVE_MAX_SPEECH, LocalSubtitles, SUBTITLE_LIMITS, SUBTITLE_SILENCE, SubtitleModels,
    VOICE_LIMITS, Voices,
};

const RATE: usize = 16_000;
const BLOCK: usize = RATE / 10;
/// Retard du suivi des voix, et durée de parole de chaque voix simulée.
const VOICES_LAG: usize = RATE;
const TURN: usize = RATE * 7;

/// Coupe d'une étendue aux changements de voix simulés (toutes les 7 s).
fn turns(range: &Range<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = range.start;
    let mut at = (range.start / TURN + 1) * TURN;
    while at < range.end {
        out.push(start..at);
        start = at;
        at += TURN;
    }
    out.push(start..range.end);
    out
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let [_, nemotron, silero, wav, switches] = args.as_slice() else {
        return Err("usage : spike_bascule <nemotron> <silero> <wav> <s1,s2,…>".into());
    };
    let switches: Vec<usize> = switches
        .split(',')
        .map(|s| (s.parse::<f64>().expect("instant en secondes") * RATE as f64) as usize)
        .collect();
    let model = Nemotron::load(std::path::Path::new(nemotron), 4)?;
    let mut audio = read_wav_16k(std::path::Path::new(wav))?;
    audio.extend(std::iter::repeat_n(0.0, RATE * 2));
    let passes = [
        ("fr", "fr"),
        ("auto", "auto"),
        ("bascule", "fr"),
        ("par voix", "fr"),
    ];
    for (pass, lang) in passes {
        let vad = Vad::load(
            std::path::Path::new(silero),
            SUBTITLE_SILENCE,
            LIVE_MAX_SPEECH,
        )?;
        let mut subs = LocalSubtitles::new(SubtitleModels::Nemotron(model.clone()), vad, lang);
        let mut out = Vec::new();
        let mut voice = false;
        let mut by_voice = false;
        for (i, block) in audio.chunks(BLOCK).enumerate() {
            let at = i * BLOCK;
            let switch = switches.iter().any(|s| (at..at + BLOCK).contains(s));
            if pass == "par voix" && switch {
                by_voice = !by_voice;
                out.extend(subs.set_by_voice(by_voice));
                eprintln!(
                    "{pass} : coupe par voix {} à {:.1} s",
                    if by_voice { "activée" } else { "coupée" },
                    at as f64 / RATE as f64
                );
            }
            if pass == "bascule" && switch {
                voice = !voice;
                subs.set_limits(if voice { VOICE_LIMITS } else { SUBTITLE_LIMITS });
                subs.set_lang(if voice { "auto" } else { "fr" });
                eprintln!(
                    "{pass} : bascule à {:.1} s → {}",
                    at as f64 / RATE as f64,
                    if voice { "voix" } else { "sous-titres" }
                );
            }
            out.extend(subs.push(block));
            if by_voice {
                let voices = Voices {
                    heard: (at + BLOCK).saturating_sub(VOICES_LAG),
                    cut: &turns,
                };
                out.extend(subs.cut(&voices));
            }
        }
        let all = Voices {
            heard: audio.len(),
            cut: &turns,
        };
        out.extend(subs.finish(by_voice.then_some(&all)));
        for event in out {
            if let SttEvent::Final {
                id,
                text,
                start,
                end,
                provisional: false,
            } = event
            {
                println!(
                    "{pass}\t{id}\t{:.2}\t{:.2}\t{text}",
                    start.unwrap_or(-1.0),
                    end.unwrap_or(-1.0)
                );
            }
        }
    }
    Ok(())
}
