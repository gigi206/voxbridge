//! Outils de développement, par variables d'environnement `VOXBRIDGE_…` :
//! démarrer et arrêter seul, jouer des touches et des clics, capturer.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui;
use voxbridge_core::config::Side;

use super::VoxApp;
use crate::dev_shot::DevShot;

/// Ce que les variables d'environnement demandent.
pub(super) struct Dev {
    screenshot: Option<DevShot>,
    /// Arrêt de la conversation à cette heure (`VOXBRIDGE_AUTOSTOP`, en
    /// secondes après le lancement).
    autostop: Option<Instant>,
    /// « Demander » puis « Résumer » à ces heures (`VOXBRIDGE_ASK`,
    /// `VOXBRIDGE_RECAP`, en secondes après le lancement).
    ask: Option<Instant>,
    recap: Option<Instant>,
    /// Touches pressées à ces heures (`VOXBRIDGE_KEYS`,
    /// « 2:ArrowDown,ArrowDown;3:Enter;4:Text=flash;5:Click=640/120 ;
    /// 6:Drag=520/337/600/337;7:Scroll=600/400/-500 »),
    /// pour essayer le clavier et les clics sans outil d'injection.
    keys: Vec<(Instant, egui::Event)>,
}

impl Dev {
    pub(super) fn from_env() -> Self {
        Self {
            screenshot: DevShot::from_env("VOXBRIDGE_SCREENSHOT"),
            autostop: after_launch("VOXBRIDGE_AUTOSTOP"),
            ask: after_launch("VOXBRIDGE_ASK"),
            recap: after_launch("VOXBRIDGE_RECAP"),
            keys: keys_from_env(),
        }
    }
}

impl VoxApp {
    /// `VOXBRIDGE_AUTOSTART=outgoing|incoming|sous-titres|assistant|lancer`,
    /// plusieurs séparés par des virgules (« incoming,lancer » : l'assistant
    /// sur la traduction de l'appli). À la création de la fenêtre plutôt que
    /// dans `logic` : elle a lieu même quand la fenêtre est masquée.
    pub(super) fn dev_launch(&mut self, ctx: &egui::Context) {
        let autostart = std::env::var("VOXBRIDGE_AUTOSTART").unwrap_or_default();
        for what in autostart.split(',') {
            match what.trim() {
                "outgoing" => self.start(Side::Outgoing, ctx),
                "incoming" => self.start(Side::Incoming, ctx),
                "sous-titres" => self.start_subtitles(ctx),
                // Comme « Démarrer » : l'assistant s'il le peut.
                "assistant" => self.start_conversation(ctx),
                // Comme « Lancer » : l'assistant sur la séance en cours.
                "lancer" => self.start_assistant(),
                _ => {}
            }
        }
    }

