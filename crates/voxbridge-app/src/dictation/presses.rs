//! Appuis de la dictée, et ce qui arrive pendant qu'elle ne peut pas
//! écouter : la reconnaissance de l'énoncé d'avant, le chargement d'un moteur.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use voxbridge_core::config::DictationTrigger;

use super::{AppProfile, DictationSettings};

/// Mains libres : un appui qui a attendu plus longtemps n'ouvre plus le micro.
/// Rien ne dit qu'il est encore voulu, et ce qui serait entendu serait tapé.
const HANDS_FREE_WAIT: Duration = Duration::from_secs(5);

/// Mains libres : un appui qui suit de si peu l'arrêt par le silence voulait
/// arrêter ; rouvrir le micro taperait ce qui n'est plus dicté.
const SAME_STOP: Duration = Duration::from_millis(500);

pub(super) enum Cmd {
    Press(Press),
    Release,
    /// Le raccourci de nouveau enfoncé, son relâchement perdu (répétition des
    /// touches coupée).
    PressAgain(Press),
    Update(Box<Update>),
    /// Un modèle a été téléchargé ou supprimé.
    ModelsChanged,
    Quit,
}

/// Réglages et clé Gemini à prendre.
pub struct Update {
    pub settings: DictationSettings,
    pub key: Option<String>,
    /// La clé d'un service a pu changer : à relire dans le trousseau, qui peut
    /// alors redemander son mot de passe.
    pub reread: bool,
}

/// Un appui.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Press {
    pub at: Instant,
    /// Son texte sera à taper.
    pub to_deliver: bool,
    /// Profil de l'application active, à la place des réglages en cours.
    pub profile: Option<Box<AppProfile>>,
}

impl Press {
    pub fn now(to_deliver: bool, profile: Option<AppProfile>) -> Self {
        Self {
            at: Instant::now(),
            to_deliver,
            profile: profile.map(Box::new),
        }
    }

    /// Mains libres : son profil le dit, sinon les réglages (`base`).
    fn hands_free(&self, base: DictationTrigger) -> bool {
        let trigger = self.profile.as_ref().map_or(base, |p| p.settings.trigger);
        trigger == DictationTrigger::HandsFree
    }
}

/// Ce qui attend que la dictée soit de nouveau libre.
#[derive(Default)]
pub(super) struct Waiting {
    /// L'appui encore tenu.
    held: Option<Press>,
    /// Un appui est passé sans être écouté.
    lost: bool,
    /// Mains libres : l'écoute s'est arrêtée d'elle-même.
    pub stopped_alone: Option<Instant>,
    /// Un appui a redemandé cet arrêt : il n'ouvre rien, à dire.
    pub same_stop: bool,
    pub update: Option<Box<Update>>,
    pub models_changed: bool,
    pub quit: bool,
}

impl Waiting {
    /// Façon de dicter d'un appui sans profil : celle des réglages qui
    /// attendent, sinon des réglages en cours.
    pub fn trigger(&self, current: DictationTrigger) -> DictationTrigger {
        self.update
            .as_ref()
            .map_or(current, |next| next.settings.trigger)
    }

    pub fn press(&mut self, press: Press, base: DictationTrigger) {
        // Mains libres : un second appui annule celui qui attendait.
        if self.held.take_if(|held| held.hands_free(base)).is_some() {
            self.lost = true;
        } else {
            self.held = Some(press);
        }
    }

    /// Relâchement ; vrai s'il est celui d'un appui en attente.
    pub fn release(&mut self) -> bool {
        let was = self.held.take().is_some();
        self.lost |= was;
        was
    }

    /// Ce qu'une commande du raccourci ou du bouton veut dire. Elle concerne
    /// l'appui qui attend, sinon celui qu'on écoute (`listening` : en mains
    /// libres ?), sinon celui qu'elle porte : chacun a sa façon de dicter. En
    /// mains libres, seuls les appuis comptent, et celui qui redemande un arrêt
    /// déjà fait ne dit rien.
    pub fn hear(
        &mut self,
        cmd: Cmd,
        listening: Option<bool>,
        base: DictationTrigger,
    ) -> Option<Cmd> {
        let current = self.held.as_ref().map(|p| p.hands_free(base)).or(listening);
        let meant = match cmd {
            Cmd::Release if current == Some(true) => None,
            Cmd::PressAgain(press) => Some(if current.unwrap_or_else(|| press.hands_free(base)) {
                Cmd::Press(press)
            } else {
                Cmd::Release
            }),
            cmd => Some(cmd),
        };
        meant.filter(|cmd| {
            let Cmd::Press(press) = cmd else { return true };
            let stopped = self.stopped_alone.take_if(|_| press.hands_free(base));
            let again = |t| press.at.saturating_duration_since(t) <= SAME_STOP;
            let same_stop = stopped.is_some_and(again);
            self.same_stop |= same_stop;
            !same_stop
        })
    }

