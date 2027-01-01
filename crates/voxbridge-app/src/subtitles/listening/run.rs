//! Le fil d'une écoute : le son sur l'horloge de la séance, donné au moteur,
//! et ce qu'il reconnaît, donné aux abonnés.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use voxbridge_audio_pw::CaptureStats;
use voxbridge_core::config::{Lang, LocalAsr, SubtitleEngine};
use voxbridge_core::stt::SttEvent;
use voxbridge_sherpa::stt::PhraseLimits;

use super::engine::{Engine, Hearing, Relay, Trouble};
use super::owners::{Owners, Writer, shift};
use super::registry::Listenings;
use super::{Kind, Leave, Left, Notify, RATE, Recognized, Subscriber, TICK, Tap, TapEvent, Who};
use crate::guarded::{crash_of, guarded};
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
    let common = wants.iter().all(|(_, lang, _)| lang.same_language(first));
    let lang = if common {
        first.clone()
    } else {
        Lang::new(Lang::AUTO)
    };
    let limits = wants.iter().map(|w| w.2).min_by_key(|l| l.long)?;
    Some((lang, limits))
}

/// Son d'une écoute, tenu à l'heure de la séance en attendant le moteur.
struct Sound {
    pending: Vec<f32>,
    /// Dernier son reçu de la capture.
    last_input: Instant,
    /// Début du flux sur l'horloge de la séance, une fois connu.
    origin: Option<f64>,
    /// Échantillons donnés à l'écoute.
    fed: usize,
    /// Perdus par la capture, déjà remplacés par du silence.
    lost: u64,
}

impl Sound {
    fn new(now: Instant) -> Self {
        Self {
            pending: Vec::with_capacity(RATE),
            last_input: now,
            origin: None,
            fed: 0,
            lost: 0,
        }
    }

    /// Prend ce que la capture a reçu ; sa crête.
    fn read(&mut self, input: &mut rtrb::Consumer<f32>, now: Instant) -> f32 {
        let available = input.slots();
        if available == 0 {
            return 0.0;
        }
        self.last_input = now;
        let from = self.pending.len();
        if let Ok(chunk) = input.read_chunk(available) {
            self.pending.extend(chunk);
        }
        self.pending[from..]
            .iter()
            .fold(0.0, |max, sample| max.max(sample.abs()))
    }

    /// Met du silence à la place du son que la capture a jeté (`overflow`
    /// échantillons depuis le début) ; vrai la première fois.
    fn fill_lost(&mut self, overflow: u64) -> bool {
        let hole = lost_since(&mut self.lost, overflow);
        self.pending.extend(std::iter::repeat_n(0.0, hole));
        hole > 0 && hole as u64 == self.lost
    }

    /// Rattrape l'horloge de la séance (`session`, en secondes) si l'entrée
    /// est muette ; rend le début du flux, dès le premier son reçu ou une
    /// entrée muette au départ.
    fn keep_time(&mut self, session: f64, now: Instant) -> Option<f64> {
        let quiet = now - self.last_input;
        if let Some(origin) = self.origin {
            let expected = (session - origin) * RATE as f64;
            let due = silence_due(expected, self.fed + self.pending.len(), quiet);
            self.pending.extend(std::iter::repeat_n(0.0, due));
        } else if !self.pending.is_empty() || quiet >= GAP_GRACE {
            let received = self.pending.len() as f64 / RATE as f64;
            self.origin = Some((session - received).max(0.0));
        }
        self.origin
    }

    /// Donne les blocs complets à `hear` ; le reste attend le passage suivant.
    fn blocks(&mut self, mut hear: impl FnMut(&[f32])) {
        let (blocks, _) = self.pending.as_chunks::<BLOCK>();
        blocks.iter().for_each(|block| hear(block));
        let heard = blocks.len() * BLOCK;
        self.pending.drain(..heard);
        self.fed += heard;
    }

