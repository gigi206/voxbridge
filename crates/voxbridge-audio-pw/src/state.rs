//! Ce que le fil PipeWire tient en marche, et ce que chaque événement et
//! chaque commande y change.

use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::registry::GlobalObject;
use pw::spa::utils::dict::DictRef;
use pw::spa::utils::result::AsyncSeq;
use pw::types::ObjectType;
use voxbridge_core::config::OWN_APP_NAME;
use voxbridge_core::i18n::tr;
use voxbridge_core::mix::CaptureMethod;
use voxbridge_core::playout::PlayoutConfig;

use crate::app_capture::SubtitleCapture;
use crate::defaults::Defaults;
use crate::graph::{Graph, LinkInfo, NodeInfo, PortInfo};
use crate::incoming::{self, IncomingSession, IncomingSetup, IncomingStats, Owed, REDIRECT_SINK};
use crate::mic::{self, CaptureStats, MicCapture};
use crate::speech::{self, SpeechStats};
use crate::thread::{AppCapture, AudioError, Command, Connections, Keepalive, RecordMic};
use crate::virtual_mic::{PlayoutCounters, VirtualMic};

/// Attente maximale du retour des applis redirigées avant de retirer la sortie
/// virtuelle (voir [`Closing`]).
const CLOSING_MAX: Duration = Duration::from_secs(2);

/// Délai entre le départ de la dernière appli et le retrait de la sortie
/// virtuelle : WirePlumber (`linking/mpris-pause.lua`, 0.5.13) met en pause,
/// via MPRIS, les lecteurs encore branchés sur une sortie qui disparaît, et ne
/// prend acte d'un lien retiré qu'après un aller-retour avec le serveur.
const CLOSING_GRACE: Duration = Duration::from_millis(500);

/// État de la boucle, emprunté par un seul rappel à la fois : ceux du
/// registre, des réponses du serveur, des commandes et du minuteur ne
/// s'imbriquent pas. Rien ici ne doit donc relancer la boucle (un aller-retour
/// avec le serveur se fait dans [`crate::thread`], sans emprunt).
pub(crate) struct Loop {
    graph: Graph,
    defaults: Defaults,
    /// Ceux qui attendent le micro par défaut, relu pour eux.
    asking_source: Vec<mpsc::Sender<Option<String>>>,
    /// Sens entrant.
    session: Option<IncomingSession>,
    closing: Option<Closing>,
    /// Sortie d'une appli à rendre à son prochain flux.
    owed: Vec<Owed>,
    captures: AppCaptures,
    mics: Mics,
    /// Micro virtuel du sens sortant : créé au premier départ, gardé jusqu'à
    /// la fermeture.
    virtual_mic: Option<VirtualMic>,
    /// Lecture à voix haute, indépendante des deux sens de traduction.
    speech: Option<Keepalive>,
    /// Le micro virtuel est dans le graphe.
    virtual_mic_there: Arc<AtomicBool>,
    cores: Connections,
}

/// Arrêt en cours d'une session M1 : la redirection est effacée, mais la
/// sortie virtuelle et nos flux restent en marche jusqu'à ce que WirePlumber
/// ait ramené les applis sur leur sortie (plus aucun lien n'y entre), puis
/// `CLOSING_GRACE` ; `CLOSING_MAX` au plus. Sinon WirePlumber croit l'appli
/// encore branchée sur la sortie qui disparaît et la met en pause (Firefox et
/// YouTube à chaque arrêt ou changement de mode, vu le 2026-10-15). Nos flux
/// restent aussi : ils donnent son horloge au groupe de la sortie virtuelle.
struct Closing {
    session: IncomingSession,
    wait: Wait,
    reply: mpsc::Sender<()>,
}

/// Attente du départ des applis redirigées.
struct Wait {
    since: Instant,
    /// Depuis quand plus aucun lien n'entre dans la sortie virtuelle.
    unused_since: Option<Instant>,
}

