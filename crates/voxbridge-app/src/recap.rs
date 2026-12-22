//! Résumé de la conversation et questions dessus : une demande au modèle de
//! texte de l'assistant (choix puis secours), dans son fil. Le texte n'est
//! envoyé qu'à la demande de l'utilisateur.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use voxbridge_core::config::{EndpointError, TextEndpoint};
use voxbridge_core::recap::{Line, Request, SYSTEM};
use voxbridge_gemini::assist::{Client, Target};

use crate::assistant::{TextAccess, save_calls, shared_calls};
use crate::i18n::tr;
use crate::secrets;

/// Réponse, au fil de son arrivée.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    pub text: String,
    /// Finie : `true` si elle a été coupée (trop longue), ou l'erreur.
    pub done: Option<Result<bool, String>>,
}

/// Demande en cours ou finie ; l'abandonner l'arrête.
pub struct Recap {
    /// Lignes que la réponse peut citer.
    pub lines: Vec<Line>,
    answer: Arc<Mutex<Answer>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Recap {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn lock(answer: &Mutex<Answer>) -> MutexGuard<'_, Answer> {
    answer.lock().unwrap_or_else(|e| e.into_inner())
}

impl Recap {
    /// Envoie `request` aux modèles `chain` (choix, puis secours).
    pub fn start(
        request: Request,
        chain: Vec<Result<TextEndpoint, EndpointError>>,
        notify: impl Fn() + Send + 'static,
    ) -> Self {
        let answer: Arc<Mutex<Answer>> = Arc::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let Request { prompt, lines } = request;
        let (out, stop) = (answer.clone(), cancel.clone());
        std::thread::spawn(move || {
            let result = run(SYSTEM, &prompt, &chain, &stop, &mut |piece| {
                lock(&out).text.push_str(piece);
                notify();
            });
            lock(&out).done = Some(result);
            notify();
        });
        Self {
            lines,
            answer,
            cancel,
        }
    }

    pub fn answer(&self) -> Answer {
        lock(&self.answer).clone()
    }

