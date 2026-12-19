//! Interface graphique (eframe/egui) : une page par activité, choisie dans
//! la barre latérale.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, CornerRadius, FontId, Margin, RichText, TextFormat};
use voxbridge_audio_pw::{AudioError, NodeInfo, PwThread, REDIRECT_SINK};
use voxbridge_core::config::{
    AppConfig, AppSelector, EngineKind, HIBIKI_CFG_RANGE, HibikiWeights, Lang, OWN_APP_NAME,
    OnScreen, OriginalMix, Side, VIRTUAL_MIC_DESCRIPTION, VIRTUAL_MIC_NODE_NAME,
};
use voxbridge_core::engine::{EngineEvent, EngineStatus, TranscriptKind};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::usages::{self, Sink};
use voxbridge_core::validate::{Issue, Severity, ValidationContext, validate};
use voxbridge_gemini::models::Family;

use crate::captions::{Captions, ScreenSwitch};
use crate::flows::{self, FlowEvent, FlowHandle, FlowMsg, FlowStats, SharedPw};
use crate::i18n::{number, parse_number, tr};
use crate::instance;
use crate::secrets::{self, KeySource};
use crate::shortcuts::{self, ShortcutState};
use crate::tray::{self, TrayOrder};
use crate::weights_dl;
use crate::{appearance, kit, monitor, settings, theme};

mod assistant;
mod dictation;
mod languages;
mod local_models;
mod models;
mod options;
mod reading;
mod recap;
mod shell;
mod subtitles;
mod text_models;

use languages::{lang_combo, optional_lang_combo};
use local_models::{LocalModel, LocalModels, PocketChoice};
use models::ModelList;
use reading::ReadingUi;
use shell::Page;

const REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Réglage modifié pendant la traduction : redémarrage après ce délai sans
/// nouveau changement (on ne redémarre pas à chaque clic).
const RESTART_DEBOUNCE: Duration = Duration::from_millis(600);

const SAVE_DELAY: Duration = Duration::from_millis(800);
/// Après SIGINT/SIGTERM, délai laissé à la fenêtre pour se fermer d'elle-même.
const SIGNAL_CLOSE_GRACE: Duration = Duration::from_secs(3);
const TRANSCRIPT_LINES: usize = 200;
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
            .with_inner_size([1180.0, 800.0])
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
    levels: Option<(f32, f32)>,
    steps: Option<Percentiles>,
    offsets: Option<Percentiles>,
    tokens: (u64, u64),
    transcripts: VecDeque<(TranscriptKind, String)>,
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
            transcripts: std::mem::take(&mut self.transcripts),
            captions: std::mem::take(&mut self.captions),
            ..FlowUi::default()
        };
    }

    fn on_engine(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => self.status = Some(status),
            EngineEvent::Transcript { kind, text, .. } => {
                // Gemini envoie des fragments : on prolonge la dernière ligne du même type.
                match self.transcripts.back_mut() {
                    Some((k, line)) if *k == kind && line.len() < 240 => line.push_str(&text),
                    _ => {
                        self.transcripts
                            .push_back((kind, text.trim_start().to_owned()));
                        if self.transcripts.len() > TRANSCRIPT_LINES {
                            self.transcripts.pop_front();
                        }
                    }
                }
            }
            EngineEvent::StepTime { duration, .. } => self
                .steps
                .get_or_insert_with(|| Percentiles::new(2_000))
                .record(duration),
            EngineEvent::Usage {
                prompt_tokens,
                response_tokens,
                ..
            } => {
                self.tokens.0 += prompt_tokens;
                self.tokens.1 += response_tokens;
            }
            EngineEvent::Levels {
                input_dbfs,
                output_dbfs,
                ..
            } => self.levels = Some((input_dbfs, output_dbfs)),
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
    slots: Arc<Mutex<Slots>>,
    page: Page,
    /// Thème du système (portail du bureau).
    system_theme: appearance::System,
    reading: ReadingUi,
    /// Modèles Gemini proposés dans les réglages.
    models: ModelList,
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
        // Aucune clé au lancement : la page où la saisir.
        if app.key.is_none() {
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
            Some("assistant") => app.start_assistant(&cc.egui_ctx),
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
                    self.flow_mut(side).notice =
                        Some("redémarré avec les nouveaux réglages".into());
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
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tray_orders(ctx);
        self.drain_messages(ctx);
        self.drain_local_models();
        self.drain_key_check();
        self.drain_reading();
        self.drain_models(ctx);
        self.drain_dictation(ctx);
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
        let wanted = self.cfg.dictation.enabled || self.assistant.wants_shortcut();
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

fn status_pill(ui: &mut egui::Ui, flow: &FlowUi) {
    let (color, text) = if flow.stopping {
        (theme::col::text_faint(), "arrêt…".to_owned())
    } else {
        match &flow.status {
            None | Some(EngineStatus::Stopped) => (theme::col::text_faint(), "arrêté".to_owned()),
            Some(EngineStatus::Connecting) => (theme::col::warning(), "démarrage…".to_owned()),
            Some(EngineStatus::Ready) => (theme::col::success(), "en cours".to_owned()),
            Some(EngineStatus::Reconnecting { attempt }) => {
                (theme::col::warning(), format!("reconnexion ({attempt})…"))
            }
        }
    };
    theme::pill(ui, color, &text);
}

/// En-tête d'une carte : titre et statut sur une ligne, explication dessous.
fn card_header(ui: &mut egui::Ui, title: &str, subtitle: &str, flow: &FlowUi) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title)
                .font(theme::semibold(17.0))
                .color(theme::col::text()),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            status_pill(ui, flow)
        });
    });
    ui.label(theme::hint(subtitle));
    ui.add_space(2.0);
}

