//! Essai : changer la langue et les limites des phrases en pleine écoute
//! (écoute partagée : la voix du casque arrive ou repart). Le fichier est
//! reconnu trois fois par [`LocalSubtitles`] (Nemotron) : en fr, en auto, et
//! en basculant aux instants donnés entre « fr + limites des sous-titres » et
//! « auto + limites de la voix ». Sort les textes définitifs de chaque passe,
//! un par ligne (`passe<TAB>id<TAB>début<TAB>fin<TAB>texte`).
//!
//! Usage : spike_bascule <dossier nemotron> <silero.onnx> <fichier.wav> <s1,s2,…>

use voxbridge_core::stt::SttEvent;
use voxbridge_sherpa::asr::{Nemotron, Vad, read_wav_16k};
use voxbridge_sherpa::stt::{
    LIVE_MAX_SPEECH, LocalSubtitles, SUBTITLE_LIMITS, SUBTITLE_SILENCE, SubtitleModels,
    VOICE_LIMITS,
};

const RATE: usize = 16_000;
const BLOCK: usize = RATE / 10;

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
    for (pass, lang) in [("fr", "fr"), ("auto", "auto"), ("bascule", "fr")] {
        let vad = Vad::load(
            std::path::Path::new(silero),
            SUBTITLE_SILENCE,
            LIVE_MAX_SPEECH,
        )?;
        let mut subs = LocalSubtitles::new(SubtitleModels::Nemotron(model.clone()), vad, lang);
        let mut out = Vec::new();
        let mut voice = false;
        for (i, block) in audio.chunks(BLOCK).enumerate() {
            let at = i * BLOCK;
            if pass == "bascule" && switches.iter().any(|s| (at..at + BLOCK).contains(s)) {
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
        }
        out.extend(subs.finish(None));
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
