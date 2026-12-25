//! Le fil d'une écoute : le son sur l'horloge de la séance, donné au moteur,
//! et ce qu'il reconnaît, donné aux abonnés.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use voxbridge_audio_pw::CaptureStats;
use voxbridge_core::config::{Lang, LocalAsr, SubtitleEngine};
use voxbridge_core::stt::SttEvent;
use voxbridge_sherpa::stt::PhraseLimits;

use super::engine::{ENGINE_FINISH, Engine, Hearing, Relay, Trouble, last_events};
use super::owners::{Owners, Writer, shift};
use super::registry::Listenings;
use super::{
    Kind, Leave, Left, Notify, RATE, Recognized, Subscriber, TICK, Tap, TapEvent, Who, seconds,
};
use crate::i18n::tr;
use crate::listen_setup::language;
use crate::subtitles::SubtitleEvent;
use crate::subtitles::lane::Lane;

/// Bloc donné aux moteurs : 100 ms.
const BLOCK: usize = RATE / 10;
/// Entrée muette depuis ce délai : complétée par du silence.
const GAP_GRACE: Duration = Duration::from_millis(300);
/// Retard toléré du flux sur l'horloge de la séance (latence de la capture).
const CLOCK_SLACK: f64 = 0.1;
/// Silence ajouté au plus en une fois (processus gelé : retard abandonné).
const MAX_FILL: usize = RATE * 2;
/// Son ajouté avant le début détecté d'un tour envoyé à Gemini (en plus du
/// délai de détection) : mots entiers.
const TURN_PRE_ROLL: f64 = 0.75;

/// Silence à ajouter pour que le flux (`have` échantillons) rattrape
/// l'horloge de la séance (`expected`), l'entrée étant muette depuis `quiet`.
fn silence_due(expected: f64, have: usize, quiet: Duration) -> usize {
    if quiet < GAP_GRACE {
        return 0;
    }
    let target = expected - CLOCK_SLACK * RATE as f64;
    if target <= have as f64 {
        return 0;
    }
    ((target - have as f64) as usize).min(MAX_FILL)
}

/// Son que la capture a jeté faute de place depuis `seen` : il laisse un trou
/// de cette durée après ce qui a été gardé.
fn lost_since(seen: &mut u64, overflow: u64) -> usize {
    let lost = overflow.saturating_sub(*seen);
    *seen = overflow;
    lost as usize
}

/// Langue et coupe des phrases d'une écoute pour ses abonnés : leur langue
/// commune, sinon « automatique » (l'un la demande, ou ils n'entendent pas
/// la même) ; les phrases les plus courtes demandées (une voix les lit à
/// mesure). Rien sans abonné.
fn settings(wants: &[(Who, Lang, PhraseLimits)]) -> Option<(Lang, PhraseLimits)> {
    let (_, first, _) = wants.first()?;
    let common = wants
        .iter()
        .all(|(_, lang, _)| !lang.is_auto() && lang.primary() == first.primary());
    let lang = if common {
        first.clone()
    } else {
        Lang::new(Lang::AUTO)
    };
    let limits = wants.iter().map(|w| w.2).min_by_key(|l| l.long)?;
    Some((lang, limits))
}

/// Ce à quoi le fil d'une écoute est relié.
pub(super) struct Links {
    pub(super) input: rtrb::Consumer<f32>,
    /// Compteurs de sa capture.
    pub(super) captured: Arc<CaptureStats>,
    pub(super) t0: Instant,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) joins: mpsc::Receiver<(Who, Subscriber)>,
    pub(super) leaves: mpsc::Receiver<Leave>,
    /// Registre de la séance, et numéro de l'écoute s'il la partage.
    pub(super) registry: Option<Listenings>,
    pub(super) id: Option<u64>,
    /// Son entendu (`app:…`, `micro:…`).
    pub(super) sound: String,
}

