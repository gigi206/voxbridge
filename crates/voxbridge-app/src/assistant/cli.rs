//! `voxbridge assistant` : sous-titres dans le terminal (comme `voxbridge
//! subtitles`) et assistant en direct branché sur leur transcription. Entrée =
//! appui sur le raccourci ; `--appui-apres` simule les appuis pour les essais ;
//! `--journal` garde chaque événement (une ligne JSON) pour la notation.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use voxbridge_core::config::{
    AssistantConfig, DecisionRef, EndpointError, TextEndpoint, TriageConfig, TriageProtocol,
    find_service,
};
use voxbridge_core::transcript::Voice;
use voxbridge_gemini::assist::Backend;

use super::runner::{AssistantRunner, KeyReader, RunnerOptions, SharedView, lock_view};
use super::screen::kind_label;
use super::{AssistantEvent, AssistantSettings, Counted, TextAccess};
use crate::seance::lock_transcript;
use crate::subtitles::Subtitles;
use crate::subtitles::cli::{Companion, SubtitlesArgs, run_with};
use crate::terminal::{say, tell};
use crate::{secrets, settings};

#[derive(Debug, clap::Args)]
pub struct AssistantArgs {
    #[command(flatten)]
    subtitles: SubtitlesArgs,
    /// Fiches après chaque réplique (mode auto ; ≈ 600 appels par heure).
    #[arg(long)]
    auto: bool,
    /// Sans le mode sollicité (ni appui, ni calcul d'avance).
    #[arg(long)]
    sans_sollicite: bool,
    /// Modèle texte de l'assistant (défaut : configuration ; voir `voxbridge models`).
    #[arg(long)]
    assistant_model: Option<String>,
    /// Service déclaré (nom ou identifiant) qui sert --assistant-model ;
    /// sans : Gemini.
    #[arg(long, requires = "assistant_model")]
    assistant_service: Option<String>,
    /// Modèle de secours (quota, serveur saturé, délai dépassé) ; défaut :
    /// configuration, ou aucun avec --assistant-model.
    #[arg(long)]
    secours: Option<String>,
    /// Service déclaré qui sert --secours ; sans : Gemini.
    #[arg(long, requires = "secours")]
    secours_service: Option<String>,
    /// Un modèle à part pour « à dire » (mode sollicité) ; les fiches gardent
    /// --assistant-model.
    #[arg(long)]
    modele_a_dire: Option<String>,
    /// Service déclaré qui sert --modele-a-dire ; sans : Gemini.
    #[arg(long, requires = "modele_a_dire")]
    service_a_dire: Option<String>,
    /// Appui avant que la réponse d'avance soit prête : réponse immédiate sur
    /// le texte du moment, au lieu de l'attendre.
    #[arg(long)]
    appui_immediat: bool,
    /// Contexte en texte libre, envoyé avec chaque demande.
    #[arg(long)]
    contexte: Option<String>,
    /// Mode auto : tri des répliques par un modèle de décision (défaut :
    /// configuration ; serveur local d3-mini).
    #[arg(long)]
    tri: bool,
    /// Tri par une passerelle compatible OpenAI (avec --tri-adresse et
    /// --tri-modele ; clé : trousseau, sinon VOXBRIDGE_TRIAGE_API_KEY) au
    /// lieu du serveur local.
    #[arg(long, requires_all = ["tri_adresse", "tri_modele"])]
    tri_passerelle: bool,
    /// Adresse du modèle de décision (sans /systemone ni /chat/completions),
    /// au lieu du service des réglages.
    #[arg(long, conflicts_with = "tri_service")]
    tri_adresse: Option<String>,
    /// Nom du modèle de décision.
    #[arg(long)]
    tri_modele: Option<String>,
    /// Tri par un service déclaré (nom ou identifiant), avec --tri-modele.
    #[arg(long, conflicts_with = "tri_passerelle", requires = "tri_modele")]
    tri_service: Option<String>,
    /// Secours du tri : modèle d'un serveur local System One (adresse par
    /// --tri-secours-adresse, sinon celle du serveur local) ou d'un service
    /// (--tri-secours-service) ; seuil 0,30 (défaut : configuration, ou aucun
    /// avec --tri-adresse ou --tri-service).
    #[arg(long)]
    tri_secours: Option<String>,
    /// Adresse du serveur local du secours (System One).
    #[arg(long, requires = "tri_secours")]
    tri_secours_adresse: Option<String>,
    /// Service déclaré qui sert le secours (nom ou identifiant).
    #[arg(long, requires = "tri_secours", conflicts_with = "tri_secours_adresse")]
    tri_secours_service: Option<String>,
    /// Seuil du tri, en centièmes (défaut : configuration, ou 30 pour un autre
    /// modèle que le sien).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..100))]
    tri_seuil: Option<u8>,
    /// Essais : appui simulé ce nombre de secondes après chaque fin de parole
    /// de l'interlocuteur (détection locale ; la réponse d'avance part 1 s
    /// après).
    #[arg(long)]
    appui_apres: Option<f64>,
    /// Journal des événements de l'assistant (une ligne JSON chacun).
    #[arg(long)]
    journal: Option<PathBuf>,
}

