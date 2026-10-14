//! Machine d'états des connexions Gemini, sans E/S : rotation préventive ou
//! sur `goAway` (nouvelle connexion ouverte avant de fermer l'ancienne),
//! reprise de session par handle, backoff et watchdog. Le pilote réseau lui
//! transmet des [`Event`] datés et exécute les [`Action`] renvoyées.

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
        handle: String,
    },
    GoAway {
        conn: ConnId,
    },
    /// Message `serverContent` reçu (preuve que la session vit).
    ServerContent {
        conn: ConnId,
    },
    /// Bloc audio envoyé ; `speech` = il contenait de la voix.
    AudioSent {
        speech: bool,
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
    /// Horloge du pilote (rotation, watchdog, nouvelle tentative).
    Tick,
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
    /// Envoyer désormais l'audio sur cette connexion.
    RouteAudio {
        conn: ConnId,
    },
    Status(EngineStatus),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReconnectConfig {
    /// Rotation préventive (le serveur coupe vers 10 min).
    pub rotate_after: Duration,
    /// Délai sans `serverContent` malgré de la voix envoyée avant de reconnecter.
    pub watchdog: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
}

impl Default for ReconnectConfig {
    fn default() -> Self {
        Self {
            rotate_after: Duration::from_secs(9 * 60),
            watchdog: Duration::from_secs(8),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Conn {
    id: ConnId,
    opened_at: Instant,
}

pub struct Reconnector {
    cfg: ReconnectConfig,
    /// Connexion qui reçoit l'audio.
    active: Option<Conn>,
    /// Connexion en cours d'ouverture (démarrage, rotation ou reprise).
    pending: Option<Conn>,
    handle: Option<String>,
    failures: u32,
    retry_at: Option<Instant>,
    /// Première voix envoyée restée sans `serverContent` depuis.
    awaiting_since: Option<Instant>,
    next_id: ConnId,
    running: bool,
}

impl Reconnector {
    pub fn new(cfg: ReconnectConfig) -> Self {
        Self {
            cfg,
            active: None,
            pending: None,
            handle: None,
            failures: 0,
            retry_at: None,
            awaiting_since: None,
            next_id: 0,
            running: false,
        }
    }

    pub fn active_conn(&self) -> Option<ConnId> {
        self.active.map(|c| c.id)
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
                for conn in [self.pending.take(), self.active.take()]
                    .into_iter()
                    .flatten()
                {
                    actions.push(Action::Close { conn: conn.id });
                }
                actions.push(Action::Status(EngineStatus::Stopped));
            }
            Event::SetupComplete { conn } if self.is_pending(conn) => {
                let new = self.pending.take().expect("is_pending");
                if let Some(old) = self.active.replace(new) {
                    actions.push(Action::Close { conn: old.id });
                }
                actions.push(Action::RouteAudio { conn });
                // Le watchdog repart de zéro sur la nouvelle connexion.
                self.awaiting_since = None;
                self.failures = 0;
                self.retry_at = None;
                actions.push(Action::Status(EngineStatus::Ready));
            }
            Event::ResumptionHandle { handle } => self.handle = Some(handle),
            Event::GoAway { conn } if self.is_active(conn) && self.pending.is_none() => {
                self.open(now, &mut actions);
            }
            Event::ServerContent { conn } if self.is_active(conn) => {
                self.awaiting_since = None;
            }
            Event::AudioSent { speech: true } if self.active.is_some() => {
                self.awaiting_since.get_or_insert(now);
            }
            Event::Closed { conn } if self.is_active(conn) => {
                self.active = None;
                if self.pending.is_none() {
                    actions.push(Action::Status(EngineStatus::Reconnecting {
                        attempt: self.failures + 1,
                    }));
                    self.open(now, &mut actions);
                }
            }
            Event::Closed { conn } | Event::OpenFailed { conn, .. } if self.is_pending(conn) => {
                self.pending = None;
                // Un handle refusé ou expiré ne doit pas bloquer les essais suivants.
                self.handle = None;
                self.failures += 1;
                self.retry_at = Some(now + self.backoff());
                if self.active.is_none() {
                    actions.push(Action::Status(EngineStatus::Reconnecting {
                        attempt: self.failures,
                    }));
                }
            }
            Event::Tick => self.tick(now, &mut actions),
            _ => {}
        }
        actions
    }

    fn tick(&mut self, now: Instant, actions: &mut Vec<Action>) {
        if self.pending.is_some() {
            return;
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
        if self
            .awaiting_since
            .is_some_and(|t| now.duration_since(t) >= self.cfg.watchdog)
        {
            actions.push(Action::Close { conn: active.id });
            self.active = None;
            self.awaiting_since = None;
            actions.push(Action::Status(EngineStatus::Reconnecting { attempt: 1 }));
            self.open(now, actions);
        } else if now.duration_since(active.opened_at) >= self.cfg.rotate_after {
            self.open(now, actions);
        }
    }

    fn backoff(&self) -> Duration {
        let exp = self.failures.saturating_sub(1).min(16);
        (self.cfg.backoff_base * 2u32.pow(exp)).min(self.cfg.backoff_max)
    }

    fn open(&mut self, now: Instant, actions: &mut Vec<Action>) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending = Some(Conn { id, opened_at: now });
        actions.push(Action::Open {
            conn: id,
            resume_handle: self.handle.clone(),
        });
    }

    fn is_active(&self, conn: ConnId) -> bool {
        self.active.is_some_and(|c| c.id == conn)
    }

    fn is_pending(&self, conn: ConnId) -> bool {
        self.pending.is_some_and(|c| c.id == conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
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

    #[test]
    fn go_away_rotates_with_resume_handle_before_closing_old() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(
            Event::ResumptionHandle {
                handle: "h1".into(),
            },
            t0,
        );
        assert_eq!(
            r.handle(Event::GoAway { conn: 0 }, t0 + secs(550)),
            vec![Action::Open {
                conn: 1,
                resume_handle: Some("h1".into())
            }]
        );
        // Un second goAway pendant l'ouverture n'ouvre rien de plus.
        assert_eq!(r.handle(Event::GoAway { conn: 0 }, t0 + secs(551)), vec![]);
        assert_eq!(
            r.active_conn(),
            Some(0),
            "l'ancienne reste active jusqu'au setup"
        );
        assert_eq!(
            r.handle(Event::SetupComplete { conn: 1 }, t0 + secs(552)),
            vec![
                Action::Close { conn: 0 },
                Action::RouteAudio { conn: 1 },
                Action::Status(EngineStatus::Ready),
            ]
        );
        assert_eq!(r.active_conn(), Some(1));
        // La fermeture de l'ancienne connexion n'est plus un incident.
        assert_eq!(r.handle(Event::Closed { conn: 0 }, t0 + secs(553)), vec![]);
    }

    #[test]
    fn preventive_rotation_after_nine_minutes() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        assert_eq!(r.handle(Event::Tick, t0 + secs(539)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(540)),
            vec![Action::Open {
                conn: 1,
                resume_handle: None
            }]
        );
    }

    #[test]
    fn unexpected_close_reopens_immediately_with_handle() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(
            Event::ResumptionHandle {
                handle: "h1".into(),
            },
            t0,
        );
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
    }

    #[test]
    fn failed_attempts_back_off_and_drop_the_handle() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(
            Event::ResumptionHandle {
                handle: "h1".into(),
            },
            t0,
        );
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
        assert_eq!(
            r.handle(Event::Tick, t0 + Duration::from_millis(999)),
            vec![]
        );
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(1)),
            vec![Action::Open {
                conn: 2,
                resume_handle: None
            }]
        );
        // Échecs suivants : 2 s, 4 s… plafonné à 30 s.
        let mut t = t0 + secs(1);
        let mut conn = 2;
        for expected in [2, 4, 8, 16, 30, 30] {
            r.handle(Event::Closed { conn }, t);
            assert_eq!(
                r.handle(Event::Tick, t + secs(expected) - Duration::from_millis(1)),
                vec![]
            );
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
        // Un succès remet le compteur à zéro.
        r.handle(Event::SetupComplete { conn }, t);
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
    fn watchdog_fires_only_when_speech_gets_no_answer() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        // Silence envoyé, aucune réponse : pas d'alerte.
        r.handle(Event::AudioSent { speech: false }, t0);
        assert_eq!(r.handle(Event::Tick, t0 + secs(20)), vec![]);

        // Voix envoyée puis réponse : pas d'alerte.
        r.handle(Event::AudioSent { speech: true }, t0 + secs(20));
        r.handle(Event::ServerContent { conn: 0 }, t0 + secs(21));
        assert_eq!(r.handle(Event::Tick, t0 + secs(30)), vec![]);

        // Voix envoyée, plus rien pendant 8 s : reconnexion.
        r.handle(Event::AudioSent { speech: true }, t0 + secs(30));
        r.handle(Event::AudioSent { speech: true }, t0 + secs(35));
        assert_eq!(r.handle(Event::Tick, t0 + secs(37)), vec![]);
        assert_eq!(
            r.handle(Event::Tick, t0 + secs(38)),
            vec![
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
    fn stop_closes_everything_and_ignores_later_events() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        r.handle(Event::GoAway { conn: 0 }, t0);
        assert_eq!(
            r.handle(Event::Stop, t0),
            vec![
                Action::Close { conn: 1 },
                Action::Close { conn: 0 },
                Action::Status(EngineStatus::Stopped),
            ]
        );
        assert_eq!(r.handle(Event::Tick, t0 + secs(600)), vec![]);
        assert_eq!(r.handle(Event::Closed { conn: 0 }, t0), vec![]);
    }

    #[test]
    fn events_from_unknown_connections_are_ignored() {
        let t0 = Instant::now();
        let mut r = ready(t0);
        assert_eq!(r.handle(Event::SetupComplete { conn: 42 }, t0), vec![]);
        assert_eq!(r.handle(Event::GoAway { conn: 42 }, t0), vec![]);
        assert_eq!(r.handle(Event::Closed { conn: 42 }, t0), vec![]);
    }
}
