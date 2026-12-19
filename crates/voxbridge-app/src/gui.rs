//! Interface graphique (eframe/egui) : une page par activité, choisie dans
//! la barre latérale.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, CornerRadius, Margin, RichText};
use voxbridge_audio_pw::{AudioError, NodeInfo, PwThread};
use voxbridge_core::config::{AppConfig, EngineKind, HibikiWeights, OnScreen, OriginalMix, Side};
use voxbridge_core::engine::{EngineEvent, EngineStatus};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::usages::{self, Sink};
use voxbridge_core::validate::{Issue, Severity, ValidationContext, validate};

use crate::captions::{Captions, ScreenSwitch};
use crate::flows::{self, FlowEvent, FlowHandle, FlowMsg, FlowStats, SharedPw};
use crate::i18n::tr;
use crate::instance;
use crate::secrets::{self, KeySource};
use crate::shortcuts::{self, ShortcutState};
use crate::tray::{self, TrayOrder};
use crate::{appearance, kit, settings, theme};

mod app_page;
mod assistant;
mod assistant_page;
mod chain;
mod conversation_page;
mod dictation;
mod dictation_page;
mod languages;
mod local_models;
mod models;
mod options;
mod reading;
mod recap;
mod shell;
mod subtitles;
mod text_models;
mod voice_page;

/// Ce qui part en ligne pendant une conversation : sous sa chaîne.
const CONVERSATION_USAGES: &[&str] = &[
    usages::SUBTITLES,
    usages::SUBTITLES_TRANSLATED,
    usages::SPEAKERS,
];
/// … pendant une dictée : sous sa chaîne.
const DICTATION_USAGES: &[&str] = &[usages::DICTATION, usages::DICTATION_FIX];
/// … et pour l'assistant : dans son panneau.
const ASSISTANT_USAGES: &[&str] = &[
    usages::RECAP,
    usages::ASSISTANT_TEXT,
    usages::ASSISTANT_ASK,
    usages::ASSISTANT_CARDS,
    usages::ASSISTANT_TRIAGE,
];

use local_models::{LocalModel, LocalModels};
use models::ModelList;
use reading::ReadingUi;
use shell::Page;
use voxbridge_core::usages::LocalPart;

const REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Réglage modifié pendant la traduction : redémarrage après ce délai sans
/// nouveau changement (on ne redémarre pas à chaque clic).
const RESTART_DEBOUNCE: Duration = Duration::from_millis(600);

const SAVE_DELAY: Duration = Duration::from_millis(800);
/// Après SIGINT/SIGTERM, délai laissé à la fenêtre pour se fermer d'elle-même.
const SIGNAL_CLOSE_GRACE: Duration = Duration::from_secs(3);
/// Tarif payant Gemini Live Translate, $ par million de jetons audio (pages
/// des modèles gemini-4-live-translate et gemini-3.5-live-translate-preview
/// d'AI Studio, vérifiées le 2026-12-18 : 0,0053 $/min en entrée, 0,0315 $/min
/// en sortie, 25 jetons par seconde de son).
const PRICE_INPUT: f64 = 3.50;
const PRICE_OUTPUT: f64 = 21.0;