/// Tri des réglages, changé par les options de la commande.
fn triage_from(
    args: &AssistantArgs,
    mut triage: TriageConfig,
    service_id: impl Fn(&Option<String>) -> Result<Option<String>>,
) -> Result<TriageConfig> {
    if args.tri_passerelle {
        triage = TriageConfig::gateway();
    }
    if args.tri_service.is_some() {
        triage.service = service_id(&args.tri_service)?;
        // Ni leur secours : les répliques ne partent pas ailleurs.
        triage.backup = None;
    }
    if let Some(model) = &args.tri_secours {
        triage.backup = Some(DecisionRef {
            service: service_id(&args.tri_secours_service)?,
            base_url: args
                .tri_secours_adresse
                .clone()
                .unwrap_or_else(|| TriageConfig::local().base_url),
            model: model.clone(),
            threshold: 30,
        });
    }
    triage.enabled |= args.tri || args.tri_passerelle || args.tri_service.is_some();
    if let Some(url) = &args.tri_adresse {
        triage.base_url = url.clone();
        // Cette adresse, ni le service des réglages ni leur secours : les
        // répliques ne partent pas ailleurs.
        triage.service = None;
        if args.tri_secours.is_none() {
            triage.backup = None;
        }
        if !args.tri_passerelle {
            triage.protocol = TriageProtocol::SystemOne;
        }
    }
    if let Some(model) = &args.tri_modele
        && *model != triage.model
    {
        triage.model = model.clone();
        // Le seuil des réglages est propre à leur modèle.
        triage.threshold = TriageConfig::local().threshold;
    }
    if let Some(threshold) = args.tri_seuil {
        triage.threshold = threshold;
    }
    Ok(triage)
}

/// Modèles de texte des réglages, changés par les options de la commande.
fn models_from(
    args: &AssistantArgs,
    cfg: &mut AssistantConfig,
    service_id: impl Fn(&Option<String>) -> Result<Option<String>>,
) -> Result<()> {
    if let Some(model) = &args.assistant_model {
        cfg.model = model.clone();
        cfg.service = service_id(&args.assistant_service)?;
        // « À dire » aussi, au lieu du modèle à part des réglages, et sans leur
        // secours : le texte ne part pas à un autre service que celui demandé.
        cfg.per_mode = false;
        cfg.backup_model = None;
        cfg.backup_service = None;
    }
    if let Some(model) = &args.secours {
        cfg.backup_model = Some(model.clone());
        cfg.backup_service = service_id(&args.secours_service)?;
    }
    if let Some(model) = &args.modele_a_dire {
        cfg.per_mode = true;
        cfg.ask_model = model.clone();
        cfg.ask_service = service_id(&args.service_a_dire)?;
    }
    Ok(())
}

