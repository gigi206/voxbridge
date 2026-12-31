//! Usages de voxbridge d'après la configuration et les chaînes : pour
//! chaque fonction, le moteur choisi, ses secours, où partent les données et
//! les modèles locaux qu'il lui faut. Source unique de « quels modèles
//! locaux ces réglages utilisent » (Réglages, profils, page « Modèles et
//! services »).

use crate::catalog::{
    self, Activity, Chains, EngineId, GeminiFamily, Langs, Need, Pick, Role, Slot,
};
use crate::config::{
    AnalysisConfig, AnalysisEngine, AppConfig, DecisionEndpoint, DictationTrigger, EndpointError,
    EngineKind, HibikiWeights, LocalAsr, LocalVoice, ServiceConfig, Side, SpeakerEngine,
    SubtitleEngine, SubtitlesConfig, TextEndpoint, TriageConfig, shown_model,
};
use crate::i18n::tr;
use crate::local_translation::target_name;
use crate::workflow::{Kind, Workflow};

/// Noms des usages de l'assistant : texte (un seul modèle, ou un par mode)
/// et tri.
pub const ASSISTANT_TEXT: &str = "Assistant · texte";
pub const ASSISTANT_CARDS: &str = "Assistant · fiches";
pub const ASSISTANT_ASK: &str = "Assistant · à dire";
pub const ASSISTANT_TRIAGE: &str = "Assistant · tri";
/// Résumé de la conversation et questions dessus (`crate::recap`).
pub const RECAP: &str = "Résumé et questions";
pub const INCOMING: &str = "Traduction entrante";
pub const OUTGOING: &str = "Traduction sortante";
pub const READING: &str = "Lecture à voix haute";
pub const DICTATION: &str = "Dictée";
pub const DICTATION_FIX: &str = "Correction de la dictée";
pub const DICTATION_TRANSLATE: &str = "Traduction de la dictée";
pub const SUBTITLES: &str = "Sous-titres";
pub const SUBTITLES_TRANSLATED: &str = "Sous-titres traduits";
pub const SPEAKERS: &str = "Plusieurs interlocuteurs";
pub const ANALYSIS: &str = "Analyse de fichiers";
pub const WORKFLOWS: &str = "Workflows";

/// Modèle à télécharger, sur cette machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalPart {
    Hibiki(HibikiWeights),
    /// Voix locale de la lecture (Pocket : le français entier).
    Voice(LocalVoice),
    /// Voix Pocket d'une autre langue que le français (code de
    /// [`crate::config::POCKET_LANGUAGES`]).
    PocketLanguage(&'static str),
    Nemotron,
    Cohere,
    /// Petit Cohere, sous-titres en direct.
    CohereNano,
    /// Détection de la parole.
    Silero,
    /// Empreinte de voix (plusieurs interlocuteurs).
    Speakers,
    /// Suivi des voix (plusieurs interlocuteurs, distinction précise).
    Diarizer,
    /// Modèle de décision du tri, lancé par voxbridge (`crate::local_decision`).
    D3Mini,
    /// Traduction des sous-titres sur cette machine (`crate::local_translation`).
    HyMt3,
}

/// Où partent les données d'un moteur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sink {
    Google,
    /// Rien ne sort de cette machine.
    Local,
    /// Hôte d'un service en ligne.
    Remote(String),
    /// Pas encore configuré.
    Nowhere,
}

/// Moteur d'un usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    pub label: String,
    pub sink: Sink,
    pub parts: Vec<LocalPart>,
    /// Service déclaré qui le sert (identifiant).
    pub service: Option<String>,
}

/// Une fonction de voxbridge et ce qui la fait tourner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub name: &'static str,
    /// Activée dans la configuration.
    pub active: bool,
    pub choice: Engine,
    /// Secours, dans l'ordre où ils prennent le relais.
    pub backups: Vec<Engine>,
}

impl Usage {
    pub fn uses(&self, part: LocalPart) -> bool {
        self.choice.parts.contains(&part) || self.backups.iter().any(|b| b.parts.contains(&part))
    }
}

fn gemini(model: &str) -> Engine {
    Engine {
        label: format!("Gemini · {model}"),
        sink: Sink::Google,
        parts: Vec::new(),
        service: None,
    }
}

fn local(label: &str, parts: &[LocalPart]) -> Engine {
    Engine {
        label: label.to_owned(),
        sink: Sink::Local,
        parts: parts.to_vec(),
        service: None,
    }
}

fn hibiki(w: HibikiWeights) -> Engine {
    local(w.label(), &[LocalPart::Hibiki(w)])
}

/// Hôte et port de `url` (`http://127.0.0.1:8931/v1` → `127.0.0.1:8931`),
/// comme la requête les lit : un `utilisateur@` devant n'est pas la
/// destination.
pub fn authority(url: &str) -> &str {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority.rsplit('@').next().unwrap_or_default()
}

/// Hôte de `url` (`https://hôte:port/chemin` → `hôte`).
fn host(url: &str) -> String {
    let authority = authority(url);
    match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_owned(),
        None => authority.split(':').next().unwrap_or_default().to_owned(),
    }
}

/// Où part ce qui est envoyé à `base_url` : nulle part ailleurs qu'ici pour
/// une adresse de boucle locale (`localhost`, `127.0.0.0/8`, `::1`) ou celle
/// d'un serveur qui écoute partout (`0.0.0.0`, `::`), que Linux mène ici.
pub fn sink_of(base_url: &str) -> Sink {
    let h = host(base_url);
    let here = h.eq_ignore_ascii_case("localhost")
        || h.parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    if here { Sink::Local } else { Sink::Remote(h) }
}

/// Ce qui part à `base_url` passe en clair sur le réseau, clé comprise :
/// `http`, ailleurs que sur cet ordinateur.
pub fn sends_in_clear(base_url: &str) -> bool {
    let http = base_url
        .trim()
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("http"));
    http && matches!(sink_of(base_url), Sink::Remote(host) if !host.is_empty())
}

/// Le service d'un choix a été retiré.
fn service_gone() -> &'static str {
    tr!("common.service_removed")
}

fn triage_engine(t: &TriageConfig, services: &[ServiceConfig]) -> Engine {
    decision_engine(t.endpoint(services), t.service.as_ref(), services)
}

fn decision_engine(
    resolved: Result<DecisionEndpoint, EndpointError>,
    service: Option<&String>,
    services: &[ServiceConfig],
) -> Engine {
    let missing = |label: &str| Engine {
        label: label.to_owned(),
        sink: Sink::Nowhere,
        parts: Vec::new(),
        service: service.cloned(),
    };
    match resolved {
        Err(e) => missing(&e.to_string()),
        Ok(ep) => {
            let name = ep
                .service
                .as_ref()
                .and_then(|id| services.iter().find(|s| &s.id == id))
                .map_or(String::new(), |s| format!(" · {}", s.name));
            // d3-mini que voxbridge lance lui-même : un modèle local de plus.
            let parts = if crate::local_decision::managed_port(&ep).is_some() {
                vec![LocalPart::D3Mini]
            } else {
                Vec::new()
            };
            let model = shown_model(&ep.model);
            let threshold = crate::i18n::number(f64::from(ep.threshold) / 100.0, 2);
            Engine {
                label: tr!("core_usages.model_with_threshold"),
                sink: sink_of(&ep.base_url),
                parts,
                service: ep.service,
            }
        }
    }
}

/// Modèle de texte de l'assistant : Gemini, ou modèle d'un service.
fn text_engine(resolved: &Result<TextEndpoint, EndpointError>) -> Engine {
    match resolved {
        Ok(TextEndpoint {
            model,
            service: None,
        }) => gemini(model),
        Ok(TextEndpoint {
            model,
            service: Some(s),
        }) => Engine {
            label: s.label(model),
            sink: sink_of(&s.base_url),
            parts: Vec::new(),
            service: Some(s.id.clone()),
        },
        Err(e) => Engine {
            label: e.to_string(),
            sink: Sink::Nowhere,
            parts: Vec::new(),
            service: None,
        },
    }
}