/// Fil d'une écoute.
pub(super) struct Core {
    hearing: Hearing,
    links: Links,
    lane: Option<Box<Lane>>,
    taps: Vec<(Who, Tap)>,
    /// Langue et coupe demandées par chaque abonné.
    wants: Vec<(Who, Lang, PhraseLimits)>,
    /// Langue donnée au moteur.
    lang: Lang,
    /// Moteur actuel : échantillon de l'écoute où il a commencé, premier
    /// numéro de ses segments ; numéro suivant de l'écoute.
    engine_from: usize,
    id_base: u64,
    next_id: u64,
    owners: Owners,
    /// La voie écrit dans la séance (comptée dans le registre).
    writing: bool,
    /// La Conversation écrivait ce son au passage précédent.
    conversation: bool,
    /// Personne n'a pu relayer Gemini muet : pas d'autre essai.
    relay_failed: bool,
}

impl Core {
    /// Écoute de `hearing` ; `first` : son premier abonné.
    pub(super) fn new(hearing: Hearing, links: Links, first: (Who, Subscriber)) -> Self {
        let mut core = Self {
            lang: hearing.lang.clone(),
            hearing,
            links,
            lane: None,
            taps: Vec::new(),
            wants: Vec::new(),
            engine_from: 0,
            id_base: 0,
            next_id: 0,
            owners: Owners::default(),
            writing: false,
            conversation: false,
            relay_failed: false,
        };
        core.add(first.0, first.1);
        core
    }

    pub(super) fn add(&mut self, who: Who, subscriber: Subscriber) {
        let Hearing { lang, limits, .. } = subscriber.hearing;
        self.wants.push((who, lang, limits));
        match subscriber.kind {
            Kind::Lane(lane) => {
                debug_assert!(self.lane.is_none(), "deux voies dans une écoute");
                self.lane = Some(lane);
            }
            Kind::Tap(tap) => self.taps.push((who, tap)),
        }
    }

    /// Le moteur s'est arrêté, ou ne répond plus : un modèle de cet
    /// ordinateur prend la suite à l'échantillon `fed`, ses segments numérotés
    /// après les précédents. Erreur : personne ne la prend. Gemini muet que
    /// personne ne relaie est réessayé.
    fn replace(&mut self, engine: &mut Engine, trouble: Trouble, fed: usize) -> Result<(), String> {
        let before = engine.local_kind();
        let relay = self.hearing.next(before).map(|relay| match relay {
            Relay::Best => self.hearing.relay(),
            Relay::Nemotron => self.hearing.nemotron(),
        });
        let next = match (relay, &trouble) {
            (Some(Ok(next)), _) => next,
            (Some(Err(relay_error)), Trouble::Stopped(error)) => {
                return Err(tr!("subtitles_listening.backup"));
            }
            (None, Trouble::Stopped(error)) => return Err(error.clone()),
            (Some(Err(relay_error)), Trouble::Silent) => {
                self.relay_failed = true;
                let error = tr!("subtitles_listening.gemini_silent");
                self.notice(tr!("subtitles_listening.backup"));
                return Ok(());
            }
            (None, Trouble::Silent) => {
                self.relay_failed = true;
                return Ok(());
            }
        };
        let (name, rest) = (next.name(), self.hearing.untranslated());
        let said = match &trouble {
            Trouble::Silent => tr!("subtitles_listening.gemini_silent_takes_over"),
            Trouble::Stopped(error) if before.is_some() => {
                tr!("subtitles_listening.local_stopped_takes_over")
            }
            Trouble::Stopped(error) => tr!("subtitles_listening.gemini_stopped_takes_over"),
        };
        *engine = next;
        self.engine_from = fed;
        self.id_base = self.next_id;
        self.relayed(said);
        self.ready(engine);
        self.engine_started(engine, &mut Vec::new());
        Ok(())
    }

    /// Un modèle de cet ordinateur a pris la suite : pourquoi.
    fn relayed(&self, message: String) {
        if let Some(lane) = &self.lane {
            lane.send(SubtitleEvent::Relay {
                voice: lane.voice(),
                message: message.clone(),
            });
        }
        self.tell_taps(message);
    }

    /// Moteur qui écoute maintenant.
    fn ready(&self, engine: &Engine) {
        if let Some(lane) = &self.lane {
            lane.send(SubtitleEvent::Ready {
                voice: lane.voice(),
                engine: engine.name(),
            });
        }
    }

    fn notice(&self, message: String) {
        if let Some(lane) = &self.lane {
            lane.notice(message.clone());
        }
        self.tell_taps(message);
    }

