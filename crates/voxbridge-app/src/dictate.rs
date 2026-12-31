//! `voxbridge dictate` : essai de la dictée sans raccourci ni frappe. Chaque
//! ligne vide de l'entrée standard appuie ou relâche (Entrée pour parler,
//! Entrée pour finir) ; le texte est affiché. « q » ou la fin de l'entrée
//! arrête l'essai.

use std::io::BufRead as _;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::ValueEnum;
use voxbridge_audio_pw::PwThread;
use voxbridge_core::catalog::{self, Activity, EngineId, GeminiFamily, Pick, Slot};
use voxbridge_core::config::{DictationTrigger, Lang, LocalAsr};

use crate::bubble::BubbleProcess;
use crate::dictation::keymap::Keymap;
use crate::dictation::portal::{Portal, PortalEvent};
use crate::dictation::service::bubble_order;
use crate::dictation::{
    CorrectionResult, Dictation, DictationEvent, DictationSettings, TranslationResult,
};
use crate::terminal::say;
use crate::{secrets, settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum EngineArg {
    Gemini,
    Cohere,
    Nemotron,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FallbackArg {
    Aucun,
    Cohere,
    Nemotron,
}

#[derive(Debug, clap::Args)]
pub struct DictateArgs {
    /// Moteur d'écoute (défaut : celui de la chaîne de la dictée).
    #[arg(long, value_enum)]
    engine: Option<EngineArg>,
    /// Relais d'une écoute en ligne (défaut : ceux de la chaîne).
    #[arg(long, value_enum)]
    fallback: Option<FallbackArg>,
    /// Micro (`node.name` ; défaut : configuration, puis source par défaut).
    #[arg(long)]
    mic: Option<String>,
    /// Langue parlée (BCP-47), ou « auto » (Gemini, Nemotron).
    #[arg(long)]
    lang: Option<String>,
    /// Gemini : mise en forme (SMART).
    #[arg(long)]
    smart: bool,
    /// Correction par le modèle de la chaîne, même éteinte.
    #[arg(long)]
    correct: bool,
    /// Traduction en anglais, même éteinte.
    #[arg(long)]
    translate: bool,
    /// Attente maximale de la correction (ms).
    #[arg(long)]
    correct_timeout: Option<u32>,
    /// Mains libres : un second appui, ou un silence, arrête l'écoute.
    #[arg(long)]
    mains_libres: bool,
    /// Affiche la bulle de dictée pendant l'essai.
    #[arg(long)]
    bulle: bool,
    /// Tape le texte dans la fenêtre active (portail RemoteDesktop).
    #[arg(long)]
    taper: bool,
    /// Appuis par le raccourci global (voxbridge ouvert depuis son lanceur)
    /// au lieu de la touche Entrée.
    #[arg(long)]
    raccourci: bool,
    /// Développement : touches qui taperaient ce texte (disposition active),
    /// sans rien taper.
    #[arg(long, hide = true)]
    keys: Option<String>,
}

pub fn run(args: DictateArgs) -> Result<()> {
    if let Some(text) = &args.keys {
        let map = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(Keymap::load())
            .map_err(anyhow::Error::msg)?;
        let (events, missing) = map.events(text);
        let shown: Vec<String> = events
            .iter()
            .map(|(code, down)| format!("{code}{}", if *down { "↓" } else { "↑" }))
            .collect();
        println!("{}", shown.join(" "));
        println!("introuvables : {missing:?}");
        return Ok(());
    }
    let live = settings::for_command()?;
    let mut cfg = live.cfg.clone();
    let mut chain = live.chain(Activity::Dictation);
    if let Some(engine) = args.engine {
        let engine = match engine {
            EngineArg::Gemini => EngineId::Gemini(GeminiFamily::Transcribe),
            EngineArg::Cohere => EngineId::Cohere,
            EngineArg::Nemotron => EngineId::Nemotron,
        };
        // Gemini : le modèle choisi ou retenu dans la chaîne.
        chain = catalog::choose(
            Activity::Dictation,
            &chain,
            Slot::Listen,
            Pick::engine(engine),
        )
        .0;
    }
    if let Some(fallback) = args.fallback
        && let Some(listen) = chain.steps.iter_mut().find(|s| s.slot == Slot::Listen)
    {
        let relay = match fallback {
            FallbackArg::Aucun => None,
            FallbackArg::Cohere => Some(LocalAsr::Cohere),
            FallbackArg::Nemotron => Some(LocalAsr::Nemotron),
        };
        listen.backups = relay.map(|r| Pick::engine(r.into())).into_iter().collect();
    }
    if args.correct
        && let Some(correct) = chain.steps.iter_mut().find(|s| s.slot == Slot::Correct)
    {
        correct.on = true;
    }
    if args.translate {
        chain = catalog::switch(Activity::Dictation, &chain, Slot::Translate, true).0;
    }
    if args.mic.is_some() {
        cfg.dictation.mic = args.mic;
    }
    if let Some(lang) = args.lang {
        cfg.dictation.language = Lang::new(lang);
    }
    cfg.dictation.smart |= args.smart;
    if args.mains_libres {
        cfg.dictation.trigger = DictationTrigger::HandsFree;
    }
    if let Some(ms) = args.correct_timeout {
        cfg.dictation.correction_timeout_ms = ms;
    }
    let hands_free = cfg.dictation.trigger == DictationTrigger::HandsFree;
    let pw = Arc::new(Mutex::new(PwThread::spawn()?));
    let settings = DictationSettings::new(&cfg, &chain);
    let key = secrets::gemini_key_or_say(settings.uses_gemini());
    let (tx, rx) = mpsc::channel();
    let t0 = Instant::now();
    let dictation = Arc::new(Dictation::spawn(pw, settings, key, tx, Arc::new(|| {})));
    let portal = (args.taper || args.raccourci).then(|| {
        let (ptx, prx) = mpsc::channel();
        let portal = Arc::new(Portal::spawn(args.raccourci, ptx, Arc::new(|| {})));
        let d = dictation.clone();
        std::thread::spawn(move || {
            for event in prx {
                let at = t0.elapsed().as_secs_f32();
                match event {
                    PortalEvent::Pressed => d.press(),
                    PortalEvent::Released => d.release(),
                    PortalEvent::PressedAgain => d.press_again(None),
                    other => {
                        say!("[{at:6.2}] portail : {other:?}");
                    }
                }
            }
        });
        portal
    });
    // Référence faible : le portail s'arrête quand `portal` est lâché.
    let typist = portal.as_ref().filter(|_| args.taper).map(Arc::downgrade);
    let mut bubble = if args.bulle {
        Some(BubbleProcess::spawn().map_err(anyhow::Error::msg)?)
    } else {
        None
    };
    // Événements affichés par un thread à part ; l'entrée pilote les appuis.
    // C'est lui qui tape le texte : `say!`, qu'un lecteur parti n'arrête pas.
    let printer = std::thread::spawn(move || {
        let mut levels = Vec::new();
        for event in rx {
            let at = t0.elapsed().as_secs_f32();
            if let (Some(b), Some(order)) = (&mut bubble, bubble_order(&event)) {
                b.send(&order);
            }
            match event {
                DictationEvent::Level(l) => levels.push(l),
                DictationEvent::Loading => {
                    say!("[{at:6.2}] chargement");
                }
                DictationEvent::Ignored => {
                    say!("[{at:6.2}] appui ignoré");
                }
                DictationEvent::AlreadyStopped => {
                    say!("[{at:6.2}] déjà arrêté par le silence");
                }
                DictationEvent::Listening => {
                    say!("[{at:6.2}] écoute");
                }
                DictationEvent::Transcribing => {
                    let max = levels.iter().copied().fold(0.0f32, f32::max);
                    say!(
                        "[{at:6.2}] relâché : reconnaissance ({} niveaux, max {max:.2})",
                        levels.len()
                    );
                    levels.clear();
                }
                DictationEvent::Correcting => {
                    say!("[{at:6.2}] correction");
                }
                DictationEvent::Translating => {
                    say!("[{at:6.2}] traduction");
                }
                DictationEvent::Ready { engine, load } => {
                    say!(
                        "[{at:6.2}] prêt : {engine} (chargé en {:.1} s)",
                        load.as_secs_f32()
                    );
                }
                DictationEvent::Done(o) => {
                    if let Some(p) = typist.as_ref().and_then(std::sync::Weak::upgrade)
                        && !o.text.is_empty()
                    {
                        p.type_text(&o.text, o.said);
                    }
                    let correction = match &o.correction {
                        CorrectionResult::NotAsked => String::new(),
                        CorrectionResult::Applied { took, .. } => {
                            format!(", corrigé en {:.2} s", took.as_secs_f32())
                        }
                        CorrectionResult::Skipped(why) => {
                            format!(", non corrigé : {}", why.text())
                        }
                    };
                    let translation = match &o.translation {
                        TranslationResult::NotAsked => String::new(),
                        TranslationResult::Applied { took, .. } => {
                            format!(", traduit en {:.2} s", took.as_secs_f32())
                        }
                        TranslationResult::Skipped(why) => format!(", non traduit : {why}"),
                    };
                    say!(
                        "[{at:6.2}] texte ({}, {:.1} s de son, {:.2} s après le relâchement, \
                         micro {}{correction}{translation}) :\n   {}",
                        o.engine,
                        o.speech.as_secs_f32(),
                        o.after_release.as_secs_f32(),
                        o.mic_delay
                            .map_or_else(|| "muet".to_owned(), |d| format!("{} ms", d.as_millis())),
                        if o.text.is_empty() {
                            "(rien entendu)"
                        } else {
                            &o.text
                        }
                    );
                    if let CorrectionResult::Applied { raw, .. } = &o.correction {
                        say!("   avant correction : {raw}");
                    }
                    if let TranslationResult::Applied { original, .. } = &o.translation {
                        say!("   avant traduction : {original}");
                    }
                }
                DictationEvent::Notice(n) => {
                    say!("[{at:6.2}] info : {n}");
                }
                DictationEvent::Failed(e) | DictationEvent::Stopped(e) => {
                    say!("[{at:6.2}] échec : {e}");
                }
            }
        }
    });
    eprintln!("Entrée : appuyer / relâcher ; q : quitter.");
    let mut pressed = false;
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim() == "q" {
            break;
        }
        pressed = !pressed;
        if pressed {
            dictation.press();
        } else {
            dictation.press_again(None);
        }
    }
    // Mains libres : l'écoute a pu s'arrêter seule, un appui en rouvrirait une.
    if pressed && !hands_free {
        dictation.release();
        std::thread::sleep(Duration::from_secs(5));
    }
    // Portail d'abord : son thread rend la dernière référence à la dictée.
    drop(portal);
    drop(dictation);
    let _ = printer.join();
    Ok(())
}