/// Usage du texte de l'assistant : choix, puis secours.
fn text_usage(
    name: &'static str,
    active: bool,
    chain: &[Result<TextEndpoint, EndpointError>],
) -> Usage {
    let mut engines = chain.iter().map(text_engine);
    Usage {
        name,
        active,
        choice: engines.next().unwrap_or_else(|| gemini("")),
        backups: engines.collect(),
    }
}

/// Nom d'un moteur intégré qui n'a pas de modèle à choisir ; aucun pour
/// Gemini (son modèle le nomme), un service, un serveur ou un moteur
/// inconnu.
pub fn engine_name(e: &EngineId) -> Option<&'static str> {
    Some(match e {
        EngineId::Nemotron => "Nemotron",
        EngineId::Cohere => "Cohere Transcribe",
        EngineId::HyMt3 => "Hy-MT3",
        EngineId::Pocket => "Pocket",
        EngineId::Siwis => "siwis",
        EngineId::Hibiki => "Hibiki",
        EngineId::TitaNet => "TitaNet",
        EngineId::Diarizer => "Nemotron 3 Diarization",
        EngineId::D3Mini => "d3-mini",
        EngineId::Gemini(_) | EngineId::Service(_) | EngineId::Server | EngineId::Unknown(_) => {
            return None;
        }
    })
}

/// Modèle `model` du service déclaré `id`.
fn service_engine(id: &str, model: &str, services: &[ServiceConfig]) -> Engine {
    match services.iter().find(|s| s.id == id) {
        Some(s) => Engine {
            label: s.label(model),
            sink: sink_of(&s.base_url),
            parts: Vec::new(),
            service: Some(id.to_owned()),
        },
        None => Engine {
            label: service_gone().to_owned(),
            sink: Sink::Nowhere,
            parts: Vec::new(),
            service: None,
        },
    }
}

/// Analyse d'un fichier : la transcription choisie, Silero pour les phrases,
/// puis les modèles des voix et de la traduction, sur cette machine.
fn analysis(a: &AnalysisConfig, services: &[ServiceConfig]) -> Engine {
    let label = match &a.engine {
        AnalysisEngine::Cohere => "Cohere Transcribe",
        AnalysisEngine::Nemotron => "Nemotron",
        AnalysisEngine::Service { id, model } => {
            let mut engine = service_engine(id, model, services);
            engine.parts = analysis_parts(a);
            return engine;
        }
    };
    local(label, &analysis_parts(a))
}

/// Modèles locaux qu'une analyse de fichier charge avec ces réglages.
pub fn analysis_parts(a: &AnalysisConfig) -> Vec<LocalPart> {
    let listen = match &a.engine {
        AnalysisEngine::Cohere => Some(EngineId::Cohere),
        AnalysisEngine::Nemotron => Some(EngineId::Nemotron),
        AnalysisEngine::Service { .. } => None,
    };
    let engines = [
        listen,
        a.speakers.then_some(a.speaker_engine.into()),
        a.target().map(|_| EngineId::HyMt3),
    ];
    // Silero vient avec une transcription de cette machine ; un service en a
    // besoin aussi, pour les phrases.
    let mut parts = match engines[0] {
        Some(_) => Vec::new(),
        None => vec![LocalPart::Silero],
    };
    for engine in engines.iter().flatten() {
        // Un fichier se passe des modèles facultatifs (voix gardées d'une
        // séance à l'autre).
        let needed = engine
            .file_parts(&Langs::default(), HibikiWeights::default())
            .into_iter()
            .filter(|&(_, need)| need == Need::Required);
        for (part, _) in needed {
            if !parts.contains(&part) {
                parts.push(part);
            }
        }
    }
    parts
}

/// Moteur d'un choix d'une chaîne : Gemini et son modèle, un modèle d'un
/// service, ou un moteur de cette machine et ses modèles locaux.
fn pick_engine(activity: Activity, pick: &Pick, langs: &Langs, cfg: &AppConfig) -> Engine {
    engine_with(pick, &cfg.services, || {
        pick.engine.parts(activity, langs, cfg.hibiki.weights)
    })
}

/// `parts` : modèles locaux d'un moteur de cette machine.
fn engine_with(
    pick: &Pick,
    services: &[ServiceConfig],
    parts: impl FnOnce() -> Vec<(LocalPart, Need)>,
) -> Engine {
    let model = pick.model.as_deref().unwrap_or_default();
    match &pick.engine {
        EngineId::Gemini(_) => gemini(model),
        EngineId::Service(id) => service_engine(id, model, services),
        other => {
            let name = engine_name(other).map_or_else(|| other.to_string(), str::to_owned);
            let label = if pick.engine.roles().contains(&Role::Voice) {
                tr!("core_usages.voice")
            } else {
                name
            };
            let parts: Vec<LocalPart> = parts().into_iter().map(|(p, _)| p).collect();
            local(&label, &parts)
        }
    }
}

/// Ce dont se sert chaque étape des enchaînements enregistrés.
pub fn of_workflows(workflows: &[Workflow], services: &[ServiceConfig]) -> Vec<Usage> {
    workflows
        .iter()
        .flat_map(|workflow| {
            workflow.steps.iter().enumerate().map(|(i, step)| {
                let langs = workflow.langs_at(i);
                let engine = |pick: &Pick| {
                    let mut engine = engine_with(pick, services, || {
                        pick.engine.file_parts(&langs, Default::default())
                    });
                    if step.kind == Kind::Listen {
                        engine.parts.push(LocalPart::Silero);
                        engine
                            .parts
                            .extend(step.speakers.map(|speakers| match speakers {
                                SpeakerEngine::Light => LocalPart::Speakers,
                                SpeakerEngine::Precise => LocalPart::Diarizer,
                            }));
                        engine.parts.dedup();
                    }
                    engine
                };
                Usage {
                    name: WORKFLOWS,
                    active: true,
                    choice: engine(&step.pick),
                    backups: step.backups.iter().map(engine).collect(),
                }
            })
        })
        .collect()
}

/// Modèles locaux qu'un lancement de `workflow` charge, relais compris.
pub fn workflow_parts(workflow: &Workflow, services: &[ServiceConfig]) -> Vec<LocalPart> {
    let usages = of_workflows(std::slice::from_ref(workflow), services);
    union(usages.iter().flat_map(|u| {
        u.choice
            .parts
            .iter()
            .chain(u.backups.iter().flat_map(|b| &b.parts))
    }))
}

/// Choix et relais qui servent à `slot` d'une activité (siwis remplacé hors
/// du français, relais endormis derrière un moteur local écartés), et si
/// l'étape sert ([`catalog::idle`] : non).
fn chain_usage(
    cfg: &AppConfig,
    chains: &Chains,
    activity: Activity,
    slot: Slot,
) -> (bool, Engine, Vec<Engine>) {
    let chain = catalog::chain_of(cfg, chains, activity);
    let langs = catalog::langs(cfg, activity);
    let engine = |p: &Pick| pick_engine(activity, p, &langs, cfg);
    let serving = catalog::active(activity, &chain, &langs, false)
        .into_iter()
        .find(|s| s.slot == slot && !catalog::idle(cfg, activity, slot));
    match (serving, chain.step(slot)) {
        (Some(s), _) => (
            true,
            engine(&s.pick),
            s.backups.iter().map(engine).collect(),
        ),
        (None, Some(s)) => (false, engine(&s.pick), Vec::new()),
        (None, None) => (false, nothing(), Vec::new()),
    }
}

/// Étape absente de sa chaîne.
fn nothing() -> Engine {
    Engine {
        label: tr!("core_usages.no_choice").into(),
        sink: Sink::Nowhere,
        parts: Vec::new(),
        service: None,
    }
}

/// Modèles locaux d'un moteur des sous-titres.
fn live_parts(engine: EngineId) -> Vec<LocalPart> {
    engine
        .parts(
            Activity::Conversation,
            &Langs::default(),
            Default::default(),
        )
        .into_iter()
        .map(|(part, _)| part)
        .collect()
}