impl Wait {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            unused_since: None,
        }
    }

    /// Finie ? `in_use` : un lien entre encore dans la sortie virtuelle.
    fn over(&mut self, in_use: bool, now: Instant) -> bool {
        if in_use {
            self.unused_since = None;
        } else {
            self.unused_since.get_or_insert(now);
        }
        now - self.since >= CLOSING_MAX
            || self.unused_since.is_some_and(|t| now - t >= CLOSING_GRACE)
    }
}

/// Captures d'applications des écoutes, par numéro ; un numéro ne sert
/// qu'une fois (le nœud d'une capture arrêtée peut traîner un instant).
#[derive(Default)]
struct AppCaptures {
    next: u32,
    running: BTreeMap<u32, SubtitleCapture>,
}

/// Emplacement d'un micro capturé.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MicSlot {
    /// Voix à traduire (sens sortant).
    Outgoing,
    /// Dictée, ouverte le temps d'un appui.
    Dictation,
    /// Sous-titres, voie « Moi ».
    Subtitles,
}

impl MicSlot {
    fn node_name(self) -> &'static str {
        match self {
            MicSlot::Outgoing => "voxbridge_mic_capture",
            MicSlot::Dictation => "voxbridge_dictation_capture",
            MicSlot::Subtitles => "voxbridge_subtitle_mic",
        }
    }
}

/// Micros capturés, indépendants l'un de l'autre.
#[derive(Default)]
struct Mics {
    outgoing: Option<MicCapture>,
    dictation: Option<MicCapture>,
    subtitles: Option<MicCapture>,
    /// Captures de l'enregistrement, par numéro.
    recording: BTreeMap<u32, MicCapture>,
    /// Numéro de la prochaine.
    next_recording: u32,
}

impl Mics {
    fn slot(&mut self, slot: MicSlot) -> &mut Option<MicCapture> {
        match slot {
            MicSlot::Outgoing => &mut self.outgoing,
            MicSlot::Dictation => &mut self.dictation,
            MicSlot::Subtitles => &mut self.subtitles,
        }
    }

    fn each(&mut self) -> impl Iterator<Item = &mut MicCapture> {
        self.outgoing
            .iter_mut()
            .chain(self.dictation.iter_mut())
            .chain(self.subtitles.iter_mut())
            .chain(self.recording.values_mut())
    }
}

impl Loop {
    pub(crate) fn new(
        cores: Connections,
        defaults: Defaults,
        virtual_mic_there: Arc<AtomicBool>,
    ) -> Self {
        Self {
            graph: Graph::default(),
            defaults,
            asking_source: Vec::new(),
            session: None,
            closing: None,
            owed: Vec::new(),
            captures: AppCaptures::default(),
            mics: Mics::default(),
            virtual_mic: None,
            speech: None,
            virtual_mic_there,
            cores,
        }
    }