/// Explication des modes du son original (bulle et ligne sous les réglages).
const MODE_HELP: [&str; 3] = [
    "Baissé : le son de l'appli baisse quand la traduction parle (niveau réglable en direct), \
     puis revient. L'appli passe par voxbridge pendant la traduction.",
    "Inchangé : le son de l'appli n'est pas touché, la traduction s'ajoute par-dessus. \
     Le plus sûr : voxbridge ne modifie pas le routage de l'appli.",
    "Coupé : tu n'entends que la traduction ; ce qui est déjà dans la langue choisie est répété. \
     L'appli passe par voxbridge pendant la traduction.",
];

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

/// Lignes « Modèle » d'une grille de réglages de traduction, avec
/// l'avertissement s'il n'est plus proposé.
fn translate_model_rows(ui: &mut egui::Ui, id_salt: &str, model: &mut String, list: &ModelList) {
    ui.label(theme::sub("Modèle"));
    models::model_combo(ui, id_salt, Family::Translate, model, list, None);
    ui.end_row();
    if let Some(note) = list.missing_note(Family::Translate, model) {
        ui.label("");
        ui.label(theme::hint(note).color(theme::col::warning()));
        ui.end_row();
    }
}

fn show_issues(ui: &mut egui::Ui, issues: &[Issue]) {
    for issue in issues {
        let color = match issue.severity() {
            Severity::Error => theme::col::error(),
            Severity::Warning => theme::col::warning(),
        };
        let text = match issue {
            Issue::GeminiKeyMissing { .. } => {
                format!("{issue} : clique sur « clé Gemini » en haut à droite")
            }
            _ => issue.to_string(),
        };
        theme::callout(ui, color, &text);
    }
}

fn transcripts(ui: &mut egui::Ui, id: &str, flow: &FlowUi) {
    theme::section(ui, "Transcriptions");
    theme::sunken(ui, Margin::same(10), |ui| {
        egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height(200.0)
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if flow.transcripts.is_empty() {
                    ui.label(theme::hint("(transcriptions de Gemini)"));
                }
                for (kind, line) in &flow.transcripts {
                    let (prefix, prefix_color, color) = match kind {
                        TranscriptKind::Source => {
                            ("entendu", theme::col::text_faint(), theme::col::text_sub())
                        }
                        TranscriptKind::Translation => {
                            ("traduit", theme::col::accent(), theme::col::text())
                        }
                    };
                    let mut job = egui::text::LayoutJob::default();
                    job.append(
                        prefix,
                        0.0,
                        TextFormat::simple(FontId::monospace(11.0), prefix_color),
                    );
                    job.append(
                        line,
                        8.0,
                        TextFormat::simple(FontId::proportional(14.0), color),
                    );
                    ui.add(egui::Label::new(job).wrap());
                }
            });
    });
}

