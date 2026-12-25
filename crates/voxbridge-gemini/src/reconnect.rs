//! Machine d'états des connexions Gemini, sans E/S : rotation préventive ou
//! sur `goAway`, reprise de session par handle, backoff et watchdog. Le pilote
//! réseau lui transmet des [`Event`] datés et exécute les [`Action`] renvoyées.
//!
//! Rotation (le serveur coupe une connexion vers 10 min) :
//! 1. à `rotate_after`, la connexion suivante s'ouvre avec le dernier handle ;
//!    prête, elle reçoit du silence en attendant ;
//! 2. l'audio bascule vers elle à la première pause d'entrée (`quiet_input`),
//!    ou de force à l'échéance (`switch_window`, raccourcie par un `goAway`) ;
//! 3. l'ancienne connexion est drainée : elle reçoit du silence pour finir la
//!    traduction en cours (sans audio entrant, le serveur ne la termine pas,
//!    spike S-a) et c'est sa sortie qu'on joue ; celle de la nouvelle est
//!    retenue. Le drainage finit quand l'ancienne se tait (`drain_quiet`), à
//!    `drain_max`, ou si elle se ferme.
//!
//! Vérifié contre le serveur (sonde J4) : la reprise par handle sur une
//! seconde connexion ne ferme pas la première, qui continue de traduire.

use std::time::{Duration, Instant};

use voxbridge_core::engine::EngineStatus;

/// Identifiant d'une connexion WebSocket ouverte par le pilote.
pub type ConnId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Start,
    Stop,
    SetupComplete {
        conn: ConnId,
    },
    ResumptionHandle {
        conn: ConnId,
        handle: String,
    },
    GoAway {
        conn: ConnId,
    },
    /// Message `serverContent` reçu (preuve que la session vit).
    ServerContent {
        conn: ConnId,
    },
    /// Bloc d'entrée envoyé à la connexion active ; `speech` = il contenait de la voix.
    AudioSent {
        speech: bool,
    },
    /// Bloc audio reçu de la connexion drainée ; `voice` = audible.
    DrainOutput {
        conn: ConnId,
        voice: bool,
    },
    /// La connexion s'est fermée (normalement ou non).
    Closed {
        conn: ConnId,
    },
    /// L'ouverture ou le setup a échoué.
    OpenFailed {
        conn: ConnId,
        http_status: Option<u16>,
    },
    /// Refus définitif de la connexion en cours d'ouverture : clé API
    /// invalide ou setup refusé (fermeture 1007 avant `setupComplete`,
    /// vérifié avec une clé bidon), ou refus HTTP 4xx. Ou refus de la
    /// connexion active (langue cible inconnue, dite au premier audio) : une
    /// reconnexion serait refusée de même.
    Refused {
        conn: ConnId,
    },
    /// Horloge du pilote (rotation, drainage, watchdog, nouvelle tentative).
    Tick,
}

/// Pourquoi un drainage s'est terminé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainEnd {
    /// L'ancienne connexion s'est tue.
    Quiet,
    /// `drain_max` atteint.
    Timeout,
    /// L'ancienne connexion s'est fermée.
    Closed,
}

