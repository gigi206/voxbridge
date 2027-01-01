//! Les deux traductions (« Ma voix », une appli) vues de la fenêtre :
//! démarrer, arrêter, repartir quand un réglage change, et ce qu'elles disent
//! d'elles.

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use voxbridge_core::catalog::{Activity, Chains};
use voxbridge_core::config::{AppConfig, EngineKind, OnScreen, OriginalMix, Side};
use voxbridge_core::engine::{EngineEvent, EngineStatus};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::validate::{Issue, ValidationContext, validate};

use super::{VoxApp, keep, wake};
use crate::flow_text::{self, Covered};
use crate::flows::{self, FlowEvent, FlowHandle, FlowStats};
use crate::i18n::tr;
use crate::screen::ScreenSwitch;
use crate::seance::{Access, Seance};
use crate::subtitles::Source;

/// Réglage modifié pendant la traduction : redémarrage après ce délai sans
/// nouveau changement (on ne redémarre pas à chaque clic).
const RESTART_DEBOUNCE: Duration = Duration::from_millis(600);

/// Flux en cours, partagés avec le gestionnaire de signaux : SIGINT/SIGTERM
/// doivent arrêter les flux même quand la fenêtre n'est plus redessinée
/// (fenêtre masquée sous Wayland, fermeture de session).
#[derive(Default)]
pub(super) struct Slots {
    outgoing: Option<FlowHandle>,
    incoming: Option<FlowHandle>,
    /// Arrêts lancés hors du thread UI : à attendre avant de quitter, sinon
    /// le nettoyage (retour des applis redirigées) serait interrompu.
    stopping: Vec<JoinHandle<()>>,
    /// Tenu pendant tout [`Self::stop_all`].
    ending: Arc<Mutex<()>>,
}

impl Slots {
    fn get(&mut self, side: Side) -> &mut Option<FlowHandle> {
        match side {
            Side::Outgoing => &mut self.outgoing,
            Side::Incoming => &mut self.incoming,
        }
    }

    /// Arrête les flux en cours et attend la fin de tous les arrêts, ceux
    /// d'un autre appel compris : un signal et la perte du serveur X peuvent
    /// se suivre, et le processus sort au premier retour.
    pub(super) fn stop_all(slots: &Mutex<Slots>) {
        let ending = lock_slots(slots).ending.clone();
        let _ending = ending.locked();
        let (handles, stopping) = {
            let mut guard = lock_slots(slots);
            (
                [guard.outgoing.take(), guard.incoming.take()],
                std::mem::take(&mut guard.stopping),
            )
        };
        for handle in handles.into_iter().flatten() {
            handle.stop();
        }
        for join in stopping {
            let _ = join.join();
        }
    }
}

fn lock_slots(slots: &Mutex<Slots>) -> std::sync::MutexGuard<'_, Slots> {
    slots.locked()
}

/// Où en est un sens de traduction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    Running,
    /// Arrêt demandé, pas fini ; `restart` : pour repartir avec un réglage
    /// modifié.
    Stopping {
        restart: bool,
    },
    /// Arrêté, sur le point de repartir ([`VoxApp::apply_settings_changes`],
    /// dans la même image).
    Restarting,
}

/// Ce avec quoi un flux est parti : il tourne ainsi jusqu'à son arrêt, quoi
/// qu'on choisisse entre-temps.
struct Started {
    /// Voir [`restart_key`].
    key: String,
    cfg: AppConfig,
    chains: Chains,
}

impl Started {
    /// Un départ avec les réglages du moment ; le micro par défaut est nommé,
    /// comme le nomme la capture. La clé reste celle des réglages : sur le
    /// micro nommé, le flux repartirait sans fin.
    fn with(cfg: &AppConfig, chains: &Chains, side: Side, default_mic: Option<&str>) -> Self {
        let mut started = Self {
            key: restart_key(cfg, side),
            cfg: cfg.clone(),
            chains: chains.clone(),
        };
        let mic = &mut started.cfg.outgoing.mic;
        *mic = cfg.mic_of(mic).or_else(|| default_mic.map(str::to_owned));
        started
    }
}