fn live_stats(ui: &mut egui::Ui, flow: &FlowUi, output_rate: u32, engine: EngineKind) {
    if !flow.running() && flow.offsets.is_none() && flow.tokens.0 == 0 {
        return;
    }
    theme::section(ui, "En direct");
    if flow.running() {
        let (input, output) = flow.levels.unwrap_or((-200.0, -200.0));
        theme::meter(ui, "entrée", input);
        theme::meter(ui, "sortie", output);
    }
    let secs = |p: &Option<Percentiles>, q| {
        p.as_ref()
            .and_then(|p| p.percentile(q))
            .map_or("—".to_owned(), |d| {
                format!("{} s", number(d.as_secs_f64(), 1))
            })
    };
    ui.horizontal_wrapped(|ui| {
        theme::metric(
            ui,
            "latence de fin de phrase (médiane)",
            &secs(&flow.offsets, 0.5),
        );
        if let Some(steps) = &flow.steps {
            theme::metric(
                ui,
                "temps par pas (budget 80 ms)",
                &format!(
                    "{} ms · p99 {} ms",
                    steps.percentile(0.5).map_or(0, |d| d.as_millis()),
                    steps.percentile(0.99).map_or(0, |d| d.as_millis())
                ),
            );
        }
        if engine == EngineKind::Gemini && flow.tokens.0 > 0 {
            let cost = flow.tokens.0 as f64 * PRICE_INPUT / 1e6
                + flow.tokens.1 as f64 * PRICE_OUTPUT / 1e6;
            theme::metric(
                ui,
                "jetons envoyés / reçus",
                &format!("{} / {}", flow.tokens.0, flow.tokens.1),
            );
            theme::metric(
                ui,
                "coût au tarif payant",
                &format!("≈ {} $", number(cost, 3)),
            );
        }
    });
    if let Some(stats) = &flow.stats {
        if let FlowStats::Outgoing { capture, .. } = stats
            && flow.running()
            && capture.unplugged.load(Ordering::Relaxed)
        {
            theme::callout(
                ui,
                theme::col::error(),
                "micro débranché : la traduction reprendra à son retour",
            );
        }
        ui.add(
            egui::Label::new(
                RichText::new(monitor::stats_line(stats, output_rate))
                    .monospace()
                    .size(11.0)
                    .color(theme::col::text_faint()),
            )
            .wrap(),
        );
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
            Page::Voice => theme::card(ui, |ui| self.outgoing_column(ui, ctx)),
            Page::App => theme::card(ui, |ui| self.incoming_column(ui, ctx)),
            Page::Conversation => {
                theme::card(ui, |ui| self.subtitles_card(ui, ctx));
                ui.add_space(16.0);
                theme::card(ui, |ui| self.assistant_card(ui, ctx));
            }
            Page::Dictation => theme::card(ui, |ui| self.dictation_card(ui)),
            Page::Reading => theme::card(ui, |ui| self.reading_card(ui, ctx)),
            Page::Models => theme::card(ui, |ui| self.options_card(ui)),
        }
    }

    /// Pied de page : ce qui sort de l'ordinateur sur la page choisie,
    /// d'après les moteurs choisis et les clés trouvées.
    fn footer(&mut self) -> String {
        let names: &[&str] = match self.page {
            Page::Voice => &[usages::OUTGOING],
            Page::App => &[usages::INCOMING],
            Page::Conversation => &[
                usages::SUBTITLES,
                usages::SUBTITLES_TRANSLATED,
                usages::SPEAKERS,
                usages::RECAP,
                usages::ASSISTANT_TEXT,
                usages::ASSISTANT_ASK,
                usages::ASSISTANT_CARDS,
                usages::ASSISTANT_TRIAGE,
            ],
            Page::Dictation => &[usages::DICTATION, usages::DICTATION_FIX],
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
        let keys = self.service_keys();
        let gemini = self.key.is_some();
        let online = usages::online(&self.cfg, names, |e| match &e.service {
            Some(id) => keys.get(id).copied().unwrap_or(false),
            None => e.sink != Sink::Google || gemini,
        });
        let mut parts = Vec::new();
        if matches!(self.page, Page::Voice | Page::App) {
            parts.push(
                tr(
                    "Casque obligatoire.",
                    "Headphones required.",
                    "必须使用耳机。",
                )
                .to_owned(),
            );
        }
        parts.push(match (online.main.join(", "), online.backup.join(", ")) {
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
            (main, backup) => tr(
                format!("Envoyé en ligne : {main} ; {backup} seulement si {main} ne répond pas."),
                format!("Sent online: {main}; {backup} only if {main} doesn't answer."),
                format!("会发送到在线服务：{main}；仅当 {main} 无响应时发送到 {backup}。"),
            ),
        });
        parts.join(" ")
    }

    fn start_stop(&mut self, ui: &mut egui::Ui, side: Side, ctx: &egui::Context, issues: &[Issue]) {
        let blocked = issues.iter().any(|i| i.severity() == Severity::Error)
            || self.pw_lost.load(Ordering::Relaxed);
        let flow = self.flow_mut(side);
        let (running, stopping) = (flow.running(), flow.stopping);
        ui.horizontal(|ui| {
            if running {
                if theme::danger_button(ui, true, "⏹  Arrêter").clicked() {
                    self.flow_mut(side).restart_pending = false;
                    self.stop(side);
                }
            } else {
                let enabled = !blocked && !stopping;
                if theme::primary_button(ui, enabled, "▶  Démarrer").clicked() {
                    self.start(side, ctx);
                }
            }
            let flow = self.flow_mut(side);
            let message = if flow.restart_pending || flow.changed_since.is_some() {
                Some("redémarrage pour appliquer le changement…")
            } else {
                flow.notice.as_deref().filter(|_| flow.running)
            };
            if let Some(message) = message {
                ui.add(egui::Label::new(theme::hint(message)).wrap());
            }
        });
        if let Some(e) = &self.flow_mut(side).error {
            theme::callout(ui, theme::col::error(), e);
        }
    }

    fn outgoing_column(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        card_header(
            ui,
            "Ma voix vers « Micro traduit »",
            &format!("Choisir « {VIRTUAL_MIC_DESCRIPTION} » comme micro dans l'appli de visio."),
            &self.outgoing,
        );
        let locked = self.outgoing.stopping || self.outgoing.restart_pending;
        let mics: Vec<(String, String)> = self
            .nodes
            .iter()
            .filter(|n| {
                n.class.starts_with("Audio/Source")
                    && n.name != VIRTUAL_MIC_NODE_NAME
                    && n.app != OWN_APP_NAME
            })
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect();
        let default_label = self
            .default_source
            .as_ref()
            .and_then(|d| mics.iter().find(|(n, _)| n == d))
            .map_or("micro par défaut".to_owned(), |(_, desc)| {
                format!("par défaut : {desc}")
            });

        theme::section(ui, "Réglages");
        ui.add_enabled_ui(!locked, |ui| {
            egui::Grid::new("reglages_sortant")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    let out = &mut self.cfg.outgoing;
                    ui.label(theme::sub("Moteur"));
                    theme::segmented(
                        ui,
                        &mut out.flow.engine,
                        &[
                            (
                                EngineKind::Hibiki,
                                "Hibiki · local",
                                Some("Sur ta carte graphique, du français vers l'anglais."),
                            ),
                            (
                                EngineKind::Gemini,
                                "Gemini · cloud",
                                Some("Plus de 70 langues ; l'audio est envoyé à Google."),
                            ),
                        ],
                    );
                    ui.end_row();

                    ui.label(theme::sub("Micro"));
                    let selected = out
                        .mic
                        .as_ref()
                        .and_then(|m| mics.iter().find(|(n, _)| n == m))
                        .map_or(default_label.clone(), |(_, d)| d.clone());
                    egui::ComboBox::from_id_salt("micro")
                        .width(theme::field_width(ui))
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut out.mic, None, default_label.clone());
                            for (name, desc) in &mics {
                                ui.selectable_value(&mut out.mic, Some(name.clone()), desc);
                            }
                        });
                    ui.end_row();

                    ui.label(theme::sub("Je parle"));
                    if out.flow.engine == EngineKind::Hibiki {
                        out.flow.source_lang = Some(Lang::new("fr"));
                        out.flow.target_lang = Lang::new("en");
                        ui.label("français");
                    } else {
                        optional_lang_combo(
                            ui,
                            "langue_parlee",
                            &mut out.flow.source_lang,
                            "détection automatique",
                        );
                    }
                    ui.end_row();

                    ui.label(theme::sub("Traduire en"));
                    if out.flow.engine == EngineKind::Hibiki {
                        ui.label("anglais");
                    } else {
                        lang_combo(ui, "langue_cible_sortant", &mut out.flow.target_lang);
                    }
                    ui.end_row();

                    if out.flow.engine == EngineKind::Gemini {
                        translate_model_rows(
                            ui,
                            "modele_sortant",
                            &mut self.cfg.gemini.outgoing_model,
                            &self.models,
                        );
                    }

                    if out.flow.engine == EngineKind::Hibiki {
                        ui.label(theme::sub("Modèle"));
                        let weights = &mut self.cfg.hibiki.weights;
                        egui::ComboBox::from_id_salt("poids_hibiki")
                            .width(theme::field_width(ui))
                            .selected_text(weights.label())
                            .show_ui(ui, |ui| {
                                for w in HibikiWeights::ALL {
                                    let size = weights_dl::download_size(w)
                                        .map_or(String::new(), |s| {
                                            format!(" — {}", crate::i18n::gigabytes(s))
                                        });
                                    let mark = if flows::hibiki_weights_present(w) {
                                        " ✔"
                                    } else {
                                        ""
                                    };
                                    ui.selectable_value(
                                        weights,
                                        w,
                                        format!("{}{size}{mark}", w.label()),
                                    );
                                }
                            });
                        ui.end_row();

                        ui.label("");
                        let selected = LocalModel::Hibiki(self.cfg.hibiki.weights);
                        self.local_model_row(ui, selected);
                        ui.end_row();

                        ui.label(theme::sub("Ressemblance de ma voix"));
                        ui.add(
                            egui::Slider::new(&mut self.cfg.hibiki.cfg_alpha, HIBIKI_CFG_RANGE)
                                .step_by(0.5)
                                .custom_formatter(|v, _| number(v, 1))
                                .custom_parser(parse_number),
                        );
                        ui.end_row();
                        ui.label("");
                        ui.label(theme::hint("1 = sans, 3 = conseillé"));
                        ui.end_row();
                    }
                });
        });
        let issues = self.issues(Side::Outgoing);
        show_issues(ui, &issues);
        ui.add_space(2.0);
        ui.separator();
        ui.add_space(2.0);
        self.start_stop(ui, Side::Outgoing, ctx, &issues);
        let engine = self.cfg.outgoing.flow.engine;
        let rate = flows::output_rate(&self.cfg, Side::Outgoing);
        live_stats(ui, &self.outgoing, rate, engine);
        if engine == EngineKind::Gemini {
            transcripts(ui, "transcriptions_sortant", &self.outgoing);
        }
    }

    /// Traduction locale : langue (les sept de Pocket) et voix, chacune avec
    /// « Télécharger » juste dessous quand elle manque ; une seule fois si
    /// tout manque. Termine les deux lignes de la grille.
    fn incoming_local_voice_rows(&mut self, ui: &mut egui::Ui) {
        self.pocket_language_cell(ui, PocketChoice::Incoming, "langue_cible_entrant_local");
        ui.end_row();
        ui.label(theme::sub("Voix"));
        self.pocket_voice_cell(ui, PocketChoice::Incoming, "voix_entrant_local");
        ui.end_row();
    }

    fn incoming_column(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let local = self.cfg.incoming.flow.engine == EngineKind::Local;
        card_header(
            ui,
            "Son d'une appli vers le casque",
            if local {
                "Traduit par Hy-MT3, phrase par phrase."
            } else {
                "Traduit par Gemini."
            },
            &self.incoming,
        );
        let locked = self.incoming.stopping || self.incoming.restart_pending;
        let mut apps: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.is_foreign_app_stream())
            .map(|n| n.app.clone())
            .collect();
        apps.sort();
        apps.dedup();
        let outputs: Vec<(String, String)> = self
            .nodes
            .iter()
            .filter(|n| n.class == "Audio/Sink" && n.name != REDIRECT_SINK && n.app != OWN_APP_NAME)
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect();

        theme::section(ui, "Réglages");
        ui.add_enabled_ui(!locked, |ui| {
            egui::Grid::new("reglages_entrant")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    let inc = &mut self.cfg.incoming;
                    ui.label(theme::sub("Moteur"));
                    theme::segmented(
                        ui,
                        &mut inc.flow.engine,
                        &[
                            (
                                EngineKind::Gemini,
                                "Gemini · cloud",
                                Some(
                                    "En direct, plus de 70 langues ; l'audio est envoyé à Google.",
                                ),
                            ),
                            (
                                EngineKind::Local,
                                "Hy-MT3 · local",
                                Some(
                                    "Rien ne sort de l'ordinateur : Nemotron écoute, Hy-MT3 \
                                     traduit sur la carte NVIDIA, la voix Pocket lit. Vers \
                                     sept langues (anglais, français, allemand, espagnol, \
                                     italien, portugais, néerlandais), et chaque phrase est \
                                     dite après sa fin : nettement plus tard qu'avec Gemini.",
                                ),
                            ),
                        ],
                    );
                    ui.end_row();

                    ui.label(theme::sub("Application"));
                    let current = match &inc.app {
                        Some(AppSelector::Name(n)) => n.clone(),
                        None => String::new(),
                    };
                    egui::ComboBox::from_id_salt("appli")
                        .width(theme::field_width(ui))
                        .selected_text(if current.is_empty() {
                            "choisir…".to_owned()
                        } else {
                            current.clone()
                        })
                        .show_ui(ui, |ui| {
                            if apps.is_empty() {
                                ui.label("aucune appli ne joue de son");
                            }
                            if !current.is_empty() && !apps.contains(&current) {
                                ui.label(format!("{current} (silencieuse)"));
                            }
                            for app in &apps {
                                ui.selectable_value(
                                    &mut inc.app,
                                    Some(AppSelector::Name(app.clone())),
                                    app,
                                );
                            }
                        });
                    ui.end_row();

                    ui.label(theme::sub("Traduire en"));
                    if inc.flow.engine == EngineKind::Local {
                        self.incoming_local_voice_rows(ui);
                    } else {
                        lang_combo(ui, "langue_cible_entrant", &mut inc.flow.target_lang);
                        ui.end_row();
                    }

                    if self.cfg.incoming.flow.engine == EngineKind::Local {
                        // Seulement ce qui manque, avec « Télécharger ».
                        for model in LocalModel::INCOMING_LOCAL {
                            if !self.local_model_present(model) {
                                ui.label(theme::sub("À installer"));
                                self.local_model_row(ui, model);
                                ui.end_row();
                            }
                        }
                    } else {
                        translate_model_rows(
                            ui,
                            "modele_entrant",
                            &mut self.cfg.gemini.model,
                            &self.models,
                        );
                    }
                    let inc = &mut self.cfg.incoming;

                    ui.label(theme::sub("Son original"));
                    let mut mode = match inc.original_mix {
                        OriginalMix::Ducked { .. } => 0,
                        OriginalMix::Unchanged => 1,
                        OriginalMix::Muted => 2,
                    };
                    let level = match inc.original_mix {
                        OriginalMix::Ducked { level } => level,
                        _ => 0.2,
                    };
                    theme::segmented(
                        ui,
                        &mut mode,
                        &[
                            (0, "baissé", Some(MODE_HELP[0])),
                            (1, "inchangé", Some(MODE_HELP[1])),
                            (2, "coupé", Some(MODE_HELP[2])),
                        ],
                    );
                    inc.original_mix = match mode {
                        0 => OriginalMix::Ducked { level },
                        1 => OriginalMix::Unchanged,
                        _ => OriginalMix::Muted,
                    };
                    ui.end_row();

                    if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                        ui.label(theme::sub("Niveau de l'original"));
                        let mut percent = *level * 100.0;
                        ui.add(
                            egui::Slider::new(&mut percent, 0.0..=100.0)
                                .suffix(" %")
                                .custom_formatter(|v, _| number(v, 0))
                                .custom_parser(parse_number),
                        );
                        *level = percent / 100.0;
                        ui.end_row();
                    }

                    ui.label(theme::sub("Sortie"));
                    let selected = inc
                        .output
                        .as_ref()
                        .and_then(|o| outputs.iter().find(|(n, _)| n == o))
                        .map_or("sortie par défaut".to_owned(), |(_, d)| d.clone());
                    egui::ComboBox::from_id_salt("sortie")
                        .width(theme::field_width(ui))
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut inc.output, None, "sortie par défaut");
                            for (name, desc) in &outputs {
                                ui.selectable_value(&mut inc.output, Some(name.clone()), desc);
                            }
                        });
                    ui.end_row();
                });
        });
        let help = match self.cfg.incoming.original_mix {
            OriginalMix::Ducked { .. } => MODE_HELP[0],
            OriginalMix::Unchanged => MODE_HELP[1],
            OriginalMix::Muted => MODE_HELP[2],
        };
        ui.add(egui::Label::new(theme::hint(help)).wrap());
        let issues = self.issues(Side::Incoming);
        show_issues(ui, &issues);
        ui.add_space(2.0);
        ui.separator();
        ui.add_space(2.0);
        self.start_stop(ui, Side::Incoming, ctx, &issues);
        let engine = self.cfg.incoming.flow.engine;
        let rate = flows::output_rate(&self.cfg, Side::Incoming);
        live_stats(ui, &self.incoming, rate, engine);
        transcripts(ui, "transcriptions_entrant", &self.incoming);
    }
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