/// Bilan d'une rotation, émis à la fin du drainage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotationReport {
    /// Bascule faite à l'échéance, sans pause d'entrée.
    pub forced: bool,
    /// Silence d'entrée au moment de la bascule.
    pub input_quiet: Duration,
    pub drain: Duration,
    pub end: DrainEnd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Ouvrir une connexion et envoyer le setup (avec ce handle de reprise).
    Open {
        conn: ConnId,
        resume_handle: Option<String>,
    },
    Close {
        conn: ConnId,
    },
    /// La connexion active ne répond plus depuis `since` (premier audio resté
    /// sans réponse) ; suivie de sa fermeture et d'une reconnexion.
    Stalled {
        conn: ConnId,
        since: Instant,
    },
    /// Envoyer désormais l'audio d'entrée sur cette connexion.
    RouteAudio {
        conn: ConnId,
    },
    /// Jouer la sortie de cette ancienne connexion (qui reçoit du silence) et
    /// retenir celle de la connexion active.
    Drain {
        conn: ConnId,
    },
    /// Fin du drainage de `conn` : libérer la sortie retenue.
    EndDrain {
        conn: ConnId,
        report: RotationReport,
    },
    Status(EngineStatus),
    /// Refus définitif et aucune connexion ne fonctionne : la session s'arrête
    /// (suivi de `Status(Stopped)`).
    Fatal,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReconnectConfig {
    /// Ouverture de la connexion suivante (le serveur envoie `goAway` à 9 min).
    pub rotate_after: Duration,
    /// Attente maximale d'une pause d'entrée pour basculer.
    pub switch_window: Duration,
    /// Bascule au plus tard ce délai après un `goAway` (`timeLeft` observé : 50 s).
    pub go_away_grace: Duration,
    /// Silence d'entrée (après la prolongation du VAD) qui permet de basculer.
    pub quiet_input: Duration,
    /// Silence de sortie de l'ancienne connexion qui termine le drainage.
    pub drain_quiet: Duration,
    pub drain_max: Duration,
    /// Délai maximal entre l'ouverture et le `setupComplete` : 0,25 à 0,56 s
    /// d'habitude, mais 2 setups sur 10 sans réponse et 1 en 5,3 s le
    /// 2026-10-20 ; un nouvel essai aboutit alors en général tout de suite.
    pub setup_timeout: Duration,
    /// Délai sans `serverContent` malgré de l'audio envoyé avant de reconnecter,
    /// une fois que la connexion a répondu (le serveur répond en continu,
    /// silences compris : un bloc toutes les 250 ms, écart maximal 758 ms
    /// mesuré par la sonde J4). Endurance J4 : connexions figées sans préavis
    /// toutes les ~10 min ; à 8 s, ~12 s de trou.
    pub watchdog: Duration,
    /// Même délai avant la première réponse (premier audio 3 à 4 s après
    /// l'ouverture).
    pub watchdog_startup: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Une connexion perdue avant ce délai sans avoir répondu n'a rien donné :
    /// à partir de la deuxième d'affilée, l'essai suivant attend, comme après
    /// un échec d'ouverture.
    pub stable_after: Duration,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            rotate_after: Duration::from_secs(8 * 60),
            switch_window: Duration::from_secs(50),
            go_away_grace: Duration::from_secs(20),
            quiet_input: Duration::from_millis(400),
            drain_quiet: Duration::from_millis(800),
            drain_max: Duration::from_secs(8),
            setup_timeout: Duration::from_secs(4),
            watchdog: Duration::from_secs(3),
            watchdog_startup: Duration::from_secs(8),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Conn {
    id: ConnId,
    opened_at: Instant,
    /// Au moins un `serverContent` reçu.
    answered: bool,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    conn: Conn,
    /// `setupComplete` reçu : prête à recevoir l'audio.
    ready: bool,
    /// Ouverte avec un handle de reprise : un refus peut venir du handle.
    resumed: bool,
}

#[derive(Debug, Clone, Copy)]
struct Drain {
    conn: ConnId,
    since: Instant,
    last_voice: Instant,
    forced: bool,
    input_quiet: Duration,
}

/// Google ne se laisse plus joindre depuis ce temps (réseau coupé, panne) : un
/// relais peut prendre la suite. Assez long pour qu'une coupure brève ne fasse
/// pas quitter Gemini.
pub const UNREACHABLE_AFTER: Duration = Duration::from_secs(60);

/// Échecs de suite, le premier compris : la panne dure quand l'un d'eux arrive
/// [`UNREACHABLE_AFTER`] après le premier. L'horloge seule ne suffit pas : le
/// réseau peut être revenu depuis le dernier essai.
#[derive(Debug, Default)]
pub struct Outage {
    since: Option<Instant>,
    lasting: bool,
}

impl Outage {
    pub fn failed(&mut self, now: Instant) {
        let since = *self.since.get_or_insert(now);
        self.lasting = now.saturating_duration_since(since) >= UNREACHABLE_AFTER;
    }

    /// Un essai a réussi.
    pub fn over(&mut self) {
        *self = Self::default();
    }

    pub fn lasting(&self) -> bool {
        self.lasting
    }

    /// Attente avant l'essai suivant, `wait` au plus : l'un d'eux tombe au
    /// terme de [`UNREACHABLE_AFTER`], pour ne pas décider plus tard.
    pub(crate) fn wait(&self, now: Instant, wait: Duration) -> Duration {
        self.since
            .map(|since| (since + UNREACHABLE_AFTER).saturating_duration_since(now))
            .filter(|left| !left.is_zero())
            .map_or(wait, |left| wait.min(left))
    }
}

pub struct Reconnector {
    cfg: ReconnectConfig,
    /// Connexion qui reçoit l'audio.
    active: Option<Conn>,
    /// Connexion en cours d'ouverture, ou prête et en attente de bascule.
    pending: Option<Pending>,
    /// Échéance de la bascule d'une rotation en cours.
    switch_deadline: Option<Instant>,
    draining: Option<Drain>,
    handle: Option<String>,
    /// Connexions de suite qui n'ont rien donné.
    failures: u32,
    /// Ouvertures ratées de suite : à part, l'active répond parfois encore.
    open_failures: u32,
    /// Plus aucune connexion depuis.
    outage: Outage,
    retry_at: Option<Instant>,
    /// Premier audio envoyé resté sans `serverContent` depuis.
    awaiting_since: Option<Instant>,
    /// Début du silence d'entrée en cours.
    quiet_since: Option<Instant>,
    next_id: ConnId,
    running: bool,
}

impl Reconnector {
    pub fn new(cfg: ReconnectConfig) -> Self {
        Self {
            cfg,
            active: None,
            pending: None,
            switch_deadline: None,
            draining: None,
            handle: None,
            failures: 0,
            open_failures: 0,
            outage: Outage::default(),
            retry_at: None,
            awaiting_since: None,
            quiet_since: None,
            next_id: 0,
            running: false,
        }
    }

    pub fn active_conn(&self) -> Option<ConnId> {
        self.active.map(|c| c.id)
    }

    /// Connexion en cours d'ouverture (avant son `setupComplete`).
    pub fn opening_conn(&self) -> Option<ConnId> {
        self.pending.filter(|p| !p.ready).map(|p| p.conn.id)
    }

    /// Connexions ouvertes qui doivent recevoir du silence : la suivante, prête
    /// mais pas encore active, et celle en cours de drainage.
    pub fn silence_targets(&self) -> impl Iterator<Item = ConnId> + use<> {
        let standby = self.pending.filter(|p| p.ready).map(|p| p.conn.id);
        standby.into_iter().chain(self.draining.map(|d| d.conn))
    }

    pub fn handle(&mut self, event: Event, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        if !self.running && event != Event::Start {
            return actions;
        }
        match event {
            Event::Start => {
                self.running = true;
                actions.push(Action::Status(EngineStatus::Connecting));
                self.open(now, &mut actions);
            }
            Event::Stop => {
                self.running = false;
                let pending = self.pending.take().map(|p| p.conn.id);
                let draining = self.draining.take().map(|d| d.conn);
                let active = self.active.take().map(|c| c.id);
                for conn in [pending, draining, active].into_iter().flatten() {
                    actions.push(Action::Close { conn });
                }
                actions.push(Action::Status(EngineStatus::Stopped));
            }
            Event::SetupComplete { conn } if self.is_pending(conn) => {
                if let Some(p) = &mut self.pending {
                    p.ready = true;
                }
                // Pendant une pause, la bascule attend la première réponse
                // de la nouvelle connexion (voir `AudioSent`).
                if self.active.is_none() {
                    self.switch(now, false, &mut actions);
                }
            }
            Event::ResumptionHandle { conn, handle } if self.is_active(conn) => {
                self.handle = Some(handle);
            }
            Event::GoAway { conn } if self.is_active(conn) => {
                let deadline = now + self.cfg.go_away_grace;
                self.switch_deadline =
                    Some(self.switch_deadline.map_or(deadline, |d| d.min(deadline)));
                if self.pending.is_none() && self.retry_at.is_none() {
                    self.open(now, &mut actions);
                }
            }
            Event::ServerContent { conn } if self.is_active(conn) => {
                self.awaiting_since = None;
                self.failures = 0;
                if let Some(c) = &mut self.active {
                    c.answered = true;
                }
            }
            Event::ServerContent { conn } if self.is_pending(conn) => {
                if let Some(p) = &mut self.pending {
                    p.conn.answered = true;
                }
            }
            Event::AudioSent { speech } => {
                if speech {
                    self.quiet_since = None;
                } else {
                    self.quiet_since.get_or_insert(now);
                }
                if self.active.is_some() {
                    self.awaiting_since.get_or_insert(now);
                }
                if self.active.is_some()
                    // Une connexion qui n'a pas encore répondu laisserait un trou
                    // (premier audio 3 à 4 s après l'ouverture ; endurance J4).
                    && self.pending.is_some_and(|p| p.ready && p.conn.answered)
                    && self.input_is_quiet(now)
                {
                    self.switch(now, false, &mut actions);
                }
            }
            Event::DrainOutput { conn, voice: true } if self.is_draining(conn) => {
                if let Some(d) = &mut self.draining {
                    d.last_voice = now;
                }
            }
            Event::Closed { conn } if self.is_draining(conn) => {
                self.end_drain(now, DrainEnd::Closed, &mut actions);
            }
            Event::Closed { conn } if self.is_active(conn) => {
                // Fermée juste après la mise en route (quota, refus) : la
                // rappeler aussitôt tournerait sans fin.
                let dead = self.active.take().is_some_and(|c| {
                    !c.answered && now.duration_since(c.opened_at) < self.cfg.stable_after
                });
                self.awaiting_since = None;
                match self.pending {
                    // La suivante est prête : bascule immédiate (rien à drainer).
                    Some(p) if p.ready => self.switch(now, false, &mut actions),
                    Some(_) => actions.push(self.reconnecting()),
                    None => self.reopen(now, dead, &mut actions),
                }
            }
            Event::Closed { conn } | Event::OpenFailed { conn, .. } if self.is_pending(conn) => {
                self.pending_failed(now, &mut actions);
            }
            Event::Refused { conn } if self.opening_conn() == Some(conn) => {
                self.refused(now, &mut actions)
            }
            Event::Refused { conn } if self.is_active(conn) => {
                self.active = None;
                if let Some(p) = self.pending.take() {
                    actions.push(Action::Close { conn: p.conn.id });
                }
                self.give_up(&mut actions);
            }
            Event::Tick => self.tick(now, &mut actions),
            _ => {}
        }
        actions
    }

    fn tick(&mut self, now: Instant, actions: &mut Vec<Action>) {
        if let Some(d) = self.draining {
            if now.duration_since(d.last_voice) >= self.cfg.drain_quiet {
                self.end_drain(now, DrainEnd::Quiet, actions);
            } else if now.duration_since(d.since) >= self.cfg.drain_max {
                self.end_drain(now, DrainEnd::Timeout, actions);
            }
        }
        // Avant tout : la connexion active se surveille aussi pendant
        // l'ouverture de la suivante et l'attente d'un nouvel essai.
        self.watchdog(now, actions);
        if let Some(p) = self.pending {
            if !p.ready {
                if now.duration_since(p.conn.opened_at) >= self.cfg.setup_timeout {
                    actions.push(Action::Close { conn: p.conn.id });
                    self.pending_failed(now, actions);
                }
                return;
            }
            if self.active.is_some() && self.switch_deadline.is_some_and(|d| now >= d) {
                self.switch(now, true, actions);
            }
        }
        if let Some(at) = self.retry_at {
            if now >= at {
                self.retry_at = None;
                self.open(now, actions);
            }
            return;
        }
        let Some(active) = self.active else {
            return;
        };
        if self.pending.is_none()
            && self.switch_deadline.is_none()
            && self.draining.is_none()
            && now.duration_since(active.opened_at) >= self.cfg.rotate_after
        {
            self.switch_deadline = Some(now + self.cfg.switch_window);
            self.open(now, actions);
        }
    }

    /// Audio resté sans réponse trop longtemps : la connexion active est figée.
    fn watchdog(&mut self, now: Instant, actions: &mut Vec<Action>) {
        let Some(active) = self.active else {
            return;
        };
        let limit = if active.answered {
            self.cfg.watchdog
        } else {
            self.cfg.watchdog_startup
        };
        let Some(since) = self
            .awaiting_since
            .filter(|&t| now.duration_since(t) >= limit)
        else {
            return;
        };
        actions.push(Action::Stalled {
            conn: active.id,
            since,
        });
        actions.push(Action::Close { conn: active.id });
        self.active = None;
        self.awaiting_since = None;
        match self.pending {
            Some(p) if p.ready => {
                actions.push(self.reconnecting());
                self.switch(now, false, actions);
            }
            // La suivante s'ouvre (elle devient active à son `setupComplete`).
            Some(_) => actions.push(self.reconnecting()),
            // Figée avant d'avoir servi, un nouvel essai est déjà programmé.
            None if self.retry_at.is_some() && !active.answered => {
                actions.push(self.reconnecting());
            }
            // Figée sans avoir jamais répondu : l'essai suivant attend ;
            // sinon aussitôt, même si la rotation espaçait les siens.
            None => self.reopen(now, !active.answered, actions),
        }
    }

    fn reconnecting(&self) -> Action {
        Action::Status(EngineStatus::Reconnecting {
            attempt: self.failures + self.open_failures + 1,
        })
    }

    /// Nouvel essai après la perte de la connexion active : aussitôt ; si
    /// elle n'avait rien donné (`dead`) et la précédente non plus, après une
    /// attente de plus en plus longue.
    fn reopen(&mut self, now: Instant, dead: bool, actions: &mut Vec<Action>) {
        if !dead {
            self.failures = 0;
            self.open_failures = 0;
        }
        actions.push(self.reconnecting());
        if dead {
            self.failures += 1;
        }
        // Une seule peut être un accident.
        if self.failures > 1 {
            // Le handle de reprise peut être en cause.
            self.handle = None;
            self.retry_at = Some(now + self.backoff(self.failures - 1));
        } else {
            self.retry_at = None;
            self.open(now, actions);
        }
    }

    /// Refus définitif de la connexion en cours d'ouverture.
    fn refused(&mut self, now: Instant, actions: &mut Vec<Action>) {
        if self.pending.is_some_and(|p| p.resumed) {
            // Le handle de reprise peut être en cause : essai suivant sans lui.
            self.pending_failed(now, actions);
        } else if self.active.is_some() {
            // Rotation refusée : la connexion active continue jusqu'à sa
            // fermeture ; pas de nouvel essai d'ici là.
            self.pending = None;
        } else {
            self.pending = None;
            self.give_up(actions);
        }
    }

    /// Plus aucune connexion ne peut fonctionner : la session s'arrête.
    fn give_up(&mut self, actions: &mut Vec<Action>) {
        self.running = false;
        if let Some(d) = self.draining.take() {
            actions.push(Action::Close { conn: d.conn });
        }
        actions.push(Action::Fatal);
        actions.push(Action::Status(EngineStatus::Stopped));
    }

    /// La connexion en attente (prête) devient active ; l'ancienne est drainée.
    fn switch(&mut self, now: Instant, forced: bool, actions: &mut Vec<Action>) {
        let Some(new) = self.pending.take() else {
            return;
        };
        if self.draining.is_some() {
            // Rotation pendant un drainage (rare) : le précédent s'arrête là.
            self.end_drain(now, DrainEnd::Timeout, actions);
        }
        actions.push(Action::RouteAudio { conn: new.conn.id });
        if let Some(old) = self.active.replace(new.conn) {
            self.draining = Some(Drain {
                conn: old.id,
                since: now,
                last_voice: now,
                forced,
                input_quiet: self
                    .quiet_since
                    .map_or(Duration::ZERO, |t| now.duration_since(t)),
            });
            actions.push(Action::Drain { conn: old.id });
        }
        self.switch_deadline = None;
        // Le watchdog repart de zéro sur la nouvelle connexion.
        self.awaiting_since = None;
        // Le `setupComplete` seul ne prouve rien : une connexion peut être
        // fermée juste après.
        self.failures = if new.conn.answered {
            0
        } else {
            self.failures + self.open_failures
        };
        self.open_failures = 0;
        self.outage.over();
        self.retry_at = None;
        actions.push(Action::Status(EngineStatus::Ready));
    }

    fn end_drain(&mut self, now: Instant, end: DrainEnd, actions: &mut Vec<Action>) {
        let Some(d) = self.draining.take() else {
            return;
        };
        if end != DrainEnd::Closed {
            actions.push(Action::Close { conn: d.conn });
        }
        actions.push(Action::EndDrain {
            conn: d.conn,
            report: RotationReport {
                forced: d.forced,
                input_quiet: d.input_quiet,
                drain: now.duration_since(d.since),
                end,
            },
        });
    }

    fn pending_failed(&mut self, now: Instant, actions: &mut Vec<Action>) {
        self.pending = None;
        // Un handle refusé ou expiré ne doit pas bloquer les essais suivants.
        self.handle = None;
        self.open_failures += 1;
        let attempt = self.failures + self.open_failures;
        let mut wait = self.backoff(attempt);
        if self.active.is_none() {
            self.outage.failed(now);
            wait = self.outage.wait(now, wait);
            actions.push(Action::Status(EngineStatus::Reconnecting { attempt }));
        }
        self.retry_at = Some(now + wait);
    }

    fn input_is_quiet(&self, now: Instant) -> bool {
        self.quiet_since
            .is_some_and(|t| now.duration_since(t) >= self.cfg.quiet_input)
    }

    /// Attente après `failures` échecs d'affilée.
    fn backoff(&self, failures: u32) -> Duration {
        let exp = failures.saturating_sub(1).min(16);
        (self.cfg.backoff_base * 2u32.pow(exp)).min(self.cfg.backoff_max)
    }

    fn open(&mut self, now: Instant, actions: &mut Vec<Action>) {
        debug_assert!(
            self.pending.is_none(),
            "une connexion en cours d'ouverture serait perdue sans être fermée"
        );
        let id = self.next_id;
        self.next_id += 1;
        self.pending = Some(Pending {
            conn: Conn {
                id,
                opened_at: now,
                answered: false,
            },
            ready: false,
            resumed: self.handle.is_some(),
        });
        actions.push(Action::Open {
            conn: id,
            resume_handle: self.handle.clone(),
        });
    }

    fn is_active(&self, conn: ConnId) -> bool {
        self.active.is_some_and(|c| c.id == conn)
    }

    fn is_pending(&self, conn: ConnId) -> bool {
        self.pending.is_some_and(|p| p.conn.id == conn)
    }

    fn is_draining(&self, conn: ConnId) -> bool {
        self.draining.is_some_and(|d| d.conn == conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    /// Démarre et rend la connexion 0 prête.
    fn ready(t0: Instant) -> Reconnector {
        let mut r = Reconnector::new(ReconnectConfig::default());
        assert_eq!(
            r.handle(Event::Start, t0),
            vec![
                Action::Status(EngineStatus::Connecting),
                Action::Open {
                    conn: 0,
                    resume_handle: None
                },
            ]
        );
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 0 }, t0),
            vec![
                Action::RouteAudio { conn: 0 },
                Action::Status(EngineStatus::Ready)
            ]
        );
        r
    }

    fn handle(r: &mut Reconnector, conn: ConnId, h: &str, t: Instant) {
        r.handle(
            Event::ResumptionHandle {
                conn,
                handle: h.into(),
            },
            t,
        );
    }

    /// Envoie des blocs de 100 ms de `from` à `to` (exclu) ; la connexion
    /// active répond à chacun, comme le serveur (flux continu).
    fn audio(r: &mut Reconnector, speech: bool, from: Instant, to: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let mut t = from;
        while t < to {
            out.extend(r.handle(Event::AudioSent { speech }, t));
            // Le serveur répond en continu, connexion en attente comprise.
            let answering = [
                r.active_conn(),
                r.pending.filter(|p| p.ready).map(|p| p.conn.id),
            ];
            for conn in answering.into_iter().flatten() {
                out.extend(r.handle(Event::ServerContent { conn }, t));
            }
            t += ms(100);
        }
        out
    }

    #[test]
    fn rotation_opens_early_then_switches_on_input_pause_and_drains() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        audio(&mut r, true, t0, t0 + secs(1));
        r.handle(Event::ServerContent { conn: 0 }, t0 + secs(1));
        assert_eq!(r.handle(Event::Tick, t0 + secs(479)), vec![]);
        let t = t0 + secs(480);
        assert_eq!(
            r.handle(Event::Tick, t),
            vec![Action::Open {
                conn: 1,
                resume_handle: Some("h1".into())
            }]
        );
        // Prête pendant que l'on parle : elle attend (et reçoit du silence).
        audio(&mut r, true, t, t + secs(1));
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 1 }, t + secs(1)),
            vec![]
        );
        assert_eq!(r.silence_targets().collect::<Vec<_>>(), vec![1]);
        assert_eq!(audio(&mut r, true, t + secs(1), t + secs(5)), vec![]);
        assert_eq!(r.active_conn(), Some(0));
        // Pause : bascule après 400 ms de silence d'entrée.
        assert_eq!(audio(&mut r, false, t + secs(5), t + ms(5_400)), vec![]);
        let switch = t + ms(5_400);
        assert_eq!(
            r.handle(Event::AudioSent { speech: false }, switch),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Drain { conn: 0 },
                Action::Status(EngineStatus::Ready),
            ]
        );
        assert_eq!(r.active_conn(), Some(1));
        assert_eq!(r.silence_targets().collect::<Vec<_>>(), vec![0]);
        // Les handles de l'ancienne connexion ne comptent plus.
        handle(&mut r, 0, "vieux", switch);
        handle(&mut r, 1, "h2", switch);
        // L'ancienne finit sa phrase (2 s de voix), puis se tait 800 ms.
        for i in 0..8 {
            r.handle(
                Event::DrainOutput {
                    conn: 0,
                    voice: true,
                },
                switch + ms(250 * i),
            );
        }
        let last_voice = switch + ms(1_750);
        assert_eq!(r.handle(Event::Tick, last_voice + ms(799)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, last_voice + ms(800)),
            vec![
                Action::Close { conn: 0 },
                Action::EndDrain {
                    conn: 0,
                    report: RotationReport {
                        forced: false,
                        input_quiet: ms(400),
                        drain: ms(2_550),
                        end: DrainEnd::Quiet,
                    }
                },
            ]
        );
        assert_eq!(r.silence_targets().count(), 0);
        // La fermeture de l'ancienne n'est plus un incident ; la rotation
        // suivante reprend avec le handle de la nouvelle.
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, last_voice + secs(1)),
            vec![]
        );
        assert_eq!(
            r.handle(Event::Tick, switch + secs(480)),
            vec![Action::Open {
                conn: 2,
                resume_handle: Some("h2".into())
            }]
        );
    }

    #[test]
    fn no_preventive_rotation_while_draining() {
        let t0 = Instant::now();
        let mut r = Reconnector::new(ReconnectConfig {
            rotate_after: secs(30),
            ..Default::default()
        });
        r.handle(Event::Start, t0);
        r.handle(Event::SetupComplete { conn: 0 }, t0);
        // La suivante attend une pause pendant 29 s : à la bascule, elle a
        // déjà presque l'âge d'une rotation.
        let t = t0 + secs(30);
        r.handle(Event::Tick, t);
        audio(&mut r, true, t, t + secs(29));
        r.handle(Event::SetupComplete { conn: 1 }, t);
        audio(&mut r, false, t + secs(29), t + ms(29_500));
        assert_eq!(r.active_conn(), Some(1));
        let drained = |r: &mut Reconnector, at| {
            r.handle(
                Event::DrainOutput {
                    conn: 0,
                    voice: true,
                },
                at,
            )
        };
        drained(&mut r, t + secs(30));
        // Âge atteint pendant le drainage : la rotation attend sa fin.
        assert_eq!(r.handle(Event::Tick, t + ms(30_100)), vec![]);
        // Fin du drainage, puis rotation au même tick.
        assert_eq!(
            r.handle(Event::Tick, t + ms(30_800)),
            vec![
                Action::Close { conn: 0 },
                Action::EndDrain {
                    conn: 0,
                    report: RotationReport {
                        forced: false,
                        input_quiet: ms(400),
                        drain: ms(1_400),
                        end: DrainEnd::Quiet,
                    }
                },
                Action::Open {
                    conn: 2,
                    resume_handle: None
                },
            ]
        );
    }

    #[test]
    fn switch_is_forced_at_deadline_without_pause() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        r.handle(Event::SetupComplete { conn: 1 }, t);
        audio(&mut r, true, t, t + secs(50));
        assert_eq!(r.handle(Event::Tick, t + ms(49_900)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t + secs(50)),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Drain { conn: 0 },
                Action::Status(EngineStatus::Ready),
            ]
        );
        // L'ancienne parle sans arrêt : drainage limité à 8 s.
        let s = t + secs(50);
        let mut t = s;
        while t < s + secs(8) {
            r.handle(
                Event::DrainOutput {
                    conn: 0,
                    voice: true,
                },
                t,
            );
            t += ms(250);
        }
        assert_eq!(
            r.handle(Event::Tick, s + secs(8)),
            vec![
                Action::Close { conn: 0 },
                Action::EndDrain {
                    conn: 0,
                    report: RotationReport {
                        forced: true,
                        input_quiet: Duration::ZERO,
                        drain: secs(8),
                        end: DrainEnd::Timeout,
                    }
                },
            ]
        );
    }

    #[test]
    fn go_away_opens_next_and_shortens_the_deadline() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        let t = t0 + secs(300);
        assert_eq!(
            r.handle(Event::GoAway { conn: 0 }, t),
            vec![Action::Open {
                conn: 1,
                resume_handle: Some("h1".into())
            }]
        );
        // Un second goAway pendant l'ouverture n'ouvre rien de plus.
        assert_eq!(r.handle(Event::GoAway { conn: 0 }, t + secs(1)), vec![]);
        r.handle(Event::SetupComplete { conn: 1 }, t + secs(1));
        audio(&mut r, true, t, t + secs(20));
        assert_eq!(r.handle(Event::Tick, t + ms(19_900)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t + secs(20))[..2],
            [Action::RouteAudio { conn: 1 }, Action::Drain { conn: 0 }]
        );
    }

    #[test]
    fn setup_during_a_pause_switches_once_the_next_connection_answers() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        audio(&mut r, false, t, t + secs(1));
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 1 }, t + secs(1)),
            vec![]
        );
        r.handle(Event::ServerContent { conn: 1 }, t + ms(1_050));
        assert_eq!(
            r.handle(Event::AudioSent { speech: false }, t + ms(1_100)),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Drain { conn: 0 },
                Action::Status(EngineStatus::Ready),
            ]
        );
    }

    #[test]
    fn drained_connection_closing_ends_the_drain() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        audio(&mut r, false, t, t + secs(1));
        r.handle(Event::SetupComplete { conn: 1 }, t + secs(1));
        r.handle(Event::ServerContent { conn: 1 }, t + secs(1));
        r.handle(Event::AudioSent { speech: false }, t + secs(1));
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, t + secs(2)),
            vec![Action::EndDrain {
                conn: 0,
                report: RotationReport {
                    forced: false,
                    input_quiet: ms(1_000),
                    drain: secs(1),
                    end: DrainEnd::Closed,
                }
            }]
        );
    }

    #[test]
    fn active_lost_while_next_is_ready_switches_without_drain() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        audio(&mut r, true, t, t + secs(1));
        r.handle(Event::SetupComplete { conn: 1 }, t + secs(1));
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, t + secs(2)),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Status(EngineStatus::Ready),
            ]
        );
        assert_eq!(r.silence_targets().count(), 0);
    }

    #[test]
    fn unexpected_close_reopens_immediately_with_handle() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        r.handle(Event::ServerContent { conn: 0 }, t0 + secs(1));
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, t0 + secs(5)),
            vec![
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
                Action::Open {
                    conn: 1,
                    resume_handle: Some("h1".into())
                },
            ]
        );
        // Ouverture réussie : active aussitôt, sans attendre de pause.
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 1 }, t0 + secs(6)),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Status(EngineStatus::Ready)
            ]
        );
    }

    #[test]
    fn failed_attempts_back_off_and_drop_the_handle() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        r.handle(Event::ServerContent { conn: 0 }, t0);
        r.handle(Event::Closed { conn: 0 }, t0);
        // Reprise refusée : handle abandonné, nouvel essai après 1 s.
        assert_eq!(
            r.handle(
                Event::OpenFailed {
                    conn: 1,
                    http_status: Some(409)
                },
                t0
            ),
            vec![Action::Status(EngineStatus::Reconnecting { attempt: 1 })]
        );
        assert_eq!(r.handle(Event::Tick, t0 + ms(999)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
        // Échecs suivants : 2 s, 4 s… plafonné à 30 s, l'un des essais tombant
        // une minute après le premier échec.
        let mut t = t0 + secs(1);
        let mut conn = 2;
        for expected in [2, 4, 8, 16, 29, 30] {
            r.handle(Event::Closed { conn }, t);
            assert_eq!(r.handle(Event::Tick, t + secs(expected) - ms(1)), vec![]);
            t += secs(expected);
            conn += 1;
            assert_eq!(
                r.handle(Event::Tick, t),
                vec![Action::Open {
                    conn,
                    resume_handle: None
                }]
            );
        }
        // Une réponse remet le compteur à zéro.
        r.handle(Event::SetupComplete { conn }, t);
        r.handle(Event::ServerContent { conn }, t);
        r.handle(Event::Closed { conn }, t);
        r.handle(Event::Closed { conn: conn + 1 }, t);
        assert_eq!(
            r.handle(Event::Tick, t + secs(1)),
            vec![Action::Open {
                conn: conn + 2,
                resume_handle: None
            }]
        );
    }

    #[test]
    fn connections_that_give_nothing_back_off() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        // La première peut être un accident : rouverte aussitôt.
        let mut t = t0 + ms(100);
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, t)[1],
            Action::Open {
                conn: 1,
                resume_handle: None
            }
        );
        r.handle(Event::SetupComplete { conn: 1 }, t);
        // Les suivantes d'affilée : 1 s, puis 2 s, 4 s.
        for (conn, wait) in [(1, 1), (2, 2), (3, 4)] {
            t += ms(100);
            assert_eq!(
                r.handle(Event::Closed { conn }, t),
                vec![Action::Status(EngineStatus::Reconnecting {
                    attempt: conn as u32 + 1
                })]
            );
            assert_eq!(r.handle(Event::Tick, t + secs(wait) - ms(1)), vec![]);
            t += secs(wait);
            assert_eq!(
                r.handle(Event::Tick, t),
                vec![Action::Open {
                    conn: conn + 1,
                    resume_handle: None
                }]
            );
            r.handle(Event::SetupComplete { conn: conn + 1 }, t);
        }
        // Une réponse : la prochaine coupure rouvre aussitôt.
        r.handle(Event::ServerContent { conn: 4 }, t);
        assert_eq!(
            r.handle(Event::Closed { conn: 4 }, t)[1],
            Action::Open {
                conn: 5,
                resume_handle: None
            }
        );
    }

    #[test]
    fn mute_connections_wait_from_the_second_one() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(Event::AudioSent { speech: true }, t0);
        let t = t0 + secs(8);
        assert_eq!(
            r.handle(Event::Tick, t)[2..],
            [
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
                Action::Open {
                    conn: 1,
                    resume_handle: None
                },
            ]
        );
        r.handle(Event::SetupComplete { conn: 1 }, t);
        r.handle(Event::AudioSent { speech: true }, t);
        let t = t + secs(8);
        assert_eq!(
            r.handle(Event::Tick, t),
            vec![
                Action::Stalled {
                    conn: 1,
                    since: t - secs(8)
                },
                Action::Close { conn: 1 },
                Action::Status(EngineStatus::Reconnecting { attempt: 2 }),
            ]
        );
        assert_eq!(
            r.handle(Event::Tick, t + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
    }

    /// Longtemps ouverte sans rien à répondre : sa perte n'est pas un échec.
    #[test]
    fn old_silent_connection_reopens_at_once() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        assert_eq!(
            r.handle(Event::Closed { conn: 0 }, t0 + secs(60))[1],
            Action::Open {
                conn: 1,
                resume_handle: None
            }
        );
    }

    #[test]
    fn setup_that_never_completes_times_out() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(Event::ServerContent { conn: 0 }, t0);
        r.handle(Event::Closed { conn: 0 }, t0);
        let limit = ReconnectConfig::default().setup_timeout;
        assert_eq!(r.handle(Event::Tick, t0 + limit - ms(100)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t0 + limit),
            vec![
                Action::Close { conn: 1 },
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
            ]
        );
        assert_eq!(
            r.handle(Event::Tick, t0 + limit + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
    }

    #[test]
    fn failed_rotation_attempt_is_retried_while_active_keeps_working() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        // Échec de la suivante : pas de changement d'état visible.
        assert_eq!(
            r.handle(
                Event::OpenFailed {
                    conn: 1,
                    http_status: None
                },
                t
            ),
            vec![]
        );
        assert_eq!(r.active_conn(), Some(0));
        assert_eq!(
            r.handle(Event::Tick, t + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
    }

    /// L'active répond entre chaque échec de la suivante : l'attente s'allonge
    /// quand même.
    #[test]
    fn a_failing_rotation_backs_off_while_the_active_answers() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let mut t = t0 + secs(480);
        r.handle(Event::Tick, t);
        for (conn, wait) in (1..).zip([1, 2, 4, 8]) {
            let http_status = Some(429);
            r.handle(Event::OpenFailed { conn, http_status }, t);
            r.handle(Event::ServerContent { conn: 0 }, t + ms(250));
            assert_eq!(r.handle(Event::Tick, t + secs(wait) - ms(1)), vec![]);
            t += secs(wait);
            assert!(matches!(
                r.handle(Event::Tick, t)[..],
                [Action::Open { .. }]
            ));
        }
    }

    /// Rotation en échec, essais espacés, puis l'active se fige : on rouvre
    /// aussitôt, plus rien ne traduit.
    #[test]
    fn a_freeze_during_a_failing_rotation_reopens_at_once() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(Event::AudioSent { speech: true }, t0 + secs(1));
        r.handle(Event::ServerContent { conn: 0 }, t0 + secs(2));
        let mut t = t0 + secs(480);
        r.handle(Event::Tick, t);
        for (conn, wait) in (1..).zip([1, 2, 4, 8]) {
            let http_status = Some(503);
            r.handle(Event::OpenFailed { conn, http_status }, t);
            t += secs(wait);
            r.handle(Event::Tick, t);
        }
        let http_status = Some(503);
        r.handle(
            Event::OpenFailed {
                conn: 5,
                http_status,
            },
            t,
        );
        r.handle(Event::AudioSent { speech: true }, t);
        let actions = r.handle(Event::Tick, t + secs(3));
        assert!(
            matches!(
                actions[..],
                [
                    Action::Stalled { conn: 0, .. },
                    Action::Close { conn: 0 },
                    Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
                    Action::Open { conn: 6, .. },
                ]
            ),
            "{actions:?}"
        );
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 6 }, t + secs(4)),
            vec![
                Action::RouteAudio { conn: 6 },
                Action::Status(EngineStatus::Ready)
            ]
        );
    }

    #[test]
    fn watchdog_fires_when_audio_gets_no_answer() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        // Rien envoyé : pas d'alerte.
        assert_eq!(r.handle(Event::Tick, t0 + secs(20)), vec![]);

        // Audio envoyé puis réponse : pas d'alerte.
        r.handle(Event::AudioSent { speech: true }, t0 + secs(20));
        r.handle(Event::ServerContent { conn: 0 }, t0 + secs(21));
        assert_eq!(r.handle(Event::Tick, t0 + secs(30)), vec![]);

        // La connexion a déjà répondu ; silence envoyé (gel pendant une pause)
        // puis plus rien pendant 3 s : reconnexion.
        let since = t0 + secs(30);
        r.handle(Event::AudioSent { speech: false }, since);
        r.handle(Event::AudioSent { speech: true }, t0 + secs(32));
        assert_eq!(r.handle(Event::Tick, t0 + ms(32_900)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(33)),
            vec![
                Action::Stalled { conn: 0, since },
                Action::Close { conn: 0 },
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
                Action::Open {
                    conn: 1,
                    resume_handle: None
                },
            ]
        );
    }

    #[test]
    fn pause_switch_waits_for_the_next_connection_to_answer() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        audio(&mut r, true, t0, t0 + secs(1));
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        r.handle(Event::SetupComplete { conn: 1 }, t);
        // Pause d'entrée, mais la connexion 1 n'a pas encore répondu : pas de bascule.
        for i in 0..20 {
            let now = t + ms(100 * i);
            let actions = r.handle(Event::AudioSent { speech: false }, now);
            assert!(
                !actions.contains(&Action::RouteAudio { conn: 1 }),
                "bascule à {i}"
            );
            r.handle(Event::ServerContent { conn: 0 }, now);
        }
        // Premier audio de la connexion 1 : bascule à l'envoi suivant.
        r.handle(Event::ServerContent { conn: 1 }, t + secs(2));
        let actions = r.handle(Event::AudioSent { speech: false }, t + ms(2_100));
        assert!(actions.contains(&Action::RouteAudio { conn: 1 }));
    }

    #[test]
    fn watchdog_waits_longer_before_the_first_answer() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        // Connexion neuve : premier audio du serveur 3 à 4 s après l'ouverture.
        let since = t0 + secs(1);
        r.handle(Event::AudioSent { speech: true }, since);
        assert_eq!(r.handle(Event::Tick, t0 + secs(5)), vec![]);
        assert_eq!(r.handle(Event::Tick, t0 + ms(8_900)), vec![]);
        let actions = r.handle(Event::Tick, t0 + secs(9));
        assert_eq!(actions[0], Action::Stalled { conn: 0, since });
    }

    #[test]
    fn watchdog_fires_while_the_next_connection_is_opening() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        audio(&mut r, true, t0, t0 + secs(1));
        let t = t0 + secs(480);
        assert_eq!(
            r.handle(Event::Tick, t)[0],
            Action::Open {
                conn: 1,
                resume_handle: None
            }
        );
        // La connexion active se fige pendant l'ouverture de la suivante.
        r.handle(Event::AudioSent { speech: true }, t);
        assert_eq!(r.handle(Event::Tick, t + ms(2_900)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t + secs(3)),
            vec![
                Action::Stalled { conn: 0, since: t },
                Action::Close { conn: 0 },
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
            ]
        );
        // Pas de seconde ouverture : la suivante prend le relais à son setup.
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 1 }, t + secs(4)),
            vec![
                Action::RouteAudio { conn: 1 },
                Action::Status(EngineStatus::Ready)
            ]
        );
    }

    #[test]
    fn watchdog_and_setup_timeout_on_the_same_tick() {
        let t0 = Instant::now();
        let mut r = Reconnector::new(ReconnectConfig {
            watchdog: secs(10),
            ..Default::default()
        });
        r.handle(Event::Start, t0);
        r.handle(Event::SetupComplete { conn: 0 }, t0);
        audio(&mut r, true, t0, t0 + secs(1));
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        r.handle(Event::AudioSent { speech: true }, t);
        assert_eq!(
            r.handle(Event::Tick, t + secs(10)),
            vec![
                Action::Stalled { conn: 0, since: t },
                Action::Close { conn: 0 },
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
                Action::Close { conn: 1 },
                Action::Status(EngineStatus::Reconnecting { attempt: 1 }),
            ]
        );
        assert_eq!(
            r.handle(Event::Tick, t + secs(11)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
    }

    #[test]
    fn refusal_without_a_working_connection_is_fatal() {
        let t0 = Instant::now();
        let mut r = Reconnector::new(ReconnectConfig::default());
        r.handle(Event::Start, t0);
        assert_eq!(
            r.handle(Event::Refused { conn: 0 }, t0),
            vec![Action::Fatal, Action::Status(EngineStatus::Stopped)]
        );
        assert_eq!(r.handle(Event::Tick, t0 + secs(60)), vec![]);
    }

    #[test]
    fn refusal_of_the_active_connection_is_fatal() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        assert_eq!(
            r.handle(Event::Refused { conn: 0 }, t0),
            vec![Action::Fatal, Action::Status(EngineStatus::Stopped)]
        );
        assert_eq!(r.handle(Event::Tick, t0 + secs(60)), vec![]);
    }

    #[test]
    fn refused_resumption_retries_without_the_handle_then_gives_up() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        handle(&mut r, 0, "h1", t0);
        r.handle(Event::ServerContent { conn: 0 }, t0);
        r.handle(Event::Closed { conn: 0 }, t0);
        assert_eq!(
            r.handle(Event::Refused { conn: 1 }, t0),
            vec![Action::Status(EngineStatus::Reconnecting { attempt: 1 })]
        );
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
        assert_eq!(
            r.handle(Event::Refused { conn: 2 }, t0 + secs(1)),
            vec![Action::Fatal, Action::Status(EngineStatus::Stopped)]
        );
    }

    #[test]
    fn refused_rotation_keeps_the_active_connection() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        assert_eq!(r.handle(Event::Refused { conn: 1 }, t), vec![]);
        assert_eq!(r.active_conn(), Some(0));
        // Plus d'essai tant que l'active fonctionne.
        audio(&mut r, true, t, t + secs(120));
        assert_eq!(r.handle(Event::Tick, t + secs(120)), vec![]);
        // Elle se ferme : un dernier essai, refusé, arrête tout.
        r.handle(Event::Closed { conn: 0 }, t + secs(121));
        assert_eq!(
            r.handle(Event::Refused { conn: 2 }, t + secs(121)),
            vec![Action::Fatal, Action::Status(EngineStatus::Stopped)]
        );
    }

    #[test]
    fn stop_closes_everything_and_ignores_later_events() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        let t = t0 + secs(480);
        r.handle(Event::Tick, t);
        audio(&mut r, false, t, t + secs(1));
        r.handle(Event::SetupComplete { conn: 1 }, t + secs(1));
        r.handle(Event::Tick, t + secs(479));
        r.handle(Event::Tick, t + secs(481));
        assert_eq!(
            r.handle(Event::Stop, t + secs(482)),
            vec![
                Action::Close { conn: 2 },
                Action::Close { conn: 1 },
                Action::Status(EngineStatus::Stopped),
            ]
        );
        assert_eq!(r.handle(Event::Tick, t0 + secs(2_000)), vec![]);
        assert_eq!(r.handle(Event::Closed { conn: 0 }, t0), vec![]);
    }

    #[test]
    fn events_from_unknown_connections_are_ignored() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        assert_eq!(r.handle(Event::SetupComplete { conn: 42 }, t0), vec![]);
        assert_eq!(r.handle(Event::GoAway { conn: 42 }, t0), vec![]);
        assert_eq!(r.handle(Event::Closed { conn: 42 }, t0), vec![]);
        handle(&mut r, 42, "intrus", t0);
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(480)),
            vec![Action::Open {
                conn: 1,
                resume_handle: None
            }]
        );
    }
}