/// État affiché d'un sens de traduction.
#[derive(Default)]
pub(super) struct FlowUi {
    phase: Phase,
    /// Le dernier départ.
    started: Option<Box<Started>>,
    /// Les réglages ont changé mais ne peuvent pas servir (un modèle à
    /// télécharger…) : le flux tourne encore avec ceux de son départ.
    pub(super) kept: bool,
    /// Réglage modifié en marche, et depuis quand ([`restart_due`]).
    changed_since: Option<(String, Instant)>,
    /// Réglage ([`restart_key`]) pour lequel la question sur le texte d'un
    /// fichier a été posée : « Annuler » ne la fait pas revenir.
    asked: Option<String>,
    pub(super) status: Option<EngineStatus>,
    pub(super) stats: Option<FlowStats>,
    /// Niveaux crête récents (entrée, sortie), en dBFS.
    pub(super) levels: Option<(f32, f32)>,
    pub(super) offsets: Option<Percentiles>,
    pub(super) tokens: (u64, u64),
    /// La Conversation écoute le même son : le texte est le sien.
    pub(super) covered: Covered,
    /// Sous-titres à l'écran, lus en marche par le flux.
    screen: ScreenSwitch,
    /// Sous-titres à l'écran impossibles.
    pub(super) screen_error: Option<String>,
    /// Dernière information de fonctionnement (rotation, entrée muette…).
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
    /// Le moteur réessaie : [`Self::error`] s'efface quand il a repris.
    passing: bool,
}

impl FlowUi {
    /// En marche, arrêt en cours compris.
    pub(super) fn running(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopping { .. })
    }

    /// En marche ou sur le point de l'être.
    pub(super) fn busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    /// Les réglages qui servent : ceux de son départ tant qu'il tourne,
    /// sinon ceux du moment (`cfg`, `chains`).
    fn settings<'a>(
        &'a self,
        cfg: &'a AppConfig,
        chains: &'a Chains,
    ) -> (&'a AppConfig, &'a Chains) {
        match &self.started {
            Some(started) if self.busy() => (&started.cfg, &started.chains),
            _ => (cfg, chains),
        }
    }

    /// Un arrêt est demandé : rien ne se change ni ne se relance d'ici.
    pub(super) fn stopping(&self) -> bool {
        matches!(self.phase, Phase::Stopping { .. } | Phase::Restarting)
    }

    /// Repart, ou va repartir, avec un réglage modifié.
    pub(super) fn restarting(&self) -> bool {
        self.changed_since.is_some()
            || matches!(
                self.phase,
                Phase::Stopping { restart: true } | Phase::Restarting
            )
    }

    /// Arrêt demandé ; le dernier dit s'il faut repartir ensuite.
    fn stop(&mut self, restart: bool) {
        self.phase = match self.phase {
            Phase::Idle | Phase::Restarting => Phase::Idle,
            Phase::Running | Phase::Stopping { .. } => Phase::Stopping { restart },
        };
    }

    /// Le flux est fini, de lui-même ou arrêté.
    fn finished(&mut self) {
        self.phase = match self.phase {
            Phase::Stopping { restart: true } => Phase::Restarting,
            _ => Phase::Idle,
        };
        self.stats = None;
        self.status = Some(EngineStatus::Stopped);
    }

    fn reset_live(&mut self) {
        *self = FlowUi {
            covered: std::mem::take(&mut self.covered),
            screen: std::mem::take(&mut self.screen),
            ..FlowUi::default()
        };
    }

    fn on_engine(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => {
                let cut = matches!(self.status, Some(EngineStatus::Reconnecting { .. }));
                let ready = status == EngineStatus::Ready;
                self.status = Some(status);
                if ready {
                    if std::mem::take(&mut self.passing) {
                        self.error = None;
                    }
                    if cut {
                        self.notice = Some(tr!("subtitles_translated.gemini_reconnected").into());
                    }
                }
            }
            // Le texte va dans la séance (fil du flux).
            EngineEvent::Transcript { .. }
            | EngineEvent::Segment { .. }
            | EngineEvent::StepTime { .. } => {}
            EngineEvent::Levels {
                input_dbfs,
                output_dbfs,
                ..
            } => self.levels = Some((input_dbfs, output_dbfs)),
            EngineEvent::Usage {
                prompt_tokens,
                response_tokens,
                ..
            } => {
                self.tokens.0 += prompt_tokens;
                self.tokens.1 += response_tokens;
            }
            EngineEvent::EndOffset { duration, .. } => self
                .offsets
                .get_or_insert_with(|| Percentiles::new(200))
                .record(duration),
            EngineEvent::Notice { message, .. } => self.notice = Some(message),
            EngineEvent::Diagnostic { message, .. } => eprintln!("voxbridge : {message}"),
            EngineEvent::Error { message, fatal, .. } => {
                if fatal || self.error.is_none() {
                    self.error = Some(message);
                    self.passing = !fatal;
                }
            }
        }
    }
}

