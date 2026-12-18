//! Usages de voxbridge d'après la configuration : pour chaque fonction, le
//! moteur choisi, ses secours, où partent les données et les modèles locaux
//! qu'il lui faut. Source unique de « quels modèles locaux cette
//! configuration utilise » (onglets et page Options).

use crate::config::{
    AppConfig, DecisionEndpoint, DictationConfig, EndpointError, EngineKind, HibikiWeights,
    LocalAsr, LocalVoice, ReaderEngine, ServiceConfig, SpeakerEngine, SubtitleEngine,
    SubtitlesConfig, TextEndpoint, TriageConfig,
};

/// Noms des usages de l'assistant : texte (un seul modèle, ou un par mode)
/// et tri.
pub const ASSISTANT_TEXT: &str = "Assistant · texte";
pub const ASSISTANT_CARDS: &str = "Assistant · fiches";
pub const ASSISTANT_ASK: &str = "Assistant · à dire";
pub const ASSISTANT_TRIAGE: &str = "Assistant · tri";
/// Résumé de la conversation et questions dessus (`crate::recap`).
pub const RECAP: &str = "Résumé et questions";
const SUBTITLES: &str = "Sous-titres";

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
    /// Service des Options qui le sert (identifiant).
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

fn local_asr(asr: LocalAsr) -> Engine {
    match asr {
        // Cohere attend la fin de la phrase : il lui faut Silero.
        LocalAsr::Cohere => local("Cohere Transcribe", &[LocalPart::Cohere, LocalPart::Silero]),
        LocalAsr::Nemotron => local("Nemotron", &[LocalPart::Nemotron]),
    }
}

/// Hôte de `url` (`https://hôte:port/chemin` → `hôte`).
fn host(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_owned(),
        None => authority.split(':').next().unwrap_or_default().to_owned(),
    }
}