    pub fn running(&self) -> bool {
        lock(&self.answer).done.is_none()
    }
}

/// Modèles de `chain` qui ont leur clé, ou pourquoi il n'y en a aucun.
pub fn targets(
    chain: &[Result<TextEndpoint, EndpointError>],
    gemini_key: Option<&str>,
    service_key: impl Fn(&str) -> Option<String>,
) -> Result<Vec<Target>, String> {
    let mut notes = Vec::new();
    let mut found = Vec::new();
    for ep in chain {
        let target = match ep {
            Ok(ep) => TextAccess::target(ep, gemini_key, &service_key),
            Err(e) => Err(tr!(
                format!("modèle de texte écarté : {e}"),
                format!("text model set aside: {e}"),
                format!("已排除文本模型：{e}"),
            )),
        };
        match target {
            Ok(t) => found.push(t),
            Err(why) => notes.push(why),
        }
    }
    if !found.is_empty() {
        Ok(found)
    } else if notes.is_empty() {
        Err(tr!(
            "aucun modèle de texte choisi",
            "no text model chosen",
            "未选择文本模型",
        )
        .into())
    } else {
        Err(notes.join(tr!(" ; ", "; ", "；")))
    }
}

/// Une demande au modèle de texte (choix puis secours) : `true` si la
/// réponse a été coupée (trop longue).
pub(crate) fn run(
    system: &str,
    prompt: &str,
    chain: &[Result<TextEndpoint, EndpointError>],
    cancel: &AtomicBool,
    on_text: &mut dyn FnMut(&str),
) -> Result<bool, String> {
    let gemini = chain
        .iter()
        .any(|r| matches!(r, Ok(ep) if ep.service.is_none()))
        .then(secrets::gemini_api_key)
        .flatten()
        .map(|(key, _)| key);
    let targets = targets(chain, gemini.as_deref(), secrets::service_key)?;
    let calls = shared_calls();
    let result = Client::for_recap(targets, calls.clone()).recap(system, prompt, cancel, on_text);
    save_calls(&calls.lock().expect("appels du jour"));
    result.map(|(_, cut)| cut).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::{ServiceConfig, TextService};
    use voxbridge_core::recap::{pieces, question, summary, to_text, with_names};
    use voxbridge_core::stt::SttEvent;
    use voxbridge_core::transcript::{Transcript, Voice};

    #[test]
    fn models_without_a_key_are_skipped() {
        let mistral = TextEndpoint {
            model: "petit".into(),
            service: Some(TextService {
                id: "m1".into(),
                name: "Mistral".into(),
                protocol: voxbridge_core::config::TriageProtocol::Chat,
                base_url: "https://exemple.test/v1".into(),
                keyless: false,
            }),
        };
        let gemini = TextEndpoint {
            model: "g".into(),
            service: None,
        };
        let chain = [Ok(gemini), Ok(mistral)];
        let found = targets(&chain, None, |_| Some("clé".into())).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].model, "petit");
        let why = targets(&chain, None, |_| None).unwrap_err();
        assert!(why.contains("clé Gemini absente") && why.contains("Mistral"));
        assert!(targets(&[], Some("k"), |_| None).is_err());
        let gone = ServiceConfig::default();
        assert!(
            targets(
                &[Err(EndpointError::ServiceGone(gone.id))],
                Some("k"),
                |_| None
            )
            .is_err()
        );
    }

    /// Transcription d'un enregistrement « .txt » de voxbridge.
    fn read(path: &str) -> Transcript {
        let mut t = Transcript::new();
        let text = std::fs::read_to_string(path).unwrap();
        for c in 0..8 {
            if text.contains(&format!("Interlocuteur {} :", c + 1)) {
                t.confirm_speaker(Voice::Them, c);
            }
        }
        for (id, line) in text.lines().filter(|l| !l.is_empty()).enumerate() {
            let (clock, rest) = line[1..].split_once("] ").unwrap();
            let at = clock
                .split(':')
                .fold(0.0, |s, n| s * 60.0 + n.parse::<f64>().unwrap());
            let (who, text) = rest.split_once(" : ").unwrap();
            let voice = if who == "Moi" { Voice::Me } else { Voice::Them };
            if voice == Voice::Them {
                let n = who.rsplit(' ').next().unwrap().parse::<u32>();
                t.speaker_span(voice, at, at + 0.9, n.map_or(99, |n| n - 1));
            }
            let event = SttEvent::Final {
                id: id as u64,
                text: text.into(),
                start: Some(at),
                end: Some(at + 0.9),
                provisional: false,
            };
            t.apply(voice, &event, at + 1.0);
        }
        t
    }

    /// Essai réel : `VOXBRIDGE_TEST_RECAP=<enregistrement .txt>|<modèle>|<id
    /// du service, vide pour Gemini>|<adresse>|<question>|…`. Un service sans
    /// clé au trousseau (serveur sur cet ordinateur) est appelé sans. Appels
    /// du jour écrits sous `XDG_STATE_HOME` (à mettre dans un dossier
    /// temporaire).
    #[test]
    #[ignore]
    fn recap_of_a_real_transcript() {
        let spec = std::env::var("VOXBRIDGE_TEST_RECAP").expect("VOXBRIDGE_TEST_RECAP");
        let [file, model, id, base_url, questions @ ..] = &spec.split('|').collect::<Vec<_>>()[..]
        else {
            panic!("<fichier>|<modèle>|<service>|<adresse>|…");
        };
        let t = read(file);
        let ep = TextEndpoint {
            model: (*model).into(),
            service: (!id.is_empty()).then(|| TextService {
                id: (*id).into(),
                name: "essai".into(),
                protocol: voxbridge_core::config::TriageProtocol::Chat,
                base_url: (*base_url).into(),
                keyless: crate::secrets::service_key(id).is_none(),
            }),
        };
        let asks = std::iter::once(("RÉSUMÉ", summary(&t)))
            .chain(questions.iter().map(|q| (*q, question(&t, q))));
        for (title, request) in asks {
            let request = request.unwrap();
            println!("\n### {title} ({} octets)", request.prompt.len());
            let t0 = std::time::Instant::now();
            let recap = Recap::start(request, vec![Ok(ep.clone())], || {});
            let mut first = None;
            while recap.running() {
                if first.is_none() && !recap.answer().text.is_empty() {
                    first = Some(t0.elapsed());
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let a = recap.answer();
            println!("{:?} (début {first:?}) {:?}", t0.elapsed(), a.done);
            let shown = pieces(&with_names(&t, &a.text), &recap.lines, true);
            println!(
                "{}",
                to_text(&shown, |t| format!(
                    "{:02}:{:02}",
                    t as u64 / 60,
                    t as u64 % 60
                ))
            );
        }
    }
}