impl VoxApp {
    pub(super) fn flow_ui(&self, side: Side) -> &FlowUi {
        match side {
            Side::Outgoing => &self.outgoing,
            Side::Incoming => &self.incoming,
        }
    }

    pub(super) fn flow_mut(&mut self, side: Side) -> &mut FlowUi {
        match side {
            Side::Outgoing => &mut self.outgoing,
            Side::Incoming => &mut self.incoming,
        }
    }

    /// La Conversation écoute-t-elle le son du sens `side` ?
    fn covered(&self, side: Side) -> bool {
        self.flow_hears(side).is_some_and(|heard| {
            flow_text::covered(
                &self.subtitles.listening(),
                &heard,
                self.default_source.as_deref(),
            )
        })
    }

    /// Les réglages d'un sens, tels qu'ils servent.
    pub(super) fn flow_settings(&self, side: Side) -> (&AppConfig, &Chains) {
        self.flow_ui(side).settings(&self.cfg, &self.chains)
    }

    /// Le moteur d'un sens : voir [`Self::flow_settings`].
    pub(super) fn flow_engine(&self, side: Side) -> EngineKind {
        self.flow_settings(side).0.flow(side).engine
    }

    /// Le son qu'écoute le sens `side`, ou qu'il écouterait.
    pub(super) fn flow_hears(&self, side: Side) -> Option<Source> {
        flow_text::heard(self.flow_settings(side).0, side)
    }

    /// Une voix, un texte : chaque flux sait si la Conversation écrit le sien.
    pub(super) fn sync_covered(&self) {
        for side in [Side::Outgoing, Side::Incoming] {
            self.flow_ui(side).covered.set(self.covered(side));
        }
    }

    /// Une traduction qui écrit du texte dans la séance tourne (Hibiki n'en
    /// a pas) ; `busy` : ou se relance.
    pub(super) fn flow_writes(&self, busy: bool) -> bool {
        [Side::Outgoing, Side::Incoming].into_iter().any(|side| {
            let f = self.flow_ui(side);
            let on = if busy { f.busy() } else { f.running() };
            on && self.flow_engine(side).caps().text
        })
    }

