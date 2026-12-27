//! Interface en allemand : la langue est commune au processus, d'où un
//! programme d'essai à part.

use voxbridge_core::catalog::Chains;
use voxbridge_core::config::{AppConfig, SubtitleEngine};
use voxbridge_core::i18n::{self, Ui};
use voxbridge_core::recap;
use voxbridge_core::stt::SttEvent;
use voxbridge_core::transcript::{Transcript, Voice};
use voxbridge_core::usages;

/// Deux voix confirmées chez l'interlocuteur.
fn two_voices() -> Transcript {
    let mut t = Transcript::default();
    for (i, cluster) in [0, 1].into_iter().enumerate() {
        let start = 10.0 * i as f64;
        t.speaker_span(Voice::Them, start, start + 4.0, cluster);
        t.confirm_speaker(Voice::Them, cluster);
        t.apply(
            Voice::Them,
            &SttEvent::Final {
                id: i as u64,
                text: "Bis Montag.".into(),
                start: Some(start),
                end: Some(start + 4.0),
                provisional: false,
            },
            start + 5.0,
        );
    }
    t
}

/// Les libellés composés par le cœur, montrés dans « Ce qui part en ligne ».
#[test]
fn engine_labels_are_in_german() {
    i18n::set(Ui::De);
    let mut cfg = AppConfig::default();
    cfg.subtitles.engine = SubtitleEngine::Cohere;
    let labels: Vec<String> = usages::usages(&cfg, &Chains::default())
        .into_iter()
        .map(|u| u.choice.label)
        .collect();
    assert!(
        labels.iter().any(|l| l == "Cohere · erst Nano, dann 2B"),
        "{labels:?}"
    );
}

#[test]
fn a_summary_is_asked_and_shown_in_german() {
    i18n::set(Ui::De);
    let system = recap::system();
    assert!(system.contains("Réponds en allemand,"), "{system}");
    assert!(!system.contains("en français"));
    let t = two_voices();
    assert_eq!(
        recap::with_names(&t, "Appli traduite meldet Regen."),
        "Übersetzte App meldet Regen."
    );
    assert_eq!(
        recap::with_names(&t, "Interlocuteur 1 ruft an, Interlocuteur ? auch."),
        "Sprecher 1 ruft an, Sprecher ? auch."
    );
}
