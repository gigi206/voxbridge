//! Service de la dictée vu de la fenêtre : démarré, mis à jour ou arrêté
//! d'après les réglages, et ses événements gardés pour la page
//! ([`super::dictation_page`]). Le service tourne dans son propre fil (la
//! fenêtre peut être réduite).

use std::sync::Arc;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui;

use super::VoxApp;
use super::keys::{KeyStore, Seen, Trouble};
use super::shell::Page;
use crate::dictation::portal::PortalEvent;
use crate::dictation::service::{DictationService, ServiceEvent, ShortcutSink};
use crate::dictation::{DictationEvent, DictationSettings, Outcome, Update};
use crate::i18n::{stopped_unexpectedly, tr};
use crate::secrets::KeyId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Loading,
    Ready,
    Listening,
    Transcribing,
    Correcting,
    Translating,
    Unavailable,
}

/// Texte qu'une frappe n'a pas écrit en entier, gardé jusqu'à ce qu'on le ferme
/// ou qu'une autre frappe en perde.
pub(super) struct Untyped {
    pub(super) why: String,
    pub(super) text: String,
}

/// Ce que la dernière frappe a donné.
pub(super) struct Typed {
    /// Caractères écrits.
    pub(super) chars: usize,
    /// Caractères absents de la disposition du clavier, non tapés.
    pub(super) missing: Vec<char>,
}

pub(super) struct DictationUi {
    service: Option<DictationService>,
    rx: Option<mpsc::Receiver<ServiceEvent>>,
    /// Réglages et clés du moteur en marche.
    applied: Option<(DictationSettings, Keys)>,
    /// Applications ouvertes, lues quand leur liste s'ouvre.
    pub(super) open_apps: Vec<String>,
    pub(super) phase: Phase,
    /// Moteur en marche (le relais quand Gemini ne peut pas servir).
    pub(super) engine: Option<String>,
    pub(super) level: f32,
    pub(super) last: Option<Outcome>,
    pub(super) typed: Option<Typed>,
    /// Caractères du dernier texte mis dans le presse-papiers.
    pub(super) copied: Option<usize>,
    pub(super) untyped: Option<Untyped>,
    pub(super) notice: Option<String>,
    pub(super) error: Option<String>,
    /// Lanceur installé, mis à jour ou retiré : ce qu'il en est.
    pub(super) launcher_message: Option<Result<String, String>>,
    /// Le bouton d'essai est maintenu.
    pub(super) trial_down: bool,
    /// Demande d'autorisation de frappe en cours, et sa réponse.
    pub(super) authorizing: bool,
    pub(super) authorization: Option<Result<(), String>>,
    /// Développement : essai maintenu entre ces deux heures
    /// (`VOXBRIDGE_TRIAL=3:9`, en secondes après le lancement).
    dev_trial: Option<(Instant, Instant)>,
}

impl Default for DictationUi {
    fn default() -> Self {
        Self {
            service: None,
            rx: None,
            applied: None,
            open_apps: Vec::new(),
            phase: Phase::Loading,
            engine: None,
            level: 0.0,
            last: None,
            typed: None,
            copied: None,
            untyped: None,
            notice: None,
            error: None,
            launcher_message: None,
            trial_down: false,
            authorizing: false,
            authorization: None,
            dev_trial: dev_trial(),
        }
    }
}

/// `VOXBRIDGE_TRIAL=début:fin` (secondes après le lancement).
fn dev_trial() -> Option<(Instant, Instant)> {
    let value = std::env::var("VOXBRIDGE_TRIAL").ok()?;
    let (from, to) = value.split_once(':')?;
    let now = Instant::now();
    Some((super::dev::after(now, from)?, super::dev::after(now, to)?))
}

impl DictationUi {
    pub(super) fn running(&self) -> bool {
        self.service.is_some()
    }

    /// Prête à écouter (essai ou raccourci).
    pub(super) fn ready(&self) -> bool {
        self.running() && !matches!(self.phase, Phase::Loading | Phase::Unavailable)
    }