    /// Arrêter, demander, résumer, quand leur heure est venue.
    pub(super) fn dev_due(&mut self, ctx: &egui::Context) {
        let due = |at: Option<Instant>| at.is_some_and(|t| Instant::now() >= t);
        if due(self.dev.autostop) {
            self.dev.autostop = None;
            self.subtitles.request_stop();
        }
        if due(self.dev.ask) && self.assistant.read_view(|v| v.running) {
            self.dev.ask = None;
            self.assistant.ask();
        }
        if due(self.dev.recap) {
            self.dev.recap = None;
            self.recap_ask(None, ctx);
        }
        if self.dev.ask.is_some() || self.dev.recap.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// Les touches et clics de `VOXBRIDGE_KEYS`, à leur
    /// heure, dans la fenêtre principale.
    pub(super) fn dev_input(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.dev.keys.is_empty() {
            return;
        }
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.dev.keys)
            .into_iter()
            .partition(|(t, _)| *t <= now);
        raw_input.events.extend(due.into_iter().map(|(_, e)| e));
        if let Some(next) = later.iter().map(|(t, _)| *t).min() {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
        self.dev.keys = later;
    }

    /// Fin de la capture demandée : voxbridge se ferme.
    pub(super) fn handle_screenshot(&mut self, ctx: &egui::Context) {
        if self
            .dev
            .screenshot
            .as_mut()
            .is_some_and(|shot| shot.poll(ctx))
        {
            self.dev.screenshot = None;
            self.quit.store(true, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

/// `VOXBRIDGE_SCROLL=1200` tient la page défilée de tant
/// de points (captures du bas d'une page longue ; le défilement est figé).
pub(super) fn scroll() -> Option<f32> {
    static Y: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *Y.get_or_init(|| std::env::var("VOXBRIDGE_SCROLL").ok()?.parse().ok())
}

/// `VOXBRIDGE_KEYS`, chaque touche pressée puis relâchée.
fn keys_from_env() -> Vec<(Instant, egui::Event)> {
    let Ok(spec) = std::env::var("VOXBRIDGE_KEYS") else {
        return Vec::new();
    };
    let start = Instant::now();
    let mut out = Vec::new();
    for part in spec.split(';') {
        let Some((secs, keys)) = part.split_once(':') else {
            continue;
        };
        let Some(at) = after(start, secs) else {
            continue;
        };
        for (i, token) in keys.split(',').enumerate() {
            // Une image par touche : la liste voit chacune.
            let at = at + Duration::from_millis(60 * i as u64);
            if let Some(text) = token.strip_prefix("Text=") {
                out.push((at, egui::Event::Text(text.to_owned())));
            } else if let Some((x, y)) = token
                .strip_prefix("Click=")
                .and_then(|c| c.split_once('/'))
                .and_then(|(x, y)| Some((x.parse::<f32>().ok()?, y.parse::<f32>().ok()?)))
            {
                let pos = egui::pos2(x, y);
                out.push((at, egui::Event::PointerMoved(pos)));
                // Comme une souris : on arrive, puis on clique.
                for (pressed, after) in [(true, 300), (false, 380)] {
                    out.push((
                        at + Duration::from_millis(after),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ));
                }
            } else if let Some(v) = token.strip_prefix("Drag=").and_then(|c| {
                let v: Vec<f32> = c.split('/').filter_map(|n| n.parse().ok()).collect();
                (v.len() == 4).then_some(v)
            }) {
                // Glisser de (x1, y1) à (x2, y2), en dix pas.
                let (from, to) = (egui::pos2(v[0], v[1]), egui::pos2(v[2], v[3]));
                let ms = |n: u64| at + Duration::from_millis(n);
                let button = |pos, pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                out.push((at, egui::Event::PointerMoved(from)));
                out.push((ms(300), button(from, true)));
                for step in 1..=10u8 {
                    let pos = from.lerp(to, f32::from(step) / 10.0);
                    out.push((
                        ms(300 + 40 * u64::from(step)),
                        egui::Event::PointerMoved(pos),
                    ));
                }
                out.push((ms(800), button(to, false)));
            } else if let Some(v) = token.strip_prefix("Scroll=").and_then(|c| {
                let v: Vec<f32> = c.split('/').filter_map(|n| n.parse().ok()).collect();
                (v.len() == 3).then_some(v)
            }) {
                // Molette en (x, y) : le contenu descend de `dy` points
                // (négatif : la page avance).
                out.push((at, egui::Event::PointerMoved(egui::pos2(v[0], v[1]))));
                out.push((
                    at + Duration::from_millis(200),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, v[2]),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ));
            } else if let Some(key) = egui::Key::from_name(token.trim()) {
                for pressed in [true, false] {
                    out.push((
                        at,
                        egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ));
                }
            }
        }
    }
    out
}

/// Une heure, `name` secondes après le lancement.
fn after_launch(name: &str) -> Option<Instant> {
    after(Instant::now(), &std::env::var(name).ok()?)
}

/// `secs` secondes après `start` ; rien si ce n'est pas une durée.
pub(super) fn after(start: Instant, secs: &str) -> Option<Instant> {
    let secs = Duration::try_from_secs_f64(secs.trim().parse().ok()?).ok()?;
    start.checked_add(secs)
}