    pub(super) fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            if matches!(msg.event, FlowEvent::Finished) {
                // Fin naturelle (erreur du moteur) : le thread est terminé.
                drop(lock_slots(&self.slots).get(msg.side).take());
            }
            let flow = self.flow_mut(msg.side);
            match msg.event {
                FlowEvent::Engine(event) => flow.on_engine(event),
                FlowEvent::Started(stats) => flow.stats = Some(stats),
                FlowEvent::Failed(message) => {
                    flow.error = Some(message);
                    flow.passing = false;
                }
                FlowEvent::ScreenFailed(message) => flow.screen_error = Some(message),
                FlowEvent::Finished => flow.finished(),
            }
        }
    }

    pub(super) fn issues(&self, side: Side) -> Vec<Issue> {
        validate(
            &flows::single_flow(&self.cfg, side),
            &ValidationContext {
                gemini_key_present: self.gemini_source().is_some(),
                hibiki_weights_present: self.hibiki_present.1,
                local_missing: (side == Side::Incoming
                    && self.cfg.incoming.flow.engine == EngineKind::Local)
                    .then(|| crate::incoming_local::missing(&self.cfg.incoming))
                    .flatten(),
            },
        )
        .into_iter()
        .filter(|i| !matches!(i, Issue::BothFlowsOnGemini | Issue::NoFlowEnabled))
        .collect()
    }

    pub(super) fn start(&mut self, side: Side, ctx: &egui::Context) {
        if self.cfg.flow(side).engine.caps().text
            && self.leaves_file(keep::Then::Translate(side), ctx)
        {
            return;
        }
        let api_key = self.gemini_value();
        let ctx = ctx.clone();
        self.refresh_nodes_now();
        let started = Started::with(
            &self.cfg,
            &self.chains,
            side,
            self.default_source.as_deref(),
        );
        let screen = self.flow_ui(side).screen.clone();
        screen.set(self.cfg.on_screen(side));
        // Le texte va dans la séance, sauf quand la Conversation écoute déjà
        // le même son (dès le départ, puis à chaque image).
        let covered = Covered::default();
        covered.set(self.covered(side));
        let handle = flows::start(
            side,
            flows::single_flow(&started.cfg, side),
            api_key,
            self.pw.clone(),
            self.tx.clone(),
            Arc::new(move || wake(&ctx)),
            Some(screen),
            access_for(&mut self.seance, started.cfg.flow(side).engine)
                .map(|access| (access, covered.clone())),
        );
        *lock_slots(&self.slots).get(side) = Some(handle);
        let flow = self.flow_mut(side);
        flow.reset_live();
        flow.covered = covered;
        flow.phase = Phase::Running;
        flow.status = Some(EngineStatus::Connecting);
        flow.started = Some(Box::new(started));
    }

    /// Démarre ce sens, ou le relance s'il tourne (Hibiki remplacé par un
    /// moteur qui écrit du texte).
    pub(super) fn start_or_restart(&mut self, side: Side, ctx: &egui::Context) {
        if !self.flow_ui(side).running() {
            self.start(side, ctx);
        } else if !self.cannot_start(side) {
            self.end(side, true);
        }
    }

    /// Ce sens, relancé maintenant, s'arrêterait aussitôt : ce que sa page
    /// dit manquer (validation, modèle, clé, carte graphique), ou son micro
    /// débranché (« par défaut » : il n'en reste aucun). Une sortie débranchée
    /// n'arrête rien.
    fn cannot_start(&mut self, side: Side) -> bool {
        self.chain_state(Activity::from(side), side).blocked
            || (side == Side::Outgoing && (self.mic_absent() || self.mics().is_empty()))
    }

    /// Relancé avec les réglages du moment, ce sens écrirait après le texte
    /// d'un fichier dont quelque chose se perdrait.
    fn would_lose_file(&self, side: Side) -> bool {
        self.cfg.flow(side).engine.caps().text && self.seance.holds_file() && {
            let (unsaved, left_out) = self.seance_state();
            unsaved || left_out.is_some()
        }
    }

    /// Réglages modifiés pendant la traduction : le niveau de l'original
    /// s'applique en direct ; tout autre changement redémarre le flux, une fois
    /// l'ancien entièrement nettoyé (jamais deux redirections de l'appli à la
    /// fois). Des réglages qui ne peuvent pas servir laissent tourner le flux en
    /// cours, comme « Annuler » à la question sur le texte d'un fichier.
    pub(super) fn apply_settings_changes(&mut self, ctx: &egui::Context) {
        for side in [Side::Outgoing, Side::Incoming] {
            self.flow_ui(side).screen.set(self.cfg.on_screen(side));
        }
        for side in [Side::Outgoing, Side::Incoming] {
            let key = restart_key(&self.cfg, side);
            let flow = self.flow_ui(side);
            let changed = flow.started.as_ref().is_some_and(|s| s.key != key);
            // Toute la page est jugée : seulement si une relance est en vue.
            let ahead = flow.phase == Phase::Restarting || changed && flow.phase == Phase::Running;
            let blocked = ahead && self.cannot_start(side);
            let level = match self.cfg.incoming.original_mix {
                OriginalMix::Ducked { level } => Some(level),
                _ => None,
            };
            // « Annuler » : tant que le texte du fichier se perdrait encore.
            let declined =
                self.flow_ui(side).asked.as_ref() == Some(&key) && self.would_lose_file(side);
            let flow = self.flow_mut(side);
            flow.kept = (blocked || declined) && changed && flow.phase == Phase::Running;
            if flow.phase == Phase::Restarting {
                flow.phase = Phase::Idle;
                if !blocked {
                    // Un seul « Démarrer » : la dépense affichée continue.
                    let tokens = flow.tokens;
                    self.start(side, ctx);
                    let flow = self.flow_mut(side);
                    flow.tokens = tokens;
                    if flow.running() {
                        flow.notice = Some(tr!("window.restarted_with_the_new_settings").into());
                    }
                }
                continue;
            }
            if flow.phase != Phase::Running {
                flow.changed_since = None;
                continue;
            }
            if let (Some(level), Some(FlowStats::Incoming(stats))) = (level, &flow.stats) {
                stats.set_duck_floor(level);
            }
            if !changed {
                flow.asked = None;
            }
            if blocked || declined || !changed {
                flow.changed_since = None;
                continue;
            }
            if restart_due(&mut flow.changed_since, &key, Instant::now()) {
                flow.changed_since = None;
                // La question d'abord : la voix traduite ne se tait pas
                // pendant qu'on y répond.
                if self.would_lose_file(side) {
                    self.flow_mut(side).asked = Some(key);
                    self.replace_seance(keep::Then::Translate(side), ctx);
                } else {
                    self.end(side, true);
                }
            }
        }
    }

    /// Arrête ce sens ; une relance prévue est oubliée.
    pub(super) fn stop(&mut self, side: Side) {
        self.end(side, false);
    }

    fn end(&mut self, side: Side, restart: bool) {
        self.flow_mut(side).stop(restart);
        let handle = lock_slots(&self.slots).get(side).take();
        if let Some(handle) = handle {
            // Le nettoyage (moteur, PipeWire) peut prendre un instant : hors du
            // thread UI. `Finished` arrivera par le canal.
            let join = std::thread::spawn(move || handle.stop());
            let mut slots = lock_slots(&self.slots);
            slots.stopping.retain(|j| !j.is_finished());
            slots.stopping.push(join);
        }
    }
}

