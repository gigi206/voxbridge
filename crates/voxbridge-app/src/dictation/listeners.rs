//! Moteurs d'écoute de la dictée tels que sa chaîne les choisit : Gemini en
//! direct, un moteur de cet ordinateur, ou un service déclaré qui transcrit
//! l'énoncé entier au relâchement ([`crate::services::audio`]). Les relais
//! reprennent l'énoncé gardé, dans l'ordre, quand l'écoute échoue.

use std::ops::Range;

use voxbridge_core::catalog::{EngineId, GeminiFamily, Pick};
use voxbridge_core::config::{Lang, LocalAsr, ServiceConfig};
use voxbridge_core::stt::STT_RATE;

use super::local::{LocalEngine, surroundings};
use crate::i18n::tr;
use crate::listen_setup;
use crate::secrets;
use crate::services::audio::AudioService;

/// Un choix d'écoute de la chaîne, tel qu'il tourne.
#[derive(Debug, Clone, PartialEq)]
pub enum Listener {
    /// Gemini en direct, avec ce modèle.
    Gemini(String),
    /// Moteur de cet ordinateur.
    Local(LocalAsr),
    /// Service déclaré : l'énoncé entier, au relâchement.
    Service(ServiceListener),
    /// Choix qui ne peut pas écouter : son nom, et pourquoi.
    Unavailable { name: String, why: String },
}

/// Modèle d'écoute d'un service déclaré.
#[derive(Debug, Clone, PartialEq)]
pub struct ServiceListener {
    /// Identifiant du service (sa clé dans le trousseau).
    pub id: String,
    /// Déclaré sans clé : aucune n'est cherchée.
    pub keyless: bool,
    pub address: String,
    pub model: String,
    /// « modèle · service ».
    pub name: String,
}

impl Listener {
    /// Ce que fait tourner `pick`, d'après les services déclarés.
    pub fn of(pick: &Pick, services: &[ServiceConfig]) -> Self {
        if let Some(kind) = pick.engine.local_asr() {
            return Self::Local(kind);
        }
        let model = pick
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        match (&pick.engine, model) {
            (EngineId::Gemini(GeminiFamily::Transcribe), Some(model)) => {
                Self::Gemini(model.to_owned())
            }
            (EngineId::Gemini(GeminiFamily::Transcribe), None) => Self::Unavailable {
                name: "Gemini".to_owned(),
                why: tr!("dictation_listeners.no_gemini_model_chosen_for_listening").to_owned(),
            },
            (EngineId::Service(id), Some(model)) => match services.iter().find(|s| &s.id == id) {
                Some(s) => Self::Service(ServiceListener {
                    id: id.clone(),
                    keyless: s.keyless,
                    address: s.base_url.clone(),
                    model: model.to_owned(),
                    name: s.label(model),
                }),
                None => Self::Unavailable {
                    name: model.to_owned(),
                    why: tr!("common.the_service_of_was_removed"),
                },
            },
            (engine, _) => {
                let name = voxbridge_core::usages::engine_name(engine)
                    .map_or_else(|| engine.to_string(), str::to_owned);
                let why = tr!("dictation_listeners.doesnt_listen_for_dictation");
                Self::Unavailable { name, why }
            }
        }
    }

    /// Nom annoncé : « Gemini », « Nemotron », « modèle · service ».
    pub fn name(&self) -> String {
        match self {
            Self::Gemini(_) => "Gemini".to_owned(),
            Self::Local(kind) => kind.name().to_owned(),
            Self::Service(s) => s.name.clone(),
            Self::Unavailable { name, .. } => name.clone(),
        }
    }

    /// Moteur de cet ordinateur.
    pub fn local(&self) -> Option<LocalAsr> {
        match self {
            Self::Local(kind) => Some(*kind),
            _ => None,
        }
    }

    /// Transcrit un énoncé entier (relais, ou remplaçant de Gemini sans clé ou
    /// d'un service retiré) : tout sauf Gemini, qui n'écoute qu'en direct.
    pub fn takes_whole(&self) -> bool {
        matches!(self, Self::Local(_) | Self::Service(_))
    }
}

/// Modèle d'écoute d'un service, prêt à transcrire.
pub(crate) struct Hosted {
    listener: ServiceListener,
    /// Ou pourquoi rien ne lui est envoyé : sa clé manque.
    audio: Result<AudioService, String>,
}

impl Hosted {
    /// Sa clé est lue dans le trousseau.
    pub(crate) fn new(listener: ServiceListener) -> Self {
        let audio = connect(&listener);
        Self { listener, audio }
    }

    /// « modèle · service ».
    pub(super) fn name(&self) -> &str {
        &self.listener.name
    }

    /// Relit sa clé (enregistrée ou remplacée depuis).
    pub(super) fn reread_key(&mut self) {
        self.audio = connect(&self.listener);
    }