pub fn run() -> Result<()> {
    let listener = match instance::claim() {
        instance::Claim::First(listener) => Some(listener),
        instance::Claim::AlreadyRunning => {
            eprintln!("voxbridge est déjà ouvert : sa fenêtre est réaffichée");
            return Ok(());
        }
        instance::Claim::Unchecked(e) => {
            eprintln!("voxbridge : instance unique non vérifiée ({e})");
            None
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("voxbridge")
            // Barre latérale de 228 points comprise : la page garde au moins
            // 600 points de large.
            .with_inner_size(window_size())
            .with_min_inner_size([900.0, 600.0])
            // Cadre dessiné par voxbridge (barre de titre façon Warp) : sous
            // GNOME/Wayland, winit sans sctk-adwaita n'a qu'un cadre de secours
            // rudimentaire. Transparence : pour les coins arrondis.
            .with_decorations(false)
            .with_transparent(true),
        // Fenêtre X11 par XWayland quand il existe : sous Wayland, une appli ne
        // peut ni cacher sa fenêtre ni la sortir de la réduction (winit 0.30 :
        // `set_visible` et `set_minimized(false)` sans effet), or la croix la
        // cache dans la barre du haut et l'icône la réaffiche.
        event_loop_builder: std::env::var_os("DISPLAY").map(|_| {
            Box::new(
                |builder: &mut winit::event_loop::EventLoopBuilder<eframe::UserEvent>| {
                    winit::platform::x11::EventLoopBuilderExtX11::with_x11(builder);
                },
            ) as eframe::EventLoopBuilderHook
        }),
        ..Default::default()
    };
    eframe::run_native(
        "voxbridge",
        options,
        Box::new(|cc| Ok(Box::new(VoxApp::new(cc, listener)?))),
    )
    .map_err(|e| anyhow::anyhow!("interface graphique : {e}"))
}

/// Flux en cours, partagés avec le gestionnaire de signaux : SIGINT/SIGTERM
/// doivent arrêter les flux même quand la fenêtre n'est plus redessinée
/// (fenêtre masquée sous Wayland, fermeture de session).
#[derive(Default)]
struct Slots {
    outgoing: Option<FlowHandle>,
    incoming: Option<FlowHandle>,
    /// Arrêts lancés hors du thread UI : à attendre avant de quitter, sinon
    /// le nettoyage (retour des applis redirigées) serait interrompu.
    stopping: Vec<JoinHandle<()>>,
}

impl Slots {
    fn get(&mut self, side: Side) -> &mut Option<FlowHandle> {
        match side {
            Side::Outgoing => &mut self.outgoing,
            Side::Incoming => &mut self.incoming,
        }
    }

    /// Arrête les flux en cours et attend la fin de tous les arrêts.
    fn stop_all(slots: &Mutex<Slots>) {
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
    slots.lock().unwrap_or_else(|e| e.into_inner())
}

/// État affiché d'un sens de traduction.
#[derive(Default)]
struct FlowUi {
    running: bool,
    stopping: bool,
    /// Réglages avec lesquels le flux tourne (voir `restart_key`).
    started_key: Option<String>,
    /// Réglage modifié en marche : depuis quand (anti-rebond).
    changed_since: Option<Instant>,
    /// Arrêt demandé pour appliquer un changement : redémarrer une fois fini.
    restart_pending: bool,
    status: Option<EngineStatus>,
    stats: Option<FlowStats>,
    /// Niveaux crête récents (entrée, sortie), en dBFS.
    levels: Option<(f32, f32)>,
    offsets: Option<Percentiles>,
    tokens: (u64, u64),
    /// Répliques (entendu et traduction), depuis le dernier démarrage voulu.
    captions: Captions,
    /// Sous-titres à l'écran impossibles.
    screen_error: Option<String>,
    /// Dernière information de fonctionnement (rotation, entrée muette…).
    notice: Option<String>,
    error: Option<String>,
}

impl FlowUi {
    fn running(&self) -> bool {
        self.running
    }

    fn reset_live(&mut self) {
        *self = FlowUi {
            captions: std::mem::take(&mut self.captions),
            ..FlowUi::default()
        };
    }

    fn on_engine(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => self.status = Some(status),
            // Les répliques vont dans `captions` (à la réception).
            EngineEvent::Transcript { .. } | EngineEvent::StepTime { .. } => {}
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
            EngineEvent::Error { message, fatal, .. } => {
                if fatal || self.error.is_none() {
                    self.error = Some(message);
                }
            }
        }
    }
}

/// Vérification de la clé Gemini (« Tester »).
enum KeyCheck {
    Running(mpsc::Receiver<Result<(), String>>),
    Done(Result<(), String>),
}

struct VoxApp {
    cfg: AppConfig,
    saved_cfg: AppConfig,
    /// Chaînes des activités lues ou enregistrées, réécrites telles quelles
    /// tant que leur activité ne change pas.
    stored: settings::Stored,
    changed_at: Option<Instant>,
    save_error: Option<String>,
    /// Réglages illisibles ou en partie inconnus au lancement.
    load_warning: Option<String>,
    pw: SharedPw,
    /// Connexion au serveur PipeWire perdue : relancer voxbridge.
    pw_lost: Arc<AtomicBool>,
    stale_cleaned: usize,
    /// Sous-titres du son d'une appli à l'écran, lus en marche par le flux.
    screen: ScreenSwitch,
    /// Ouverture de la fenêtre : origine des heures des répliques.
    opened: (Instant, chrono::DateTime<chrono::Local>),
    tx: mpsc::Sender<FlowMsg>,
    rx: mpsc::Receiver<FlowMsg>,
    outgoing: FlowUi,
    incoming: FlowUi,
    nodes: Vec<NodeInfo>,
    default_source: Option<String>,
    last_refresh: Option<Instant>,
    key: Option<KeySource>,
    /// 4 derniers caractères de la clé utilisée (la reconnaître sans l'afficher).
    key_tail: Option<String>,
    /// Une clé est aussi dans `GEMINI_API_KEY` (secours si le trousseau est vide).
    key_env: bool,
    key_input: String,
    key_message: Option<String>,
    key_check: Option<KeyCheck>,
    /// Confirmation de la suppression de la clé affichée.
    key_delete_confirm: bool,
    /// Poids Hibiki choisis et leur présence, recalculée quand le choix change.
    hibiki_present: (HibikiWeights, bool),
    screenshot: Option<(String, Instant, bool)>,
    /// Développement : démarre `outgoing` ou `incoming` au lancement.
    autostart: Option<String>,
    /// Développement : arrêt de la conversation à cette heure
    /// (`VOXBRIDGE_AUTOSTOP`, en secondes après le lancement).
    autostop: Option<Instant>,
    /// Développement : « Demander » puis « Résumer » à ces heures
    /// (`VOXBRIDGE_ASK`, `VOXBRIDGE_RECAP`, en secondes après le lancement).
    dev_ask: Option<Instant>,
    dev_recap: Option<Instant>,
    /// Développement : touches pressées à ces heures (`VOXBRIDGE_KEYS`,
    /// « 2:ArrowDown,ArrowDown;3:Enter;4:Text=flash;5:Click=640/120 ;
    /// 6:Drag=520/337/600/337 »),
    /// pour essayer le clavier et les clics sans outil d'injection.
    dev_keys: Vec<(Instant, egui::Event)>,
    slots: Arc<Mutex<Slots>>,
    page: Page,
    /// Thème du système (portail du bureau).
    system_theme: appearance::System,
    reading: ReadingUi,
    /// Modèles Gemini proposés dans les réglages.
    models: ModelList,
    /// Pages à chaîne (appli, ma voix) : ce que le dernier choix a changé.
    chain_views: chain::ChainViews,
    /// Modèles locaux : téléchargements et suppressions.
    local_models: LocalModels,
    services_ui: options::ServicesUi,
    dictation: dictation::DictationUi,
    subtitles: subtitles::SubtitlesUi,
    assistant: assistant::AssistantUi,
    /// Raccourcis globaux (dictée, assistant) : ouverts tant que l'une des
    /// deux fonctions tourne.
    shortcuts: Option<shortcuts::Shortcuts>,
    /// Icône de la barre du haut ; sans elle, la croix ferme voxbridge.
    tray: Option<tray::Tray>,
    tray_rx: mpsc::Receiver<TrayOrder>,
    /// Écoute des lancements suivants, fermée avec la fenêtre.
    _instance: Option<instance::Serving>,
    /// Fermeture voulue (menu « Quitter », signal) : la croix ne cache plus.
    quit: Arc<AtomicBool>,
}

impl VoxApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        listener: Option<std::os::unix::net::UnixListener>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // SIGINT/SIGTERM : arrêt des flux depuis le thread du signal (les applis
        // redirigées retrouvent leur sortie), puis fermeture par la boucle de
        // la fenêtre. Un `exit` depuis ce thread pendant qu'elle dessine (flux
        // en cours : 10 images/s) fait planter les destructeurs de libEGL
        // (SIGSEGV vu sous gdb) ; sortie directe seulement si la fenêtre ne se
        // ferme pas (masquée, plus redessinée).
        let slots: Arc<Mutex<Slots>> = Arc::default();
        let quit = Arc::new(AtomicBool::new(false));
        let (s, ctx, q) = (slots.clone(), cc.egui_ctx.clone(), quit.clone());
        ctrlc::set_handler(move || {
            // Fermeture voulue : la fenêtre ne doit pas se cacher dans la barre.
            q.store(true, Ordering::Relaxed);
            Slots::stop_all(&s);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
            std::thread::sleep(SIGNAL_CLOSE_GRACE);
            crate::before_exit();
            std::process::exit(0);
        })?;
        theme::apply(&cc.egui_ctx);
        // `llama-server` d'un autre programme vérifié en arrière-plan.
        let ctx = cc.egui_ctx.clone();
        crate::assistant::local_server::on_checked(move || ctx.request_repaint());
        let _ = crate::assistant::local_server::foreign_server_now();
        let pw = PwThread::spawn()?;
        let stale_cleaned = pw.stale_redirects_cleaned;
        let (cfg, stored, load_warning) = settings::load();
        let ui = crate::i18n::apply(cfg.interface.language);
        if ui == crate::i18n::Ui::Zh || crate::i18n::config_needs_cjk(&cfg) {
            theme::need_cjk(&cc.egui_ctx);
        }
        let weights = cfg.hibiki.weights;
        let (tx, rx) = mpsc::channel();
        let (tray_tx, tray_rx) = mpsc::channel();
        // Lancements suivants : même effet que « Afficher voxbridge » de l'icône.
        let instance = listener.and_then(|listener| {
            let (tx, ctx) = (tray_tx.clone(), cc.egui_ctx.clone());
            instance::serve(listener, move || {
                let _ = tx.send(TrayOrder::Show);
                ctx.request_repaint();
            })
        });
        let mut app = Self {
            saved_cfg: cfg.clone(),
            stored,
            cfg,
            changed_at: None,
            save_error: None,
            load_warning,
            pw_lost: pw.lost_flag(),
            pw: Arc::new(Mutex::new(pw)),
            stale_cleaned,
            screen: ScreenSwitch::new(OnScreen::Off),
            opened: (Instant::now(), chrono::Local::now()),
            tx,
            rx,
            outgoing: FlowUi::default(),
            incoming: FlowUi::default(),
            nodes: Vec::new(),
            default_source: None,
            last_refresh: None,
            key: None,
            key_tail: None,
            key_env: false,
            key_input: String::new(),
            key_message: None,
            key_check: None,
            key_delete_confirm: false,
            hibiki_present: (weights, flows::hibiki_weights_present(weights)),
            // Capture d'écran de développement : VOXBRIDGE_SCREENSHOT=fichier.ppm
            // (après VOXBRIDGE_SCREENSHOT_DELAY secondes, 1,5 par défaut).
            screenshot: std::env::var("VOXBRIDGE_SCREENSHOT")
                .ok()
                .map(|p| (p, Instant::now(), false)),
            autostart: std::env::var("VOXBRIDGE_AUTOSTART").ok(),
            autostop: dev_time("VOXBRIDGE_AUTOSTOP"),
            dev_ask: dev_time("VOXBRIDGE_ASK"),
            dev_recap: dev_time("VOXBRIDGE_RECAP"),
            dev_keys: dev_keys(),
            slots,
            page: std::env::var("VOXBRIDGE_TAB")
                .ok()
                .and_then(|name| Page::from_env(&name))
                .unwrap_or(Page::Voice),
            system_theme: {
                let ctx = cc.egui_ctx.clone();
                appearance::System::watch(move || ctx.request_repaint())
            },
            reading: ReadingUi::default(),
            models: ModelList::default(),
            chain_views: Default::default(),
            local_models: LocalModels::default(),
            services_ui: options::ServicesUi::default(),
            dictation: dictation::DictationUi::default(),
            subtitles: subtitles::SubtitlesUi::default(),
            assistant: assistant::AssistantUi::default(),
            shortcuts: None,
            tray: None,
            tray_rx,
            _instance: instance,
            quit,
        };
        // Icône seulement avec une fenêtre X11 (sinon elle ne pourrait pas la
        // réafficher) ; affichée par la zone de notification (extension AppIndicator).
        if std::env::var_os("DISPLAY").is_some() {
            match tray::Tray::spawn(tray_tx, cc.egui_ctx.clone()) {
                Ok(tray) => app.tray = Some(tray),
                Err(e) => eprintln!("voxbridge : {e} ; la croix fermera voxbridge"),
            }
        }
        app.refresh_key();
        // Aucune clé au lancement : la page où la saisir (sauf page demandée
        // pour les essais).
        if app.key.is_none() && std::env::var_os("VOXBRIDGE_TAB").is_none() {
            app.page = Page::Models;
        }
        app.follow_theme(&cc.egui_ctx);
        // Développement : VOXBRIDGE_AUTOSTART=outgoing|incoming|sous-titres|assistant. Ici
        // plutôt que dans `logic` : la création a lieu même quand la fenêtre
        // est masquée.
        match app.autostart.take().as_deref() {
            Some("outgoing") => app.start(Side::Outgoing, &cc.egui_ctx),
            Some("incoming") => app.start(Side::Incoming, &cc.egui_ctx),
            Some("sous-titres") => app.start_subtitles(&cc.egui_ctx),
            // Comme « Démarrer » : l'assistant s'il le peut.
            Some("assistant") => app.start_conversation(&cc.egui_ctx),
            _ => {}
        }
        Ok(app)
    }

    fn flow_mut(&mut self, side: Side) -> &mut FlowUi {
        match side {
            Side::Outgoing => &mut self.outgoing,
            Side::Incoming => &mut self.incoming,
        }
    }

    fn refresh_nodes(&mut self) {
        if self
            .last_refresh
            .is_some_and(|t| t.elapsed() < REFRESH_PERIOD)
        {
            return;
        }
        // Sans attendre : l'arrêt du flux entrant garde le verrou jusqu'à 2 s
        // (retour des applis redirigées) ; nouvel essai à l'image suivante.
        let pw = match self.pw.try_lock() {
            Ok(pw) => pw,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        self.last_refresh = Some(Instant::now());
        if let Ok(nodes) = pw.list_nodes() {
            self.nodes = nodes;
        }
        if let Ok(default) = pw.default_source() {
            self.default_source = default;
        }
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            if let FlowEvent::Engine(EngineEvent::Transcript { text, .. }) = &msg.event {
                theme::note_text(ctx, text);
            }
            if matches!(msg.event, FlowEvent::Finished) {
                // Fin naturelle (erreur du moteur) : le thread est terminé.
                drop(lock_slots(&self.slots).get(msg.side).take());
            }
            let at = msg
                .at
                .saturating_duration_since(self.opened.0)
                .as_secs_f64();
            let flow = self.flow_mut(msg.side);
            match msg.event {
                FlowEvent::Engine(event) => {
                    if let EngineEvent::Transcript { kind, text, .. } = &event {
                        flow.captions.push(*kind, text, at);
                    }
                    flow.on_engine(event)
                }
                FlowEvent::Started(stats) => flow.stats = Some(stats),
                FlowEvent::Failed(message) => flow.error = Some(message),
                FlowEvent::ScreenFailed(message) => flow.screen_error = Some(message),
                FlowEvent::Finished => {
                    flow.running = false;
                    flow.stopping = false;
                    flow.stats = None;
                    flow.status = Some(EngineStatus::Stopped);
                }
            }
        }
    }

    fn refresh_hibiki_present(&mut self, force: bool) {
        let weights = self.cfg.hibiki.weights;
        if force || self.hibiki_present.0 != weights {
            self.hibiki_present = (weights, flows::hibiki_weights_present(weights));
        }
    }

    fn autosave(&mut self, ctx: &egui::Context) {
        if self.cfg != self.saved_cfg {
            match self.changed_at {
                None => {
                    // Langue CJK choisie : la police avant le premier texte.
                    if crate::i18n::config_needs_cjk(&self.cfg) {
                        theme::need_cjk(ctx);
                    }
                    self.changed_at = Some(Instant::now());
                }
                Some(t) if t.elapsed() >= SAVE_DELAY => {
                    self.save_error =
                        settings::save(&self.saved_cfg, &self.cfg, &mut self.stored).err();
                    self.saved_cfg = self.cfg.clone();
                    self.changed_at = None;
                }
                Some(_) => {}
            }
        }
    }

    fn issues(&self, side: Side) -> Vec<Issue> {
        validate(
            &flows::single_flow(&self.cfg, side),
            &ValidationContext {
                gemini_key_present: self.key.is_some(),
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

    fn start(&mut self, side: Side, ctx: &egui::Context) {
        let api_key = secrets::gemini_api_key().map(|(key, _)| key);
        let ctx = ctx.clone();
        self.screen.set(self.cfg.incoming.on_screen);
        let handle = flows::start(
            side,
            flows::single_flow(&self.cfg, side),
            api_key,
            self.pw.clone(),
            self.tx.clone(),
            Arc::new(move || ctx.request_repaint()),
            (side == Side::Incoming).then(|| self.screen.clone()),
        );
        *lock_slots(&self.slots).get(side) = Some(handle);
        let key = restart_key(&self.cfg, side);
        let arrival = flows::arrival(self.cfg.flow(side).engine);
        let flow = self.flow_mut(side);
        flow.reset_live();
        flow.captions.set_arrival(arrival);
        flow.running = true;
        flow.status = Some(EngineStatus::Connecting);
        flow.started_key = Some(key);
    }

    /// Réglages modifiés pendant la traduction : le niveau de l'original
    /// s'applique en direct ; tout autre changement redémarre le flux, une fois
    /// l'ancien entièrement nettoyé (jamais deux redirections de l'appli à la
    /// fois). Un réglage invalide laisse tourner le flux en cours.
    fn apply_settings_changes(&mut self, ctx: &egui::Context) {
        self.screen.set(self.cfg.incoming.on_screen);
        for side in [Side::Outgoing, Side::Incoming] {
            let key = restart_key(&self.cfg, side);
            let blocked = self
                .issues(side)
                .iter()
                .any(|i| i.severity() == Severity::Error)
                || self.pw_lost.load(Ordering::Relaxed);
            let level = match self.cfg.incoming.original_mix {
                OriginalMix::Ducked { level } => Some(level),
                _ => None,
            };
            let flow = self.flow_mut(side);
            if flow.restart_pending && !flow.running {
                flow.restart_pending = false;
                if !blocked {
                    self.start(side, ctx);
                    self.flow_mut(side).notice = Some(
                        tr(
                            "Redémarré avec les nouveaux réglages.",
                            "Restarted with the new settings.",
                            "已按新设置重新启动。",
                        )
                        .into(),
                    );
                }
                continue;
            }
            if !flow.running || flow.stopping {
                flow.changed_since = None;
                continue;
            }
            if let (Some(level), Some(FlowStats::Incoming(stats))) = (level, &flow.stats) {
                stats.set_duck_floor(level);
            }
            if blocked || flow.started_key.as_deref() == Some(key.as_str()) {
                flow.changed_since = None;
                continue;
            }
            let since = *flow.changed_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= RESTART_DEBOUNCE {
                flow.changed_since = None;
                flow.restart_pending = true;
                self.stop(side);
            }
        }
    }

    fn stop(&mut self, side: Side) {
        let handle = lock_slots(&self.slots).get(side).take();
        if let Some(handle) = handle {
            self.flow_mut(side).stopping = true;
            // Le nettoyage (moteur, PipeWire) peut prendre un instant : hors du
            // thread UI. `Finished` arrivera par le canal.
            let join = std::thread::spawn(move || handle.stop());
            let mut slots = lock_slots(&self.slots);
            slots.stopping.retain(|j| !j.is_finished());
            slots.stopping.push(join);
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, since, requested)) = &mut self.screenshot else {
            return;
        };
        let delay = std::env::var("VOXBRIDGE_SCREENSHOT_DELAY")
            .ok()
            .and_then(|d| d.parse::<f32>().ok())
            .unwrap_or(1.5);
        if !*requested && since.elapsed().as_secs_f32() > delay {
            *requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        // Fenêtre masquée (Wayland ne la redessine plus) : on n'attend pas indéfiniment.
        if *requested && since.elapsed().as_secs_f32() > delay + 10.0 {
            eprintln!("capture impossible (fenêtre masquée ?) : fermeture");
            self.quit.store(true, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(image) = image {
            let _ = std::fs::write(&*path, theme::ppm(&image));
            self.quit.store(true, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

impl VoxApp {
    /// Icône de la barre du haut : réafficher ou quitter ; croix de la fenêtre
    /// (et Alt+F4) : cacher, tant que l'icône est affichée pour la réafficher
    /// (sinon fermer : jamais de fenêtre cachée sans moyen de la retrouver).
    fn tray_orders(&mut self, ctx: &egui::Context) {
        while let Ok(order) = self.tray_rx.try_recv() {
            match order {
                TrayOrder::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayOrder::Quit => {
                    self.quit.store(true, Ordering::Relaxed);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if self.tray.as_ref().is_some_and(tray::Tray::shown)
            && !self.quit.load(Ordering::Relaxed)
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
    }
}

impl Drop for VoxApp {
    fn drop(&mut self) {
        self.local_models.cancel_all();
        self.reading.shutdown();
        drop(self.shortcuts.take());
        // Avant PipeWire : la dictée a peut-être un micro ouvert, les
        // sous-titres une capture.
        self.dictation.shutdown();
        // L'assistant lit les sous-titres : arrêté avant eux.
        self.assistant.shutdown();
        self.subtitles.shutdown();
        // Arrête proprement les flux (rend aux applis leur routage) avant
        // PipeWire, arrêts déjà lancés compris.
        Slots::stop_all(&self.slots);
        // Réglage modifié juste avant la fermeture (`SAVE_DELAY` pas écoulé).
        if self.cfg != self.saved_cfg {
            let _ = settings::save(&self.saved_cfg, &self.cfg, &mut self.stored);
        }
    }
}

impl eframe::App for VoxApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.dev_keys.is_empty() {
            return;
        }
        let now = Instant::now();
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.dev_keys)
            .into_iter()
            .partition(|(t, _)| *t <= now);
        raw_input.events.extend(due.into_iter().map(|(_, e)| e));
        if let Some(next) = later.iter().map(|(t, _)| *t).min() {
            ctx.request_repaint_after(next.saturating_duration_since(now));
        }
        self.dev_keys = later;
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tray_orders(ctx);
        self.drain_messages(ctx);
        self.drain_local_models();
        self.drain_key_check();
        self.drain_reading();
        self.drain_models(ctx);
        self.drain_dictation(ctx);
        if self.autostop.is_some_and(|t| Instant::now() >= t) {
            self.autostop = None;
            self.subtitles.request_stop();
        }
        if self.dev_ask.is_some_and(|t| Instant::now() >= t) && self.assistant.view().running {
            self.dev_ask = None;
            self.assistant.ask();
        }
        if self.dev_recap.is_some_and(|t| Instant::now() >= t) {
            self.dev_recap = None;
            self.recap_ask(None, ctx);
        }
        if self.dev_ask.is_some() || self.dev_recap.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.drain_subtitles();
        self.drain_assistant(ctx);
        self.drain_shortcuts(ctx);
        self.refresh_hibiki_present(false);
        self.refresh_nodes();
        self.autosave(ctx);
        self.apply_settings_changes(ctx);
        self.handle_screenshot(ctx);
        if self.outgoing.running()
            || self.incoming.running()
            || self.changed_at.is_some()
            || self.outgoing.restart_pending
            || self.incoming.restart_pending
            || self.local_models.downloading()
            || self.reading.running()
            || self.dictation.busy()
            || self.subtitles.busy()
            || self.assistant.busy()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            ctx.request_repaint_after(REFRESH_PERIOD);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.follow_theme(&ctx);
        let p = theme::pal();
        // Coins arrondis de la fenêtre (le reste est transparent) : en haut
        // pour la barre de titre, en bas pour la barre latérale et le pied.
        let radius = theme::window_radius(&ctx);
        egui::Panel::top("titre")
            .exact_size(46.0)
            .frame(
                egui::Frame::new()
                    .fill(p.sidebar)
                    .inner_margin(Margin::symmetric(18, 0))
                    .corner_radius(CornerRadius {
                        nw: radius,
                        ne: radius,
                        ..CornerRadius::ZERO
                    }),
            )
            .show(ui, |ui| self.title_bar(ui));
        egui::Panel::left("navigation")
            .exact_size(228.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(p.sidebar)
                    .inner_margin(Margin {
                        left: 12,
                        right: 12,
                        top: 6,
                        bottom: 14,
                    })
                    .corner_radius(CornerRadius {
                        sw: radius,
                        ..CornerRadius::ZERO
                    }),
            )
            .show(ui, |ui| self.sidebar(ui));
        let footer = self.footer();
        if !footer.is_empty() {
            egui::Panel::bottom("pied")
                .frame(
                    egui::Frame::new()
                        .fill(p.canvas)
                        .inner_margin(Margin::symmetric(34, 9))
                        .corner_radius(CornerRadius {
                            se: radius,
                            ..CornerRadius::ZERO
                        }),
                )
                .show(ui, |ui| kit::hint(ui, &footer));
        }
        // Derrière le coin arrondi du contenu : la couleur de la barre, pas
        // le fond transparent de la fenêtre.
        ui.painter()
            .rect_filled(ui.available_rect_before_wrap(), 0.0, p.sidebar);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.canvas)
                    .inner_margin(Margin {
                        left: 34,
                        right: 0,
                        top: 28,
                        bottom: 0,
                    })
                    .corner_radius(CornerRadius {
                        nw: 14,
                        // Sans pied de page, le coin de la fenêtre.
                        se: if footer.is_empty() { radius } else { 0 },
                        ..CornerRadius::ZERO
                    }),
            )
            .show(ui, |ui| {
                // La barre de la page tient dans la marge de droite, que la
                // page défile ou non, hors du bord qui redimensionne la fenêtre.
                let scroll = ui.spacing().scroll;
                ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                ui.spacing_mut().scroll.bar_outer_margin = theme::RESIZE_EDGE;
                egui::ScrollArea::vertical()
                    .id_salt(self.page)
                    .auto_shrink([false, false])
                    .content_margin(Margin {
                        right: 34,
                        bottom: 20,
                        ..Margin::ZERO
                    })
                    .show(ui, |ui| {
                        ui.spacing_mut().scroll = scroll;
                        self.notices(ui);
                        self.page_content(ui, &ctx);
                    });
            });
        if self.key_delete_confirm {
            self.key_delete_modal(&ctx);
        }
        self.local_delete_modal(&ctx);
        theme::window_edges(&ctx);
    }

    /// Fenêtre transparente hors des panneaux : coins arrondis.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

impl VoxApp {
    /// Raccourcis globaux : ouverts tant que la dictée est activée ou
    /// l'assistant démarré, appuis donnés aux services en marche (appelé à
    /// chaque image ; les appuis eux-mêmes ne passent pas par ici).
    fn drain_shortcuts(&mut self, ctx: &egui::Context) {
        // Le raccourci de l'assistant ne sert qu'à « Demander » : rien à
        // déclarer pour les fiches seules.
        let wanted = self.cfg.dictation.enabled
            || (self.assistant.wants_shortcut() && self.cfg.assistant.solicited);
        match (&self.shortcuts, wanted) {
            (None, true) => {
                let ctx = ctx.clone();
                self.shortcuts = Some(shortcuts::Shortcuts::spawn(Arc::new(move || {
                    ctx.request_repaint()
                })));
            }
            (Some(_), false) => {
                // Fermeture du portail (jusqu'à 1 s) hors du fil de la fenêtre.
                if let Some(s) = self.shortcuts.take() {
                    std::thread::spawn(move || drop(s));
                }
            }
            _ => {}
        }
        if let Some(s) = &self.shortcuts {
            s.set_targets(self.dictation.shortcut_sink(), self.assistant.presses());
        }
    }

    /// État des raccourcis globaux (rien tant qu'ils ne sont pas ouverts).
    pub(super) fn shortcut_state(&self) -> ShortcutState {
        self.shortcuts
            .as_ref()
            .map(shortcuts::Shortcuts::state)
            .unwrap_or_default()
    }
}

// ------------------------------------------------------------------ vues

/// Taille de la fenêtre au lancement ; développement :
/// `VOXBRIDGE_WINDOW=900x600` (captures à la taille minimale).
fn window_size() -> [f32; 2] {
    std::env::var("VOXBRIDGE_WINDOW")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.parse().ok()?, h.parse().ok()?])
        })
        .unwrap_or([1180.0, 800.0])
}

/// Réglages d'un sens dont le changement impose de redémarrer le flux. Le
/// niveau de l'original (mode Baissé) n'en fait pas partie : réglé en direct.
/// Des modèles Gemini, seul celui de la traduction compte.
fn restart_key(cfg: &AppConfig, side: Side) -> String {
    let model = cfg.translate_model(side);
    match side {
        Side::Incoming => {
            let mut inc = cfg.incoming.clone();
            if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                *level = 0.0;
            }
            // Sous-titres à l'écran : réglés en marche.
            inc.on_screen = OnScreen::Off;
            format!("{inc:?} {model}")
        }
        Side::Outgoing => format!("{:?} {:?} {model}", cfg.outgoing, cfg.hibiki),
    }
}

impl VoxApp {
    /// Relit la clé utilisée et son origine.
    fn refresh_key(&mut self) {
        let found = secrets::gemini_api_key();
        self.key = found.as_ref().map(|(_, source)| *source);
        let tail = found.map(|(key, _)| secrets::key_tail(&key));
        // Autre clé, autre projet Google : les modèles proposés peuvent changer.
        if tail != self.key_tail {
            self.models.invalidate();
        }
        self.key_tail = tail;
        self.key_env = secrets::env_key_present();
    }

    /// Pastille de la clé Gemini : ouvre l'onglet Options, où elle se gère.
    /// Clé Gemini (onglet Options) : origine, saisie, essai, suppression.
    fn key_panel(&mut self, ui: &mut egui::Ui) {
        let origin = match (self.key, &self.key_tail) {
            (Some(KeySource::Keyring), Some(tail)) => {
                format!("Trousseau système, se termine par « {tail} ».")
            }
            (Some(KeySource::Environment), Some(tail)) => {
                format!("Variable GEMINI_API_KEY, se termine par « {tail} ».")
            }
            _ => "Aucune clé : colle la tienne ci-dessous.".to_owned(),
        };
        ui.label(theme::sub(origin));
        match self.key {
            Some(KeySource::Keyring) if self.key_env => {
                ui.label(theme::hint(
                    "La variable GEMINI_API_KEY sert de secours si tu oublies cette clé.",
                ));
            }
            Some(KeySource::Environment) => {
                ui.label(theme::hint(
                    "Elle se retire là où la variable est définie. \
                     Une clé enregistrée ici passera avant elle.",
                ));
            }
            _ => {}
        }
        let hint = if self.key.is_some() {
            "coller une nouvelle clé"
        } else {
            "coller la clé"
        };
        ui.add(
            theme::field(&mut self.key_input)
                .password(true)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
        let typed = !self.key_input.trim().is_empty();
        let testing = matches!(self.key_check, Some(KeyCheck::Running(_)));
        ui.horizontal(|ui| {
            if theme::primary_button(ui, typed, "Enregistrer").clicked() {
                self.key_message = secrets::save_gemini_api_key(&self.key_input).err();
                if self.key_message.is_none() {
                    self.key_input.clear();
                    self.key_check = None;
                }
                self.refresh_key();
            }
            if ui
                .add_enabled(
                    (typed || self.key.is_some()) && !testing,
                    egui::Button::new("Tester"),
                )
                .on_hover_text("ouvre une session Gemini sans audio")
                .clicked()
            {
                self.start_key_check(ui.ctx());
            }
            // Une clé de la variable d'environnement ne se supprime pas d'ici :
            // bouton grisé, avec la raison.
            if let Some(source) = self.key {
                let stored = source == KeySource::Keyring;
                let button = theme::danger_button(ui, stored, "Supprimer")
                    .on_hover_text("retirer la clé du trousseau système")
                    .on_disabled_hover_text(
                        "clé fournie par la variable d'environnement GEMINI_API_KEY, pas \
                         par le trousseau : à retirer là où elle est définie",
                    );
                if button.clicked() {
                    self.key_delete_confirm = true;
                }
            }
        });
        match &self.key_check {
            Some(KeyCheck::Running(_)) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(theme::sub("vérification…"));
                });
            }
            Some(KeyCheck::Done(Ok(()))) => {
                ui.label(RichText::new("✓ clé acceptée par Gemini").color(theme::col::success()));
            }
            Some(KeyCheck::Done(Err(e))) => {
                theme::callout(ui, theme::col::error(), &format!("refusée : {e}"))
            }
            None => {}
        }
        if let Some(message) = &self.key_message {
            theme::callout(ui, theme::col::error(), &format!("trousseau : {message}"));
        }
        ui.label(theme::hint(
            "Gardée dans le trousseau système, jamais dans un fichier. « Tester » envoie \
             la clé et la configuration à Google, sans audio.",
        ));
        ui.separator();
        self.models_status(ui);
    }

    /// « Supprimer la clé ? » : la suppression n'a lieu qu'après confirmation.
    fn key_delete_modal(&mut self, ctx: &egui::Context) {
        let tail = self.key_tail.clone().unwrap_or_default();
        let env = self.key_env;
        let response = egui::Modal::new(egui::Id::new("supprimer-cle-gemini")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new("Supprimer la clé Gemini ?")
                    .font(theme::semibold(16.0))
                    .color(theme::col::text()),
            );
            ui.label(theme::sub(format!(
                "La clé qui se termine par « {tail} » sera retirée du trousseau système. \
                 Il faudra la coller de nouveau pour utiliser Gemini."
            )));
            if env {
                ui.label(theme::hint("La variable GEMINI_API_KEY prendra le relais."));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let delete = theme::danger_button(ui, true, "Supprimer").clicked();
                let cancel = ui.button("Annuler").clicked();
                (delete, cancel)
            })
            .inner
        });
        let (delete, cancel) = response.inner;
        if delete {
            self.key_message = secrets::delete_gemini_api_key().err();
            self.key_check = None;
            self.refresh_key();
        }
        // Échap ou clic hors de la fenêtre : annulation.
        if delete || cancel || response.should_close() {
            self.key_delete_confirm = false;
        }
    }

    /// Vérifie la clé saisie, sinon la clé utilisée, hors du thread UI.
    fn start_key_check(&mut self, ctx: &egui::Context) {
        let key = match self.key_input.trim() {
            "" => secrets::gemini_api_key().map(|(key, _)| key),
            typed => Some(typed.to_owned()),
        };
        let Some(key) = key else {
            return;
        };
        let model = self.cfg.gemini.model.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(voxbridge_gemini::session::check_key(&key, &model));
            ctx.request_repaint();
        });
        self.key_check = Some(KeyCheck::Running(rx));
    }

    fn drain_key_check(&mut self) {
        if let Some(KeyCheck::Running(rx)) = &self.key_check {
            match rx.try_recv() {
                Ok(result) => self.key_check = Some(KeyCheck::Done(result)),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.key_check = Some(KeyCheck::Done(Err("vérification interrompue".into())));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// Messages de la fenêtre, en tête de chaque page.
    fn notices(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        let before = ui.cursor().top();
        if self.pw_lost.load(Ordering::Relaxed) {
            kit::callout(ui, p.live, &AudioError::Lost.to_string());
        }
        if let Some(message) = &self.key_message {
            kit::callout(
                ui,
                p.live,
                &tr(
                    format!("Trousseau : {message}"),
                    format!("Keyring: {message}"),
                    format!("密钥环：{message}"),
                ),
            );
        }
        if let Some(e) = &self.save_error {
            kit::callout(
                ui,
                p.live,
                &tr(
                    format!("Réglages non enregistrés : {e}"),
                    format!("Settings not saved: {e}"),
                    format!("设置未保存：{e}"),
                ),
            );
        }
        if let Some(warning) = &self.load_warning {
            kit::callout(ui, p.warn, warning);
        }
        if self.stale_cleaned > 0 {
            let n = self.stale_cleaned;
            kit::hint(
                ui,
                &tr(
                    format!(
                        "{n} redirection(s) laissée(s) par un arrêt brutal précédent : effacée(s)"
                    ),
                    format!("{n} redirection(s) left by an earlier crash: removed"),
                    format!("已清除上次异常退出留下的 {n} 个重定向"),
                ),
            );
        }
        if ui.cursor().top() > before {
            ui.add_space(12.0);
        }
    }

    /// Contenu de la page choisie.
    fn page_content(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        match self.page {
            Page::Settings => self.settings_page(ui),
            Page::Voice => self.voice_page(ui, ctx),
            Page::App => self.app_page(ui, ctx),
            Page::Conversation => self.conversation_page(ui, ctx),
            Page::Dictation => self.dictation_page(ui, ctx),
            Page::Reading => theme::card(ui, |ui| self.reading_card(ui, ctx)),
            Page::Models => theme::card(ui, |ui| self.options_card(ui)),
        }
    }

    /// Pied de page : ce qui sort de l'ordinateur sur la page choisie,
    /// d'après les moteurs choisis et les clés trouvées.
    fn footer(&mut self) -> String {
        // Conversation en cours : sa chaîne est cachée, le pied de page dit
        // ce qui part en ligne ; l'assistant s'il tourne, le résumé toujours
        // (« Résumer » reste à portée).
        let session = if self.assistant.launched() {
            [CONVERSATION_USAGES, ASSISTANT_USAGES].concat()
        } else {
            [CONVERSATION_USAGES, &[usages::RECAP]].concat()
        };
        let names: &[&str] = match self.page {
            Page::Conversation if self.subtitles.phase() != subtitles::Phase::Idle => &session,
            // Ces pages disent elles-mêmes ce qui part en ligne, sous la chaîne.
            Page::Voice | Page::App | Page::Conversation | Page::Dictation => {
                return String::new();
            }
            Page::Reading => &[usages::READING],
            Page::Models => {
                return tr(
                    "Les clés restent dans le trousseau du système, jamais dans un fichier.",
                    "Keys stay in the system keyring, never in a file.",
                    "密钥保存在系统密钥环中，从不写入文件。",
                )
                .to_owned();
            }
            Page::Settings => {
                return tr(
                    "Les réglages s'enregistrent d'eux-mêmes.",
                    "Settings are saved automatically.",
                    "设置会自动保存。",
                )
                .to_owned();
            }
        };
        self.online_text(names).1
    }

    /// Ce qui part en ligne pour ces usages ([`usages`]), clés et relais
    /// compris : vrai si quelque chose part, et la phrase qui le dit.
    pub(super) fn online_text(&mut self, names: &[&str]) -> (bool, String) {
        let keys = self.service_keys();
        let gemini = self.key.is_some();
        // d3-mini pas téléchargé : écarté au lancement du tri, son secours
        // reçoit alors chaque réplique.
        let d3_mini = LocalModel::of_part(LocalPart::D3Mini)
            .into_iter()
            .all(|m| self.local_models.present(m));
        let online = usages::online(&self.cfg, names, |e| {
            if e.parts.contains(&LocalPart::D3Mini) && !d3_mini {
                return false;
            }
            match &e.service {
                Some(id) => keys.get(id).copied().unwrap_or(false),
                None => e.sink != Sink::Google || gemini,
            }
        });
        let text = match (online.main.join(", "), online.backup.join(", ")) {
            (main, _) if main.is_empty() => tr(
                "Rien ne quitte cet ordinateur.",
                "Nothing leaves this computer.",
                "所有内容都留在本机。",
            )
            .to_owned(),
            (main, backup) if backup.is_empty() => tr(
                format!("Envoyé en ligne : {main}."),
                format!("Sent online: {main}."),
                format!("会发送到在线服务：{main}。"),
            ),
            // Chaque secours relaie son propre choix, pas forcément le
            // premier nommé : dit sans le nommer.
            (main, backup) => tr(
                format!("Envoyé en ligne : {main} ; {backup} seulement en secours."),
                format!("Sent online: {main}; {backup} only as a backup."),
                format!("会发送到在线服务：{main}；{backup} 仅作备用。"),
            ),
        };
        (!online.main.is_empty(), text)
    }
}

/// Développement : `VOXBRIDGE_KEYS`, chaque touche pressée puis relâchée.
fn dev_keys() -> Vec<(Instant, egui::Event)> {
    let Ok(spec) = std::env::var("VOXBRIDGE_KEYS") else {
        return Vec::new();
    };
    let start = Instant::now();
    let mut out = Vec::new();
    for part in spec.split(';') {
        let Some((secs, keys)) = part.split_once(':') else {
            continue;
        };
        let Ok(secs) = secs.trim().parse::<f64>() else {
            continue;
        };
        let at = start + Duration::from_secs_f64(secs);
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

/// Développement : une heure, `name` secondes après le lancement.
fn dev_time(name: &str) -> Option<Instant> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|s| Instant::now() + Duration::from_secs_f64(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_key_ignores_live_level_and_the_other_side() {
        let base = AppConfig::default();
        let key = |cfg: &AppConfig, side| restart_key(cfg, side);

        // Niveau de l'original : appliqué en direct, pas de redémarrage.
        let mut level = base.clone();
        level.incoming.original_mix = OriginalMix::Ducked { level: 0.55 };
        assert_eq!(key(&level, Side::Incoming), key(&base, Side::Incoming));

        // Sous-titres à l'écran : réglés en marche, pas de redémarrage.
        let mut screen = base.clone();
        screen.incoming.on_screen = OnScreen::WithOriginal;
        assert_eq!(key(&screen, Side::Incoming), key(&base, Side::Incoming));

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
        // modèles de la lecture à voix haute et des sous-titres : aucun.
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
        let mut tts = base.clone();
        tts.gemini.tts_models = vec!["gemini-9.9-flash-tts".into()];
        assert_eq!(key(&tts, Side::Incoming), key(&base, Side::Incoming));
        assert_eq!(key(&tts, Side::Outgoing), key(&base, Side::Outgoing));
    }
}