/// Où part ce qui est envoyé à `base_url`.
pub fn sink_of(base_url: &str) -> Sink {
    let h = host(base_url);
    match h.as_str() {
        "localhost" | "127.0.0.1" | "::1" => Sink::Local,
        _ => Sink::Remote(h),
    }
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
        Err(EndpointError::Incomplete) => missing("adresse ou modèle manquant"),
        Err(EndpointError::ServiceGone(_)) => missing("service retiré des Options"),
        Err(e @ EndpointError::NotText(_)) => missing(&e.to_string()),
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
            Engine {
                label: format!("{}{name} · seuil {}", ep.model, hundredths(ep.threshold)),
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
            label: format!("{model} · {}", s.name),
            sink: sink_of(&s.base_url),
            parts: Vec::new(),
            service: Some(s.id.clone()),
        },
        Err(e) => Engine {
            label: match e {
                EndpointError::ServiceGone(_) => "service retiré des Options".to_owned(),
                other => other.to_string(),
            },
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

/// 30 → « 0,30 ».
fn hundredths(v: u8) -> String {
    format!("{:.2}", f64::from(v) / 100.0).replace('.', ",")
}

/// Dictée : moteur choisi, puis le local qui prend le relais quand Gemini
/// échoue (seulement avec Gemini).
fn dictation(d: &DictationConfig, transcribe_model: &str) -> (Engine, Vec<Engine>) {
    match d.engine.local() {
        Some(asr) => (local_asr(asr), Vec::new()),
        None => (
            gemini(transcribe_model),
            d.fallback.map(local_asr).into_iter().collect(),
        ),
    }
}

/// Sous-titres : Silero sert toujours (fins de parole) ; le relais de
/// Gemini est local (Cohere, ou Nemotron pour les langues que Cohere ignore).
fn subtitles(s: &SubtitlesConfig, transcribe_model: &str) -> (Engine, Vec<Engine>) {
    match s.engine {
        SubtitleEngine::Gemini => (
            Engine {
                parts: vec![LocalPart::Silero],
                ..gemini(transcribe_model)
            },
            if s.fallback {
                vec![local(
                    "relais local · Cohere ou Nemotron",
                    &[
                        LocalPart::CohereNano,
                        LocalPart::Cohere,
                        LocalPart::Nemotron,
                    ],
                )]
            } else {
                Vec::new()
            },
        ),
        SubtitleEngine::Nemotron => (
            local("Nemotron", &[LocalPart::Nemotron, LocalPart::Silero]),
            Vec::new(),
        ),
        SubtitleEngine::Cohere => (
            local(
                "Cohere · Nano puis 2B",
                &[LocalPart::CohereNano, LocalPart::Cohere, LocalPart::Silero],
            ),
            Vec::new(),
        ),
    }
}

/// Sous-titres traduits : Gemini avec lui (le relais lancé au démarrage, si
/// Gemini manque, traduit sur cette machine), Hy-MT3 avec un moteur local.
fn subtitles_translated(s: &SubtitlesConfig, model: &str) -> (Engine, Vec<Engine>) {
    let hy_mt3 = |label: &str| local(label, &[LocalPart::HyMt3]);
    match s.engine {
        SubtitleEngine::Gemini => (
            gemini(model),
            if s.fallback {
                vec![hy_mt3("relais local · Hy-MT3 (Gemini absent au démarrage)")]
            } else {
                Vec::new()
            },
        ),
        SubtitleEngine::Nemotron | SubtitleEngine::Cohere => (hy_mt3("Hy-MT3"), Vec::new()),
    }
}

/// Modèles locaux de la dictée (choix et relais).
pub fn dictation_parts(d: &DictationConfig) -> Vec<LocalPart> {
    let (choice, backups) = dictation(d, "");
    parts_of(&choice, &backups)
}

/// Modèles locaux des sous-titres (moteur, relais, empreinte de voix).
pub fn subtitles_parts(s: &SubtitlesConfig) -> Vec<LocalPart> {
    let (choice, backups) = subtitles(s, "");
    let mut parts = parts_of(&choice, &backups);
    if s.speakers && s.app.is_some() {
        parts.extend(speakers(s).parts);
    }
    if s.translate && s.app.is_some() {
        let (choice, backups) = subtitles_translated(s, "");
        for p in parts_of(&choice, &backups) {
            if !parts.contains(&p) {
                parts.push(p);
            }
        }
    }
    parts
}

/// Distinction des interlocuteurs.
fn speakers(s: &SubtitlesConfig) -> Engine {
    match s.speaker_engine {
        SpeakerEngine::Light => local("TitaNet small", &[LocalPart::Speakers]),
        SpeakerEngine::Precise => local("Nemotron 3 Diarization", &[LocalPart::Diarizer]),
    }
}

fn parts_of(choice: &Engine, backups: &[Engine]) -> Vec<LocalPart> {
    let mut parts = Vec::new();
    for p in choice
        .parts
        .iter()
        .chain(backups.iter().flat_map(|b| &b.parts))
    {
        if !parts.contains(p) {
            parts.push(*p);
        }
    }
    parts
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

/// Voix locale de la lecture, dans sa langue.
fn reader_local_voice(reader: &crate::config::ReaderConfig) -> Engine {
    match reader.preferred_local_voice() {
        LocalVoice::Pocket => local("Voix Pocket", &[pocket_part(&reader.language)]),
        voice => local_voice(voice),
    }
}

fn local_voice(voice: LocalVoice) -> Engine {
    local(
        &format!("Voix {}", voice.label()),
        &[LocalPart::Voice(voice)],
    )
}

/// Tous les usages, dans l'ordre des onglets.
pub fn usages(cfg: &AppConfig) -> Vec<Usage> {
    let g = &cfg.gemini;
    let flow = |engine: EngineKind| match engine {
        EngineKind::Gemini => gemini(&g.model),
        EngineKind::Hibiki => hibiki(cfg.hibiki.weights),
        EngineKind::Local => {
            let i = &cfg.incoming;
            let mut parts = match i.local_asr {
                LocalAsr::Nemotron => vec![LocalPart::Nemotron, LocalPart::Silero],
                LocalAsr::Cohere => {
                    vec![LocalPart::CohereNano, LocalPart::Cohere, LocalPart::Silero]
                }
            };
            parts.push(LocalPart::HyMt3);
            parts.push(match i.local_reader {
                LocalVoice::Pocket => pocket_part(&i.flow.target_lang),
                voice => LocalPart::Voice(voice),
            });
            let name = format!(
                "{}, Hy-MT3, voix {}",
                i.local_asr.name(),
                i.local_reader.label()
            );
            local(&name, &parts)
        }
    };
    let reading = match cfg.reader.engine {
        ReaderEngine::Gemini => {
            let mut models = g.tts_models.iter();
            let choice = models.next().map_or_else(
                || Engine {
                    label: "aucun modèle de voix".into(),
                    ..gemini("")
                },
                |m| gemini(m),
            );
            let mut backups: Vec<Engine> = models.map(|m| gemini(m)).collect();
            backups.push(reader_local_voice(&cfg.reader));
            (choice, backups)
        }
        ReaderEngine::Local => (reader_local_voice(&cfg.reader), Vec::new()),
    };
    let (dictation_choice, dictation_backups) = dictation(&cfg.dictation, &g.transcribe_model);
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
            name: "Traduction entrante",
            active: cfg.incoming.flow.enabled,
            choice: flow(cfg.incoming.flow.engine),
            backups: Vec::new(),
        },
        Usage {
            name: "Traduction sortante",
            active: cfg.outgoing.flow.enabled,
            choice: flow(cfg.outgoing.flow.engine),
            backups: Vec::new(),
        },
        Usage {
            name: "Lecture à voix haute",
            active: true,
            choice: reading.0,
            backups: reading.1,
        },
        Usage {
            name: "Dictée",
            active: cfg.dictation.enabled,
            choice: dictation_choice,
            backups: dictation_backups,
        },
        Usage {
            name: "Correction de la dictée",
            active: cfg.dictation.enabled && cfg.dictation.correction,
            choice: gemini(&g.text_model),
            backups: Vec::new(),
        },
        Usage {
            name: SUBTITLES,
            active: true,
            choice: subtitles_choice,
            backups: subtitles_backups,
        },
        Usage {
            name: "Sous-titres traduits",
            active: s.translate && s.app.is_some(),
            choice: translated_choice,
            backups: translated_backups,
        },
        Usage {
            name: "Plusieurs interlocuteurs",
            active: s.speakers && s.app.is_some(),
            choice: speakers(s),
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

/// Où part le texte d'un résumé ou d'une question : modèle choisi, et secours
/// s'il est ailleurs ; rien si aucun n'a sa clé (`has_key`).
pub fn recap_destination(cfg: &AppConfig, has_key: impl Fn(&Engine) -> bool) -> Option<String> {
    let list = usages(cfg);
    let u = list.iter().find(|u| u.name == RECAP)?;
    let mut places: Vec<String> = std::iter::once(&u.choice)
        .chain(&u.backups)
        .filter(|e| has_key(e))
        .filter_map(|e| destination(e, &cfg.services))
        .collect();
    places.dedup();
    match places.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        [first, rest @ ..] => Some(format!("{first}, ou {} en secours", rest.join(" ou "))),
    }
}

/// Où part un moteur, dans une phrase : « Google », « Mistral
/// (api.mistral.ai) », « cette machine » ; rien s'il n'est pas configuré.
fn destination(e: &Engine, services: &[ServiceConfig]) -> Option<String> {
    match &e.sink {
        Sink::Google => Some("Google".into()),
        Sink::Local => Some("cette machine".into()),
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
        Sink::Nowhere => None,
    }
}

/// Qui sert un moteur, en court : « Google », « Mistral », un hôte.
fn provider(e: &Engine, services: &[ServiceConfig]) -> Option<String> {
    match (&e.sink, e.service.as_ref()) {
        (Sink::Remote(_), Some(id)) => services
            .iter()
            .find(|s| &s.id == id)
            .map(|s| s.name.clone())
            .or_else(|| destination(e, services)),
        _ => destination(e, services),
    }
}

/// Pied de l'onglet Assistant : où partent le son (transcription), le
/// texte de la conversation (modèles choisis, puis secours) et le tri,
/// d'après [`usages`]. `has_key` : la clé d'un modèle de texte est trouvée
/// (sans elle, il est écarté au lancement et rien ne lui part).
pub fn assistant_footer(cfg: &AppConfig, has_key: impl Fn(&Engine) -> bool) -> String {
    let list = usages(cfg);
    let services = &cfg.services;
    let find = |name: &str| list.iter().find(|u| u.name == name);
    let mut out = Vec::new();
    if find(SUBTITLES).is_some_and(|u| u.choice.sink == Sink::Google) {
        out.push("Le son des sources part chez Google (transcription).".to_owned());
    } else {
        out.push("Transcription locale.".to_owned());
    }
    // Un modèle par mode : les deux, sauf si un seul mode est coché.
    let modes: Vec<(&str, &Usage)> = match (
        find(ASSISTANT_TEXT),
        find(ASSISTANT_ASK),
        find(ASSISTANT_CARDS),
    ) {
        (Some(t), ..) => vec![("", t)],
        (None, Some(ask), Some(cards)) => {
            let both = ask.active == cards.active;
            [("« à dire »", ask), ("fiches", cards)]
                .into_iter()
                .filter(|(_, u)| both || u.active)
                .collect()
        }
        _ => Vec::new(),
    };
    let mains: Vec<(&str, String, String)> = modes
        .iter()
        .filter(|(_, u)| has_key(&u.choice))
        .filter_map(|(mode, u)| {
            Some((
                *mode,
                destination(&u.choice, services)?,
                provider(&u.choice, services)?,
            ))
        })
        .collect();
    let backup = modes
        .first()
        .and_then(|(_, u)| u.backups.first())
        .filter(|b| has_key(b))
        .and_then(|b| Some((destination(b, services)?, provider(b, services)?)));
    let mut text = match mains.as_slice() {
        [] => String::new(),
        [(_, d, _)] if modes.len() == 1 && modes[0].0.is_empty() => {
            format!("Le texte de la conversation part chez {d}")
        }
        [(mode, d, _)] => format!("Les demandes {} partent chez {d}", mode_name(mode)),
        [(_, d1, _), (_, d2, _)] if d1 == d2 => {
            format!("Les demandes « à dire » et les fiches partent chez {d1}")
        }
        [(_, d1, _), (_, d2, _), ..] => {
            format!("Les demandes « à dire » partent chez {d1}, les fiches chez {d2}")
        }
    };
    match (&backup, text.is_empty()) {
        (Some((d, _)), true) => {
            text = format!("Le texte de la conversation part chez {d} (secours)")
        }
        (Some((d, who)), false) if !mains.iter().any(|(_, m, _)| m == d) => {
            let mut others: Vec<&str> = mains
                .iter()
                .map(|(_, _, p)| p.as_str())
                .filter(|p| p != who)
                .collect();
            others.dedup();
            if !others.is_empty() {
                text.push_str(&format!(
                    " ; chez {d} seulement si {} ne répond pas",
                    others.join(" ou ")
                ));
            }
        }
        _ => {}
    }
    if !text.is_empty() {
        out.push(format!("{text}."));
    }
    if let Some(t) = find(ASSISTANT_TRIAGE).filter(|t| t.active) {
        match &t.choice.sink {
            Sink::Local => out.push("Le tri se fait sur cette machine.".into()),
            Sink::Nowhere => {}
            _ => {
                if let Some(d) = destination(&t.choice, services) {
                    out.push(format!("Le tri part chez {d}."));
                }
            }
        }
    }
    out.join(" ")
}

/// « fiches » → « de fiches » ; « « à dire » » tel quel.
fn mode_name(mode: &str) -> String {
    if mode == "fiches" {
        "de fiches".into()
    } else {
        mode.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AssistantConfig, DictationEngine, TriageProtocol};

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
                let parts = dictation_parts(&d);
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

    #[test]
    fn the_precise_speaker_engine_replaces_the_voice_prints() {
        let s = SubtitlesConfig {
            app: Some("Firefox".into()),
            speakers: true,
            speaker_engine: SpeakerEngine::Precise,
            ..SubtitlesConfig::default()
        };
        let parts = subtitles_parts(&s);
        assert!(parts.contains(&LocalPart::Diarizer));
        assert!(!parts.contains(&LocalPart::Speakers));
    }

    fn find<'a>(u: &'a [Usage], name: &str) -> &'a Usage {
        u.iter().find(|u| u.name == name).expect(name)
    }

    #[test]
    fn defaults_go_to_google_with_local_relays() {
        let u = usages(&AppConfig::default());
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
        let u = usages(&cfg);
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
        let u = usages(&cfg);
        let translated = find(&u, "Sous-titres traduits");
        assert!(translated.active);
        assert_eq!(translated.choice.sink, Sink::Local);
        assert!(translated.uses(LocalPart::HyMt3));
        assert!(subtitles_parts(&cfg.subtitles).contains(&LocalPart::HyMt3));
        // Avec Gemini : Gemini, et Hy-MT3 pour le relais lancé au démarrage.
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        let u = usages(&cfg);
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
        let u = usages(&cfg);
        let text = find(&u, "Assistant · texte");
        assert_eq!(text.choice.label, "ministral-14b-2512 · Mistral");
        assert_eq!(text.choice.sink, Sink::Remote("api.mistral.ai".into()));
        assert_eq!(text.choice.service.as_deref(), Some("m1"));
        assert_eq!(text.backups[0].sink, Sink::Google);
        assert!(!u.iter().any(|u| u.name == "Assistant · à dire"));
        // Un modèle par mode : deux lignes, chacune active avec son mode.
        cfg.assistant.per_mode = true;
        cfg.assistant.ask_model = "gemini-3.5-flash-lite".into();
        let u = usages(&cfg);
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
        let u = usages(&cfg);
        assert_eq!(find(&u, "Assistant · fiches").choice.sink, Sink::Nowhere);
    }

    #[test]
    fn the_assistant_footer_says_where_the_conversation_goes() {
        let mut cfg = AppConfig::default();
        cfg.subtitles.engine = SubtitleEngine::Nemotron;
        assert_eq!(
            assistant_footer(&cfg, |_| true),
            "Transcription locale. Le texte de la conversation part chez Google."
        );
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
        cfg.assistant.triage = TriageConfig {
            enabled: true,
            ..TriageConfig::local()
        };
        assert_eq!(
            assistant_footer(&cfg, |_| true),
            "Transcription locale. Le texte de la conversation part chez Mistral \
             (api.mistral.ai) ; chez Google seulement si Mistral ne répond pas. Le tri se fait \
             sur cette machine."
        );
        // Un modèle par mode, secours déjà servi pour les fiches : pas de « seulement si ».
        cfg.assistant.per_mode = true;
        cfg.assistant.ask_model = "ministral-14b-2512".into();
        cfg.assistant.ask_service = Some("m1".into());
        cfg.assistant.model = "gemini-3.5-flash-lite".into();
        cfg.assistant.service = None;
        cfg.assistant.backup_model = Some("gemini-3.1-flash-lite".into());
        cfg.assistant.triage.enabled = false;
        assert_eq!(
            assistant_footer(&cfg, |_| true),
            "Transcription locale. Les demandes « à dire » partent chez Mistral \
             (api.mistral.ai), les fiches chez Google."
        );
        // Un seul mode coché : seul le sien est dit.
        cfg.assistant.auto = false;
        assert_eq!(
            assistant_footer(&cfg, |_| true),
            "Transcription locale. Les demandes « à dire » partent chez Mistral \
             (api.mistral.ai) ; chez Google seulement si Mistral ne répond pas."
        );
        // Clé de Mistral absente : rien n'y part, le secours sert.
        let no_mistral = |e: &Engine| e.service.is_none();
        assert_eq!(
            assistant_footer(&cfg, no_mistral),
            "Transcription locale. Le texte de la conversation part chez Google (secours)."
        );
        // Service retiré : le secours seul.
        cfg.services.clear();
        cfg.subtitles.engine = SubtitleEngine::Gemini;
        assert_eq!(
            assistant_footer(&cfg, |_| true),
            "Le son des sources part chez Google (transcription). Le texte de la conversation \
             part chez Google (secours)."
        );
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
        // Par un service des Options : son adresse, son nom ; retiré, rien ne part.
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Passerelle".into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://autre.exemple/v1".into(),
            models: Vec::new(),
        }];
        let via = TriageConfig {
            service: Some("s1".into()),
            ..t
        };
        let e = triage_engine(&via, &services);
        assert_eq!(e.label, "decision · Passerelle · seuil 0,25");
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
        let u = usages(&cfg);
        let tri = find(&u, "Assistant · tri");
        assert_eq!(tri.backups.len(), 1);
        assert_eq!(
            (tri.backups[0].label.as_str(), &tri.backups[0].sink),
            ("d3-mini · seuil 0,30", &Sink::Local)
        );
        let gone = triage_engine(&via, &[]);
        assert_eq!(
            (gone.label.as_str(), gone.sink),
            ("service retiré des Options", Sink::Nowhere)
        );
    }

    #[test]
    fn a_recap_says_where_the_text_goes() {
        let cfg = AppConfig::default();
        assert_eq!(recap_destination(&cfg, |_| true).as_deref(), Some("Google"));
        assert_eq!(recap_destination(&cfg, |_| false), None);
    }
}