    /// Texte de `samples` (mono, 16 kHz) ; la langue en deux lettres
    /// (Cohere hébergé refuse `fr-FR`, essai S-n), aucune en détection
    /// automatique.
    pub(crate) fn transcribe(&self, samples: &[f32], lang: &Lang) -> Result<String, String> {
        let lang = (!lang.is_auto()).then(|| lang.primary());
        self.audio
            .as_ref()
            .map_err(Clone::clone)?
            .transcribe(&self.listener.model, lang.as_deref(), samples, STT_RATE)
            .map_err(|e| e.to_string())
    }
}

fn connect(listener: &ServiceListener) -> Result<AudioService, String> {
    secrets::sending_key(&listener.id, &listener.name, listener.keyless)
        .map(|key| AudioService::new(&listener.address, key))
}

/// Moteur qui transcrit un énoncé entier.
pub(crate) enum Batch {
    Local(LocalEngine),
    Service(Box<Hosted>),
}

impl Batch {
    pub(crate) fn load(listener: &Listener) -> Result<Self, String> {
        match listener {
            Listener::Local(kind) => {
                LocalEngine::load(*kind).map(|(engine, _)| Self::Local(engine))
            }
            Listener::Service(s) => Ok(Self::Service(Box::new(Hosted::new(s.clone())))),
            Listener::Gemini(_) => {
                Err(tr!("dictation_listeners.gemini_only_listens_live").to_owned())
            }
            Listener::Unavailable { why, .. } => Err(why.clone()),
        }
    }

    /// Lui-même s'il peut transcrire ; sinon pourquoi rien n'est envoyé au
    /// service.
    pub(crate) fn ready(self) -> Result<Self, String> {
        if let Self::Service(hosted) = &self {
            hosted.audio.as_ref().map_err(Clone::clone)?;
        }
        Ok(self)
    }

    /// Enregistrement : lots de phrases lues ensemble, et leur texte (voir
    /// [`LocalEngine::groups`]) ; un service les lit une à une.
    pub(crate) fn groups(&self, phrases: &[Range<usize>]) -> Vec<Range<usize>> {
        match self {
            Self::Local(engine) => engine.groups(phrases),
            Self::Service(_) => (0..phrases.len()).map(|i| i..i + 1).collect(),
        }
    }

    pub(crate) fn recording(
        &self,
        samples: &[f32],
        phrases: &[Range<usize>],
        group: Range<usize>,
        lang: &Lang,
    ) -> Result<Vec<(Range<usize>, String)>, String> {
        match self {
            Self::Local(engine) => engine.recording(samples, phrases, group, lang),
            Self::Service(hosted) => group
                .map(|i| {
                    let heard = surroundings(phrases, i, samples.len());
                    let text = hosted.transcribe(&samples[heard], lang)?;
                    Ok((phrases[i].clone(), text))
                })
                .collect(),
        }
    }

    /// Texte de `samples` (mono, 16 kHz).
    pub(crate) fn transcribe(&self, samples: &[f32], lang: &Lang) -> Result<String, String> {
        match self {
            Self::Local(engine) => engine.transcribe(samples, lang),
            Self::Service(hosted) => hosted.transcribe(samples, lang),
        }
    }
}

/// Relais de l'écoute, chargés au premier échec et essayés dans l'ordre.
pub(crate) struct Relays {
    listeners: Vec<Listener>,
    loaded: Vec<Option<Result<Batch, String>>>,
}

impl Relays {
    pub(crate) fn new(listeners: Vec<Listener>) -> Self {
        let loaded = listeners.iter().map(|_| None).collect();
        Self { listeners, loaded }
    }

    /// Les clés des services ont pu changer : leurs relais sont refaits à
    /// leur prochain usage (sans frais) ; ceux de cet ordinateur restent
    /// chargés.
    pub(super) fn reread_keys(&mut self) {
        for (listener, loaded) in self.listeners.iter().zip(&mut self.loaded) {
            if matches!(listener, Listener::Service(_)) {
                *loaded = None;
            }
        }
    }

    /// Les relais qui n'ont pas pu se charger le seront à leur prochain usage.
    pub(super) fn forget_failures(&mut self) {
        for loaded in &mut self.loaded {
            if matches!(loaded, Some(Err(_))) {
                *loaded = None;
            }
        }
    }

    /// L'écoute a échoué (`error`) : texte du premier relais qui en rend
    /// un, et son nom ; sinon, pourquoi aucun n'a pu. `notice` dit le
    /// chargement d'un moteur et qui a écrit le texte.
    pub(crate) fn take_over(
        &mut self,
        error: &str,
        kept: &[f32],
        lang: &Lang,
        mut notice: impl FnMut(String),
    ) -> Result<(String, String), String> {
        let mut failure = error.to_owned();
        for (listener, loaded) in self.listeners.iter().zip(&mut self.loaded) {
            let name = listener.name();
            if let Some(kind) = listener.local()
                && let Err(e) = listen_setup::language(kind, lang)
            {
                failure = relay_failed(error, &e);
                continue;
            }
            if loaded.is_none() {
                if listener.local().is_some() {
                    notice(tr!("dictation_listeners.loading_the_local_relay_engine"));
                }
                *loaded = Some(Batch::load(listener));
            }
            let text = match loaded.as_ref().expect("relais chargé") {
                Ok(batch) => batch.transcribe(kept, lang),
                Err(e) => Err(e.clone()),
            };
            match text {
                Ok(text) => {
                    notice(tr!("dictation_listeners.text_from_backup"));
                    return Ok((text, crate::i18n::as_relay(&name)));
                }
                Err(e) => failure = relay_failed(error, &e),
            }
        }
        Err(failure)
    }
}