/// Sous-titres : Silero sert toujours (fins de parole) ; le relais de
/// Gemini est local (Cohere, ou Nemotron pour les langues que Cohere ignore).
fn subtitles(s: &SubtitlesConfig, transcribe_model: &str) -> (Engine, Vec<Engine>) {
    match s.engine {
        SubtitleEngine::Gemini => (
            Engine {
                parts: live_parts(EngineId::Gemini(GeminiFamily::Transcribe)),
                ..gemini(transcribe_model)
            },
            if s.fallback {
                let relays = [EngineId::Cohere, EngineId::Nemotron].map(live_parts);
                vec![local(
                    tr!("core_usages.local_relay_cohere_or_nemotron"),
                    &union(relays.iter().flatten()),
                )]
            } else {
                Vec::new()
            },
        ),
        SubtitleEngine::Nemotron => (
            local("Nemotron", &live_parts(EngineId::Nemotron)),
            Vec::new(),
        ),
        SubtitleEngine::Cohere => (
            local(
                tr!("core_usages.cohere_in_two_passes"),
                &live_parts(EngineId::Cohere),
            ),
            Vec::new(),
        ),
    }
}

/// Sous-titres traduits : Gemini avec lui (le relais lancé au démarrage, si
/// Gemini manque, traduit sur cette machine), Hy-MT3 avec un moteur local.
fn subtitles_translated(s: &SubtitlesConfig, model: &str) -> (Engine, Vec<Engine>) {
    let hy_mt3 = |label: &str| local(label, &live_parts(EngineId::HyMt3));
    match s.engine {
        SubtitleEngine::Gemini => (
            gemini(model),
            if s.fallback && !s.nothing_to_translate() {
                vec![hy_mt3(tr!(
                    "core_usages.local_relay_hy_mt3_gemini_unavailable"
                ))]
            } else {
                Vec::new()
            },
        ),
        SubtitleEngine::Nemotron | SubtitleEngine::Cohere => (hy_mt3("Hy-MT3"), Vec::new()),
    }
}

/// Modèles des étapes d'une chaîne qui servent, relais compris.
fn chain_parts(cfg: &AppConfig, chains: &Chains, activity: Activity) -> Vec<LocalPart> {
    let chain = catalog::chain_of(cfg, chains, activity);
    let langs = catalog::langs(cfg, activity);
    let steps = catalog::active(activity, &chain, &langs, false);
    let parts: Vec<LocalPart> = steps
        .iter()
        .flat_map(|step| step.picks())
        .flat_map(|pick| pick_engine(activity, pick, &langs, cfg).parts)
        .collect();
    union(&parts)
}

/// Modèles locaux de la traduction d'une voie (ma voix, ou le son d'une
/// application) avec son moteur.
pub fn flow_parts(cfg: &AppConfig, chains: &Chains, side: Side) -> Vec<LocalPart> {
    let activity = match side {
        Side::Outgoing => Activity::MyVoice,
        Side::Incoming => Activity::AppAudio,
    };
    chain_parts(cfg, chains, activity)
}

/// Sans doublon, dans l'ordre.
fn union<'a>(parts: impl IntoIterator<Item = &'a LocalPart>) -> Vec<LocalPart> {
    let mut out = Vec::new();
    for &part in parts {
        if !out.contains(&part) {
            out.push(part);
        }
    }
    out
}

/// Modèles locaux de la dictée : écoute (choix et relais), et traduction
/// si elle est allumée.
pub fn dictation_parts(cfg: &AppConfig, chains: &Chains) -> Vec<LocalPart> {
    let (_, choice, backups) = chain_usage(cfg, chains, Activity::Dictation, Slot::Listen);
    let mut parts = parts_of(&choice, &backups);
    parts.extend(dictation_extra_parts(cfg, chains));
    parts
}

/// Ce dont la dictée se sert hors de son écoute : sa traduction et, en mains
/// libres, le détecteur qui arrête sur un silence. D'un profil d'application,
/// seul cela compte : le raccourci garde l'écoute de la page.
pub fn dictation_extra_parts(cfg: &AppConfig, chains: &Chains) -> Vec<LocalPart> {
    let (translating, translation, _) =
        chain_usage(cfg, chains, Activity::Dictation, Slot::Translate);
    let mut parts = if translating {
        translation.parts
    } else {
        Vec::new()
    };
    parts.extend(silence_detector(cfg));
    parts
}

/// Mains libres : ce détecteur entend le silence, quel que soit le moteur
/// d'écoute.
fn silence_detector(cfg: &AppConfig) -> Option<LocalPart> {
    (cfg.dictation.trigger == DictationTrigger::HandsFree).then_some(LocalPart::Silero)
}

/// Ce qu'un profil d'application de la dictée (`profile`, ses usages)
/// corrige ou traduit autrement que la page (`page`) : cela part quand le
/// raccourci sert dans ses applications.
pub fn added_by_app_profile(page: &[Usage], profile: Vec<Usage>) -> Vec<Usage> {
    profile
        .into_iter()
        .filter(|u| u.active && [DICTATION_FIX, DICTATION_TRANSLATE].contains(&u.name))
        .filter(|u| !page.contains(u))
        .collect()
}

/// Modèles locaux des sous-titres (moteur, relais, empreinte de voix).
pub fn subtitles_parts(s: &SubtitlesConfig) -> Vec<LocalPart> {
    let (choice, backups) = subtitles(s, "");
    let mut parts = parts_of(&choice, &backups);
    if s.speakers && s.app.is_some() {
        parts.extend(speakers(s).parts);
    }
    if s.translates() {
        let (choice, backups) = subtitles_translated(s, "");
        parts.extend(parts_of(&choice, &backups));
    }
    union(&parts)
}

/// Ceux qui y serviraient vraiment : ni Cohere ni Nemotron n'entendent toutes
/// les langues, ni Hy-MT3 ne traduit vers toutes.
pub fn useful_subtitles_parts(s: &SubtitlesConfig) -> Vec<LocalPart> {
    let hears = |asr: LocalAsr| {
        let app = s.app.is_some() && asr.language(&s.app_language).is_some();
        app || s.mic_enabled && asr.language(&s.mic_language).is_some()
    };
    let mut parts = subtitles_parts(s);
    parts.retain(|part| match part {
        LocalPart::Cohere | LocalPart::CohereNano => hears(LocalAsr::Cohere),
        LocalPart::Nemotron => hears(LocalAsr::Nemotron),
        LocalPart::HyMt3 => target_name(&s.translate_language).is_some(),
        _ => true,
    });
    parts
}

/// Distinction des interlocuteurs.
fn speakers(s: &SubtitlesConfig) -> Engine {
    let engine = EngineId::from(s.speaker_engine);
    local(
        engine_name(&engine).unwrap_or_default(),
        &live_parts(engine),
    )
}

fn parts_of(choice: &Engine, backups: &[Engine]) -> Vec<LocalPart> {
    union(
        choice
            .parts
            .iter()
            .chain(backups.iter().flat_map(|b| &b.parts)),
    )
}

/// Voix Pocket de la langue : le dossier français est celui de la lecture.
pub fn pocket_part(lang: &crate::config::Lang) -> LocalPart {
    let primary = lang.primary();
    match crate::config::POCKET_LANGUAGES
        .iter()
        .find(|&&c| c == primary)
    {
        Some(&"fr") | None => LocalPart::Voice(LocalVoice::Pocket),
        Some(code) => LocalPart::PocketLanguage(code),
    }
}

/// Tous les usages.
pub fn usages(cfg: &AppConfig, chains: &Chains) -> Vec<Usage> {
    all_usages(cfg, chains, cfg.dictation.enabled)
}

/// [`usages`], la dictée tenue pour activée : sa page dit ce qui partira une
/// fois qu'elle le sera, correction et traduction comprises.
pub fn usages_once_dictating(cfg: &AppConfig, chains: &Chains) -> Vec<Usage> {
    all_usages(cfg, chains, true)
}

