//! « Tester » un modèle de texte de l'assistant : la conversation d'essai
//! fixe (`voxbridge_core::assistant::trial_prompts`), une demande de fiches
//! puis une demande « à dire », envoyées comme en session (même client, mêmes
//! requêtes) et comptées dans les appels du jour.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use voxbridge_core::assistant::trial_prompts;
use voxbridge_core::config::TextEndpoint;
use voxbridge_core::sync::LockExt as _;
use voxbridge_gemini::assist::Client;
use voxbridge_gemini::text::TextError;

use super::{TextAccess, save_calls, shared_calls};
use crate::secrets;

/// Résultat d'un essai.
#[derive(Debug)]
pub struct Trial {
    /// Fiches lues (nombre) et durée de la demande, ou l'erreur.
    pub cards: Result<(usize, Duration), TextError>,
    /// Premier morceau de la réponse « à dire », ou l'erreur.
    pub ask: Result<Duration, TextError>,
}

/// Essaie `cards` (fiches) et `ask` (« à dire »), le même modèle d'ordinaire.
/// Clés lues dans le trousseau : à lancer hors du fil de la fenêtre. `Err` :
/// un modèle sans clé.
pub fn run(cards: &TextEndpoint, ask: &TextEndpoint) -> Result<Trial, String> {
    let gemini = secrets::gemini_key();
    let target = |ep| TextAccess::target(ep, gemini.as_deref(), &secrets::service_key);
    let calls = shared_calls();
    let client = Client::with_chains(vec![target(cards)?], vec![target(ask)?], calls.clone());
    let (cards_prompt, ask_prompt) = trial_prompts();
    let t0 = Instant::now();
    let cancel = AtomicBool::new(false);
    let cards = client
        .cards(&cards_prompt, &cancel)
        .map(|c| (c.len(), t0.elapsed()));
    let t0 = Instant::now();
    let mut first = None;
    let ask = client
        .ask(&ask_prompt, &cancel, &mut |_| {
            first.get_or_insert_with(|| t0.elapsed());
        })
        .map(|_| first.unwrap_or_else(|| t0.elapsed()));
    save_calls(&calls.locked());
    Ok(Trial { cards, ask })
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::TextService;

    /// Essai réel d'un modèle d'un service déclaré (clé lue dans le
    /// trousseau, sous son identifiant) : `VOXBRIDGE_TEST_TRIAL=<id du
    /// service>,<adresse>,<modèle>` et `cargo test -- --ignored
    /// trial_on_a_real_service`. Deux appels ; appels du jour écrits sous
    /// `XDG_STATE_HOME` (à mettre dans un dossier temporaire).
    #[test]
    #[ignore]
    fn trial_on_a_real_service() {
        let spec = std::env::var("VOXBRIDGE_TEST_TRIAL").expect("VOXBRIDGE_TEST_TRIAL");
        let [id, base_url, model] = spec.splitn(3, ',').collect::<Vec<_>>()[..] else {
            panic!("<id>,<adresse>,<modèle>");
        };
        let ep = TextEndpoint {
            model: model.into(),
            service: Some(TextService {
                id: id.into(),
                name: "essai".into(),
                protocol: voxbridge_core::config::TriageProtocol::Chat,
                base_url: base_url.into(),
                keyless: false,
            }),
        };
        let trial = run(&ep, &ep).unwrap();
        println!("fiches : {:?}", trial.cards);
        println!("« à dire » : {:?}", trial.ask);
        assert!(trial.cards.is_ok() && trial.ask.is_ok());
    }
}