    fn tell_taps(&self, message: String) {
        let notice = Recognized {
            event: SttEvent::Notice(message),
            write: false,
        };
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Heard(vec![notice.clone()]));
        }
    }

    /// Arrêt sur une erreur : les abonnés, et ceux qui arrivaient, la
    /// reçoivent ; plus personne ne rejoint l'écoute.
    fn fail(&mut self, message: String) {
        if let (Some(registry), Some(id)) = (&self.links.registry, self.links.id) {
            registry.closed(id);
        }
        for (who, subscriber) in self.links.joins.try_iter().collect::<Vec<_>>() {
            self.add(who, subscriber);
        }
        if let Some(lane) = &self.lane {
            lane.send(SubtitleEvent::Failed {
                voice: lane.voice(),
                message: message.clone(),
            });
        }
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Failed(message.clone()));
        }
        for leave in self.links.leaves.try_iter() {
            let _ = leave.left.send(Left::Done);
        }
        // Les phrases que la voie faisait traduire : écrites avant de partir.
        if let Some(lane) = self.lane.take() {
            lane.write_last(Vec::new(), self.links.t0.elapsed().as_secs_f64());
        }
        self.writes(false);
    }

    /// La voie commence ou cesse d'écrire le texte de ce son.
    fn writes(&mut self, on: bool) {
        if self.writing == on || on && self.lane.is_none() {
            return;
        }
        self.writing = on;
        if let Some(registry) = &self.links.registry {
            registry.conversation_writes(&self.links.sound, on);
        }
    }

    /// La Conversation écrit-elle ce son, ici ou dans une autre écoute ?
    fn conversation_now(&self) -> bool {
        match &self.links.registry {
            Some(registry) => registry.conversation_hears(&self.links.sound),
            None => self.writing,
        }
    }

    /// Le moteur (premier ou relais) tourne pour les abonnés : traduction de
    /// la voie, langue, coupe des phrases et par voix (ce qui attendait les
    /// voix est rendu dans `out`).
    fn engine_started(&mut self, engine: &mut Engine, out: &mut Vec<SttEvent>) {
        let local = engine.local().is_some();
        if let Some(lane) = &mut self.lane {
            lane.engine_started(local);
        }
        self.writes(true);
        let by_voice = self.lane.as_deref().is_some_and(Lane::by_voice);
        let (lang, limits) =
            settings(&self.wants).unwrap_or((self.hearing.lang.clone(), self.hearing.limits));
        let Some(pipeline) = engine.local() else {
            return;
        };
        pipeline.set_limits(limits);
        // Seule une écoute partagée (Nemotron) change de langue en marche.
        if lang != self.lang
            && self.hearing.engine == SubtitleEngine::Nemotron
            && let Ok(code) = language(LocalAsr::Nemotron, &lang)
        {
            pipeline.set_lang(&code);
            self.lang = lang;
        }
        out.extend(pipeline.set_by_voice(by_voice));
    }

    /// Un abonné arrive, le moteur tournant ; `fed` : son déjà écouté.
    #[allow(clippy::too_many_arguments)]
    fn join(
        &mut self,
        (who, subscriber): (Who, Subscriber),
        engine: &mut Engine,
        fed: usize,
        origin: Option<f64>,
        out: &mut Vec<SttEvent>,
    ) {
        let lane = matches!(subscriber.kind, Kind::Lane(_));
        self.add(who, subscriber);
        if let Some(lane) = self.lane.as_mut().filter(|_| lane) {
            lane.joined(fed);
            if let Some(origin) = origin {
                lane.set_origin(origin);
            }
            self.ready(engine);
        } else if let Some((_, tap)) = self.taps.last() {
            tap.send(TapEvent::Ready);
        }
        self.engine_started(engine, out);
    }

    /// Un abonné part, d'autres restent : ses phrases inachevées passent à
    /// l'autre page, la coupe suit ceux qui restent.
    fn leave(
        &mut self,
        who: Who,
        engine: &mut Engine,
        origin: Option<f64>,
        out: &mut Vec<SttEvent>,
    ) -> Left {
        self.wants.retain(|(w, ..)| *w != who);
        match who {
            Who::Lane => {
                let lane = self.lane.take();
                // Ce qui attendait les voix est écrit sans elles, par la voie
                // qui part ; ses phrases encore en cours passent au flux.
                let mut waiting = Vec::new();
                self.engine_started(engine, &mut waiting);
                let (waiting, _) = self.shifted(waiting);
                let (last, heard) = self.route(waiting, lane.is_some());
                if let Some(origin) = origin {
                    for (_, tap) in &self.taps {
                        tap.heard(&heard, origin);
                    }
                }
                self.owners.left(Writer::Conversation);
                self.writes(false);
                if let (Some(registry), Some(id)) = (&self.links.registry, self.links.id) {
                    registry.lane_left(id);
                }
                lane.map_or(Left::Done, |lane| Left::Lane(lane, origin, last))
            }
            Who::Tap(_) => {
                self.taps.retain(|(w, _)| *w != who);
                self.owners.left(Writer::Flow);
                self.engine_started(engine, out);
                Left::Done
            }
        }
    }

    /// Partage les phrases entre les pages : celles de la Conversation à sa
    /// voie (messages compris), toutes à la voix, chacune marquée.
    /// `lane` : une voie les reçoit.
    fn route(&mut self, events: Vec<SttEvent>, lane: bool) -> (Vec<SttEvent>, Vec<Recognized>) {
        let mut text = Vec::new();
        let mut heard = Vec::with_capacity(events.len());
        for event in events {
            let writer = self.owners.writer(&event, self.conversation);
            if writer != Some(Writer::Flow) && lane {
                text.push(event.clone());
            }
            heard.push(Recognized {
                event,
                write: writer == Some(Writer::Flow),
            });
        }
        (text, heard)
    }

    /// Identifiants et bornes du moteur ramenés à ceux de l'écoute ; son
    /// erreur, s'il s'est arrêté.
    fn shifted(&mut self, events: Vec<SttEvent>) -> (Vec<SttEvent>, Option<String>) {
        let offset = self.engine_from as f64 / RATE as f64;
        let mut failed = None;
        let events = events
            .into_iter()
            .filter_map(|event| match shift(event, self.id_base, offset) {
                SttEvent::Failed(e) => {
                    failed = Some(e);
                    None
                }
                event => {
                    if let Some(id) = event.id() {
                        self.next_id = self.next_id.max(id + 1);
                    }
                    Some(event)
                }
            })
            .collect();
        (events, failed)
    }

    pub(super) fn run(mut self) {
        let mut notices = Vec::new();
        let notify = self
            .lane
            .as_deref()
            .map_or_else(|| Arc::new(|| {}) as Notify, Lane::notify);
        let first = self.hearing.first_engine(&mut notices, notify);
        for message in notices {
            self.notice(message);
        }
        let (mut engine, relay) = match first {
            Ok(first) => first,
            Err(message) => return self.fail(message),
        };
        if let Some(why) = relay {
            self.relayed(why);
        }
        self.ready(&engine);
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Ready);
        }
        self.engine_started(&mut engine, &mut Vec::new());
        let mut last_input = Instant::now();
        let mut pending: Vec<f32> = Vec::with_capacity(RATE);
        let mut origin: Option<f64> = None;
        // Échantillons donnés à l'écoute.
        let mut fed = 0usize;
        // Perdus par la capture, déjà remplacés par du silence.
        let mut lost = 0u64;
        // Fin du dernier tour envoyé à Gemini (le suivant ne commence pas avant).
        let mut turn_end = 0usize;
        // Dernier abonné parti : réponse après la fin.
        let mut last = None;
        while !self.links.stop.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            let mut out = Vec::new();
            for joining in self.links.joins.try_iter().collect::<Vec<_>>() {
                self.join(joining, &mut engine, fed, origin, &mut out);
            }
            for leave in self.links.leaves.try_iter().collect::<Vec<_>>() {
                if leave.last {
                    // Plus rien n'est entendu ici après cet instant : une
                    // autre écoute de ce son écrit dès maintenant ce qui
                    // commence, sans attendre la fin du moteur (Cohere finit
                    // sa dernière phrase en quelques secondes).
                    self.writes(false);
                    last = Some(leave.left);
                    break;
                }
                let left = self.leave(leave.who, &mut engine, origin, &mut out);
                let _ = leave.left.send(left);
            }
            if last.is_some() {
                break;
            }
            let now = Instant::now();
            let available = self.links.input.slots();
            let mut peak = 0.0f32;
            if available > 0 {
                if let Ok(chunk) = self.links.input.read_chunk(available) {
                    let from = pending.len();
                    pending.extend(chunk);
                    peak = pending[from..].iter().fold(0.0, |m, s| m.max(s.abs()));
                }
                last_input = now;
            }
            let hole = lost_since(
                &mut lost,
                self.links.captured.overflow.load(Ordering::Relaxed),
            );
            if hole > 0 {
                // Dit la première fois seulement.
                if hole as u64 == lost {
                    self.notice(tr!("subtitles_listening.sound_lost_too_slow").into());
                }
                pending.extend(std::iter::repeat_n(0.0, hole));
            }
            if let Some(lane) = &self.lane {
                lane.level(peak);
            }
            let session = self.links.t0.elapsed().as_secs_f64();
            let at_origin = match origin {
                Some(origin) => {
                    let expected = (session - origin) * RATE as f64;
                    let due = silence_due(expected, fed + pending.len(), now - last_input);
                    pending.extend(std::iter::repeat_n(0.0, due));
                    origin
                }
                // Début du flux : premier son reçu (ou entrée muette au départ).
                None if !pending.is_empty() || now - last_input >= GAP_GRACE => {
                    let at = (session - pending.len() as f64 / RATE as f64).max(0.0);
                    if let Some(lane) = &self.lane {
                        lane.set_origin(at);
                    }
                    origin = Some(at);
                    at
                }
                None => continue,
            };
            let blocks = pending.len() / BLOCK;
            for block in pending.chunks(BLOCK).take(blocks) {
                let first = self.lane.as_deref().map_or(0, |l| l.marks().len());
                if let Some(lane) = &mut self.lane {
                    lane.hear(block);
                }
                let marks = self
                    .lane
                    .as_deref()
                    .map_or(&[][..], |l| &l.marks()[first..]);
                match &mut engine {
                    Engine::Turns(turns, _) => {
                        turns.audio(block);
                        let post_roll = self.lane.as_deref().map_or(0.0, Lane::post_roll);
                        for &(started, at) in marks {
                            if started {
                                let from = at.saturating_sub(seconds(TURN_PRE_ROLL)).max(turn_end);
                                turns.start(from);
                            } else {
                                turn_end = at + seconds(post_roll);
                                turns.end(turn_end);
                            }
                        }
                    }
                    Engine::Gemini(stt, _) => stt.audio(block),
                    Engine::Local(pipeline, _) => out.extend(pipeline.push(block)),
                    Engine::Translate(translation) => {
                        translation.audio(block);
                        for &(started, at) in marks {
                            translation.speech(started, at as f64 / RATE as f64);
                        }
                    }
                }
                fed += BLOCK;
            }
            pending.drain(..blocks * BLOCK);
            if let Some(lane) = &mut self.lane {
                lane.listen(engine.local(), self.engine_from, &mut out);
            }
            match &mut engine {
                Engine::Turns(_, rx) | Engine::Gemini(_, rx) => out.extend(rx.try_iter()),
                Engine::Translate(translation) => {
                    out.extend(translation.poll(fed as f64 / RATE as f64));
                }
                Engine::Local(..) => {}
            }
            let (out, failed) = self.shifted(out);
            // La Conversation partie (ici ou ailleurs) : ses phrases
            // inachevées passent au flux.
            let conversation = self.conversation_now();
            if self.conversation && !conversation {
                self.owners.left(Writer::Conversation);
            }
            self.conversation = conversation;
            let lane = self.lane.is_some();
            let (lane_text, heard) = self.route(out, lane);
            for (_, tap) in &self.taps {
                tap.heard(&heard, at_origin);
            }
            if let Some(lane) = &mut self.lane {
                lane.write(lane_text, at_origin, self.links.t0.elapsed().as_secs_f64());
            }
            let trouble = match failed {
                Some(error) => Some(Trouble::Stopped(error)),
                None => (engine.mute() && !self.relay_failed).then_some(Trouble::Silent),
            };
            if let Some(trouble) = trouble
                && let Err(message) = self.replace(&mut engine, trouble, fed)
            {
                return self.fail(message);
            }
        }
        self.finish(engine, origin, fed as f64 / RATE as f64);
        if let Some(left) = last {
            let _ = left.send(Left::Done);
        }
    }

    /// Arrêt : dernières voix de la voie, puis derniers segments du moteur
    /// (coupés par voix), phrase traduite en cours.
    fn finish(&mut self, mut engine: Engine, origin: Option<f64>, position: f64) {
        // Gemini : la phrase en cours est demandée d'abord, les deux attentes
        // se recouvrent.
        match &engine {
            Engine::Turns(turns, _) => turns.finish(),
            Engine::Gemini(stt, _) => stt.finish(),
            Engine::Local(..) | Engine::Translate(_) => {}
        }
        if let Some(lane) = &mut self.lane {
            lane.close_voices(origin);
        }
        let last = match &mut engine {
            Engine::Local(pipeline, _) => match &self.lane {
                Some(lane) => lane.voices(self.engine_from, |v| pipeline.finish(v)),
                None => pipeline.finish(None),
            },
            Engine::Translate(translation) => translation.finish(position, ENGINE_FINISH),
            Engine::Turns(_, rx) | Engine::Gemini(_, rx) => last_events(rx, ENGINE_FINISH),
        };
        let (last, _) = self.shifted(last);
        let lane = self.lane.is_some();
        let (lane_text, heard) = self.route(last, lane);
        if let Some(origin) = origin {
            for (_, tap) in &self.taps {
                tap.heard(&heard, origin);
            }
        }
        if let Some(lane) = self.lane.take() {
            lane.write_last(lane_text, self.links.t0.elapsed().as_secs_f64());
        }
        self.writes(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_listening_hears_every_language_asked_and_cuts_for_the_voice() {
        use voxbridge_sherpa::stt::{SUBTITLE_LIMITS, VOICE_LIMITS};
        let lane = |lang: &str| (Who::Lane, Lang::new(lang), SUBTITLE_LIMITS);
        let tap = |lang: &str| (Who::Tap(0), Lang::new(lang), VOICE_LIMITS);
        assert!(settings(&[]).is_none());
        let (lang, limits) = settings(&[lane("fr-FR")]).unwrap();
        assert_eq!(
            (lang.as_str(), limits.long),
            ("fr-FR", SUBTITLE_LIMITS.long)
        );
        // Même langue : gardée ; une voix écoute : ses phrases courtes.
        let (lang, limits) = settings(&[lane("fr-FR"), tap("fr")]).unwrap();
        assert_eq!((lang.as_str(), limits.long), ("fr-FR", VOICE_LIMITS.long));
        // Langues différentes, ou l'une automatique : détection.
        assert!(settings(&[lane("fr-FR"), tap("en")]).unwrap().0.is_auto());
        assert!(settings(&[lane("auto"), tap("fr")]).unwrap().0.is_auto());
    }

    /// Le moteur en retard : le trou garde sa durée, une seule fois.
    #[test]
    fn a_lost_sound_leaves_a_hole_of_its_length() {
        let mut seen = 0;
        assert_eq!(lost_since(&mut seen, 0), 0);
        assert_eq!(lost_since(&mut seen, 16_000), 16_000);
        assert_eq!(lost_since(&mut seen, 16_000), 0);
        assert_eq!(lost_since(&mut seen, 20_000), 4_000);
    }

    #[test]
    fn a_quiet_input_is_padded_up_to_the_session_clock() {
        let quiet = Duration::from_millis(500);
        // Flux à l'heure (latence de capture comprise) : rien.
        assert_eq!(silence_due(16_000.0, 15_000, quiet), 0);
        // Application en pause depuis 2 s : le flux rattrape l'horloge.
        assert_eq!(silence_due(48_000.0, 16_000, quiet), 30_400);
        // Entrée qui vient de se taire : on attend encore.
        assert_eq!(silence_due(48_000.0, 16_000, Duration::from_millis(100)), 0);
        // Gel de plusieurs secondes : 2 s au plus d'un coup.
        assert_eq!(silence_due(16_000.0 * 60.0, 0, quiet), MAX_FILL);
    }
}