    /// Où le raccourci envoie ses appuis (service en marche).
    pub(super) fn shortcut_sink(&self) -> Option<ShortcutSink> {
        self.service.as_ref().map(DictationService::shortcut_sink)
    }

    pub(super) fn busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Loading
                | Phase::Listening
                | Phase::Transcribing
                | Phase::Correcting
                | Phase::Translating
        ) && self.running()
    }

    /// Une dictée est en cours (écoute, transcription, correction,
    /// traduction) : ses réglages ne changent pas sous elle.
    pub(super) fn dictating(&self) -> bool {
        self.busy() && self.phase != Phase::Loading
    }

    /// Le bouton d'essai, maintenu ou relâché à cette image (sans effet
    /// pendant un essai de développement).
    pub(super) fn trial_button(&mut self, down: bool) {
        if self.dev_trial.is_none() {
            self.trial(down);
        }
    }

    fn trial(&mut self, down: bool) {
        if let Some(service) = &self.service {
            if down && !self.trial_down {
                service.trial_press();
            } else if !down && self.trial_down {
                service.trial_release();
            }
        }
        self.trial_down = down && self.service.is_some();
    }

    /// Demande à GNOME l'autorisation de frappe, sans rien taper.
    pub(super) fn authorize(&mut self) {
        if self.running() && self.rx.is_none() {
            // Planté : personne ne la demanderait.
            self.authorization = Some(Err(stopped_unexpectedly().to_owned()));
        } else if let Some(service) = &self.service {
            self.authorizing = true;
            self.authorization = None;
            service.authorize();
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.service = None;
        self.rx = None;
        self.applied = None;
        self.error = None;
        self.notice = None;
        self.authorization = None;
    }

    /// Un modèle a été téléchargé ou supprimé : la dictée « indisponible » se
    /// recharge.
    pub(super) fn models_changed(&self) {
        if let Some(service) = &self.service {
            service.models_changed();
        }
    }

    /// Lit ce que le service a dit. Planté, il ne dira plus rien : ni appui ni
    /// autorisation n'aboutirait.
    fn read_events(&mut self) {
        while let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(event) => self.on_event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.phase = Phase::Unavailable;
                    self.authorizing = false;
                }
            }
        }
    }

    fn on_event(&mut self, event: ServiceEvent) {
        match event {
            ServiceEvent::Dictation(event) => match event {
                // L'ancien moteur n'écrit plus : son nom part avec lui.
                DictationEvent::Loading => {
                    self.phase = Phase::Loading;
                    self.engine = None;
                }
                DictationEvent::Ready { engine, .. } => {
                    self.phase = Phase::Ready;
                    self.engine = Some(engine);
                    self.error = None;
                }
                DictationEvent::Listening => {
                    self.phase = Phase::Listening;
                    self.level = 0.0;
                    self.error = None;
                    self.notice = None;
                }
                DictationEvent::Level(l) => self.level = l,
                DictationEvent::Transcribing => self.phase = Phase::Transcribing,
                DictationEvent::Correcting => self.phase = Phase::Correcting,
                DictationEvent::Translating => self.phase = Phase::Translating,
                DictationEvent::Done(outcome) => {
                    self.phase = Phase::Ready;
                    self.last = Some(outcome);
                    self.typed = None;
                    self.copied = None;
                }
                DictationEvent::Ignored => {
                    self.notice = Some(tr!("dictation.press_ignored").into());
                }
                DictationEvent::AlreadyStopped => {}
                DictationEvent::Notice(n) => self.notice = Some(n),
                // Plantée, elle repart à l'appui suivant.
                DictationEvent::Failed(e) | DictationEvent::Stopped(e) => {
                    if self.phase == Phase::Loading {
                        self.phase = Phase::Unavailable;
                    } else if self.phase != Phase::Unavailable {
                        self.phase = Phase::Ready;
                    }
                    self.error = Some(e);
                }
            },
            ServiceEvent::Portal(event) => match event {
                // Portail de la frappe : ses propres échecs seulement (les
                // raccourcis sont déclarés par `crate::shortcuts`).
                PortalEvent::ShortcutUnavailable(e) => self.error = Some(e),
                PortalEvent::ShortcutsReady(_)
                | PortalEvent::ShortcutsChanged(_)
                | PortalEvent::AssistantPressed
                | PortalEvent::PressedAgain => {}
                PortalEvent::Typed {
                    chars,
                    missing,
                    text,
                    ..
                } => {
                    if !missing.is_empty() {
                        let chars: String = missing.iter().collect();
                        let why = tr!("dictation_page.not_on_the_keyboard_not_written");
                        self.untyped = Some(Untyped { why, text });
                    }
                    self.typed = Some(Typed { chars, missing });
                    // Tapé : GNOME l'a autorisé, quoi qu'il ait dit avant.
                    if matches!(self.authorization, Some(Err(_))) {
                        self.authorization = None;
                    }
                }
                PortalEvent::TypeFailed { why, text, .. } => {
                    self.untyped = Some(Untyped { why, text });
                }
                PortalEvent::Authorization(result) => {
                    self.authorizing = false;
                    self.authorization = Some(result);
                }
                PortalEvent::Notice(n) => self.notice = Some(n),
                PortalEvent::Pressed | PortalEvent::Released => {}
            },
            ServiceEvent::Copied { chars } => self.copied = Some(chars),
            ServiceEvent::NotCopied { why, text } => {
                self.untyped = Some(Untyped { why, text });
            }
            ServiceEvent::NoBubble(e) => {
                self.notice = Some(tr!("gui_dictation.bubble"));
            }
        }
    }
}