/// Le réglage `key`, changé en marche, ne bouge plus depuis assez longtemps
/// pour relancer : un curseur qu'on glisse fait repartir l'attente à chaque cran.
fn restart_due(waiting: &mut Option<(String, Instant)>, key: &str, now: Instant) -> bool {
    match waiting {
        Some((waited, since)) if waited == key => now.duration_since(*since) >= RESTART_DEBOUNCE,
        _ => {
            *waiting = Some((key.to_owned(), now));
            false
        }
    }
}

/// Réglages d'un sens dont le changement impose de redémarrer le flux. Le
/// niveau de l'original (mode Baissé) et les sous-titres à l'écran n'en font
/// pas partie : réglés en marche. Des modèles Gemini, seul celui de la
/// traduction compte.
fn restart_key(cfg: &AppConfig, side: Side) -> String {
    let model = cfg.translate_model(side);
    match side {
        Side::Incoming => {
            let mut inc = cfg.incoming.clone();
            inc.output = cfg.output_of(&inc.output);
            if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                *level = 0.0;
            }
            inc.on_screen = OnScreen::Off;
            format!("{inc:?} {model}")
        }
        Side::Outgoing => {
            let mut out = cfg.outgoing.clone();
            out.mic = cfg.mic_of(&out.mic);
            out.on_screen = OnScreen::Off;
            format!("{out:?} {:?} {model}", cfg.hibiki)
        }
    }
}