fn all_usages(cfg: &AppConfig, chains: &Chains, dictating: bool) -> Vec<Usage> {
    let g = &cfg.gemini;
    let flow = |side: Side| match cfg.flow(side).engine {
        EngineKind::Gemini => gemini(cfg.translate_model(side)),
        EngineKind::Hibiki => hibiki(cfg.hibiki.weights),
        EngineKind::Local => {
            let i = &cfg.incoming;
            let (asr, voice) = (i.local_asr.name(), i.local_reader.label());
            let name = tr!("core_usages.hy_mt3_voice");
            local(&name, &flow_parts(cfg, chains, side))
        }
    };
    let (_, reading_choice, reading_backups) =
        chain_usage(cfg, chains, Activity::Reading, Slot::Voice);
    let (_, mut dictation_choice, dictation_backups) =
        chain_usage(cfg, chains, Activity::Dictation, Slot::Listen);
    if let Some(detector) = silence_detector(cfg)
        && !dictation_choice.parts.contains(&detector)
    {
        dictation_choice.parts.push(detector);
    }
    let (correction, correction_choice, correction_backups) =
        chain_usage(cfg, chains, Activity::Dictation, Slot::Correct);
    let (translation, translation_choice, translation_backups) =
        chain_usage(cfg, chains, Activity::Dictation, Slot::Translate);
    let s = &cfg.subtitles;
    let (subtitles_choice, subtitles_backups) = subtitles(s, &g.transcribe_model);
    let (translated_choice, translated_backups) = subtitles_translated(s, &g.subtitles_model);
    let a = &cfg.assistant;
    let assistant = a.auto || a.solicited;
    let cards = a.cards_chain(&cfg.services);
    let text = if a.per_mode {
        text_usage(ASSISTANT_CARDS, a.auto, &cards)
    } else {
        text_usage(ASSISTANT_TEXT, assistant, &cards)
    };
    let mut list = vec![
        Usage {
            name: INCOMING,
            active: cfg.incoming.flow.enabled,
            choice: flow(Side::Incoming),
            backups: Vec::new(),
        },
        Usage {
            name: OUTGOING,
            active: cfg.outgoing.flow.enabled,
            choice: flow(Side::Outgoing),
            backups: Vec::new(),
        },
        Usage {
            name: READING,
            active: true,
            choice: reading_choice,
            backups: reading_backups,
        },
        Usage {
            name: DICTATION,
            active: dictating,
            choice: dictation_choice,
            backups: dictation_backups,
        },
        Usage {
            name: DICTATION_FIX,
            active: dictating && correction,
            choice: correction_choice,
            backups: correction_backups,
        },
        Usage {
            name: DICTATION_TRANSLATE,
            active: dictating && translation,
            choice: translation_choice,
            backups: translation_backups,
        },
        Usage {
            name: SUBTITLES,
            active: true,
            choice: subtitles_choice,
            backups: subtitles_backups,
        },
        Usage {
            name: SUBTITLES_TRANSLATED,
            active: s.translates(),
            choice: translated_choice,
            backups: translated_backups,
        },
        Usage {
            name: SPEAKERS,
            active: s.speakers && s.app.is_some(),
            choice: speakers(s),
            backups: Vec::new(),
        },
        Usage {
            name: ANALYSIS,
            active: true,
            choice: analysis(&cfg.analysis, &cfg.services),
            backups: Vec::new(),
        },
        text,
        Usage {
            name: ASSISTANT_TRIAGE,
            active: a.auto && a.triage.enabled,
            choice: triage_engine(&a.triage, &cfg.services),
            backups: a
                .triage
                .backup_endpoint(&cfg.services)
                .map(|r| {
                    let service = a.triage.backup.as_ref().and_then(|b| b.service.as_ref());
                    decision_engine(r, service, &cfg.services)
                })
                .into_iter()
                .collect(),
        },
    ];
    if a.per_mode {
        // Juste après les fiches, avant le tri.
        let at = list.len() - 1;
        list.insert(
            at,
            text_usage(ASSISTANT_ASK, a.solicited, &a.ask_chain(&cfg.services)),
        );
    }
    // Même si l'assistant ne sert pas.
    list.push(text_usage(RECAP, true, &a.recap_chain(&cfg.services)));
    list
}

/// Où part un moteur, dans une phrase : « Google », « Mistral
/// (api.mistral.ai) » ; rien s'il reste sur cette machine ou n'est pas
/// configuré.
fn destination(e: &Engine, services: &[ServiceConfig]) -> Option<String> {
    match &e.sink {
        Sink::Google => Some("Google".into()),
        Sink::Remote(host) => Some(
            match e
                .service
                .as_ref()
                .and_then(|id| services.iter().find(|s| &s.id == id))
            {
                Some(s) => format!("{} ({host})", s.name),
                None => host.clone(),
            },
        ),
        Sink::Local | Sink::Nowhere => None,
    }
}

/// Destinations en ligne d'une page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Online {
    /// Où partent les moteurs choisis (le premier secours quand le choix
    /// n'a pas sa clé).
    pub main: Vec<String>,
    /// Où partent les autres secours, seulement si le choix ne répond pas.
    pub backup: Vec<String>,
}

/// Jusqu'où va ce qui est traité : « rien ne sort » n'est vrai que sans
/// aucune destination, secours compris.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Tout reste sur cette machine.
    Local,
    /// Seuls des secours sont en ligne : rien ne part tant que le choix
    /// répond.
    Backup,
    /// Un moteur qui sert est en ligne.
    Sent,
}

impl Online {
    /// Avec ce qu'envoie un travail déjà lancé, tel qu'à son départ.
    pub fn and(mut self, running: &Online) -> Self {
        let join = |into: &mut Vec<String>, from: &[String]| {
            for d in from {
                if !into.contains(d) {
                    into.push(d.clone());
                }
            }
        };
        join(&mut self.main, &running.main);
        join(&mut self.backup, &running.backup);
        self.backup.retain(|d| !self.main.contains(d));
        self
    }

    pub fn reach(&self) -> Reach {
        if !self.main.is_empty() {
            Reach::Sent
        } else if !self.backup.is_empty() {
            Reach::Backup
        } else {
            Reach::Local
        }
    }
}

/// Ce qui sort de cette machine pour les usages `names` d'une page : le
/// premier compte toujours (moteur de la page, même arrêté), les suivants
/// s'ils sont activés. `has_key` : la clé d'un moteur est trouvée (sans
/// elle, il est écarté au lancement et rien ne lui part).
pub fn online(
    cfg: &AppConfig,
    chains: &Chains,
    names: &[&str],
    has_key: impl Fn(&Engine) -> bool,
) -> Online {
    online_among(usages(cfg, chains), &cfg.services, names, has_key)
}