/// Les clés que le moteur en marche a lues. Celle de Gemini changée, il
/// recharge s'il écoute avec Gemini ; celle d'un service (enregistrée, lue après un refus du
/// trousseau), il la relit seulement.
#[derive(Debug, Clone, PartialEq)]
struct Keys {
    gemini: Seen,
    services: Vec<Seen>,
    /// Compte des clés de service enregistrées ou retirées : deux clés
    /// peuvent finir pareil.
    service_changes: u64,
}

impl Keys {
    fn of(settings: &DictationSettings, keys: &KeyStore, service_changes: u64) -> Self {
        let service = |id: &str| keys.seen(&KeyId::Service(id.to_owned()));
        Self {
            gemini: keys.seen(&KeyId::Gemini),
            services: settings.key_services().into_iter().map(service).collect(),
            service_changes,
        }
    }
}

impl VoxApp {
    /// Démarre, met à jour ou arrête le service selon les réglages, puis lit
    /// ses événements (appelé à chaque image).
    pub(super) fn drain_dictation(&mut self, ctx: &egui::Context) {
        // Le bouton d'essai n'est plus tenu (page quittée au clavier, fenêtre
        // cachée) : sa page ne le relâcherait pas, le micro resterait ouvert.
        if self.dictation.trial_down && (self.page != Page::Dictation || !crate::kit::holding(ctx))
        {
            self.dictation.trial_button(false);
        }
        let wanted = self.cfg.dictation.enabled;
        let settings = self.running_dictation_settings();
        let keys = Keys::of(&settings, &self.keys, self.service_key_changes);
        let gemini = self.gemini_value();
        // La clé arrive encore (mot de passe demandé) : un moteur qui la
        // demande l'attend, plutôt que de charger un relais pour rien.
        let awaiting_key =
            settings.uses_gemini() && self.keys.trouble(&KeyId::Gemini) == Some(Trouble::Reading);
        let d = &mut self.dictation;
        match (&d.service, wanted) {
            (None, true) if awaiting_key => d.phase = Phase::Loading,
            (None, true) => {
                let (tx, rx) = mpsc::channel();
                let ctx = ctx.clone();
                d.service = Some(DictationService::spawn(
                    self.pw.clone(),
                    settings.clone(),
                    gemini,
                    tx,
                    Arc::new(move || super::wake(&ctx)),
                ));
                d.rx = Some(rx);
                d.applied = Some((settings, keys));
                d.phase = Phase::Loading;
                d.engine = None;
                d.error = None;
                d.notice = None;
            }
            (Some(_), false) => {
                // Arrêt en arrière-plan : une transcription ou une fenêtre
                // d'autorisation en cours ne fige pas la fenêtre.
                if let Some(service) = d.service.take() {
                    std::thread::spawn(move || drop(service));
                }
                d.shutdown();
                d.phase = Phase::Loading;
                d.trial_down = false;
                d.authorizing = false;
            }
            (Some(service), true) => {
                let reread = d.applied.as_ref().is_none_or(|(_, read)| *read != keys);
                if reread || d.applied.as_ref().is_none_or(|(s, _)| *s != settings) {
                    service.reconfigure(Update {
                        settings: settings.clone(),
                        key: gemini,
                        reread,
                    });
                    d.applied = Some((settings, keys));
                }
            }
            (None, false) => {}
        }
        d.read_events();
        // Développement : un essai maintenu, sans souris.
        if let Some((from, to)) = d.dev_trial {
            let now = Instant::now();
            if now >= to {
                d.trial(false);
                d.dev_trial = None;
            } else if now >= from && d.ready() {
                d.trial(true);
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Service planté : la page ne dit plus « Prêt », et la demande
    /// d'autorisation en cours prend fin. Ce qu'il a dit avant est lu.
    #[test]
    fn a_dead_service_is_not_ready() {
        let (events, rx) = mpsc::channel();
        let mut d = DictationUi {
            phase: Phase::Ready,
            authorizing: true,
            rx: Some(rx),
            ..Default::default()
        };
        d.read_events();
        assert!(d.phase == Phase::Ready && d.authorizing);
        let stopped = DictationEvent::Stopped("plantée".into());
        events.send(ServiceEvent::Dictation(stopped)).unwrap();
        drop(events);
        d.read_events();
        assert!(d.phase == Phase::Unavailable && !d.authorizing);
        assert_eq!(d.error.as_deref(), Some("plantée"));
    }

    /// Espace tenue sur le bouton d'essai : un appui à l'enfoncement, un
    /// relâchement à la fin, quoi que la fenêtre relève entre deux images. La
    /// page quittée le relâche aussi.
    #[test]
    #[ignore = "réglages vides, hors de la session"]
    fn the_trial_button_is_held_with_the_keyboard() {
        use egui::Key::{self, Space, Tab};
        let ctx = egui::Context::default();
        let mut app = crate::gui::drawing::isolated_app(&ctx);
        let (service, pressed) = DictationService::recorded();
        app.cfg.dictation.enabled = true;
        app.dictation.service = Some(service);
        app.dictation.phase = Phase::Ready;
        app.page = Page::Dictation;
        let frame = |app: &mut VoxApp, key: Option<(Key, bool)>| {
            let event = |(key, pressed)| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Default::default(),
            };
            let input = egui::RawInput {
                events: key.map(event).into_iter().collect(),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                app.drain_dictation(ui.ctx());
                if app.page == Page::Dictation {
                    app.trial_controls(ui);
                }
            });
            output.textures_delta.clear();
            pressed()
        };
        frame(&mut app, Some((Tab, true)));
        assert!(frame(&mut app, Some((Tab, false))).is_empty());
        assert_eq!(frame(&mut app, Some((Space, true))), [true]);
        for _ in 0..3 {
            assert!(frame(&mut app, None).is_empty() && app.dictation.trial_down);
        }
        assert_eq!(frame(&mut app, Some((Space, false))), [false]);
        assert_eq!(frame(&mut app, Some((Space, true))), [true]);
        app.page = Page::Reading;
        assert_eq!(frame(&mut app, None), [false]);
    }
}