/// La séance, pour un moteur qui y écrit : la demander en fixe l'heure de
/// début.
fn access_for(seance: &mut Seance, engine: EngineKind) -> Option<Access> {
    engine.caps().text.then(|| seance.access())
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::config::AppSelector;

    /// Un signal et la perte du serveur X ensemble : le second attend ce que le
    /// premier arrête.
    #[test]
    fn a_second_stop_waits_for_the_first() {
        let long = Duration::from_millis(300);
        let slots = Arc::new(Mutex::new(Slots::default()));
        let (ended, is_ended) = std::sync::mpsc::channel();
        lock_slots(&slots)
            .stopping
            .push(std::thread::spawn(move || {
                std::thread::sleep(long);
                let _ = ended.send(());
            }));
        let first = {
            let slots = slots.clone();
            std::thread::spawn(move || Slots::stop_all(&slots))
        };
        while !lock_slots(&slots).stopping.is_empty() {
            std::thread::yield_now();
        }
        Slots::stop_all(&slots);
        assert!(is_ended.try_recv().is_ok());
        first.join().unwrap();
    }

    #[test]
    fn a_flow_restarts_only_when_its_last_stop_asked_for_it() {
        let mut flow = FlowUi::default();
        assert!(!flow.busy());
        // Rien ne tourne : un arrêt n'y change rien.
        flow.stop(true);
        assert!(!flow.busy() && !flow.stopping());

        flow.phase = Phase::Running;
        assert!(flow.running() && !flow.stopping() && !flow.restarting());
        flow.stop(false);
        assert!(flow.running() && flow.stopping() && !flow.restarting());
        flow.finished();
        assert_eq!(flow.phase, Phase::Idle);

        // Un réglage modifié : la relance suit la fin.
        flow.phase = Phase::Running;
        flow.stop(true);
        assert!(flow.running() && flow.restarting());
        flow.finished();
        assert_eq!(flow.phase, Phase::Restarting);
        assert!(!flow.running() && flow.busy() && flow.stopping());

        // « Arrêter » entre-temps l'annule, avant ou après la fin.
        flow.stop(false);
        assert_eq!(flow.phase, Phase::Idle);
        flow.phase = Phase::Stopping { restart: true };
        flow.stop(false);
        flow.finished();
        assert_eq!(flow.phase, Phase::Idle);

        // Fin d'elle-même (erreur du moteur).
        flow.phase = Phase::Running;
        flow.finished();
        assert_eq!(flow.phase, Phase::Idle);
    }

    /// Hibiki n'écrit rien : la séance, qui n'a pas commencé, prendra l'heure de
    /// son premier texte.
    #[test]
    fn only_an_engine_that_writes_starts_the_session() {
        let mut seance = Seance::default();
        assert!(access_for(&mut seance, EngineKind::Hibiki).is_none());
        assert!(seance.started_at().is_none());
        assert!(access_for(&mut seance, EngineKind::Gemini).is_some());
        assert!(seance.started_at().is_some());
    }

    /// Un curseur glissé pendant deux secondes ne relance qu'une fois, sur sa
    /// dernière valeur.
    #[test]
    fn a_dragged_slider_restarts_once_at_its_last_value() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut waiting = None;
        for step in 0..20 {
            assert!(!restart_due(
                &mut waiting,
                &step.to_string(),
                at(step * 100)
            ));
        }
        assert!(!restart_due(&mut waiting, "19", at(1900 + 599)));
        assert!(restart_due(&mut waiting, "19", at(1900 + 600)));
    }

    /// Un moteur choisi en marche, qui ne peut pas encore servir : le flux
    /// tourne avec l'ancien, et c'est l'ancien qu'on décrit.
    #[test]
    fn a_running_flow_is_described_as_it_started() {
        let chains = Chains::default();
        let mut now = AppConfig::default();
        now.outgoing.flow.engine = EngineKind::Gemini;
        let mut flow = FlowUi {
            phase: Phase::Running,
            started: Some(Box::new(Started::with(&now, &chains, Side::Outgoing, None))),
            ..FlowUi::default()
        };
        now.outgoing.flow.engine = EngineKind::Hibiki;
        let engine = |flow: &FlowUi| flow.settings(&now, &chains).0.outgoing.flow.engine;
        assert_eq!(engine(&flow), EngineKind::Gemini);
        flow.stop(true);
        assert_eq!(engine(&flow), EngineKind::Gemini);
        flow.stop(false);
        flow.finished();
        assert_eq!(engine(&flow), EngineKind::Hibiki);
    }

    /// Ce qu'écoute un flux en marche : l'appli et le micro de son départ,
    /// quoi qu'on choisisse et quel que soit le micro par défaut ensuite.
    #[test]
    fn a_running_flow_hears_what_it_started_with() {
        let chains = Chains::default();
        let mut now = AppConfig::default();
        now.incoming.app = Some(AppSelector::Name("A".into()));
        for (side, first, then) in [
            (Side::Incoming, "app:A", "app:B"),
            (Side::Outgoing, "micro:casque", "micro:usb"),
        ] {
            let started = Started::with(&now, &chains, side, Some("casque"));
            // Le micro nommé ne fait pas repartir le flux.
            assert_eq!(started.key, restart_key(&now, side));
            let mut flow = FlowUi {
                phase: Phase::Running,
                started: Some(Box::new(started)),
                ..FlowUi::default()
            };
            let mut later = now.clone();
            later.incoming.app = Some(AppSelector::Name("B".into()));
            let hears = |flow: &FlowUi| {
                let source = flow_text::heard(flow.settings(&later, &chains).0, side);
                source.and_then(|s| s.key(Some("usb")))
            };
            assert_eq!(hears(&flow).as_deref(), Some(first));
            flow.stop(false);
            flow.finished();
            assert_eq!(hears(&flow).as_deref(), Some(then));
        }
    }

    #[test]
    fn restart_key_ignores_live_level_and_the_other_side() {
        let base = AppConfig::default();
        let key = |cfg: &AppConfig, side| restart_key(cfg, side);

        // Niveau de l'original : appliqué en direct, pas de redémarrage.
        let mut level = base.clone();
        level.incoming.original_mix = OriginalMix::Ducked { level: 0.55 };
        assert_eq!(key(&level, Side::Incoming), key(&base, Side::Incoming));

        // Sous-titres à l'écran : réglés en marche, pas de redémarrage.
        for side in [Side::Incoming, Side::Outgoing] {
            let mut screen = base.clone();
            *screen.on_screen_mut(side) = OnScreen::WithOriginal;
            assert_eq!(key(&screen, side), key(&base, side));
        }

        // Micro et sortie communs : suivis par le flux qui n'a pas les siens.
        let mut common = base.clone();
        common.audio.mic = Some("alsa_input.usb".into());
        common.audio.output = Some("alsa_output.usb".into());
        for side in [Side::Incoming, Side::Outgoing] {
            assert_ne!(key(&common, side), key(&base, side));
        }
        let mut own = base.clone();
        own.outgoing.mic = Some("alsa_input.usb".into());
        assert_eq!(key(&own, Side::Outgoing), key(&common, Side::Outgoing));

        // Changement de mode : redémarrage du flux entrant seulement.
        let mut mode = base.clone();
        mode.incoming.original_mix = OriginalMix::Unchanged;
        assert_ne!(key(&mode, Side::Incoming), key(&base, Side::Incoming));
        assert_eq!(key(&mode, Side::Outgoing), key(&base, Side::Outgoing));

        // Ressemblance de voix : redémarrage du flux sortant seulement.
        let mut cfg = base.clone();
        cfg.hibiki.cfg_alpha = 6.0;
        assert_ne!(key(&cfg, Side::Outgoing), key(&base, Side::Outgoing));
        assert_eq!(key(&cfg, Side::Incoming), key(&base, Side::Incoming));

        // Modèle de traduction : le flux de son sens redémarre, pas l'autre ;
        // celui des sous-titres : aucun.
        let mut model = base.clone();
        model.gemini.model = "gemini-9.9-live-translate".into();
        assert_ne!(key(&model, Side::Incoming), key(&base, Side::Incoming));
        assert_eq!(key(&model, Side::Outgoing), key(&base, Side::Outgoing));
        let mut model = base.clone();
        model.gemini.outgoing_model = "gemini-9.9-live-translate".into();
        assert_eq!(key(&model, Side::Incoming), key(&base, Side::Incoming));
        assert_ne!(key(&model, Side::Outgoing), key(&base, Side::Outgoing));
        let mut model = base.clone();
        model.gemini.subtitles_model = "gemini-9.9-live-translate".into();
        assert_eq!(key(&model, Side::Incoming), key(&base, Side::Incoming));
        assert_eq!(key(&model, Side::Outgoing), key(&base, Side::Outgoing));
    }

    /// Coupée puis reprise, la traduction ne reste pas en erreur ; ce qui
    /// l'arrête pour de bon reste affiché.
    #[test]
    fn a_passing_error_leaves_when_the_engine_is_back() {
        let side = Side::Outgoing;
        let status = |status| EngineEvent::Status { side, status };
        let error = |fatal| EngineEvent::Error {
            side,
            message: "connexion fermée".into(),
            fatal,
        };
        let mut ui = FlowUi {
            notice: Some("avis du départ".into()),
            ..FlowUi::default()
        };
        // Le premier « prêt » et une rotation n'annoncent rien.
        for _ in 0..2 {
            ui.on_engine(status(EngineStatus::Ready));
            assert_eq!(ui.notice.as_deref(), Some("avis du départ"));
        }
        // Rotation ratée, puis réussie.
        ui.on_engine(error(false));
        assert!(ui.error.is_some());
        ui.on_engine(status(EngineStatus::Ready));
        assert_eq!(ui.error, None);
        // Coupure.
        ui.on_engine(error(false));
        ui.on_engine(status(EngineStatus::Reconnecting { attempt: 1 }));
        assert!(ui.error.is_some());
        ui.on_engine(status(EngineStatus::Ready));
        assert_eq!(ui.error, None);
        let back = tr!("subtitles_translated.gemini_reconnected");
        assert_eq!(ui.notice.as_deref(), Some(back));
        // Arrêt définitif, même après une erreur passagère.
        ui.on_engine(error(false));
        ui.on_engine(error(true));
        ui.on_engine(status(EngineStatus::Stopped));
        ui.on_engine(status(EngineStatus::Ready));
        assert!(ui.error.is_some());
    }

    /// Un réglage changé pendant que le micro choisi est débranché, ou qu'il
    /// n'y en a plus aucun : la traduction garde les siens, et repart avec les
    /// nouveaux au retour du micro.
    #[test]
    #[ignore = "réglages vides, hors de la session"]
    fn a_setting_that_cannot_serve_yet_leaves_the_translation_running() {
        let ctx = egui::Context::default();
        let mut app = super::super::drawing::isolated_app(&ctx);
        app.keys = super::super::keys::KeyStore::new(
            |_, _| {
                Ok(Some((
                    "fausse clé".into(),
                    crate::secrets::KeySource::Keyring,
                )))
            },
            || {},
        );
        app.refresh_nodes_now();
        let side = Side::Outgoing;
        app.cfg.outgoing.mic = Some("micro débranché".into());
        let started = Started::with(&app.cfg, &app.chains, side, None);
        let flow = app.flow_mut(side);
        flow.started = Some(Box::new(started));
        flow.phase = Phase::Running;
        let phase_after = |app: &mut VoxApp| {
            app.apply_settings_changes(&ctx);
            std::thread::sleep(RESTART_DEBOUNCE + Duration::from_millis(50));
            app.apply_settings_changes(&ctx);
            (app.flow_ui(side).phase, app.flow_ui(side).kept)
        };
        assert_eq!(phase_after(&mut app), (Phase::Running, false));
        app.cfg.outgoing.flow.target_lang = voxbridge_core::config::Lang::new("de");
        assert_eq!(phase_after(&mut app), (Phase::Running, true));
        app.cfg.outgoing.mic = None;
        let there = std::mem::take(&mut app.nodes);
        assert_eq!(phase_after(&mut app), (Phase::Running, true));
        app.nodes = there;
        assert_eq!(phase_after(&mut app).0, Phase::Stopping { restart: true });
    }
}