    /// Un objet apparaît dans le registre.
    pub(crate) fn on_global(&mut self, global: &GlobalObject<&DictRef>) {
        let Some(props) = global.props else {
            return;
        };
        let get = |k: &str| props.get(k).unwrap_or_default().to_owned();
        match global.type_ {
            ObjectType::Node => {
                let name = get("node.name");
                for capture in self.mics.each() {
                    capture.on_node_added(global.id, &name);
                }
                let node = NodeInfo {
                    id: global.id,
                    class: get("media.class"),
                    name,
                    description: get("node.description"),
                    app: get("application.name"),
                    serial: get("object.serial"),
                };
                self.graph.nodes.insert(global.id, node);
                self.defaults.node_appeared(global.id);
                self.look_for_the_virtual_mic();
            }
            ObjectType::Port => {
                if let Ok(node) = get("node.id").parse() {
                    let port = PortInfo {
                        node,
                        output: get("port.direction") == "out",
                        monitor: get("port.monitor") == "true",
                        channel: get("audio.channel"),
                    };
                    self.graph.ports.insert(global.id, port);
                }
            }
            ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                self.defaults.appeared(global);
            }
            ObjectType::Link => {
                let nodes = (
                    get("link.output.node").parse(),
                    get("link.input.node").parse(),
                );
                if let (Ok(from), Ok(to)) = nodes {
                    self.graph.links.insert(global.id, LinkInfo { from, to });
                }
                return;
            }
            _ => return,
        }
        self.sync();
    }

    /// Un objet a quitté le registre.
    pub(crate) fn on_removed(&mut self, id: u32) {
        self.graph.remove(id);
        self.defaults.removed(id);
        self.look_for_the_virtual_mic();
        // Une appli redirigée vient peut-être de quitter la sortie virtuelle.
        self.finish_closing(false);
        if let Some(session) = &mut self.session {
            session.on_removed(id);
        }
        for capture in self.captures.running.values_mut() {
            capture.on_removed(id);
        }
        // Recompte les flux de l'appli (affichage) après un départ.
        self.sync();
        for capture in self.mics.each() {
            capture.on_node_removed(id);
        }
    }

    /// Le serveur a répondu à l'aller-retour `seq`.
    pub(crate) fn on_done(&mut self, seq: AsyncSeq) {
        let Some(renewed) = self.defaults.finished(seq) else {
            return;
        };
        // WirePlumber redémarré : nos cibles posées dans la métadonnée d'avant
        // sont perdues.
        if renewed && let Some(session) = &self.session {
            session.redirect_again(&self.defaults);
        }
        self.tell_source();
        self.sync_session();
    }

    /// À intervalle régulier : délai maximal de l'arrêt différé et de la
    /// relecture, sortie d'une appli reposée par WirePlumber ou à rendre (les
    /// métadonnées changent sans passer par le registre, et parfois sans être
    /// annoncées), lien refusé à redemander, reconnexion d'un micro revenu.
    pub(crate) fn on_tick(&mut self) {
        self.finish_closing(false);
        let doubts = self.session.as_mut().is_some_and(|session| {
            let table = self.defaults.table();
            session.doubts(&self.graph, &table.targets)
        });
        if doubts {
            self.defaults.read_again();
        }
        if !self.defaults.reading() {
            self.tell_source();
        }
        self.sync();
        self.pay_owed();
        for capture in self.mics.each() {
            capture.retry_reconnect(Instant::now());
        }
    }

    /// Défait les redirections laissées par un voxbridge arrêté brutalement ;
    /// leur nombre.
    pub(crate) fn clean_stale(&self) -> usize {
        let Some(stale) = incoming::stale_redirect() else {
            return 0;
        };
        let mut nodes = self.graph.nodes.values();
        let still_there = nodes.any(|n| n.serial == stale.sink_serial);
        if still_there || !self.defaults.bound() {
            return 0;
        }
        incoming::clean_stale_redirects(&self.defaults, &stale)
    }

    /// Exécute une commande et y répond ; ce qu'elle a ouvert pour quelqu'un
    /// qui n'attend plus est refermé. `Break` : la boucle doit finir.
    pub(crate) fn on_command(&mut self, command: Command) -> ControlFlow<()> {
        match command {
            Command::ListNodes(reply) => {
                let _ = reply.send(self.graph.nodes.values().cloned().collect());
            }
            Command::DefaultSource(reply) => {
                let _ = reply.send(self.default_source());
            }
            Command::DefaultSourceNow(reply) => {
                self.asking_source.push(reply);
                self.defaults.read_again();
                if !self.defaults.reading() {
                    self.tell_source();
                }
            }
            Command::StartMic {
                slot,
                target,
                rate,
                producer,
                reply,
            } => {
                let result = self.start_mic(slot, &target, rate, producer);
                if answer(&reply, result).is_some() {
                    *self.mics.slot(slot) = None;
                }
            }
            Command::StopMic(slot, reply) => {
                *self.mics.slot(slot) = None;
                let _ = reply.send(());
            }
            Command::StartRecordMic {
                target,
                rate,
                producer,
                reply,
            } => {
                let result = self.start_record_mic(&target, rate, producer);
                if let Some(mic) = answer(&reply, result) {
                    self.mics.recording.remove(&mic.id);
                }
            }
            Command::StopRecordMic(id, reply) => {
                self.mics.recording.remove(&id);
                let _ = reply.send(());
            }
            Command::StartVirtualMic {
                consumer,
                rate,
                playout,
                reply,
            } => {
                let result = self.start_virtual_mic(consumer, rate, playout);
                if answer(&reply, result).is_some() {
                    self.mute_virtual_mic();
                }
            }
            Command::StopOutgoing(reply) => {
                self.mics.outgoing = None;
                self.mute_virtual_mic();
                let _ = reply.send(());
            }
            Command::StartIncoming {
                setup,
                engine_producer,
                translation_consumer,
                reply,
            } => {
                let result = self.start_incoming(setup, engine_producer, translation_consumer);
                if answer(&reply, result).is_some() {
                    self.stop_incoming(mpsc::channel().0);
                }
            }
            Command::StopIncoming(reply) => self.stop_incoming(reply),
            Command::StartSpeech {
                consumer,
                rate,
                output,
                input_done,
                reply,
            } => {
                let result = self.start_speech(consumer, rate, output.as_deref(), input_done);
                if answer(&reply, result).is_some() {
                    self.speech = None;
                }
            }
            Command::StopSpeech(reply) => {
                self.speech = None;
                let _ = reply.send(());
            }
            Command::StartAppCapture {
                app,
                rate,
                producer,
                reply,
            } => {
                let result = self.start_app_capture(app, rate, producer);
                if let Some(capture) = answer(&reply, result) {
                    self.captures.running.remove(&capture.id);
                }
            }
            Command::StopAppCapture(id, reply) => {
                self.captures.running.remove(&id);
                let _ = reply.send(());
            }
            Command::Quit => return ControlFlow::Break(()),
        }
        ControlFlow::Continue(())
    }

    /// Avant la fermeture : rend leur sortie aux applis. La nôtre reste, le
    /// temps que la demande arrive ; [`Self::shut_down`] la retire.
    pub(crate) fn give_back(&mut self) {
        self.stop_incoming(mpsc::channel().0);
    }

    /// Après la boucle (fermeture, connexion perdue) : défait ce qui resterait.
    pub(crate) fn shut_down(&mut self) {
        self.finish_closing(true);
        self.mics = Mics::default();
        self.captures.running.clear();
        self.virtual_mic = None;
        // Serveur perdu : aucun retrait n'est annoncé, le micro n'est plus là.
        self.virtual_mic_there.store(false, Ordering::Relaxed);
        self.speech = None;
    }

    /// Une fois l'arrêt fini : la sortie virtuelle partie, WirePlumber ne la
    /// repose plus.
    fn pay_owed(&mut self) {
        let defaults = &self.defaults;
        if self.closing.is_some() || defaults.reading() || !defaults.bound() {
            return;
        }
        let (nodes, now) = (&self.graph.nodes, Instant::now());
        self.owed.retain_mut(|o| !o.pay(defaults, nodes, now));
    }

    fn default_source(&self) -> Option<String> {
        self.defaults.table().default_source().map(str::to_owned)
    }

    /// Répond à ceux qui attendaient le micro par défaut.
    fn tell_source(&mut self) {
        let source = self.default_source();
        for reply in self.asking_source.drain(..) {
            let _ = reply.send(source.clone());
        }
    }

    fn look_for_the_virtual_mic(&self) {
        let there = self.graph.has_virtual_mic();
        self.virtual_mic_there.store(there, Ordering::Relaxed);
    }

    fn mute_virtual_mic(&self) {
        if let Some(mic) = &self.virtual_mic {
            mic.mute();
        }
    }

    /// Applique la session entrante et les captures d'applis à l'état courant
    /// du graphe.
    fn sync(&mut self) {
        self.sync_session();
        for capture in self.captures.running.values_mut() {
            capture.sync(&self.graph.nodes, &self.graph.ports);
        }
    }

    fn sync_session(&mut self) {
        // La table des cibles arrive : [`Self::on_done`] reprendra.
        if self.defaults.reading() {
            return;
        }
        if let Some(session) = &mut self.session {
            session.sync(&self.graph, &self.defaults);
        }
    }

    fn start_mic(
        &mut self,
        slot: MicSlot,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<Arc<CaptureStats>, AudioError> {
        let id = self.graph.mic_target(target)?;
        if self.mics.slot(slot).is_some() {
            return Err(AudioError::Refused(
                tr!("audio-pw_thread.a_microphone_is_already_captured").into(),
            ));
        }
        let (capture, stats) = mic::start(
            &self.cores.streams,
            slot.node_name(),
            target,
            id,
            rate,
            producer,
        )?;
        *self.mics.slot(slot) = Some(capture);
        Ok(stats)
    }

    fn start_record_mic(
        &mut self,
        target: &str,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<RecordMic, AudioError> {
        let node = self.graph.mic_target(target)?;
        let id = self.mics.next_recording;
        let name = format!("voxbridge_record_mic_{id}");
        let (capture, stats) =
            mic::start(&self.cores.streams, &name, target, node, rate, producer)?;
        self.mics.next_recording += 1;
        self.mics.recording.insert(id, capture);
        Ok(RecordMic { id, stats })
    }

    fn start_virtual_mic(
        &mut self,
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        playout: PlayoutConfig,
    ) -> Result<Arc<PlayoutCounters>, AudioError> {
        // Une seule source à la fois : le flux en cours la garde.
        if self.virtual_mic.as_ref().is_some_and(VirtualMic::is_fed) {
            return Err(AudioError::Refused(
                tr!("audio-pw_thread.the_virtual_microphone_is_already_active").into(),
            ));
        }
        // Une autre fréquence demande un autre flux.
        let mic = match self.virtual_mic.take().filter(|m| m.rate() == rate) {
            Some(mic) => mic,
            None => VirtualMic::new(&self.cores.streams, rate)?,
        };
        let counters = mic.feed(consumer, playout);
        self.virtual_mic = Some(mic);
        Ok(counters)
    }

    fn start_incoming(
        &mut self,
        setup: IncomingSetup,
        engine_producer: Option<rtrb::Producer<f32>>,
        translation_consumer: rtrb::Consumer<f32>,
    ) -> Result<Arc<IncomingStats>, AudioError> {
        // Un arrêt inachevé : sa sortie virtuelle doit partir avant la nouvelle.
        self.finish_closing(true);
        if self.session.is_some() {
            return Err(AudioError::Refused(
                tr!("audio-pw_thread.an_incoming_stream_is_already_active").into(),
            ));
        }
        // Son départ n'est peut-être pas encore annoncé : elle porte le même nom.
        self.graph.nodes.retain(|_, n| n.name != REDIRECT_SINK);
        // Une session qui ne déplace pas l'appli n'a rien à lui rendre.
        let app = setup.app.clone();
        let takes_over = setup.mode.capture_method() == CaptureMethod::NullSinkRedirect;
        let owed = self.owed.iter().find(|o| takes_over && o.app == app);
        let owed = owed.map(|o| o.target.clone());
        let (session, stats) = IncomingSession::start(
            &self.cores,
            setup,
            owed,
            engine_producer,
            translation_consumer,
        )?;
        self.session = Some(session);
        self.owed.retain(|o| !takes_over || o.app != app);
        // La sortie d'avant, à rendre à l'arrêt, se lit dans la table.
        if takes_over {
            self.defaults.read_again();
        }
        self.sync();
        Ok(stats)
    }

    fn start_speech(
        &mut self,
        consumer: rtrb::Consumer<f32>,
        rate: u32,
        output: Option<&str>,
        input_done: Arc<AtomicBool>,
    ) -> Result<Arc<SpeechStats>, AudioError> {
        // L'ancienne lecture s'arrête avant que la nouvelle ne prenne son nom.
        self.speech = None;
        let (keepalive, stats) =
            speech::start(&self.cores.streams, consumer, rate, output, input_done)?;
        self.speech = Some(keepalive);
        Ok(stats)
    }

    fn start_app_capture(
        &mut self,
        app: String,
        rate: u32,
        producer: rtrb::Producer<f32>,
    ) -> Result<AppCapture, AudioError> {
        if app == OWN_APP_NAME {
            return Err(AudioError::Refused(
                tr!("audio-pw_thread.voxbridge_doesnt_capture_itself").into(),
            ));
        }
        let id = self.captures.next;
        self.captures.next += 1;
        let (capture, stats) = SubtitleCapture::start(&self.cores, id, app, rate, producer)?;
        self.captures.running.insert(id, capture);
        self.sync();
        Ok(AppCapture { id, stats })
    }

    /// Arrêt du flux entrant : immédiat, sauf en M1 (voir [`Closing`]).
    fn stop_incoming(&mut self, reply: mpsc::Sender<()>) {
        self.finish_closing(true);
        let Some(mut session) = self.session.take() else {
            let _ = reply.send(());
            return;
        };
        session.restore(&self.defaults);
        self.owed.extend(session.owed());
        if session.redirects() {
            let wait = Wait::new(Instant::now());
            self.closing = Some(Closing {
                session,
                wait,
                reply,
            });
            // Vérifiée de nouveau à chaque retrait d'objet et par le minuteur.
            self.finish_closing(false);
        } else {
            session.stop();
            let _ = reply.send(());
        }
    }

    /// Termine l'arrêt en cours s'il peut l'être (ou de force).
    fn finish_closing(&mut self, force: bool) {
        let in_use = self.graph.redirect_sink_in_use();
        let over = |c: &mut Closing| c.wait.over(in_use, Instant::now()) || force;
        if let Some(closing) = self.closing.take_if(over) {
            closing.session.stop();
            let _ = closing.reply.send(());
        }
    }
}

/// Répond. Personne n'attend plus (délai de [`REPLY_TIMEOUT`] dépassé) : ce
/// qui vient d'être ouvert est rendu à l'appelant, pour le refermer.
fn answer<T>(
    reply: &mpsc::Sender<Result<T, AudioError>>,
    result: Result<T, AudioError>,
) -> Option<T> {
    match reply.send(result) {
        Err(mpsc::SendError(Ok(unclaimed))) => Some(unclaimed),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une réponse que plus personne n'attend est rendue pour être défaite.
    #[test]
    fn an_answer_nobody_waits_for_comes_back() {
        let (reply, response) = mpsc::channel();
        assert_eq!(answer(&reply, Ok(1)), None);
        drop(response);
        assert_eq!(answer(&reply, Ok(2)), Some(2));
        assert_eq!(answer::<u8>(&reply, Err(AudioError::Lost)), None);
    }

    /// La sortie virtuelle attend que les applis l'aient quittée depuis un
    /// moment, mais pas indéfiniment.
    #[test]
    fn the_virtual_output_waits_for_the_apps_to_leave() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut wait = Wait::new(start);
        assert!(!wait.over(true, at(100)));
        // Libre, puis reprise : l'attente repart de zéro.
        assert!(!wait.over(false, at(200)));
        assert!(!wait.over(true, at(600)));
        assert!(!wait.over(false, at(700)));
        assert!(!wait.over(false, at(1_199)));
        assert!(wait.over(false, at(1_200)));
        // Jamais quittée : 2 s au plus.
        let mut wait = Wait::new(start);
        assert!(!wait.over(true, at(1_999)));
        assert!(wait.over(true, at(2_000)));
    }
}