/// L'écoute a échoué et un relais ne peut pas prendre la suite.
fn relay_failed(error: &str, why: &str) -> String {
    tr!("dictation_listeners.backup_unavailable")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use voxbridge_core::config::TriageProtocol;

    use super::*;
    use crate::services::http::testing::{http, serve};

    fn service(id: &str, base_url: &str) -> ServiceConfig {
        ServiceConfig {
            id: id.into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Chat,
            base_url: base_url.into(),
            models: Vec::new(),
            keyless: true,
        }
    }

    #[test]
    fn picks_become_listeners() {
        let services = [service("s1", "http://127.0.0.1:9/v1")];
        let of = |pick: Pick| Listener::of(&pick, &services);
        assert_eq!(
            of(Pick::gemini(GeminiFamily::Transcribe, "gemini-a")),
            Listener::Gemini("gemini-a".into())
        );
        assert_eq!(
            of(Pick::engine(EngineId::Cohere)),
            Listener::Local(LocalAsr::Cohere)
        );
        let hosted = of(Pick::new(
            EngineId::Service("s1".into()),
            Some("cohere-transcribe".into()),
        ));
        assert_eq!(hosted.name(), "cohere-transcribe · Hébergeur");
        assert!(hosted.takes_whole());
        let gone = of(Pick::new(
            EngineId::Service("s2".into()),
            Some("whisper".into()),
        ));
        assert!(matches!(gone, Listener::Unavailable { .. }), "{gone:?}");
        let Listener::Unavailable { why, .. } =
            of(Pick::engine(EngineId::Gemini(GeminiFamily::Transcribe)))
        else {
            panic!("Gemini sans modèle");
        };
        assert!(why.contains("modèle"), "{why}");
        assert!(!of(Pick::gemini(GeminiFamily::Transcribe, "g")).takes_whole());
    }

    /// Un relais qui ne peut pas est passé ; le suivant écrit le texte, avec
    /// la langue en deux lettres.
    #[test]
    fn relays_take_over_in_order() {
        let (url, rx) = serve(vec![http(
            "200 OK",
            "Content-Type: application/json\r\n",
            r#"{"text": "  bonjour   à tous "}"#,
        )]);
        let services = [service("s1", &url)];
        let hosted = Listener::of(
            &Pick::new(EngineId::Service("s1".into()), Some("whisper".into())),
            &services,
        );
        let babel = Listener::Unavailable {
            name: "Babel".into(),
            why: "Babel n'écoute pas pour la dictée".into(),
        };
        let mut relays = Relays::new(vec![babel, hosted]);
        let notices = RefCell::new(Vec::new());
        let (text, by) = relays
            .take_over(
                "Gemini : pas de réponse",
                &[0.1; 1600],
                &Lang::new("fr-FR"),
                |n| notices.borrow_mut().push(n),
            )
            .unwrap();
        assert_eq!(text, "bonjour à tous");
        assert!(by.contains("whisper · Hébergeur"), "{by}");
        assert!(notices.borrow().last().unwrap().contains("whisper"));
        let sent = rx.recv().unwrap().body_text();
        assert!(sent.contains("name=\"language\"\r\n\r\nfr\r\n"), "{sent}");
        // Une clé de service changée : le service sera refait, avec elle ;
        // le reste garde son état.
        assert!(relays.loaded[1].is_some());
        relays.reread_keys();
        assert!(relays.loaded[1].is_none());
        assert!(relays.loaded[0].is_some());
    }

    /// Tous les relais échouent : la raison de l'écoute et celle du dernier.
    #[test]
    fn without_a_working_relay_the_reasons_are_given() {
        let (url, _rx) = serve(vec![http(
            "500 Internal Server Error",
            "Content-Type: application/json\r\n",
            r#"{"error": {"message": "surchargé"}}"#,
        )]);
        let services = [service("s1", &url)];
        let hosted = Listener::of(
            &Pick::new(EngineId::Service("s1".into()), Some("whisper".into())),
            &services,
        );
        let mut relays = Relays::new(vec![hosted]);
        let why = relays
            .take_over("Gemini : refusé", &[0.1; 1600], &Lang::new("auto"), |_| {})
            .unwrap_err();
        assert!(why.starts_with("Gemini : refusé"), "{why}");
        assert!(why.contains("surchargé"), "{why}");
        assert!(
            Relays::new(Vec::new())
                .take_over("Gemini : refusé", &[], &Lang::new("fr"), |_| {})
                .is_err_and(|e| e == "Gemini : refusé")
        );
    }
}