    /// Durée écoutée, en secondes.
    fn position(&self) -> f64 {
        self.fed as f64 / RATE as f64
    }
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
    /// Début du flux sur l'horloge de la séance, dès qu'il est connu : aucun
    /// texte n'est reconnu avant.
    origin: Option<f64>,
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
            origin: None,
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
        self.take_over(engine, next, fed);
        self.relayed(said);
        self.ready(engine);
        self.engine_started(engine, &mut Vec::new());
        Ok(())
    }

    /// `next` prend la place de `engine` à l'échantillon `fed`, une fois
    /// donné ce que celui-ci avait à l'écran.
    fn take_over(&mut self, engine: &mut Engine, next: Engine, fed: usize) {
        let last = std::mem::replace(engine, next).give_back();
        self.deliver(last);
        self.settle();
        self.engine_from = fed;
        self.id_base = self.next_id;
    }

    /// Donne aux abonnés ce que le moteur a rendu ; son erreur, s'il s'est
    /// arrêté.
    fn deliver(&mut self, events: Vec<SttEvent>) -> Option<String> {
        let (events, failed) = self.shifted(events);
        self.give(events);
        failed
    }

    /// Le moteur est parti sans confirmer ces phrases : leur dernier texte
    /// devient définitif, pour les pages comme pour l'assistant, qui l'attend.
    fn settle(&mut self) {
        let ended = [Writer::Conversation, Writer::Flow]
            .into_iter()
            .flat_map(|writer| self.owners.unconfirmed(writer))
            .collect();
        self.give(ended);
    }

    /// Donne ces phrases de l'écoute à ses abonnés.
    fn give(&mut self, events: Vec<SttEvent>) {
        let (text, heard) = self.route(events, self.lane.is_some());
        self.tell_heard(&heard);
        if let Some(lane) = &mut self.lane {
            let origin = self.origin.unwrap_or_default();
            lane.write(text, origin, self.links.t0.elapsed().as_secs_f64());
        }
    }

    fn tell_heard(&self, heard: &[Recognized]) {
        for (_, tap) in &self.taps {
            tap.heard(heard, self.origin.unwrap_or_default());
        }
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
        // Après un plantage, un second n'empêcherait pas de dire le premier.
        crash_of(|| self.settle());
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
    fn join(
        &mut self,
        (who, subscriber): (Who, Subscriber),
        engine: &mut Engine,
        fed: usize,
        out: &mut Vec<SttEvent>,
    ) {
        let lane = matches!(subscriber.kind, Kind::Lane(_));
        self.add(who, subscriber);
        if let Some(lane) = self.lane.as_mut().filter(|_| lane) {
            lane.joined(fed);
            if let Some(origin) = self.origin {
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
    fn leave(&mut self, who: Who, engine: &mut Engine, out: &mut Vec<SttEvent>) -> Left {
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
                self.tell_heard(&heard);
                self.owners.left(Writer::Conversation);
                self.writes(false);
                if let (Some(registry), Some(id)) = (&self.links.registry, self.links.id) {
                    registry.lane_left(id);
                }
                lane.map_or(Left::Done, |lane| Left::Lane(lane, self.origin, last))
            }
            Who::Tap(_) => {
                // Ses phrases qui attendent encore leurs voix, dont elle ne
                // saurait plus rien : leur texte est définitif pour elle.
                let ended = self.owners.unconfirmed(Writer::Flow);
                let ended: Vec<Recognized> = ended
                    .map(|event| Recognized { event, write: true })
                    .collect();
                for (_, tap) in self.taps.extract_if(.., |(w, _)| *w == who) {
                    tap.heard(&ended, self.origin.unwrap_or_default());
                }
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

    /// Écoute jusqu'au départ du dernier abonné.
    pub(super) fn run(self) {
        self.or_failed(Self::listen);
    }

    /// `listen`, son erreur ou son plantage dits aux abonnés : sans cela, la
    /// page resterait « En direct », muette.
    fn or_failed(mut self, listen: impl FnOnce(&mut Self) -> Result<(), String>) {
        if let Err(message) = guarded(|| listen(&mut self)) {
            self.fail(message);
        }
    }

    fn listen(&mut self) -> Result<(), String> {
        let mut notices = Vec::new();
        let notify = self
            .lane
            .as_deref()
            .map_or_else(|| Arc::new(|| {}) as Notify, Lane::notify);
        let marks = self.lane.as_deref().is_some_and(Lane::hears_speech);
        let first = self.hearing.first_engine(&mut notices, notify, marks);
        for message in notices {
            self.notice(message);
        }
        let (engine, relay) = first?;
        if let Some(why) = relay {
            self.relayed(why);
        }
        self.follow(engine)
    }

    /// Écoute avec `engine`, prêt, jusqu'au départ du dernier abonné.
    fn follow(&mut self, mut engine: Engine) -> Result<(), String> {
        self.ready(&engine);
        for (_, tap) in &self.taps {
            tap.send(TapEvent::Ready);
        }
        self.engine_started(&mut engine, &mut Vec::new());
        let mut sound = Sound::new(Instant::now());
        // Dernier abonné parti : réponse après la fin.
        let mut last = None;
        while !self.links.stop.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            let mut out = Vec::new();
            for joining in self.links.joins.try_iter().collect::<Vec<_>>() {
                self.join(joining, &mut engine, sound.fed, &mut out);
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
                let left = self.leave(leave.who, &mut engine, &mut out);
                let _ = leave.left.send(left);
            }
            if last.is_some() {
                break;
            }
            let now = Instant::now();
            let peak = sound.read(&mut self.links.input, now);
            let overflow = self.links.captured.overflow.load(Ordering::Relaxed);
            // Dit la première fois seulement.
            if sound.fill_lost(overflow) {
                self.notice(tr!("subtitles_listening.sound_lost_too_slow").into());
            }
            if let Some(lane) = &self.lane {
                lane.level(peak);
            }
            let Some(origin) = sound.keep_time(self.links.t0.elapsed().as_secs_f64(), now) else {
                continue;
            };
            if self.origin.replace(origin).is_none()
                && let Some(lane) = &self.lane
            {
                lane.set_origin(origin);
            }
            sound.blocks(|block| {
                let first = self.lane.as_deref().map_or(0, |l| l.marks().len());
                if let Some(lane) = &mut self.lane {
                    lane.hear(block);
                }
                let (marks, post_roll) = match self.lane.as_deref() {
                    Some(lane) => (&lane.marks()[first..], lane.post_roll()),
                    None => (&[][..], 0.0),
                };
                out.extend(engine.hear(block, marks, post_roll));
            });
            if let Some(lane) = &mut self.lane {
                lane.listen(engine.local(), self.engine_from, &mut out);
            }
            out.extend(engine.poll(sound.position()));
            // La Conversation partie (ici ou ailleurs) : ses phrases
            // inachevées passent au flux.
            let conversation = self.conversation_now();
            if self.conversation && !conversation {
                self.owners.left(Writer::Conversation);
            }
            self.conversation = conversation;
            let trouble = match self.deliver(out) {
                Some(error) => Some(Trouble::Stopped(error)),
                None => (engine.mute() && !self.relay_failed).then_some(Trouble::Silent),
            };
            if let Some(trouble) = trouble
                && let Err(error) = self.replace(&mut engine, trouble, sound.fed)
            {
                // La séance apprend les voix : relancée, elle les reconnaît.
                if let Some(lane) = &mut self.lane {
                    lane.close_voices(Some(origin));
                }
                return Err(error);
            }
        }
        self.finish(engine, sound.position());
        if let Some(left) = last {
            let _ = left.send(Left::Done);
        }
        Ok(())
    }

    /// Arrêt : dernières voix de la voie, puis derniers segments du moteur
    /// (coupés par voix), phrase traduite en cours.
    fn finish(&mut self, mut engine: Engine, position: f64) {
        // Gemini : la phrase en cours est demandée d'abord, les deux attentes
        // se recouvrent.
        engine.ask_the_end();
        if let Some(lane) = &mut self.lane {
            lane.close_voices(self.origin);
        }
        let last = match &self.lane {
            Some(lane) => lane.voices(self.engine_from, |v| engine.finish(v, position)),
            None => engine.finish(None, position),
        };
        let (mut last, failed) = self.shifted(last);
        last.extend(failed.map(SttEvent::Notice));
        let lane = self.lane.is_some();
        let (lane_text, heard) = self.route(last, lane);
        self.tell_heard(&heard);
        if let Some(lane) = self.lane.take() {
            lane.write_last(lane_text, self.links.t0.elapsed().as_secs_f64());
        }
        self.writes(false);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use voxbridge_core::sync::LockExt as _;
    use voxbridge_core::transcript::Voice;
    use voxbridge_gemini::stt::TranscribeConfig;
    use voxbridge_gemini::turns::GeminiTurns;

    use super::*;
    use crate::seance::{Access, Seance};
    use crate::subtitles::lane::tests::{fin, plain_lane, written};
    use crate::subtitles::listening::registry::Open;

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

    /// Une écoute qui plante le dit à ses abonnés.
    #[test]
    fn a_crash_is_said() {
        let (core, heard, _outside) = tapped();
        core.or_failed(|_| panic!("essai"));
        assert!(matches!(
            &heard.try_iter().collect::<Vec<_>>()[..],
            [TapEvent::Failed(e)] if e == crate::i18n::stopped_unexpectedly()
        ));
    }

    /// Phrase finie, que le moteur doit encore confirmer.
    fn unconfirmed(id: u64, text: &str, start: f64) -> SttEvent {
        SttEvent::Final {
            id,
            text: text.into(),
            start: Some(start),
            end: Some(start + 1.0),
            provisional: true,
        }
    }

    /// Phrases finies reçues par une voix : numéro, texte, provisoire, et si
    /// c'est au flux de l'écrire.
    fn ended(heard: &mpsc::Receiver<TapEvent>) -> Vec<(u64, String, bool, bool)> {
        let events = heard.try_iter().filter_map(|event| match event {
            TapEvent::Heard(texts) => Some(texts),
            _ => None,
        });
        let ended = events.flatten().filter_map(|r| match r.event {
            SttEvent::Final {
                id,
                text,
                provisional,
                ..
            } => Some((id, text, provisional, r.write)),
            _ => None,
        });
        ended.collect()
    }

    /// Le moteur s'arrête ou plante sans avoir confirmé une phrase : le texte
    /// du direct devient définitif, une fois, pour la voix et dans la séance.
    #[test]
    fn a_sentence_a_lost_engine_never_confirmed_is_definitive() {
        for crashes in [true, false] {
            for with_lane in [true, false] {
                let (mut core, heard, outside) = tapped();
                let (conversation, _said) = outside.conversation();
                if with_lane {
                    core.add(Who::Lane, conversation);
                    core.conversation = true;
                }
                core.or_failed(|core| {
                    core.deliver(vec![
                        unconfirmed(0, "Confirmé.", 0.0),
                        unconfirmed(1, "Du direct.", 2.0),
                        fin(0, "Confirmée.", 0.0),
                        partial(2),
                    ]);
                    assert!(!crashes, "essai");
                    Err("plus là".into())
                });
                let flow = !with_lane;
                assert_eq!(
                    ended(&heard),
                    [
                        (0, "Confirmé.".to_owned(), true, flow),
                        (1, "Du direct.".to_owned(), true, flow),
                        (0, "Confirmée.".to_owned(), false, flow),
                        (1, "Du direct.".to_owned(), false, flow),
                    ]
                );
                let entries = written(&outside.seance);
                let entries: Vec<_> = entries
                    .iter()
                    .map(|e| (e.text.as_str(), e.provisional))
                    .collect();
                let both = [("Confirmée.", false), ("Du direct.", false)];
                assert_eq!(entries, if with_lane { &both[..] } else { &[] });
                assert!(
                    outside
                        .seance
                        .transcript()
                        .locked()
                        .partial(Voice::Them)
                        .is_none()
                );
            }
        }
    }

    /// Un relais ne confirmera pas les phrases du moteur d'avant.
    #[test]
    fn a_relay_leaves_no_sentence_unconfirmed() {
        let (mut core, heard, _outside) = tapped();
        core.deliver(vec![unconfirmed(0, "Du direct.", 0.0)]);
        let mut current = engine(mpsc::channel().1);
        core.take_over(&mut current, engine(mpsc::channel().1), RATE);
        let given = |provisional| (0, "Du direct.".to_owned(), provisional, true);
        assert_eq!(ended(&heard), [given(true), given(false)]);
    }

    /// Une voix part avant que ses phrases soient confirmées : elle les garde,
    /// et la Conversation qui reste n'écrit pas ce qui en vient plus tard.
    #[test]
    fn a_voice_that_leaves_keeps_its_unconfirmed_sentences() {
        let (mut core, heard, outside) = tapped();
        core.deliver(vec![unconfirmed(0, "Du direct.", 0.0)]);
        let (conversation, _said) = outside.conversation();
        core.add(Who::Lane, conversation);
        core.conversation = true;
        core.deliver(vec![unconfirmed(1, "À la Conversation.", 2.0)]);
        let mut current = engine(mpsc::channel().1);
        core.leave(Who::Tap(0), &mut current, &mut Vec::new());
        assert_eq!(
            ended(&heard),
            [
                (0, "Du direct.".to_owned(), true, true),
                (1, "À la Conversation.".to_owned(), true, false),
                (0, "Du direct.".to_owned(), false, true),
            ]
        );
        core.deliver(vec![fin(0, "Trop tard.", 0.0), fin(1, "Confirmée.", 2.0)]);
        let entries = written(&outside.seance);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].text, "Confirmée.");
    }

    /// Son de l'écoute d'essai, et son numéro dans le registre.
    const SOUND: &str = "app:essai";
    const ID: u64 = 1;

    /// Ce à quoi une écoute d'essai est reliée.
    struct Outside {
        hearing: Hearing,
        capture: rtrb::Producer<f32>,
        captured: Arc<CaptureStats>,
        joins: mpsc::Sender<(Who, Subscriber)>,
        leaves: mpsc::Sender<Leave>,
        seance: Access,
    }

    impl Outside {
        /// `who` part ; la réponse de l'écoute.
        fn leave(&self, who: Who, last: bool) -> mpsc::Receiver<Left> {
            let (left, wait) = mpsc::channel();
            self.leaves.send(Leave { who, last, left }).unwrap();
            wait
        }

        /// La Conversation, prête à s'abonner ; ce qu'en reçoit sa page.
        fn conversation(&self) -> (Subscriber, mpsc::Receiver<SubtitleEvent>) {
            let (lane, said, _) = plain_lane(&self.seance, None);
            let subscriber = Subscriber {
                hearing: self.hearing.clone(),
                kind: Kind::Lane(Box::new(lane)),
            };
            (subscriber, said)
        }

        /// Le son commence.
        fn sound(&mut self) {
            for _ in 0..BLOCK {
                self.capture.push(0.1).unwrap();
            }
        }

        /// Les autres pages peuvent rejoindre l'écoute.
        fn registered(&self) -> bool {
            !self.seance.listenings().lock().open.is_empty()
        }
    }

    /// Une écoute de la séance sans moteur, et ce qu'en reçoit la voix abonnée.
    fn tapped() -> (Core, mpsc::Receiver<TapEvent>, Outside) {
        let (source, lang) = (crate::subtitles::Source::Mic(None), Lang::new("fr"));
        let limits = voxbridge_sherpa::stt::SUBTITLE_LIMITS;
        let hearing = Hearing::local(source, lang, LocalAsr::Cohere, limits);
        let (capture, input) = rtrb::RingBuffer::new(RATE);
        let (joins, joining) = mpsc::channel();
        let (leaves, leaving) = mpsc::channel();
        let seance = Seance::default().access();
        let registry = seance.listenings();
        registry.lock().open.push(Open {
            id: ID,
            running: Weak::new(),
            subscribers: 1,
            lane: false,
        });
        let captured = Arc::<CaptureStats>::default();
        let links = Links {
            input,
            captured: captured.clone(),
            // La séance dure déjà : son heure n'est pas celle du son.
            t0: seance.t0() - Duration::from_secs(10),
            stop: Arc::default(),
            joins: joining,
            leaves: leaving,
            registry: Some(registry),
            id: Some(ID),
            sound: SOUND.to_owned(),
        };
        let (tap, heard) = mpsc::channel();
        let subscriber = Subscriber {
            hearing: hearing.clone(),
            kind: Kind::Tap(Tap::new(tap)),
        };
        let core = Core::new(hearing.clone(), links, (Who::Tap(0), subscriber));
        let outside = Outside {
            hearing,
            capture,
            captured,
            joins,
            leaves,
            seance,
        };
        (core, heard, outside)
    }

    /// Un moteur qui rend ce que donne `rx` (sans tour, il n'ouvre aucune
    /// connexion).
    fn engine(rx: mpsc::Receiver<SttEvent>) -> Engine {
        let config = TranscribeConfig {
            model: String::new(),
            languages: Vec::new(),
            smart: false,
            vocabulary: Vec::new(),
        };
        let (own, _) = mpsc::channel();
        let turns = GeminiTurns::spawn(String::new(), config, own, Arc::new(|| {})).unwrap();
        Engine::Turns { turns, rx, sent: 0 }
    }

    fn partial(id: u64) -> SttEvent {
        SttEvent::Partial {
            id,
            text: "…".into(),
        }
    }

    fn next<T>(rx: &mpsc::Receiver<T>) -> T {
        rx.recv_timeout(Duration::from_secs(20))
            .expect("rien n'est venu")
    }

    /// Prochain texte donné à la voix : son numéro, son début, et si c'est au
    /// flux de l'écrire.
    fn given(heard: &mpsc::Receiver<TapEvent>) -> (Option<u64>, Option<f64>, bool) {
        let event = next(heard);
        let TapEvent::Heard(texts) = &event else {
            panic!("{event:?}");
        };
        assert_eq!(texts.len(), 1, "{texts:?}");
        let start = match texts[0].event {
            SttEvent::Final { start, .. } => start,
            _ => None,
        };
        (texts[0].event.id(), start, texts[0].write)
    }

    /// Deux pages entendent le même son, la Conversation arrivant et repartant
    /// en route : la voix reçoit tout, et chaque phrase est écrite par une
    /// seule page, aux mêmes heures.
    #[test]
    fn each_sentence_of_a_shared_listening_is_written_by_one_page() {
        let (core, heard, mut outside) = tapped();
        let (says, rx) = mpsc::channel();
        let say = |event| says.send(event).unwrap();
        let running = std::thread::spawn(move || {
            core.or_failed(|core| core.follow(engine(rx)));
        });
        assert!(matches!(next(&heard), TapEvent::Ready));
        outside.sound();
        say(partial(0));
        assert_eq!(given(&heard), (Some(0), None, true));
        let (conversation, said) = outside.conversation();
        outside.joins.send((Who::Lane, conversation)).unwrap();
        assert!(matches!(
            next(&said),
            SubtitleEvent::Ready { voice: Voice::Them, engine } if engine == "Gemini"
        ));
        let writes = || outside.seance.listenings().conversation_hears(SOUND);
        say(fin(0, "Commencée avant elle.", 0.0));
        assert!(matches!(given(&heard), (Some(0), Some(_), true)));
        assert!(writes());
        say(fin(1, "À elle.", 2.0));
        let (id, start, flow) = given(&heard);
        assert_eq!((id, flow), (Some(1), false));
        say(partial(2));
        assert_eq!(given(&heard), (Some(2), None, false));
        let Left::Lane(lane, origin, last) = next(&outside.leave(Who::Lane, false)) else {
            panic!("la voie n'est pas rendue");
        };
        lane.close(origin, last, 5.0);
        assert!(!writes());
        let entries = written(&outside.seance);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(
            (entries[0].text.as_str(), entries[0].start),
            ("À elle.", start)
        );
        say(fin(2, "Laissée au flux.", 4.0));
        assert!(matches!(given(&heard), (Some(2), Some(_), true)));
        // Le dernier part : ce que le moteur rend en finissant est donné.
        let left = outside.leave(Who::Tap(0), true);
        say(fin(3, "Dite à la fin.", 6.0));
        drop(says);
        assert!(matches!(next(&left), Left::Done));
        assert!(matches!(given(&heard), (Some(3), Some(_), true)));
        running.join().unwrap();
        assert_eq!(written(&outside.seance).len(), 1);
    }

    /// La Conversation part d'ici quand une autre écoute écrit déjà ce son : le
    /// flux écrit la phrase qu'elle laisse.
    #[test]
    fn a_sentence_left_for_another_listening_is_not_lost() {
        let (mut core, heard, mut outside) = tapped();
        let (conversation, _said) = outside.conversation();
        core.add(Who::Lane, conversation);
        let (says, rx) = mpsc::channel();
        let running = std::thread::spawn(move || {
            core.or_failed(|core| core.follow(engine(rx)));
        });
        assert!(matches!(next(&heard), TapEvent::Ready));
        outside.sound();
        says.send(fin(0, "Écrite ici.", 0.0)).unwrap();
        let (_, start, flow) = given(&heard);
        assert!(!flow);
        says.send(partial(1)).unwrap();
        assert_eq!(given(&heard), (Some(1), None, false));
        let elsewhere = outside.seance.listenings();
        elsewhere.conversation_writes(SOUND, true);
        next(&outside.leave(Who::Lane, false));
        assert!(elsewhere.conversation_hears(SOUND));
        says.send(fin(1, "Laissée au flux.", 2.0)).unwrap();
        assert!(matches!(given(&heard), (Some(1), Some(_), true)));
        let entries = written(&outside.seance);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_eq!(entries[0].start, start);
        outside.leave(Who::Tap(0), true);
        running.join().unwrap();
    }

    /// Connexion perdue pendant que l'arrêt attend la dernière phrase : elle
    /// manque, et la page dit pourquoi.
    #[test]
    fn what_goes_wrong_during_the_stop_is_said() {
        let (mut core, _heard, outside) = tapped();
        let (conversation, said) = outside.conversation();
        core.add(Who::Lane, conversation);
        core.conversation = true;
        let (says, rx) = mpsc::channel();
        for event in [
            SttEvent::Notice("connexion perdue".into()),
            // Son début, déjà reçu : la fin manque.
            fin(1, "Il faudrait", 0.0),
            SttEvent::Failed("refusé".into()),
        ] {
            says.send(event).unwrap();
        }
        drop(says);
        core.finish(engine(rx), 1.0);
        let said: Vec<String> = said
            .try_iter()
            .filter_map(|event| match event {
                SubtitleEvent::Late { message, .. } => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(said, ["connexion perdue", "refusé"]);
    }

    /// Le moteur s'arrête et personne ne le relaie : chacun le sait. Le son
    /// perdu avant est dit une fois.
    #[test]
    fn a_stopped_engine_nobody_relays_ends_the_listening() {
        let (mut core, heard, outside) = tapped();
        let (conversation, said) = outside.conversation();
        core.add(Who::Lane, conversation);
        outside.captured.overflow.store(800, Ordering::Relaxed);
        let (says, rx) = mpsc::channel();
        let running = std::thread::spawn(move || {
            core.or_failed(|core| core.follow(engine(rx)));
        });
        assert!(matches!(next(&heard), TapEvent::Ready));
        assert_eq!(given(&heard), (None, None, false), "son perdu");
        says.send(SttEvent::Failed("plus là".into())).unwrap();
        assert!(matches!(next(&heard), TapEvent::Failed(why) if why == "plus là"));
        running.join().unwrap();
        assert!(heard.try_recv().is_err(), "dit une fois");
        let said: Vec<_> = said.try_iter().collect();
        assert!(
            matches!(&said[..], [
                SubtitleEvent::Ready { .. },
                SubtitleEvent::Notice { .. },
                SubtitleEvent::Failed { message, .. },
            ] if message == "plus là"),
            "{said:?}"
        );
        assert!(!outside.registered());
        assert!(!outside.seance.listenings().conversation_hears(SOUND));
    }

    /// Le moteur s'arrête pour de bon après une parole : la séance a appris la
    /// voix, et la reconnaîtra au prochain « Démarrer ».
    #[test]
    #[ignore = "modèles Silero, Sortformer et TitaNet, voix siwis"]
    fn a_failure_does_not_lose_the_voices() {
        use voxbridge_core::config::SpeakerEngine;
        use voxbridge_sherpa::asr::AsrModel;
        use voxbridge_sherpa::speakers::VoicePrint;

        use crate::local_voice::siwis_says;
        use crate::subtitles::lane::LaneSetup;

        for model in [AsrModel::Silero, AsrModel::Diarizer, AsrModel::Speakers] {
            model.local_dir().expect("modèle absent");
        }
        let [spoken] = siwis_says([
            "Bonjour à toutes et à tous, nous allons commencer la réunion de ce matin. \
             Le premier point concerne le calendrier des travaux de la gare, \
             et le second les horaires d'ouverture de la bibliothèque.",
        ]);

        let (mut core, heard, mut outside) = tapped();
        let (events, _said) = mpsc::channel();
        let lane = Lane::new(LaneSetup {
            voice: Voice::Them,
            lang: Lang::new("fr"),
            writer: outside.seance.writer(Voice::Them, false),
            events,
            notify: Arc::new(|| {}),
            levels: crate::subtitles::Levels::default(),
            speakers: Some(SpeakerEngine::Precise),
            speakers_gpu: false,
            translate: None,
        });
        let conversation = Subscriber {
            hearing: outside.hearing.clone(),
            kind: Kind::Lane(Box::new(lane)),
        };
        core.add(Who::Lane, conversation);
        let (says, rx) = mpsc::channel();
        let running = std::thread::spawn(move || {
            core.or_failed(|core| core.follow(engine(rx)));
        });
        for &sample in &spoken {
            while outside.capture.push(sample).is_err() {
                std::thread::sleep(TICK);
            }
        }
        while outside.capture.slots() < RATE {
            std::thread::sleep(TICK);
        }
        says.send(SttEvent::Failed("plus là".into())).unwrap();
        while !matches!(next(&heard), TapEvent::Failed(_)) {}
        running.join().unwrap();
        let prints = VoicePrint::load(&AsrModel::Speakers.local_dir().unwrap()).unwrap();
        let print = prints.embed(&spoken).unwrap();
        let transcript = outside.seance.transcript();
        let known = transcript
            .locked()
            .voices_mut(Voice::Them)
            .recognize(&print, &[]);
        assert_eq!(known, Some(0));
    }

    /// Qui arrivait ou partait au moment de l'erreur a sa réponse aussi.
    #[test]
    fn a_failure_answers_those_who_were_joining_or_leaving() {
        let (mut core, _heard, outside) = tapped();
        let (conversation, said) = outside.conversation();
        outside.joins.send((Who::Lane, conversation)).unwrap();
        let left = outside.leave(Who::Tap(0), false);
        core.fail("plus là".into());
        assert!(matches!(next(&said), SubtitleEvent::Failed { .. }));
        assert!(matches!(next(&left), Left::Done));
        assert!(!outside.registered());
    }

    /// Google ne répond plus et personne ne le relaie : on l'attend, sans rien
    /// arrêter ni redire.
    #[test]
    fn a_silent_engine_nobody_relays_is_waited_for() {
        let (mut core, heard, _outside) = tapped();
        let mut current = engine(mpsc::channel().1);
        core.replace(&mut current, Trouble::Silent, RATE).unwrap();
        assert!(core.relay_failed);
        assert_eq!(current.name(), "Gemini");
        assert!(heard.try_recv().is_err());
    }

    /// Gemini ne répond plus au milieu d'une phrase : elle est donnée avec ses
    /// bornes avant que le relais, numéroté après elle, commence.
    #[test]
    fn a_sentence_on_screen_is_given_before_the_relay() {
        let (mut core, heard, _outside) = tapped();
        (core.id_base, core.next_id, core.engine_from) = (3, 5, 2 * RATE);
        core.origin = Some(10.0);
        let (says, rx) = mpsc::channel();
        says.send(fin(2, "Bonjour à tous", 1.0)).unwrap();
        drop(says);
        let mut current = engine(rx);
        core.take_over(&mut current, engine(mpsc::channel().1), 7 * RATE);
        assert_eq!(given(&heard), (Some(5), Some(13.0), true));
        assert!(heard.try_recv().is_err());
        assert_eq!((core.id_base, core.engine_from), (6, 7 * RATE));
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

    /// Le son attend par blocs, commence à l'heure de la séance et la suit
    /// quand l'application se tait.
    #[test]
    fn the_sound_starts_on_the_session_clock_and_follows_it() {
        let start = Instant::now();
        let mut sound = Sound::new(start);
        let (mut capture, mut input) = rtrb::RingBuffer::new(RATE);
        // Rien reçu, depuis peu : le début n'est pas encore connu.
        assert_eq!(sound.read(&mut input, start), 0.0);
        assert_eq!(sound.keep_time(5.0, start), None);
        // Un quart de seconde reçu à 5,25 s : le flux commence à 5 s.
        for _ in 0..RATE / 4 {
            capture.push(-0.5).unwrap();
        }
        assert_eq!(sound.read(&mut input, start), 0.5);
        assert_eq!(sound.keep_time(5.25, start), Some(5.0));
        let mut heard = 0;
        sound.blocks(|block| heard += block.len());
        assert_eq!(heard, 2 * BLOCK);
        assert_eq!((sound.fed, sound.pending.len()), (2 * BLOCK, BLOCK / 2));
        // Une seconde sans son : du silence, au retard de la capture près.
        let later = start + Duration::from_secs(1);
        assert_eq!(sound.keep_time(6.25, later), Some(5.0));
        let (have, due) = (sound.fed + sound.pending.len(), 1.25 - CLOCK_SLACK);
        assert!((have as f64 - due * RATE as f64).abs() <= 1.0, "{have}");
    }

    /// Le son perdu laisse sa durée de silence ; il est dit une seule fois.
    #[test]
    fn a_lost_sound_is_told_once() {
        let mut sound = Sound::new(Instant::now());
        assert!(!sound.fill_lost(0));
        assert!(sound.fill_lost(800));
        assert!(!sound.fill_lost(800));
        assert!(!sound.fill_lost(1_000));
        assert_eq!(sound.pending.len(), 1_000);
    }
}