    /// Garde ce qui n'est pas un appui.
    pub fn keep(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Update(mut next) => {
                // Une relecture demandée reste due, quels que soient les
                // réglages arrivés après elle.
                next.reread |= self.update.take().is_some_and(|before| before.reread);
                self.update = Some(next);
            }
            Cmd::ModelsChanged => self.models_changed = true,
            Cmd::Quit => self.quit = true,
            Cmd::Press(_) | Cmd::Release | Cmd::PressAgain(_) => {}
        }
    }

    /// Tout ce qui est arrivé pendant que rien n'écoutait.
    pub fn catch_up(&mut self, rx: &mpsc::Receiver<Cmd>, current: DictationTrigger) {
        for cmd in rx.try_iter() {
            let base = self.trigger(current);
            match self.hear(cmd, None, base) {
                Some(Cmd::Press(press)) => self.press(press, base),
                Some(Cmd::Release) => {
                    self.release();
                }
                Some(cmd) => self.keep(cmd),
                None => {}
            }
        }
    }

    /// La dictée est libre : l'appui à ouvrir à présent, et si un autre a été
    /// perdu.
    pub fn next(&mut self, base: DictationTrigger, now: Instant) -> (Option<Press>, bool) {
        let mut press = self.held.take();
        let gave_up = |p: &mut Press| {
            p.hands_free(base) && now.saturating_duration_since(p.at) > HANDS_FREE_WAIT
        };
        self.lost |= press.take_if(gave_up).is_some();
        (press, std::mem::take(&mut self.lost))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, Activity};
    use voxbridge_core::config::{AppConfig, Lang};

    const HOLD: DictationTrigger = DictationTrigger::Hold;
    const FREE: DictationTrigger = DictationTrigger::HandsFree;

    fn press(to_deliver: bool) -> Press {
        Press::now(to_deliver, None)
    }

    /// Profil d'application qui dicte de cette façon.
    fn profile_with(trigger: DictationTrigger) -> Option<AppProfile> {
        let cfg = AppConfig::default();
        let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
        let mut settings = DictationSettings::new(&cfg, &chain);
        settings.trigger = trigger;
        Some(AppProfile {
            name: "Mail".into(),
            apps: Vec::new(),
            settings,
        })
    }

    /// Un appui complet reçu pendant la reconnaissance est dit perdu ; un
    /// appui encore tenu attend.
    #[test]
    fn a_press_made_while_recognizing_is_not_lost_in_silence() {
        let mut waiting = Waiting::default();
        assert!(!waiting.release());
        waiting.press(press(true), HOLD);
        assert!(waiting.release());
        assert_eq!(waiting.next(HOLD, Instant::now()), (None, true));
        // Dit une fois.
        assert_eq!(waiting.next(HOLD, Instant::now()), (None, false));
        let held = press(false);
        waiting.press(held.clone(), HOLD);
        assert_eq!(
            waiting.next(HOLD, Instant::now()),
            (Some(held.clone()), false)
        );
        // Un appui complet, puis un autre encore tenu.
        waiting.press(press(true), HOLD);
        waiting.release();
        waiting.press(held.clone(), HOLD);
        assert_eq!(waiting.next(HOLD, Instant::now()), (Some(held), true));
        // Mains libres : un second appui annule celui qui attendait.
        waiting.press(press(true), FREE);
        waiting.press(press(true), FREE);
        assert_eq!(waiting.next(FREE, Instant::now()), (None, true));
    }

    /// Une lettre tapée dans « Mes mots » juste après une clé relue : les
    /// derniers réglages, et la relecture toujours due.
    #[test]
    fn a_key_to_read_again_survives_the_next_settings() {
        let update = |language: &str, reread| {
            let cfg = AppConfig::default();
            let chain = catalog::chain_of(&cfg, &Default::default(), Activity::Dictation);
            let mut settings = DictationSettings::new(&cfg, &chain);
            settings.language = Lang::new(language);
            let key = None;
            Cmd::Update(Box::new(Update {
                settings,
                key,
                reread,
            }))
        };
        let mut waiting = Waiting::default();
        waiting.keep(update("fr", true));
        waiting.keep(update("de", false));
        let kept = waiting.update.take().expect("une mise à jour");
        assert_eq!((kept.settings.language.as_str(), kept.reread), ("de", true));
        // Prise une fois.
        waiting.keep(update("de", false));
        assert!(!waiting.update.take().expect("une mise à jour").reread);
    }

    /// Appuyé pendant que le moteur se charge : la phrase entière est dite
    /// perdue, le micro ne s'ouvre pas un instant pour rien.
    #[test]
    fn a_press_made_while_loading_is_told_lost() {
        let (tx, rx) = mpsc::channel();
        let mut waiting = Waiting::default();
        tx.send(Cmd::Press(press(true))).unwrap();
        tx.send(Cmd::ModelsChanged).unwrap();
        tx.send(Cmd::Release).unwrap();
        waiting.catch_up(&rx, HOLD);
        assert_eq!(waiting.next(HOLD, Instant::now()), (None, true));
        assert!(waiting.models_changed);
        // Encore tenu : il s'ouvre, début perdu.
        tx.send(Cmd::Press(press(true))).unwrap();
        waiting.catch_up(&rx, HOLD);
        let (held, lost) = waiting.next(HOLD, Instant::now());
        assert!(held.is_some() && !lost);
    }

    /// Mains libres : le micro ne s'ouvre pas tout seul longtemps après
    /// l'appui. « Maintenir » : tant que la touche est tenue, l'appui vaut.
    #[test]
    fn an_old_hands_free_press_does_not_open_the_microphone() {
        let now = Instant::now();
        let later = now + HANDS_FREE_WAIT + Duration::from_millis(1);
        for (trigger, opens) in [(FREE, false), (HOLD, true)] {
            for (at, opens) in [(now, true), (later, opens)] {
                let mut waiting = Waiting::default();
                waiting.press(
                    Press {
                        at: now,
                        ..press(true)
                    },
                    trigger,
                );
                let (held, lost) = waiting.next(trigger, at);
                assert_eq!((held.is_some(), lost), (opens, !opens));
            }
        }
    }

    /// Un relâchement concerne l'appui qui attend : sa façon de dicter compte,
    /// pas celle de la dictée qui s'achève.
    #[test]
    fn a_waiting_press_is_read_with_its_own_trigger() {
        // La dictée qui finit est en mains libres, l'appui en attente non :
        // son relâchement l'enlève, sinon le micro resterait ouvert.
        let mut waiting = Waiting::default();
        waiting.press(press(true), HOLD);
        assert!(matches!(
            waiting.hear(Cmd::Release, Some(true), HOLD),
            Some(Cmd::Release)
        ));
        // Et l'inverse : le relâchement d'un appui mains libres ne l'enlève pas.
        let mut waiting = Waiting::default();
        waiting.press(Press::now(true, profile_with(FREE)), HOLD);
        assert!(waiting.hear(Cmd::Release, Some(false), HOLD).is_none());
        // Son second appui l'annule, même sans profil.
        waiting.press(press(true), HOLD);
        assert_eq!(waiting.next(HOLD, Instant::now()), (None, true));
    }

    /// L'appui qui suit de peu l'arrêt par le silence le demandait aussi ;
    /// plus tard, ou le suivant, il ouvre le micro.
    #[test]
    fn a_press_just_after_the_silence_stops_nothing_and_opens_nothing() {
        let stop = Instant::now();
        let at = |ms| Press {
            at: stop + Duration::from_millis(ms),
            ..press(true)
        };
        let opens = |waiting: &mut Waiting, ms| {
            let (tx, rx) = mpsc::channel();
            tx.send(Cmd::Press(at(ms))).unwrap();
            waiting.catch_up(&rx, FREE);
            let (held, lost) = waiting.next(FREE, stop + Duration::from_secs(1));
            assert!(!lost);
            held.is_some()
        };
        let stopped = || Waiting {
            stopped_alone: Some(stop),
            ..Waiting::default()
        };
        let mut waiting = stopped();
        assert!(!opens(&mut waiting, 200));
        assert!(std::mem::take(&mut waiting.same_stop));
        assert!(opens(&mut waiting, 400) && !waiting.same_stop);
        assert!(opens(&mut stopped(), 800));
        // Arrêté par un appui : le suivant ouvre, si proche soit-il.
        assert!(opens(&mut Waiting::default(), 200));
        // « Maintenir » : un appui est toujours une nouvelle phrase.
        assert!(stopped().hear(Cmd::Press(at(200)), None, HOLD).is_some());
    }

    #[test]
    fn hands_free_only_counts_presses() {
        let mut idle = Waiting::default();
        assert!(idle.hear(Cmd::Release, Some(true), HOLD).is_none());
        assert!(matches!(
            idle.hear(Cmd::Release, Some(false), FREE),
            Some(Cmd::Release)
        ));
        let again = || Cmd::PressAgain(press(true));
        assert!(matches!(
            idle.hear(again(), Some(true), HOLD),
            Some(Cmd::Press(Press {
                to_deliver: true,
                ..
            }))
        ));
        assert!(matches!(
            idle.hear(again(), Some(false), FREE),
            Some(Cmd::Release)
        ));
        assert!(matches!(
            idle.hear(Cmd::Press(press(false)), None, FREE),
            Some(Cmd::Press(Press {
                to_deliver: false,
                ..
            }))
        ));
        // Au repos, le profil de l'appui dit sa façon de dicter ; pendant une
        // écoute, c'est celle qui a commencé.
        let again = || Cmd::PressAgain(Press::now(true, profile_with(FREE)));
        assert!(matches!(
            idle.hear(again(), None, HOLD),
            Some(Cmd::Press(_))
        ));
        assert!(matches!(
            idle.hear(again(), Some(false), HOLD),
            Some(Cmd::Release)
        ));
        let again = || Cmd::PressAgain(Press::now(true, profile_with(HOLD)));
        assert!(matches!(idle.hear(again(), None, FREE), Some(Cmd::Release)));
    }
}