pub fn run(args: AssistantArgs) -> Result<()> {
    // Ses modèles viennent de la même chaîne que l'écoute : `--engine` ne dit
    // rien des leurs.
    let app = settings::for_conversation(false)?;
    let mut cfg = app.assistant;
    let service_id = |name: &Option<String>| -> Result<Option<String>> {
        match name {
            None => Ok(None),
            Some(name) => match find_service(&app.services, name) {
                Some(s) => Ok(Some(s.id.clone())),
                None => bail!("aucun service « {name} » dans « Modèles et services »"),
            },
        }
    };
    cfg.auto |= args.auto;
    cfg.solicited &= !args.sans_sollicite;
    models_from(&args, &mut cfg, service_id)?;
    cfg.immediate_press |= args.appui_immediat;
    if let Some(context) = &args.contexte {
        cfg.context = context.clone();
    }
    cfg.triage = triage_from(&args, cfg.triage, service_id)?;
    if !cfg.auto && !cfg.solicited {
        bail!("ni mode auto, ni mode sollicité : rien à faire");
    }
    let settings = AssistantSettings::from_config(&cfg, &app.services);
    // Le tri choisi ne se trouve plus : son secours sert, s'il en a un.
    let unusable = (cfg.auto && cfg.triage.enabled)
        .then(|| cfg.triage.endpoint(&app.services).err())
        .flatten();
    if let Some(why) = &unusable {
        tell!("Assistant : {}", no_triage(why, settings.triage.is_empty()));
    }
    let modes: Vec<&str> = [(settings.auto, "auto"), (settings.solicited, "sollicité")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    // Clés des modèles de texte : vérifiées avant de lancer les sous-titres.
    let keys = secrets::reader();
    let (text, notes) = TextAccess::resolve(&settings, &keys).map_err(anyhow::Error::msg)?;
    for note in &notes {
        tell!("Assistant : {note}");
    }
    let models = if cfg.per_mode {
        format!(
            "fiches {} ; « à dire » {}",
            chain_label(&settings.cards),
            chain_label(&settings.ask)
        )
    } else {
        format!("modèle {}", chain_label(&settings.cards))
    };
    tell!(
        "Assistant : mode {} ; {models}{}",
        modes.join(" + "),
        if settings.solicited {
            if cfg.immediate_press {
                " ; appui : réponse immédiate"
            } else {
                " ; appui : attend la réponse d'avance (Entrée pour appuyer)"
            }
        } else {
            ""
        }
    );
    for (i, t) in settings.triage.iter().enumerate() {
        tell!(
            "Assistant : {} par {} ({}), seuil {:.2}",
            if i == 0 && unusable.is_none() {
                "tri"
            } else {
                "secours du tri"
            },
            t.model,
            t.base_url,
            f64::from(t.threshold) / 100.0
        );
    }
    let journal = args.journal.as_ref().map(File::create).transpose()?;
    let (press_tx, presses) = mpsc::channel();
    if settings.solicited {
        // Entrée = appui ; l'entrée fermée (script) ne fait rien.
        std::thread::spawn(move || {
            for _ in std::io::stdin().lock().lines().map_while(Result::ok) {
                if press_tx.send(()).is_err() {
                    break;
                }
            }
        });
    }
    let mut companion = AssistantCli {
        google_day: text
            .counted()
            .is_some_and(|t| matches!(t.backend, Backend::Gemini { .. })),
        settings: Some((settings, Box::new(keys))),
        screen: args.subtitles.superposition(),
        runner: None,
        events: None,
        error_shown: false,
        presses,
        press_after: args.appui_apres,
        last_end: None,
        due: Vec::new(),
        journal,
        answers: BTreeMap::new(),
        waiting: None,
        counted: None,
    };
    run_with(args.subtitles, Some(&mut companion))
}

/// Réponse suivie : texte reçu, premiers mots, appui qui l'attend.
#[derive(Default)]
struct Answer {
    text: String,
    first: Option<f64>,
    done: bool,
    /// Appui (instant) qui la met à l'écran, s'il y en a un.
    pressed: Option<f64>,
    /// Remplace la réponse à l'écran (texte devenu définitif).
    update: bool,
}

/// Le tri choisi ne peut pas servir ; `alone` : il n'a pas de secours.
fn no_triage(why: &EndpointError, alone: bool) -> String {
    let instead = if alone {
        "les répliques partent sans tri"
    } else {
        "son secours trie"
    };
    format!("tri impossible ({why}) : {instead}")
}

/// « modèle (service), secours modèle » ; un modèle qui ne peut pas servir
/// est donné avec sa raison.
fn chain_label(chain: &[Result<TextEndpoint, EndpointError>]) -> String {
    chain
        .iter()
        .map(|r| match r {
            Ok(ep) => ep.label(),
            Err(e) => format!("[{e}]"),
        })
        .collect::<Vec<_>>()
        .join(", secours ")
}

struct AssistantCli {
    /// Pris au départ, avec les clés déjà lues.
    settings: Option<(AssistantSettings, KeyReader)>,
    /// Le modèle principal est chez Google : ses appels se comptent par jour
    /// de quota de Google.
    google_day: bool,
    /// Réponse aussi dans la superposition (`--superposition`).
    screen: bool,
    runner: Option<AssistantRunner>,
    events: Option<mpsc::Receiver<AssistantEvent>>,
    error_shown: bool,
    presses: mpsc::Receiver<()>,
    press_after: Option<f64>,
    last_end: Option<f64>,
    /// Appuis simulés à venir (horloge de la transcription).
    due: Vec<f64>,
    journal: Option<File>,
    answers: BTreeMap<u64, Answer>,
    /// Appui en attente de la réponse d'avance : son instant.
    waiting: Option<f64>,
    counted: Option<Counted>,
}

impl AssistantCli {
    fn log(&mut self, value: Value) {
        if let Some(f) = &mut self.journal {
            let _ = writeln!(f, "{value}");
        }
    }

    fn press(&mut self, at: f64, source: &str) {
        if self.runner.is_none() {
            return;
        }
        say!("[{at:7.2}] Assistant        appui ({source})");
        self.log(json!({"t": at, "evt": "appui", "source": source}));
        if let Some(r) = &self.runner {
            r.press();
        }
    }

    /// Une réponse voulue s'affiche : ses premiers mots, puis le texte entier.
    fn show(&mut self, id: u64, pressed: f64) {
        let answer = self.answers.entry(id).or_default();
        answer.pressed.get_or_insert(pressed);
        if answer.done {
            let wait = answer.first.map_or(0.0, |f| (f - pressed).max(0.0));
            let what = if answer.update { "mise à jour, " } else { "" };
            say!(
                "[{pressed:7.2}] Assistant        réponse #{id} ({what}à l'écran après {wait:.2} s) : {}",
                answer.text
            );
        }
    }

    fn handle(&mut self, event: AssistantEvent) {
        match &event {
            AssistantEvent::Card { card, at } => {
                let kind = kind_label(card.kind);
                say!(
                    "[{at:7.2}] Assistant        fiche ({kind}, réplique {} de {}) : {}",
                    card.reply,
                    card.name,
                    card.text
                );
                self.log(
                    json!({"t": at, "evt": "fiche", "type": kind, "replique": card.reply,
                    "voie": card.name, "texte": card.text}),
                );
            }
            AssistantEvent::CardsDone { .. } => {}
            AssistantEvent::CardsFailed { message, at } => {
                say!("[{at:7.2}] Assistant        fiches : ÉCHEC {message}");
                self.log(json!({"t": at, "evt": "echec_fiches", "message": message}));
            }
            AssistantEvent::Asked {
                id,
                wanted,
                update,
                at,
                ..
            } => {
                let what = if *update {
                    "mise à jour (texte définitif)"
                } else if *wanted {
                    "demande"
                } else {
                    "calcul d'avance"
                };
                say!("[{at:7.2}] Assistant        {what} #{id}");
                self.log(
                    json!({"t": at, "evt": "demande", "id": id, "voulue": wanted, "maj": update}),
                );
                if *wanted {
                    // Une mise à jour ne répond à aucun appui en attente.
                    let pressed = if *update {
                        *at
                    } else {
                        self.waiting.take().unwrap_or(*at)
                    };
                    let answer = self.answers.entry(*id).or_default();
                    answer.pressed.get_or_insert(pressed);
                    answer.update = *update;
                }
            }
            AssistantEvent::Piece { id, piece, at } => {
                let answer = self.answers.entry(*id).or_default();
                answer.first.get_or_insert(*at);
                answer.text.push_str(piece);
                let first = answer.text.len() == piece.len();
                if first {
                    self.log(json!({"t": at, "evt": "premiers_mots", "id": id}));
                }
            }
            AssistantEvent::Answered { id, text, at } => {
                let answer = self.answers.entry(*id).or_default();
                answer.text = text.clone();
                answer.done = true;
                let pressed = answer.pressed;
                self.log(json!({"t": at, "evt": "reponse", "id": id, "texte": text}));
                match pressed {
                    Some(p) => self.show(*id, p),
                    None => {
                        say!("[{at:7.2}] Assistant        réponse d'avance #{id} prête");
                    }
                }
            }
            AssistantEvent::AnswerFailed { id, message, at } => {
                say!("[{at:7.2}] Assistant        réponse #{id} : ÉCHEC {message}");
                self.log(json!({"t": at, "evt": "echec_reponse", "id": id, "message": message}));
            }
            AssistantEvent::Show { id, at } => {
                self.log(json!({"t": at, "evt": "montre", "id": id}));
                if !self.answers.get(id).is_some_and(|a| a.done) {
                    say!("[{at:7.2}] Assistant        appui → réponse #{id} (en cours)");
                }
                self.show(*id, *at);
            }
            AssistantEvent::Waiting { at } => {
                say!("[{at:7.2}] Assistant        appui → attente de la réponse d'avance");
                self.log(json!({"t": at, "evt": "attente"}));
                self.waiting = Some(*at);
            }
            AssistantEvent::NoText { at } => {
                say!("[{at:7.2}] Assistant        appui → dernière réplique pas encore transcrite");
                self.log(json!({"t": at, "evt": "pas_de_texte"}));
                self.waiting = None;
            }
            AssistantEvent::TextPending { at } => {
                say!(
                    "[{at:7.2}] Assistant        appui → texte pas encore arrivé, réponse en attente"
                );
                self.log(json!({"t": at, "evt": "attente_texte"}));
            }
            AssistantEvent::Counted(model) => self.counted = Some(model.clone()),
            AssistantEvent::Triaged {
                keep,
                p,
                relayed,
                at,
            } => {
                let what = if *keep { "gardée" } else { "écartée" };
                let by = if *relayed { ", par le secours" } else { "" };
                say!("[{at:7.2}] Assistant        tri : réplique {what} ({p:.2}{by})");
                self.log(json!({"t": at, "evt": "tri", "garde": keep, "p": p, "secours": relayed}));
            }
            AssistantEvent::TriageFailed { message, at } => {
                say!("[{at:7.2}] Assistant        tri : ÉCHEC {message} (réplique gardée)");
                self.log(json!({"t": at, "evt": "echec_tri", "message": message}));
            }
            AssistantEvent::TriagePaused { model, at } => {
                say!("[{at:7.2}] Assistant        tri : {model} sauté 1 min (3 échecs de suite)");
                self.log(json!({"t": at, "evt": "pause_tri", "modele": model}));
            }
            AssistantEvent::TriageServer { message, at } => {
                say!("[{at:7.2}] Assistant        tri : {message}");
                self.log(json!({"t": at, "evt": "serveur_tri", "message": message}));
            }
            AssistantEvent::Notice { message, at } => {
                say!("[{at:7.2}] Assistant        {message}");
                self.log(json!({"t": at, "evt": "remarque", "message": message}));
            }
        }
    }
}

impl Companion for AssistantCli {
    fn tick(&mut self, session: &Subtitles) {
        if let Some((settings, keys)) = self.settings.take() {
            let (tx, rx) = mpsc::channel();
            let options = RunnerOptions {
                keys,
                screen: self.screen,
                forward: Some(tx),
                notify: Arc::new(|| {}),
                after: None,
            };
            let view = SharedView::default();
            match AssistantRunner::start(session.seance().clone(), settings, options, view) {
                Ok(r) => {
                    self.runner = Some(r);
                    self.events = Some(rx);
                }
                Err(e) => tell!("Assistant : ÉCHEC du démarrage ({e})"),
            }
        }
        if !self.error_shown
            && let Some(e) = self
                .runner
                .as_ref()
                .and_then(|r| lock_view(&r.view()).error.clone())
        {
            tell!("Assistant : ÉCHEC {e}");
            self.error_shown = true;
        }
        let at = session.started().elapsed().as_secs_f64();
        while self.presses.try_recv().is_ok() {
            self.press(at, "Entrée");
        }
        if let Some(after) = self.press_after {
            let end = lock_transcript(&session.transcript()).last_speech_end(Voice::Them);
            if end.is_some() && end != self.last_end {
                self.last_end = end;
                self.due.extend(end.map(|e| e + after));
            }
            let (now, later): (Vec<f64>, Vec<f64>) = self.due.iter().partition(|&&d| d <= at);
            self.due = later;
            for _ in now {
                self.press(at, "simulé");
            }
        }
        let events: Vec<AssistantEvent> = self
            .events
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            self.handle(event);
        }
    }

    fn stop(&mut self) {
        // Arrêt du fil (les demandes en cours sont annulées), derniers événements.
        drop(self.runner.take());
        let events: Vec<AssistantEvent> = self
            .events
            .take()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            self.handle(event);
        }
        if let Some(counted) = &self.counted {
            let (today, model) = (counted.today(), &counted.name);
            tell!(
                "Assistant : {today} appel{} à {model} aujourd'hui{}",
                if today > 1 { "s" } else { "" },
                if self.google_day {
                    " (jour de quota de Google)"
                } else {
                    ""
                }
            );
        }
        if let Some(f) = &mut self.journal {
            let _ = f.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: AssistantArgs,
    }

    /// Une adresse de cet ordinateur : rien ne part au service des réglages.
    #[test]
    fn an_address_replaces_the_service_of_the_settings() {
        let settings = TriageConfig {
            enabled: true,
            service: Some("en-ligne".into()),
            protocol: TriageProtocol::Chat,
            threshold: 47,
            backup: Some(DecisionRef {
                service: Some("en-ligne".into()),
                base_url: String::new(),
                model: "secours".into(),
                threshold: 30,
            }),
            ..TriageConfig::local()
        };
        let triage = |options: &[&str]| {
            let options = std::iter::once("assistant").chain(options.iter().copied());
            let args = Cli::try_parse_from(options)
                .map_err(|e| e.to_string())?
                .args;
            triage_from(&args, settings.clone(), |name| Ok(name.clone())).map_err(|e| e.to_string())
        };
        let url = "http://127.0.0.1:8899/v1";
        let local = triage(&["--tri-adresse", url, "--tri-modele", "d3-mini"]).unwrap();
        assert_eq!(
            (local.service, local.backup, local.protocol),
            (None, None, TriageProtocol::SystemOne)
        );
        assert_eq!(local.base_url, url);
        let gateway = [
            "--tri-passerelle",
            "--tri-adresse",
            url,
            "--tri-modele",
            "m",
        ];
        assert_eq!(triage(&gateway).unwrap().protocol, TriageProtocol::Chat);
        // Un secours demandé avec elle reste.
        let backed = ["--tri-adresse", url, "--tri-secours", "d3-mini"];
        assert_eq!(triage(&backed).unwrap().backup.unwrap().model, "d3-mini");
        // Un service demandé non plus ne garde pas leur secours.
        let service = ["--tri-service", "s", "--tri-modele", "m"];
        let asked = triage(&service).unwrap();
        assert_eq!((asked.service.as_deref(), asked.backup), (Some("s"), None));
        let backed = [&service[..], &["--tri-secours", "d3-mini"]].concat();
        assert_eq!(triage(&backed).unwrap().backup.unwrap().model, "d3-mini");
        // Rien de demandé : le tri des réglages.
        assert_eq!(triage(&[]).unwrap(), settings);
        // Leur seuil est celui de leur modèle.
        let threshold = |options: &[&str]| triage(options).unwrap().threshold;
        assert_eq!(threshold(&["--tri-modele", &settings.model]), 47);
        assert_eq!(threshold(&["--tri-modele", "autre"]), 30);
        assert_eq!(
            threshold(&["--tri-modele", "autre", "--tri-seuil", "21"]),
            21
        );
        assert!(
            triage(&[
                "--tri-adresse",
                url,
                "--tri-service",
                "s",
                "--tri-modele",
                "m"
            ])
            .is_err()
        );
    }

    /// Le modèle demandé sert aussi « à dire », sauf si le sien l'est aussi, et
    /// se passe du secours des réglages.
    #[test]
    fn the_asked_model_serves_both_modes() {
        let settings = AssistantConfig {
            model: "fiches".into(),
            per_mode: true,
            ask_model: "en-ligne".into(),
            backup_model: Some("secours".into()),
            backup_service: Some("s".into()),
            ..AssistantConfig::default()
        };
        let models = |options: &[&str]| {
            let options = std::iter::once("assistant").chain(options.iter().copied());
            let args = Cli::try_parse_from(options).unwrap().args;
            let mut cfg = settings.clone();
            models_from(&args, &mut cfg, |name| Ok(name.clone())).unwrap();
            let ask = if cfg.per_mode {
                cfg.ask_model
            } else {
                cfg.model.clone()
            };
            let backup = cfg.backup_model.unwrap_or_default();
            assert_eq!(cfg.backup_service.is_some(), backup == "secours");
            [cfg.model, ask, backup]
        };
        assert_eq!(models(&[]), ["fiches", "en-ligne", "secours"]);
        let here = ["--assistant-model", "ici"];
        assert_eq!(models(&here), ["ici", "ici", ""]);
        let ask = ["--modele-a-dire", "là"];
        assert_eq!(models(&ask), ["fiches", "là", "secours"]);
        assert_eq!(models(&[here, ask].concat()), ["ici", "là", ""]);
        let backed = [here, ["--secours", "autre"]].concat();
        assert_eq!(models(&backed), ["ici", "ici", "autre"]);
    }

    /// Le service du tri retiré, son secours sert : le dire, et non « sans
    /// tri ».
    #[test]
    fn a_removed_triage_service_says_who_sorts() {
        let mut triage = TriageConfig {
            enabled: true,
            service: Some("retiré".into()),
            model: "m".into(),
            backup: Some(DecisionRef {
                service: None,
                base_url: "http://127.0.0.1:8899/v1".into(),
                model: "d3-mini".into(),
                threshold: 50,
            }),
            ..TriageConfig::default()
        };
        let said = |triage: &TriageConfig| {
            let why = triage.endpoint(&[]).unwrap_err();
            let cfg = AssistantConfig {
                auto: true,
                triage: triage.clone(),
                ..AssistantConfig::default()
            };
            let settings = AssistantSettings::from_config(&cfg, &[]);
            no_triage(&why, settings.triage.is_empty())
        };
        assert!(said(&triage).ends_with("son secours trie"));
        triage.backup = None;
        assert!(said(&triage).ends_with("les répliques partent sans tri"));
    }
}