/// [`online`] sur des usages déjà établis (ceux d'un enchaînement,
/// [`of_workflows`]).
pub fn online_among(
    list: Vec<Usage>,
    services: &[ServiceConfig],
    names: &[&str],
    has_key: impl Fn(&Engine) -> bool,
) -> Online {
    let mut out = Online::default();
    let push = |list: &mut Vec<String>, e: &Engine| {
        if let Some(d) = destination(e, services)
            && !list.contains(&d)
        {
            list.push(d);
        }
    };
    for u in list {
        let Some(at) = names.iter().position(|n| *n == u.name) else {
            continue;
        };
        if at > 0 && !u.active {
            continue;
        }
        let mut engines = std::iter::once(&u.choice)
            .chain(&u.backups)
            .filter(|e| has_key(e));
        if let Some(first) = engines.next() {
            push(&mut out.main, first);
        }
        for e in engines {
            push(&mut out.backup, e);
        }
    }
    out.backup.retain(|d| !out.main.contains(d));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        AssistantConfig, DEFAULT_TRANSCRIBE_MODEL, DictationConfig, DictationEngine, Lang,
        ReaderEngine, TriageProtocol,
    };

    /// Ce qu'envoie un travail lancé s'ajoute à ce qu'enverraient les choix.
    #[test]
    fn a_running_job_still_counts_in_what_goes_online() {
        let online = |main: &[&str], backup: &[&str]| Online {
            main: main.iter().map(|&s| s.into()).collect(),
            backup: backup.iter().map(|&s| s.into()).collect(),
        };
        let local = Online::default();
        assert_eq!(local.clone().and(&local).reach(), Reach::Local);
        let sent = local.and(&online(&["Google"], &["b.fr"]));
        assert_eq!(sent, online(&["Google"], &["b.fr"]));
        // Un relais de l'un, choisi par l'autre : il reçoit bien tout.
        let both = online(&["a.fr"], &["Google"]).and(&sent);
        assert_eq!(both, online(&["a.fr", "Google"], &["b.fr"]));
    }

    impl DictationEngine {
        /// Moteur local correspondant (aucun pour Gemini).
        fn local(self) -> Option<LocalAsr> {
            match self {
                DictationEngine::Gemini => None,
                DictationEngine::Cohere => Some(LocalAsr::Cohere),
                DictationEngine::Nemotron => Some(LocalAsr::Nemotron),
            }
        }
    }

    /// Logique d'avant (onglets), gardée comme référence.
    fn old_dictation(d: &DictationConfig, m: LocalPart) -> bool {
        let to = |k: LocalAsr| match k {
            LocalAsr::Cohere => LocalPart::Cohere,
            LocalAsr::Nemotron => LocalPart::Nemotron,
        };
        let engine = d.engine.local().map(to);
        let fallback = d
            .fallback
            .map(to)
            .filter(|_| d.engine == DictationEngine::Gemini);
        engine == Some(m)
            || fallback == Some(m)
            || (m == LocalPart::Silero
                && (engine == Some(LocalPart::Cohere) || fallback == Some(LocalPart::Cohere)))
    }

    fn old_subtitles(s: &SubtitlesConfig, m: LocalPart) -> bool {
        match m {
            LocalPart::Silero => true,
            LocalPart::Nemotron => match s.engine {
                SubtitleEngine::Gemini => s.fallback,
                engine => engine != SubtitleEngine::Cohere,
            },
            LocalPart::CohereNano | LocalPart::Cohere => {
                s.engine == SubtitleEngine::Cohere
                    || (s.engine == SubtitleEngine::Gemini && s.fallback)
            }
            LocalPart::Speakers => s.speakers && s.app.is_some(),
            _ => false,
        }
    }

    const ASR_PARTS: [LocalPart; 5] = [
        LocalPart::CohereNano,
        LocalPart::Nemotron,
        LocalPart::Cohere,
        LocalPart::Silero,
        LocalPart::Speakers,
    ];

    #[test]
    fn local_parts_match_the_former_tab_logic() {
        for engine in [
            DictationEngine::Gemini,
            DictationEngine::Cohere,
            DictationEngine::Nemotron,
        ] {
            for fallback in [None, Some(LocalAsr::Cohere), Some(LocalAsr::Nemotron)] {
                let d = DictationConfig {
                    engine,
                    fallback,
                    ..DictationConfig::default()
                };
                let cfg = AppConfig {
                    dictation: d.clone(),
                    ..AppConfig::default()
                };
                let parts = dictation_parts(&cfg, &Chains::from_config(&cfg));
                for m in ASR_PARTS {
                    assert_eq!(parts.contains(&m), old_dictation(&d, m), "{d:?} {m:?}");
                }
            }
        }
        for engine in [
            SubtitleEngine::Gemini,
            SubtitleEngine::Nemotron,
            SubtitleEngine::Cohere,
        ] {
            for fallback in [false, true] {
                for speakers in [false, true] {
                    for app in [None, Some("Firefox".to_owned())] {
                        let s = SubtitlesConfig {
                            engine,
                            fallback,
                            speakers,
                            app,
                            ..SubtitlesConfig::default()
                        };
                        let parts = subtitles_parts(&s);
                        for m in ASR_PARTS {
                            assert_eq!(parts.contains(&m), old_subtitles(&s, m), "{s:?} {m:?}");
                        }
                    }
                }
            }
        }
    }

    /// Un modèle qui n'entendrait aucune des langues parlées, ou ne traduirait
    /// pas vers celle voulue, ne se conseille pas.
    #[test]
    fn only_models_that_know_the_languages_are_useful() {
        let mut s = SubtitlesConfig {
            app: Some("Firefox".into()),
            mic_enabled: false,
            app_language: Lang::new("auto"),
            translate: true,
            translate_language: Lang::new("kk"),
            ..SubtitlesConfig::default()
        };
        let has = |s: &SubtitlesConfig, part| useful_subtitles_parts(s).contains(&part);
        assert!(subtitles_parts(&s).contains(&LocalPart::Cohere));
        assert!(has(&s, LocalPart::Nemotron) && has(&s, LocalPart::Silero));
        assert!(!has(&s, LocalPart::Cohere) && !has(&s, LocalPart::CohereNano));
        assert!(!has(&s, LocalPart::HyMt3));
        // Le micro parle français : Cohere sert à cette voie.
        s.mic_enabled = true;
        s.mic_language = Lang::new("fr-FR");
        s.translate_language = Lang::new("fr");
        assert!(has(&s, LocalPart::Cohere) && has(&s, LocalPart::HyMt3));
        // Langue d'une voie fermée : elle ne compte pas.
        s.mic_enabled = false;
        assert!(!has(&s, LocalPart::Cohere));
    }

    /// Déjà dans la langue demandée : le traducteur ne sert à personne.
    #[test]
    fn nothing_to_translate_uses_no_translator() {
        let mut cfg = AppConfig::default();
        cfg.dictation.enabled = true;
        cfg.subtitles.app = Some("Firefox".into());
        cfg.subtitles.translate = true;
        cfg.subtitles.translate_language = Lang::new("en");
        cfg.analysis.translate = true;
        let mut chains = Chains::from_config(&cfg);
        let dictation = catalog::chain_of(&cfg, &chains, Activity::Dictation);
        let (on, _) = catalog::switch(Activity::Dictation, &dictation, Slot::Translate, true);
        *chains.get_mut(Activity::Dictation) = on;
        let hy_mt3 = |cfg: &AppConfig| {
            let used = usages(cfg, &chains);
            let used = used.iter().filter(|u| u.active && u.uses(LocalPart::HyMt3));
            used.map(|u| u.name).collect::<Vec<_>>()
        };
        let all = [DICTATION_TRANSLATE, SUBTITLES_TRANSLATED, ANALYSIS];
        for (engine, lang, used) in [
            (SubtitleEngine::Gemini, "fr-FR", &all[..]),
            (SubtitleEngine::Cohere, "fr-FR", &all[..]),
            (SubtitleEngine::Gemini, "en-US", &[]),
            (SubtitleEngine::Cohere, "en-US", &[]),
        ] {
            cfg.subtitles.engine = engine;
            cfg.dictation.language = Lang::new(lang);
            cfg.subtitles.app_language = Lang::new(lang);
            cfg.analysis.language = Lang::new(lang);
            assert_eq!(hy_mt3(&cfg), used, "{engine:?} {lang}");
            // Gemini traduit toujours lui-même.
            let u = usages(&cfg, &chains);
            let online = engine == SubtitleEngine::Gemini;
            let translated = find(&u, SUBTITLES_TRANSLATED);
            assert_eq!(translated.active, online || !used.is_empty(), "{lang}");
        }
    }

    #[test]
    fn the_precise_speaker_engine_keeps_the_voice_prints_for_restarts() {
        let s = SubtitlesConfig {
            app: Some("Firefox".into()),
            speakers: true,
            speaker_engine: SpeakerEngine::Precise,
            ..SubtitlesConfig::default()
        };
        let parts = subtitles_parts(&s);
        assert!(parts.contains(&LocalPart::Diarizer));
        // Les empreintes reconnaissent les voix après un arrêt.
        assert!(parts.contains(&LocalPart::Speakers));
    }

    fn find<'a>(u: &'a [Usage], name: &str) -> &'a Usage {
        u.iter().find(|u| u.name == name).expect(name)
    }

    #[test]
    fn defaults_go_to_google_with_local_relays() {
        let u = usages(&AppConfig::default(), &Chains::default());
        let reading = find(&u, "Lecture à voix haute");
        assert_eq!(reading.choice.sink, Sink::Google);
        assert_eq!(reading.backups.last().unwrap().label, "Voix Pocket");
        let dictation = find(&u, "Dictée");
        assert!(!dictation.active);
        assert_eq!(
            dictation.choice.label,
            "Gemini · gemini-3.5-transcribe-live"
        );
        assert_eq!(dictation.backups[0].label, "Nemotron");
        let triage = find(&u, "Assistant · tri");
        assert!(!triage.active);
        assert_eq!(triage.choice.label, "d3-mini · seuil 0,30");
        assert_eq!(triage.choice.sink, Sink::Local);
        assert!(triage.uses(LocalPart::D3Mini));
    }

    /// Configuration de l'utilisateur du 2026-10-22 (relue dans son fichier).
    #[test]
    fn the_user_configuration_reads_as_expected() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.enabled = true;
        cfg.outgoing.flow.enabled = true;
        cfg.reader.engine = ReaderEngine::Local;
        cfg.dictation.enabled = true;
        cfg.dictation.engine = DictationEngine::Cohere;
        cfg.dictation.fallback = Some(LocalAsr::Nemotron);
        cfg.subtitles.engine = SubtitleEngine::Cohere;
        cfg.subtitles.fallback = true;
        cfg.subtitles.translate = true;
        cfg.assistant = AssistantConfig {
            auto: true,
            backup_model: Some("gemini-3.1-flash-lite".into()),
            triage: TriageConfig {
                enabled: true,
                ..TriageConfig::local()
            },
            ..AssistantConfig::default()
        };
        let u = usages(&cfg, &Chains::from_config(&cfg));
        // Le relais de la dictée ne vaut qu'avec Gemini : aucun ici.
        let dictation = find(&u, "Dictée");
        assert_eq!(dictation.choice.label, "Cohere Transcribe");
        assert!(dictation.backups.is_empty());
        assert!(dictation.uses(LocalPart::Silero));
        let subtitles = find(&u, "Sous-titres");
        assert_eq!(subtitles.choice.sink, Sink::Local);
        assert!(subtitles.backups.is_empty());
        // Sans application, rien à traduire.
        assert!(!find(&u, "Sous-titres traduits").active);
        assert_eq!(find(&u, "Lecture à voix haute").choice.label, "Voix Pocket");
        let text = find(&u, "Assistant · texte");
        assert_eq!(text.backups[0].label, "Gemini · gemini-3.1-flash-lite");
        assert!(find(&u, "Assistant · tri").active);
        assert!(
            !u.iter()
                .any(|u| u.uses(LocalPart::Hibiki(HibikiWeights::Q8)))
        );
        // Avec une application et un moteur local : Hy-MT3, sur cette machine.
        cfg.subtitles.app = Some("Firefox".into());
        cfg.subtitles.app_language = Lang::new("en");
        let u = usages(&cfg, &Chains::from_config(&cfg));
        let translated = find(&u, "Sous-titres traduits");
        assert!(translated.active);
        assert_eq!(translated.choice.sink, Sink::Local);
        assert!(translated.uses(LocalPart::HyMt3));
        assert!(subtitles_parts(&cfg.subtitles).contains(&LocalPart::HyMt3));
        // Avec Gemini : Gemini, et Hy-MT3 pour le relais lancé au démarrage.
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        let u = usages(&cfg, &Chains::from_config(&cfg));
        let translated = find(&u, "Sous-titres traduits");
        assert_eq!(translated.choice.sink, Sink::Google);
        assert!(translated.uses(LocalPart::HyMt3));
    }

    #[test]
    fn a_service_text_model_sends_to_its_host() {
        let mut cfg = AppConfig::default();
        cfg.services.push(ServiceConfig {
            id: "m1".into(),
            name: "Mistral".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            ..ServiceConfig::default()
        });
        cfg.assistant.model = "ministral-14b-2512".into();
        cfg.assistant.service = Some("m1".into());
        cfg.assistant.backup_model = Some("gemini-3.5-flash-lite".into());
        let u = usages(&cfg, &Chains::from_config(&cfg));
        let text = find(&u, "Assistant · texte");
        assert_eq!(text.choice.label, "ministral-14b-2512 · Mistral");
        assert_eq!(text.choice.sink, Sink::Remote("api.mistral.ai".into()));
        assert_eq!(text.choice.service.as_deref(), Some("m1"));
        assert_eq!(text.backups[0].sink, Sink::Google);
        assert!(!u.iter().any(|u| u.name == "Assistant · à dire"));
        // Un modèle par mode : deux lignes, chacune active avec son mode.
        cfg.assistant.per_mode = true;
        cfg.assistant.ask_model = "gemini-3.5-flash-lite".into();
        let u = usages(&cfg, &Chains::from_config(&cfg));
        let names: Vec<&str> = u.iter().map(|u| u.name).collect();
        let at = names
            .iter()
            .position(|n| *n == "Assistant · fiches")
            .unwrap();
        assert_eq!(
            names[at + 1..at + 3],
            ["Assistant · à dire", "Assistant · tri"]
        );
        assert!(!u[at].active && u[at + 1].active);
        assert_eq!(u[at + 1].choice.sink, Sink::Google);
        // Service retiré : rien ne part.
        cfg.services.clear();
        let u = usages(&cfg, &Chains::from_config(&cfg));
        assert_eq!(find(&u, "Assistant · fiches").choice.sink, Sink::Nowhere);
    }

    #[test]
    fn dictation_says_what_will_leave_before_it_is_on() {
        let mut cfg = AppConfig::default();
        cfg.dictation.engine = DictationEngine::Nemotron;
        cfg.dictation.correction = true;
        let chains = Chains::from_config(&cfg);
        let page = [DICTATION, DICTATION_FIX, DICTATION_TRANSLATE];
        let leaves = |list| online_among(list, &cfg.services, &page, |_| true);
        // Arrêtée, rien ne part ; activée, le texte ira à la correction.
        assert_eq!(leaves(usages(&cfg, &chains)), Online::default());
        assert_eq!(
            leaves(usages_once_dictating(&cfg, &chains)).main,
            ["Google"]
        );
    }

    /// La correction d'un profil d'application envoie le texte même si la
    /// page n'envoie rien ; la même que celle de la page n'est pas redite.
    #[test]
    fn an_app_profile_says_what_it_sends_too() {
        let mut page_cfg = AppConfig::default();
        page_cfg.dictation.engine = DictationEngine::Nemotron;
        let mut profile_cfg = page_cfg.clone();
        profile_cfg.dictation.correction = true;
        let of = |cfg: &AppConfig| usages_once_dictating(cfg, &Chains::from_config(cfg));
        let names = [DICTATION, DICTATION_FIX, DICTATION_TRANSLATE];
        let mut page = of(&page_cfg);
        let leaves = |list| online_among(list, &page_cfg.services, &names, |_| true).main;
        assert!(leaves(page.clone()).is_empty());
        let added = added_by_app_profile(&page, of(&profile_cfg));
        assert_eq!(
            added.iter().map(|u| u.name).collect::<Vec<_>>(),
            [DICTATION_FIX]
        );
        page.extend(added);
        assert_eq!(leaves(page), ["Google"]);
        let same = of(&profile_cfg);
        assert!(added_by_app_profile(&same, of(&profile_cfg)).is_empty());
    }

    /// Mains libres : le détecteur de parole sert à la dictée, même avec une
    /// écoute en ligne qui n'en demande pas.
    #[test]
    fn hands_free_dictation_uses_the_speech_detector() {
        let mut cfg = AppConfig::default();
        cfg.dictation.engine = DictationEngine::Gemini;
        cfg.dictation.fallback = None;
        let uses = |cfg: &AppConfig| {
            let chains = Chains::from_config(cfg);
            let usages = usages(cfg, &chains);
            let dictation = usages.iter().find(|u| u.name == DICTATION).unwrap();
            (
                dictation.uses(LocalPart::Silero),
                dictation_parts(cfg, &chains).contains(&LocalPart::Silero),
                dictation_extra_parts(cfg, &chains).contains(&LocalPart::Silero),
            )
        };
        assert_eq!(uses(&cfg), (false, false, false));
        cfg.dictation.trigger = DictationTrigger::HandsFree;
        assert_eq!(uses(&cfg), (true, true, true));
    }

    #[test]
    fn a_page_says_what_leaves_this_machine() {
        let mut cfg = AppConfig::default();
        cfg.outgoing.flow.engine = EngineKind::Gemini;
        cfg.incoming.flow.engine = EngineKind::Local;
        // Le moteur de la page compte même arrêté (flux désactivé).
        cfg.outgoing.flow.enabled = false;
        assert_eq!(
            online(&cfg, &Chains::from_config(&cfg), &[OUTGOING], |_| true).main,
            ["Google"]
        );
        assert_eq!(
            online(&cfg, &Chains::from_config(&cfg), &[INCOMING], |_| true),
            Online::default()
        );
        // Conversation : transcription locale, texte chez Mistral, Google en secours.
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        cfg.services.push(ServiceConfig {
            id: "m1".into(),
            name: "Mistral".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            ..ServiceConfig::default()
        });
        cfg.assistant.model = "ministral-14b-2512".into();
        cfg.assistant.service = Some("m1".into());
        cfg.assistant.backup_model = Some("gemini-3.5-flash-lite".into());
        cfg.assistant.auto = true;
        cfg.assistant.recap_model = "ministral-14b-2512".into();
        cfg.assistant.recap_service = Some("m1".into());
        let page = [SUBTITLES, ASSISTANT_TEXT, RECAP];
        assert_eq!(
            online(&cfg, &Chains::from_config(&cfg), &page, |_| true),
            Online {
                main: vec!["Mistral (api.mistral.ai)".into()],
                backup: vec!["Google".into()],
            }
        );
        // Clé de Mistral absente : rien n'y part, le secours sert.
        let no_mistral = |e: &Engine| e.service.is_none();
        assert_eq!(
            online(&cfg, &Chains::from_config(&cfg), &page, no_mistral),
            Online {
                main: vec!["Google".into()],
                backup: Vec::new(),
            }
        );
        // Assistant coupé : ses usages ne comptent plus.
        cfg.assistant.auto = false;
        cfg.assistant.solicited = false;
        assert_eq!(
            online(
                &cfg,
                &Chains::from_config(&cfg),
                &[SUBTITLES, ASSISTANT_TEXT],
                |_| true
            ),
            Online::default()
        );
        // Le résumé se demande à tout moment : en ligne, il compte, même
        // assistant coupé.
        cfg.assistant.recap_model = "gemini-3.5-flash-lite".into();
        cfg.assistant.recap_service = None;
        let online_recap = online(&cfg, &Chains::from_config(&cfg), &page, |_| true);
        assert_eq!(online_recap.main, ["Google"]);
        // Aucune clé : rien ne part.
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        assert_eq!(
            online(&cfg, &Chains::from_config(&cfg), &[SUBTITLES], |_| false),
            Online::default()
        );
    }

    #[test]
    fn a_backup_alone_is_not_nothing() {
        // Le texte de l'assistant sur un serveur de cette machine, Gemini en
        // secours : quelque chose peut partir. Sans la clé du secours, rien.
        let mut cfg = AppConfig::default();
        cfg.services.push(ServiceConfig {
            id: "l1".into(),
            name: "Maison".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:8080/v1".into(),
            ..ServiceConfig::default()
        });
        cfg.assistant.model = "petit".into();
        cfg.assistant.service = Some("l1".into());
        cfg.assistant.backup_model = Some("gemini-3.5-flash-lite".into());
        let chains = Chains::from_config(&cfg);
        let with_key = online(&cfg, &chains, &[ASSISTANT_TEXT], |_| true);
        assert_eq!(
            with_key,
            Online {
                main: Vec::new(),
                backup: vec!["Google".into()],
            }
        );
        assert_eq!(with_key.reach(), Reach::Backup);
        let without = online(&cfg, &chains, &[ASSISTANT_TEXT], |e| e.service.is_some());
        assert_eq!(without.reach(), Reach::Local);
    }

    /// Un relais en ligne de la dictée ou de la lecture (le modèle d'un
    /// service) est dit comme secours ; derrière un moteur de cette
    /// machine, il dort et rien ne lui part.
    #[test]
    fn a_service_relay_is_said_as_a_backup() {
        let mut cfg = AppConfig::default();
        cfg.services.push(ServiceConfig {
            id: "h1".into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://audio.example/v1".into(),
            ..ServiceConfig::default()
        });
        let mut chains = Chains::from_config(&cfg);
        let hosted = |m: &str| Pick::new(EngineId::Service("h1".into()), Some(m.into()));
        // `slot` de `activity` : `front` en tête, `relay` derrière.
        fn with_relay(
            cfg: &mut AppConfig,
            chains: &mut Chains,
            (activity, slot): (Activity, Slot),
            front: Pick,
            relay: Pick,
        ) {
            let mut chain = catalog::chain_of(cfg, chains, activity);
            let step = chain
                .steps
                .iter_mut()
                .find(|s| s.slot == slot)
                .expect("l'étape existe");
            step.pick = front;
            step.backups = vec![relay];
            catalog::set_chain(cfg, chains, activity, chain).unwrap();
        }
        let listen = (Activity::Dictation, Slot::Listen);
        let gemini = Pick::gemini(GeminiFamily::Transcribe, DEFAULT_TRANSCRIBE_MODEL);
        with_relay(&mut cfg, &mut chains, listen, gemini, hosted("whisper"));
        let speech = Pick::gemini(GeminiFamily::Speech, "gemini-tts");
        let voice = (Activity::Reading, Slot::Voice);
        with_relay(&mut cfg, &mut chains, voice, speech, hosted("tts"));
        let said = Online {
            main: vec!["Google".into()],
            backup: vec!["Hébergeur (audio.example)".into()],
        };
        assert_eq!(online(&cfg, &chains, &[DICTATION], |_| true), said);
        assert_eq!(online(&cfg, &chains, &[READING], |_| true), said);
        // Derrière Nemotron, le relais dort.
        let nemotron = Pick::engine(EngineId::Nemotron);
        with_relay(&mut cfg, &mut chains, listen, nemotron, hosted("whisper"));
        assert_eq!(
            online(&cfg, &chains, &[DICTATION], |_| true),
            Online::default()
        );
    }

    #[test]
    fn only_http_leaving_this_computer_goes_in_clear() {
        for url in ["http://192.168.1.20:8080/v1", " HTTP://exemple.fr/v1"] {
            assert!(sends_in_clear(url), "{url}");
        }
        let kept = [
            "https://exemple.fr/v1",
            "http://127.0.0.1:8931/v1",
            "http://[::1]/v1",
            "http://localhost",
            // Pas encore fini de taper.
            "http://",
            "exemple.fr",
            "",
        ];
        for url in kept {
            assert!(!sends_in_clear(url), "{url}");
        }
    }

    #[test]
    fn loopback_addresses_are_here_and_look_alike_names_are_not() {
        for url in [
            "http://localhost:8080/v1",
            "http://LOCALHOST/v1",
            "http://127.0.0.1:8931/v1",
            "http://127.0.0.2:8931/v1",
            "http://[::1]:9000/v1",
        ] {
            assert_eq!(sink_of(url), Sink::Local, "{url}");
        }
        for url in [
            "http://127.example.com/v1",
            "http://localhost.example.com/v1",
            "http://192.168.1.20:8080/v1",
        ] {
            assert!(matches!(sink_of(url), Sink::Remote(_)), "{url}");
        }
        assert_eq!(authority("http://127.0.0.1:8931/v1"), "127.0.0.1:8931");
        assert_eq!(authority("https://api.mistral.ai/v1"), "api.mistral.ai");
        // Ce qui précède « @ » n'est pas la destination.
        let url = "http://localhost:80@autre.exemple/v1";
        assert_eq!(authority(url), "autre.exemple");
        assert_eq!(sink_of(url), Sink::Remote("autre.exemple".into()));
        assert_eq!(
            authority("http://moi:secret@[::1]:8080?x=a@b"),
            "[::1]:8080"
        );
    }

    /// Un serveur sur cet ordinateur (adresse de boucle locale) : rien ne
    /// part, qu'il écoute ou lise en premier ou en relais.
    #[test]
    fn a_server_on_this_computer_sends_nothing_online() {
        let mut cfg = AppConfig::default();
        for (id, base_url) in [
            ("l1", "http://127.0.0.1:8931/v1"),
            ("l2", "http://localhost:8080/v1"),
            ("l3", "http://[::1]:9000/v1"),
        ] {
            cfg.services.push(ServiceConfig {
                id: id.into(),
                name: "Serveur maison".into(),
                protocol: TriageProtocol::Chat,
                base_url: base_url.into(),
                keyless: true,
                ..ServiceConfig::default()
            });
        }
        let mut chains = Chains::from_config(&cfg);
        for id in ["l1", "l2", "l3"] {
            let at_home = |m: &str| Pick::new(EngineId::Service(id.into()), Some(m.into()));
            for (activity, slot, name) in [
                (Activity::Dictation, Slot::Listen, DICTATION),
                (Activity::Reading, Slot::Voice, READING),
            ] {
                let mut chain = catalog::chain_of(&cfg, &chains, activity);
                let step = chain.steps.iter_mut().find(|s| s.slot == slot).unwrap();
                step.pick = at_home("premier");
                step.backups = vec![at_home("relais")];
                catalog::set_chain(&mut cfg, &mut chains, activity, chain).unwrap();
                assert_eq!(
                    online(&cfg, &chains, &[name], |_| true),
                    Online::default(),
                    "{id} : {name}"
                );
            }
        }
    }

    #[test]
    fn a_gateway_sends_to_its_host_and_an_incomplete_one_nowhere() {
        let t = TriageConfig {
            enabled: true,
            service: None,
            protocol: TriageProtocol::Chat,
            base_url: "https://passerelle.exemple:8443/v1".into(),
            model: "decision".into(),
            threshold: 25,
            backup: None,
        };
        let e = triage_engine(&t, &[]);
        assert_eq!(e.sink, Sink::Remote("passerelle.exemple".into()));
        assert_eq!(e.label, "decision · seuil 0,25");
        assert_eq!(
            triage_engine(&TriageConfig::gateway(), &[]).sink,
            Sink::Nowhere
        );
        assert_eq!(host("http://[::1]:8899/v1"), "::1");
        assert_eq!(host("http://localhost:8899"), "localhost");
        // Par un service déclaré : son adresse, son nom ; retiré, rien ne part.
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://autre.exemple/v1".into(),
            models: Vec::new(),
            keyless: false,
        }];
        let via = TriageConfig {
            service: Some("s1".into()),
            ..t
        };
        let e = triage_engine(&via, &services);
        assert_eq!(e.label, "decision · Passerelle · seuil 0,25");
        // llama.cpp nomme son modèle par un chemin.
        let by_path = TriageConfig {
            model: "/x/y/m.gguf".into(),
            ..via.clone()
        };
        let e = triage_engine(&by_path, &services);
        assert_eq!(e.label, "m.gguf · Passerelle · seuil 0,25");
        assert_eq!(e.sink, Sink::Remote("autre.exemple".into()));
        assert_eq!(e.service.as_deref(), Some("s1"));
        // Secours : listé après le choix, avec sa destination.
        let mut cfg = AppConfig {
            services: services.clone(),
            ..AppConfig::default()
        };
        cfg.assistant.auto = true;
        cfg.assistant.triage = TriageConfig {
            backup: Some(crate::config::DecisionRef {
                service: None,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 30,
            }),
            ..via.clone()
        };
        let u = usages(&cfg, &Chains::from_config(&cfg));
        let tri = find(&u, "Assistant · tri");
        assert_eq!(tri.backups.len(), 1);
        assert_eq!(
            (tri.backups[0].label.as_str(), &tri.backups[0].sink),
            ("d3-mini · seuil 0,30", &Sink::Local)
        );
        let gone = triage_engine(&via, &[]);
        assert_eq!(
            (gone.label.as_str(), gone.sink),
            ("service retiré", Sink::Nowhere)
        );
    }

    #[test]
    fn a_saved_workflow_counts_in_the_usages() {
        use crate::workflow::Step;
        let mut listen = Step::new(Kind::Listen, Pick::engine(EngineId::Cohere));
        listen.backups.push(Pick::engine(EngineId::Nemotron));
        let fix = Step {
            instruction: Some("x".into()),
            ..Step::new(
                Kind::Instruct,
                Pick::gemini(crate::catalog::GeminiFamily::Text, "g"),
            )
        };
        let workflow = Workflow {
            id: "w1".into(),
            name: "n".into(),
            source: crate::workflow::Source::Files,
            language: crate::config::Lang::new("fr"),
            outputs: Vec::new(),
            steps: vec![listen, fix],
        };
        let found = of_workflows(&[workflow], &[]);
        assert!(found.iter().all(|u| u.name == WORKFLOWS && u.active));
        assert_eq!(
            found[0].choice.parts,
            [LocalPart::Cohere, LocalPart::Silero]
        );
        assert_eq!(
            found[0].backups[0].parts,
            [LocalPart::Nemotron, LocalPart::Silero]
        );
        assert_eq!(found[1].choice.sink, Sink::Google);
    }

    /// La traduction locale du son d'une application prend les modèles de la
    /// reconnaissance choisie : rien d'autre n'est retenu à la suppression.
    #[test]
    fn a_local_app_translation_takes_the_chosen_listening_models() {
        let mut cfg = AppConfig::default();
        cfg.incoming.flow.engine = EngineKind::Local;
        cfg.incoming.flow.target_lang = crate::config::Lang::new("fr");
        let parts = |cfg: &AppConfig| flow_parts(cfg, &Chains::default(), Side::Incoming);
        cfg.incoming.local_asr = LocalAsr::Cohere;
        let cohere = parts(&cfg);
        assert!(cohere.contains(&LocalPart::Cohere) && cohere.contains(&LocalPart::CohereNano));
        assert!(!cohere.contains(&LocalPart::Nemotron) && cohere.contains(&LocalPart::HyMt3));
        cfg.incoming.local_asr = LocalAsr::Nemotron;
        let nemotron = parts(&cfg);
        assert!(nemotron.contains(&LocalPart::Nemotron) && !nemotron.contains(&LocalPart::Cohere));
    }

    #[test]
    fn a_file_analysis_says_its_models_and_where_it_sends() {
        let mut cfg = AppConfig::default();
        cfg.analysis.translate = true;
        let found = |cfg: &AppConfig| {
            usages(cfg, &Chains::default())
                .into_iter()
                .find(|u| u.name == ANALYSIS)
                .expect("analyse")
        };
        assert_eq!(
            found(&cfg).choice.parts,
            [
                LocalPart::Cohere,
                LocalPart::Silero,
                LocalPart::Diarizer,
                LocalPart::HyMt3
            ]
        );
        cfg.services.push(ServiceConfig {
            id: "s1".into(),
            name: "Essai".into(),
            base_url: "https://ecoute.exemple/v1".into(),
            ..Default::default()
        });
        cfg.analysis.engine = AnalysisEngine::Service {
            id: "s1".into(),
            model: "m".into(),
        };
        let engine = found(&cfg).choice;
        assert_eq!(engine.sink, Sink::Remote("ecoute.exemple".into()));
        assert_eq!(engine.service.as_deref(), Some("s1"));
        let out = online(&cfg, &Chains::default(), &[ANALYSIS], |_| true);
        assert_eq!(out.main, ["Essai (ecoute.exemple)"]);
    }
}
