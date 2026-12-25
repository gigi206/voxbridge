//! Interface graphique (eframe/egui) : une page par activité, choisie dans
//! la barre latérale.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, TryLockError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, CornerRadius, Margin};
use voxbridge_audio_pw::{AudioError, NodeInfo, PwThread};
use voxbridge_core::catalog::{Activity, Chains};
use voxbridge_core::config::{AppConfig, EngineKind, HibikiWeights, OnScreen, OriginalMix, Side};
use voxbridge_core::engine::{EngineEvent, EngineStatus};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::sync::LockExt as _;
use voxbridge_core::usages::{self, Reach, Sink};
use voxbridge_core::validate::{Issue, Severity, ValidationContext, validate};

use crate::dev_shot::DevShot;
use crate::flow_text::{self, Covered};
use crate::flows::{self, FlowEvent, FlowHandle, FlowMsg, FlowStats, SharedPw};
use crate::i18n::tr;
use crate::instance;
use crate::screen::ScreenSwitch;
use crate::secrets::{self, KeyId, KeySource};
use crate::shortcuts::{self, ShortcutState};
use crate::tray::{self, TrayOrder};
use crate::{appearance, icons, kit, settings, theme};

mod analysis;
mod app_page;
mod app_profiles;
mod assistant;
mod assistant_page;
mod chain;
mod conversation_page;
mod devices;
mod dictation;
mod dictation_page;
mod file_list;
mod job;
mod keep;
mod keys;
mod languages;
mod local_models;
mod mic_test;
mod models;
mod models_page;
mod options;
mod profiles;
mod reading;
mod reading_page;
mod recap;
mod record;
mod seance_window;
mod search;
mod shell;
mod subtitles;
mod text_models;
mod voice_page;
mod welcome_page;
mod words;
mod workflow_page;

/// Fenêtre plus basse : marge et titres réduits, la place va au contenu.
const SHORT_BELOW: f32 = 700.0;

/// La fenêtre de `ctx` est basse ([`SHORT_BELOW`]).
fn short_window(ctx: &egui::Context) -> bool {
    ctx.content_rect().height() < SHORT_BELOW
}

/// Usages de la conversation, pour dire ce qui part en ligne.
const CONVERSATION_USAGES: &[&str] = &[
    usages::SUBTITLES,
    usages::SUBTITLES_TRANSLATED,
    usages::SPEAKERS,
];
/// … pendant une dictée : sous sa chaîne.
const DICTATION_USAGES: &[&str] = &[
    usages::DICTATION,
    usages::DICTATION_FIX,
    usages::DICTATION_TRANSLATE,
];
/// … et pour l'assistant.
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

/// Marge sous le contenu d'une page.
const PAGE_BOTTOM: i8 = 20;
const SAVE_DELAY: Duration = Duration::from_millis(800);
/// Après une écriture ratée (disque plein…), nouvel essai.
const SAVE_RETRY: Duration = Duration::from_secs(10);

/// Dans combien de temps écrire (zéro : maintenant) ; `None` : rien à écrire.
/// `since` : le premier changement pas encore écrit (dans le futur après un
/// échec, pour espacer les essais), oublié dès que tout est comme au fichier.
fn save_due(pending: bool, since: &mut Option<Instant>, now: Instant) -> Option<Duration> {
    if !pending {
        *since = None;
        return None;
    }
    let from = *since.get_or_insert(now);
    Some((from + SAVE_DELAY).saturating_duration_since(now))
}
/// Temps au moins entre deux images : la cadence, puisque l'affichage
/// n'attend pas l'écran (voir [`run`]).
const FRAME: Duration = Duration::from_millis(16);
/// Après SIGINT/SIGTERM, délai laissé à la fenêtre pour se fermer d'elle-même.
const SIGNAL_CLOSE_GRACE: Duration = Duration::from_secs(3);
/// Fermeture commencée : temps laissé au plus pour finir les enregistrements
/// et écrire les réglages.
const CLOSE_LIMIT: Duration = Duration::from_secs(60);
/// Arrêt tenu pour bloqué, le processus est alors tué : plus que la somme de
/// ses attentes bornées.
const QUIT_GUARD: Duration = Duration::from_secs(120);
/// Où en est la fermeture de [`VoxApp`], pour le fil du signal.
static CLOSING: AtomicU8 = AtomicU8::new(OPEN);
const OPEN: u8 = 0;
const ENDING: u8 = 1;
const ENDED: u8 = 2;

/// Temps laissé à l'arrêt une fois le serveur X disparu : une fermeture déjà
/// commencée n'a pas besoin de lui pour finir.
fn time_without_x() -> Duration {
    match CLOSING.load(Ordering::SeqCst) {
        OPEN => crate::end::LAST_WORDS,
        _ => CLOSE_LIMIT,
    }
}

/// Attend, avant de sortir d'un signal, qu'une fermeture commencée finisse ;
/// puis laisse à la fenêtre le temps de se détruire.
fn wait_for_the_close(state: &AtomicU8, limit: Duration, pause: Duration) {
    if state.load(Ordering::SeqCst) == OPEN {
        return;
    }
    let deadline = Instant::now() + limit;
    while state.load(Ordering::SeqCst) != ENDED && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(pause);
}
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
        // Sans attendre l'écran : XWayland ne rend la main qu'une fois par
        // seconde à une fenêtre invisible (autre bureau, session
        // verrouillée), et toutes les fenêtres partagent ce fil : la Séance
        // se figeait avec la principale (mesuré). Cadence : [`FRAME`].
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: false,
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "voxbridge",
        options,
        Box::new(|cc| {
            let app = VoxApp::new(cc, listener)?;
            Ok(Box::new(Windows(Arc::new(Mutex::new(app)))))
        }),
    )
    .map_err(|e| anyhow::anyhow!("interface graphique : {e}"))
}

/// Réveille la fenêtre principale, de n'importe quel fil : elle relève ce
/// qui est arrivé, et la Séance suit. Un simple `request_repaint` viserait
/// la fenêtre en train de se dessiner, qui peut être la Séance.
pub(crate) fn wake(ctx: &egui::Context) {
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

/// L'appli, partagée entre ses deux fenêtres : la Séance se dessine
/// d'elle-même (fenêtre « différée » d'egui), même la principale réduite.
/// Toutes deux sur le fil de la fenêtre, jamais l'une pendant l'autre : le
/// verrou n'attend pas.
struct Windows(Arc<Mutex<VoxApp>>);

fn lock_app(app: &Mutex<VoxApp>) -> std::sync::MutexGuard<'_, VoxApp> {
    app.locked()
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
    slots.locked()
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
    /// La Conversation écoute le même son : le texte est le sien.
    covered: Covered,
    /// Sous-titres à l'écran, lus en marche par le flux.
    screen: ScreenSwitch,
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
            covered: std::mem::take(&mut self.covered),
            screen: std::mem::take(&mut self.screen),
            ..FlowUi::default()
        };
    }

    fn on_engine(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status { status, .. } => self.status = Some(status),
            // Le texte va dans la séance (fil du flux).
            EngineEvent::Transcript { .. }
            | EngineEvent::Segment { .. }
            | EngineEvent::StepTime { .. } => {}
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
            EngineEvent::Diagnostic { message, .. } => eprintln!("voxbridge : {message}"),
            EngineEvent::Error { message, fatal, .. } => {
                if fatal || self.error.is_none() {
                    self.error = Some(message);
                }
            }
        }
    }
}

struct VoxApp {
    cfg: AppConfig,
    saved_cfg: AppConfig,
    /// Chaînes des activités ; font foi pour celles qui tournent sur la
    /// leur ([`voxbridge_core::catalog::chain_of`]).
    chains: Chains,
    saved_chains: Chains,
    /// Chaînes des activités lues ou enregistrées, réécrites telles quelles
    /// tant que leur activité ne change pas.
    stored: settings::Stored,
    /// Les autres profils (`profiles.toml`).
    profiles: settings::ProfileStore,
    profile_ui: profiles::ProfileUi,
    changed_at: Option<Instant>,
    save_error: Option<String>,
    /// Réglages illisibles ou en partie inconnus au lancement.
    load_warning: Option<String>,
    pw: SharedPw,
    /// Connexion au serveur PipeWire perdue : relancer voxbridge.
    pw_lost: Arc<AtomicBool>,
    /// Ce qui dépendait de PipeWire a été arrêté depuis sa perte.
    pw_stopped: bool,
    /// Le micro traduit est là (il reste après l'arrêt).
    virtual_mic: Arc<AtomicBool>,
    stale_cleaned: usize,
    tx: mpsc::Sender<FlowMsg>,
    rx: mpsc::Receiver<FlowMsg>,
    outgoing: FlowUi,
    incoming: FlowUi,
    nodes: Vec<NodeInfo>,
    default_source: Option<String>,
    /// Essai d'un micro, tant qu'il est à l'écran, et son dernier raté.
    mic_test: Option<mic_test::MicTest>,
    /// Le micro et ce qui l'a empêché.
    mic_test_error: Option<(String, String)>,
    /// Niveau du son d'origine réglé pour « Baissé », avant qu'un autre
    /// choix le quitte.
    lowered_level: Option<f32>,
    last_refresh: Option<Instant>,
    /// Clés du trousseau, lues hors du fil de la fenêtre.
    keys: keys::KeyStore,
    /// Fin de la clé Gemini vue en dernier : quand elle change, les modèles
    /// proposés sont relus.
    seen_key_tail: Option<String>,
    /// Clés de service enregistrées ou retirées depuis le lancement : ce
    /// qui en garde une la relit quand ce compte change.
    service_key_changes: u64,
    /// Une clé est aussi dans `GEMINI_API_KEY` (secours si le trousseau est vide).
    key_env: bool,
    /// Aperçu de la superposition (Réglages) et son début.
    overlay_preview: Option<(crate::overlay::SharedOverlay, Instant)>,
    /// Aperçu impossible : pourquoi.
    overlay_preview_error: Option<String>,
    /// Poids Hibiki choisis et leur présence, recalculée quand le choix change.
    hibiki_present: (HibikiWeights, bool),
    screenshot: Option<DevShot>,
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
    /// 6:Drag=520/337/600/337;7:Scroll=600/400/-500 »),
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
    welcome: welcome_page::WelcomeUi,
    dictation: dictation::DictationUi,
    subtitles: subtitles::SubtitlesUi,
    /// Ce qui s'est dit depuis « Nouvelle séance » (la Conversation l'écrit).
    seance: crate::seance::Seance,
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
    /// La croix a caché la fenêtre principale dans la barre du haut ;
    /// `hiding` : elle le sera après cette image.
    hidden: bool,
    hiding: bool,
    /// Début de la dernière image de chaque fenêtre (voir [`FRAME`]).
    last_frames: egui::ViewportIdMap<Instant>,
    /// La séance détachée dans sa fenêtre.
    seance_window: seance_window::SeanceWindow,
    /// La séance enregistrée, ou à enregistrer avant de quitter.
    keep: keep::Keep,
    /// Enregistrement du son.
    recording: record::Recording,
    analysis: analysis::Analysis,
    workflows: workflow_page::WorkflowUi,
}

impl VoxApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        listener: Option<instance::Listening>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // SIGINT/SIGTERM : arrêt des flux depuis le thread du signal (les applis
        // redirigées retrouvent leur sortie), puis fermeture par la boucle de
        // la fenêtre. Un `exit` depuis ce thread pendant qu'elle dessine (flux
        // en cours : 10 images/s) fait planter les destructeurs de libEGL
        // (SIGSEGV vu sous gdb) ; sortie directe seulement si la fenêtre ne se
        // ferme pas (masquée, plus redessinée).
        let slots: Arc<Mutex<Slots>> = Arc::default();
        let quit = Arc::new(AtomicBool::new(false));
        // Serveur X disparu : la fenêtre ne fermera rien, les applis
        // redirigées retrouvent leur sortie d'ici.
        let s = slots.clone();
        crate::end::when_x_server_dies(time_without_x, move || {
            Slots::stop_all(&s);
            wait_for_the_close(&CLOSING, CLOSE_LIMIT, Duration::ZERO);
        });
        let (s, ctx, q) = (slots.clone(), cc.egui_ctx.clone(), quit.clone());
        ctrlc::set_handler(move || {
            // D'abord : ce fil ne rendra pas la main, un autre signal n'y
            // ferait rien.
            crate::end::within(QUIT_GUARD);
            // Fermeture voulue : la fenêtre ne doit pas se cacher dans la barre.
            q.store(true, Ordering::Relaxed);
            Slots::stop_all(&s);
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            wake(&ctx);
            std::thread::sleep(SIGNAL_CLOSE_GRACE);
            wait_for_the_close(&CLOSING, CLOSE_LIMIT, SIGNAL_CLOSE_GRACE);
            crate::before_exit();
            std::process::exit(0);
        })?;
        theme::apply(&cc.egui_ctx);
        // `llama-server` d'un autre programme vérifié en arrière-plan.
        let ctx = cc.egui_ctx.clone();
        crate::assistant::local_server::on_checked(move || wake(&ctx));
        let _ = crate::assistant::local_server::foreign_server_now();
        // Sans PipeWire, la fenêtre s'ouvre et le dit (depuis le menu, une
        // erreur ici ne se verrait nulle part).
        let pw = PwThread::spawn().unwrap_or_else(|e| {
            eprintln!("voxbridge : {e}");
            PwThread::lost()
        });
        let stale_cleaned = pw.stale_redirects_cleaned;
        // La langue d'abord : les avertissements du chargement sont écrits
        // dedans (`peek` ne fait que lire).
        crate::i18n::apply(settings::peek().cfg.interface.language);
        let (settings::Live { cfg, chains }, stored, load_warning) = settings::load();
        let ui = crate::i18n::apply(cfg.interface.language);
        if ui.cjk().is_some() || crate::i18n::config_needs_cjk(&cfg) {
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
                wake(&ctx);
            })
        });
        let mut app = Self {
            saved_cfg: cfg.clone(),
            saved_chains: chains.clone(),
            chains,
            stored,
            profiles: settings::load_profiles(),
            profile_ui: Default::default(),
            cfg,
            changed_at: None,
            save_error: None,
            load_warning,
            pw_lost: pw.lost_flag(),
            pw_stopped: false,
            virtual_mic: pw.virtual_mic_flag(),
            pw: Arc::new(Mutex::new(pw)),
            stale_cleaned,
            tx,
            rx,
            outgoing: FlowUi::default(),
            incoming: FlowUi::default(),
            nodes: Vec::new(),
            default_source: None,
            mic_test: None,
            mic_test_error: None,
            lowered_level: None,
            last_refresh: None,
            keys: {
                let ctx = cc.egui_ctx.clone();
                keys::KeyStore::new(secrets::lookup_unless, move || wake(&ctx))
            },
            seen_key_tail: None,
            service_key_changes: 0,
            key_env: false,
            overlay_preview: None,
            overlay_preview_error: None,
            hibiki_present: (weights, flows::hibiki_weights_present(weights)),
            screenshot: DevShot::from_env("VOXBRIDGE_SCREENSHOT"),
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
                appearance::System::watch(move || wake(&ctx))
            },
            reading: ReadingUi::default(),
            models: ModelList::default(),
            chain_views: Default::default(),
            local_models: LocalModels::default(),
            services_ui: options::ServicesUi::default(),
            welcome: Default::default(),
            dictation: dictation::DictationUi::default(),
            subtitles: subtitles::SubtitlesUi::default(),
            seance: Default::default(),
            assistant: assistant::AssistantUi::default(),
            shortcuts: None,
            tray: None,
            tray_rx,
            _instance: instance,
            quit,
            hidden: false,
            hiding: false,
            last_frames: Default::default(),
            seance_window: Default::default(),
            keep: Default::default(),
            recording: Default::default(),
            analysis: Default::default(),
            workflows: workflow_page::WorkflowUi::load(),
        };
        // Icône seulement avec une fenêtre X11 (sinon elle ne pourrait pas la
        // réafficher) ; affichée par la zone de notification (extension AppIndicator).
        if std::env::var_os("DISPLAY").is_some() {
            match tray::Tray::spawn(tray_tx, cc.egui_ctx.clone()) {
                Ok(tray) => app.tray = Some(tray),
                Err(e) => eprintln!("voxbridge : {e} ; la croix fermera voxbridge"),
            }
        }
        app.request_keys();
        app.note_gemini_key();
        // Page de départ (sauf page demandée pour les essais) : l'accueil
        // tant que rien n'est prêt ; sans clé ni accueil passé, la page où
        // la saisir (comme avant l'accueil).
        if std::env::var_os("VOXBRIDGE_TAB").is_none() {
            let models = app.any_local_model();
            let welcomed = app.cfg.interface.welcomed;
            let services = !app.cfg.services.is_empty();
            // Clé pas encore lue : pas de détour, elle est sans doute là.
            let key = app.gemini_source().is_some()
                || app.keys.trouble(&KeyId::Gemini) == Some(keys::Trouble::Reading);
            if welcome_page::should_welcome(welcomed, key, models, services) {
                app.page = Page::Welcome;
            } else if !key && !welcomed {
                app.page = Page::Models;
            }
        }
        app.follow_theme(&cc.egui_ctx);
        // Développement : VOXBRIDGE_AUTOSTART=outgoing|incoming|sous-titres|assistant|lancer,
        // plusieurs séparés par des virgules (« incoming,lancer » : l'assistant
        // sur la traduction de l'appli). Ici plutôt que dans `logic` : la
        // création a lieu même quand la fenêtre est masquée.
        app.record_at_launch();
        let autostart = app.autostart.take().unwrap_or_default();
        for what in autostart.split(',') {
            match what.trim() {
                "outgoing" => app.start(Side::Outgoing, &cc.egui_ctx),
                "incoming" => app.start(Side::Incoming, &cc.egui_ctx),
                "sous-titres" => app.start_subtitles(&cc.egui_ctx),
                // Comme « Démarrer » : l'assistant s'il le peut.
                "assistant" => app.start_conversation(&cc.egui_ctx),
                // Comme « Lancer » : l'assistant sur la séance en cours.
                "lancer" => app.start_assistant(),
                _ => {}
            }
        }
        Ok(app)
    }

    /// La Conversation écoute-t-elle le son du sens `side` ?
    fn covered(&self, side: Side) -> bool {
        flow_text::heard(&self.cfg, side).is_some_and(|heard| {
            flow_text::covered(
                &self.subtitles.listening(),
                &heard,
                self.default_source.as_deref(),
            )
        })
    }

    /// Une voix, un texte : chaque flux sait si la Conversation écrit le sien.
    fn sync_covered(&self) {
        for side in [Side::Outgoing, Side::Incoming] {
            self.flow_ui(side).covered.set(self.covered(side));
        }
    }

    /// Une traduction qui écrit du texte dans la séance tourne (Hibiki n'en
    /// a pas) ; `busy` : ou démarre, s'arrête, se relance.
    fn flow_writes(&self, busy: bool) -> bool {
        [Side::Outgoing, Side::Incoming].into_iter().any(|side| {
            let f = self.flow_ui(side);
            let on = f.running || (busy && (f.stopping || f.restart_pending));
            on && self.cfg.flow(side).engine.caps().text
        })
    }

    /// L'assistant a de quoi lire : la Conversation, ou une traduction qui
    /// écrit du texte, tourne.
    fn assistant_reads(&self) -> bool {
        self.subtitles.session().is_some() || self.flow_writes(false)
    }

    /// Quelque chose écrit dans la séance (ou va y écrire, ou finit) :
    /// Conversation, ma voix ou une appli traduites, analyse d'un fichier.
    fn seance_busy(&self) -> bool {
        self.writers_busy() || self.analysis.running()
    }

    /// La conversation ou une traduction écrit (ou va écrire) dans la séance.
    fn writers_busy(&self) -> bool {
        self.subtitles.busy()
            || [&self.outgoing, &self.incoming]
                .iter()
                .any(|f| f.running || f.stopping || f.restart_pending)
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
            let flow = self.flow_mut(msg.side);
            match msg.event {
                FlowEvent::Engine(event) => flow.on_engine(event),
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

    /// PipeWire perdu : plus aucun son n'arrive ; ce qui écoute s'arrête au
    /// lieu de continuer sur du silence (la bannière dit pourquoi).
    fn stop_after_pipewire_loss(&mut self) {
        if self.pw_stopped || !self.pw_lost.load(Ordering::Relaxed) {
            return;
        }
        self.pw_stopped = true;
        self.stop_recording();
        self.stop_listening();
    }

    fn refresh_hibiki_present(&mut self, force: bool) {
        let weights = self.cfg.hibiki.weights;
        if force || self.hibiki_present.0 != weights {
            self.hibiki_present = (weights, flows::hibiki_weights_present(weights));
        }
    }

    /// Écrit les réglages ; ratés, ils le seront de nouveau plus tard.
    fn write(&mut self) -> Result<(), String> {
        let saved = self.save();
        self.save_error = saved.clone().err();
        self.changed_at = saved
            .is_err()
            .then(|| Instant::now() + SAVE_RETRY - SAVE_DELAY);
        saved
    }

    /// Réglages ou chaînes changés depuis le dernier enregistrement.
    fn unsaved(&self) -> bool {
        self.cfg != self.saved_cfg || self.chains != self.saved_chains
    }

    fn save(&mut self) -> Result<(), String> {
        let saved = settings::save(&self.saved_cfg, &self.cfg, &self.chains, &mut self.stored);
        self.saved_cfg = self.cfg.clone();
        self.saved_chains = self.chains.clone();
        saved
    }

    fn autosave(&mut self, ctx: &egui::Context) {
        let pending = self.unsaved() || self.save_error.is_some();
        // Langue CJK choisie : la police avant le premier texte.
        if pending && self.changed_at.is_none() && crate::i18n::config_needs_cjk(&self.cfg) {
            theme::need_cjk(ctx);
        }
        match save_due(pending, &mut self.changed_at, Instant::now()) {
            Some(Duration::ZERO) => {
                let _ = self.write();
            }
            Some(wait) => ctx.request_repaint_after(wait),
            None => {}
        }
    }

    fn issues(&self, side: Side) -> Vec<Issue> {
        validate(
            &flows::single_flow(&self.cfg, side),
            &ValidationContext {
                gemini_key_present: self.gemini_source().is_some(),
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
        if self.cfg.flow(side).engine.caps().text
            && self.leaves_file(keep::Then::Translate(side), ctx)
        {
            return;
        }
        let api_key = self.gemini_value();
        let ctx = ctx.clone();
        let screen = self.flow_ui(side).screen.clone();
        screen.set(self.cfg.on_screen(side));
        // Le texte va dans la séance, sauf quand la Conversation écoute déjà
        // le même son (dès le départ, puis à chaque image).
        let covered = Covered::default();
        covered.set(self.covered(side));
        let handle = flows::start(
            side,
            flows::single_flow(&self.cfg, side),
            api_key,
            self.pw.clone(),
            self.tx.clone(),
            Arc::new(move || wake(&ctx)),
            Some(screen),
            Some((self.seance.access(), covered.clone())),
        );
        *lock_slots(&self.slots).get(side) = Some(handle);
        let key = restart_key(&self.cfg, side);
        let flow = self.flow_mut(side);
        flow.reset_live();
        flow.covered = covered;
        flow.running = true;
        flow.status = Some(EngineStatus::Connecting);
        flow.started_key = Some(key);
    }

    /// Réglages modifiés pendant la traduction : le niveau de l'original
    /// s'applique en direct ; tout autre changement redémarre le flux, une fois
    /// l'ancien entièrement nettoyé (jamais deux redirections de l'appli à la
    /// fois). Un réglage invalide laisse tourner le flux en cours.
    fn apply_settings_changes(&mut self, ctx: &egui::Context) {
        for side in [Side::Outgoing, Side::Incoming] {
            self.flow_ui(side).screen.set(self.cfg.on_screen(side));
        }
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
                        Some(tr!("window.restarted_with_the_new_settings").into());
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
        if self.screenshot.as_mut().is_some_and(|shot| shot.poll(ctx)) {
            self.screenshot = None;
            self.quit.store(true, Ordering::Relaxed);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl VoxApp {
    /// Icône de la barre du haut : réafficher ou quitter ; croix de la fenêtre
    /// (et Alt+F4) : cacher, tant que l'icône est affichée pour la réafficher
    /// (sinon fermer, en proposant d'abord de garder la séance : jamais de
    /// fenêtre cachée sans moyen de la retrouver).
    fn tray_orders(&mut self, ctx: &egui::Context) {
        while let Ok(order) = self.tray_rx.try_recv() {
            match order {
                TrayOrder::Show => self.show_main(ctx),
                TrayOrder::Quit => self.ask_to_quit(ctx),
            }
        }
        if self.quit.load(Ordering::Relaxed) || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.tray.as_ref().is_some_and(tray::Tray::shown) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hiding = true;
        } else if self.quitting_loses() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.ask_to_quit(ctx);
        }
    }

    /// La fenêtre principale, devant.
    fn show_main(&mut self, ctx: &egui::Context) {
        (self.hidden, self.hiding) = (false, false);
        raise_main(ctx);
    }

    /// Ferme voxbridge, sans plus rien demander.
    fn quit_now(&mut self, ctx: &egui::Context) {
        // Les fichiers finis proprement avant de partir.
        self.stop_recording();
        self.quit.store(true, Ordering::Relaxed);
        // La principale : fermer la fenêtre en cours laisserait voxbridge
        // ouvert.
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    /// Attend que [`FRAME`] soit passé depuis l'image précédente de cette
    /// fenêtre ; rien après un temps mort.
    fn pace(&mut self, window: egui::ViewportId) {
        if let Some(last) = self.last_frames.get(&window) {
            std::thread::sleep(FRAME.saturating_sub(last.elapsed()));
        }
        self.last_frames.insert(window, Instant::now());
    }
}

impl VoxApp {
    /// Réglages et workflows en attente, écrits ; un échec est dit sur la
    /// sortie d'erreur.
    fn save_pending(&mut self) {
        if (self.unsaved() || self.save_error.is_some())
            && let Err(e) = self.save()
        {
            eprintln!("voxbridge : {e}");
            self.save_error = Some(e);
        }
        self.workflows.save(true);
        if let Some(e) = self.workflows.save_error() {
            eprintln!("voxbridge : {e}");
        }
    }
}

impl Drop for VoxApp {
    fn drop(&mut self) {
        CLOSING.store(ENDING, Ordering::SeqCst);
        crate::end::within(QUIT_GUARD);
        // D'abord : la suite peut attendre (des fichiers à finir), et les applis
        // redirigées retrouvent leur sortie. Arrêts déjà lancés compris.
        self.save_pending();
        Slots::stop_all(&self.slots);
        self.local_models.cancel_all();
        self.analysis.cancel();
        self.reading.shutdown();
        drop(self.shortcuts.take());
        // Avant PipeWire : la dictée a peut-être un micro ouvert, les
        // sous-titres une capture.
        self.dictation.shutdown();
        // L'assistant lit les sous-titres : arrêté avant eux.
        self.assistant.shutdown();
        self.finish_recordings();
        self.subtitles.shutdown();
        self.workflows.shutdown();
        // Ce qu'une étape de l'arrêt aurait encore changé.
        self.save_pending();
        CLOSING.store(ENDED, Ordering::SeqCst);
    }
}

impl eframe::App for Windows {
    /// Une fois par image de chaque fenêtre, avant tout le reste.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Texte collé ou saisi, dans quelque champ que ce soit : sa police
        // avant qu'il soit dessiné.
        for event in &raw_input.events {
            if let egui::Event::Paste(text)
            | egui::Event::Text(text)
            | egui::Event::Ime(egui::ImeEvent::Commit(text)) = event
            {
                theme::note_text(ctx, text);
            }
        }
        let mut app = lock_app(&self.0);
        app.pace(raw_input.viewport_id);
        if raw_input.viewport_id == egui::ViewportId::ROOT {
            app.dev_input(ctx, raw_input);
        }
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        lock_app(&self.0).logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut app = lock_app(&self.0);
        app.ui(ui);
        app.seance_window.declare(ui.ctx(), &self.0);
    }

    /// Fenêtre transparente hors des panneaux : coins arrondis.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

impl VoxApp {
    /// Développement : les touches et clics de `VOXBRIDGE_KEYS`, à leur
    /// heure, dans la fenêtre principale.
    fn dev_input(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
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

    /// Relève ce qui est arrivé, à chaque image de la principale (même
    /// cachée ou réduite).
    fn logic(&mut self, ctx: &egui::Context) {
        self.tray_orders(ctx);
        self.drain_messages(ctx);
        self.end_mic_test(ctx);
        self.stop_after_pipewire_loss();
        self.poll_analysis(ctx);
        self.poll_workflow(ctx);
        if self.keys.collect() {
            self.note_gemini_key();
        }
        self.drain_local_models();
        self.drain_reading();
        self.drain_models(ctx);
        self.drain_dictation(ctx);
        self.guard_logout(ctx);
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
        self.sync_covered();
        self.follow_recording();
        self.end_recordings(ctx);
        self.drain_assistant(ctx);
        self.drain_shortcuts(ctx);
        self.overlay_preview_tick(ctx);
        self.refresh_hibiki_present(false);
        self.refresh_nodes();
        self.autosave(ctx);
        if self.workflows.save(false) {
            ctx.request_repaint_after(SAVE_DELAY);
        }
        self.apply_settings_changes(ctx);
        self.handle_screenshot(ctx);
        self.finish_quit(ctx);
        self.seance_window.follow(ctx);
        if self.outgoing.running()
            || self.incoming.running()
            || self.outgoing.restart_pending
            || self.incoming.restart_pending
            || self.local_models.downloading()
            || self.reading.running()
            || self.workflows.running()
            || self.dictation.busy()
            || self.subtitles.busy()
            || self.assistant.busy()
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            ctx.request_repaint_after(REFRESH_PERIOD);
        }
    }

    /// Une image de la principale.
    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.follow_theme(&ctx);
        // Cachée ou réduite, elle n'a rien à dessiner (egui la passe quand
        // même en revue tant que la Séance est visible).
        if !self.hidden && ctx.input(|i| i.viewport().visible() != Some(false)) {
            self.main_window(ui, &ctx);
        }
        if std::mem::take(&mut self.hiding) {
            self.hidden = true;
        }
    }

    /// La fenêtre principale : barre de titre, activités, page.
    fn main_window(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = theme::pal();
        // Coins arrondis de la fenêtre (le reste est transparent) : en haut
        // pour la barre de titre, en bas pour la barre latérale et le pied.
        let radius = theme::window_radius(ctx);
        egui::Panel::top("titre")
            .exact_size(theme::TITLE_BAR)
            .frame(theme::title_bar_frame(radius, 18))
            .show(ui, |ui| self.title_bar(ui));
        self.sidebar_panel(ui, ctx, radius);
        let footer = self.footer();
        if let Some(footer) = &footer {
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
                .show(ui, |ui| footer.show(ui));
        }
        // Derrière le coin arrondi du contenu : la couleur de la barre, pas
        // le fond transparent de la fenêtre. Sans pied de page, il a aussi
        // le coin de la fenêtre.
        let corner = CornerRadius {
            se: if footer.is_none() { radius } else { 0 },
            ..CornerRadius::ZERO
        };
        ui.painter()
            .rect_filled(ui.available_rect_before_wrap(), corner, p.sidebar);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.canvas)
                    .inner_margin(Margin {
                        left: 34,
                        right: 0,
                        top: if short_window(ctx) { 14 } else { 28 },
                        // Le fondu du défilement, un rectangle, s'arrête
                        // avant le coin.
                        bottom: corner.se as i8,
                    })
                    .corner_radius(CornerRadius { nw: 14, ..corner }),
            )
            .show(ui, |ui| {
                // La barre de la page tient dans la marge de droite, que la
                // page défile ou non, hors du bord qui redimensionne la fenêtre.
                let scroll = ui.spacing().scroll;
                ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                ui.spacing_mut().scroll.bar_outer_margin = theme::RESIZE_EDGE;
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(self.page)
                    .auto_shrink([false, false])
                    .content_margin(Margin {
                        right: 34,
                        bottom: PAGE_BOTTOM,
                        ..Margin::ZERO
                    });
                if let Some(y) = dev_scroll() {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| {
                    ui.spacing_mut().scroll = scroll;
                    self.notices(ui);
                    self.page_content(ui, ctx);
                });
            });
        // Fenêtres des services, ouvertes de toute page (l'accueil, une
        // chaîne sans clé).
        self.record_question(ctx, record::Asked::Main);
        self.service_dialog(ctx);
        self.service_remove_modal(ctx);
        self.local_delete_modal(ctx);
        self.profile_modals(ctx);
        self.replace_modal(ctx);
        self.quit_modal(ctx);
        theme::window_edges(ctx);
    }

    /// Raccourcis globaux : ouverts tant que la dictée est activée ou
    /// l'assistant démarré, appuis donnés aux services en marche (appelé à
    /// chaque image ; les appuis eux-mêmes ne passent pas par ici).
    fn drain_shortcuts(&mut self, ctx: &egui::Context) {
        // Le raccourci de l'assistant ne sert qu'à « Demander » : rien à
        // déclarer pour les fiches seules.
        let wanted = self.cfg.dictation.enabled
            || self.assistant.answers_requests()
            || (self.assistant.starting() && self.cfg.assistant.solicited);
        match (&self.shortcuts, wanted) {
            (None, true) => {
                let ctx = ctx.clone();
                self.shortcuts = Some(shortcuts::Shortcuts::spawn(Arc::new(move || wake(&ctx))));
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

/// Développement : `VOXBRIDGE_SCROLL=1200` tient la page défilée de tant
/// de points (captures du bas d'une page longue ; le défilement est figé).
fn dev_scroll() -> Option<f32> {
    static Y: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *Y.get_or_init(|| std::env::var("VOXBRIDGE_SCROLL").ok()?.parse().ok())
}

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
/// niveau de l'original (mode Baissé) et les sous-titres à l'écran n'en font
/// pas partie : réglés en marche. Des modèles Gemini, seul celui de la
/// traduction compte.
fn restart_key(cfg: &AppConfig, side: Side) -> String {
    let model = cfg.translate_model(side);
    match side {
        Side::Incoming => {
            let mut inc = cfg.incoming.clone();
            inc.output = cfg.output_of(&inc.output);
            if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                *level = 0.0;
            }
            inc.on_screen = OnScreen::Off;
            format!("{inc:?} {model}")
        }
        Side::Outgoing => {
            let mut out = cfg.outgoing.clone();
            out.mic = cfg.mic_of(&out.mic);
            out.on_screen = OnScreen::Off;
            format!("{out:?} {:?} {model}", cfg.hibiki)
        }
    }
}

impl VoxApp {
    /// Demande la clé Gemini et celles des services : au lancement, et
    /// quand elle a pu changer.
    fn request_keys(&mut self) {
        let mut ids = vec![KeyId::Gemini];
        ids.extend(
            self.cfg
                .services
                .iter()
                .filter(|s| s.needs_key())
                .map(|s| KeyId::Service(s.id.clone())),
        );
        self.keys.ensure(&ids);
    }

    /// Relit la clé Gemini et son origine.
    fn refresh_key(&mut self) {
        self.keys.forget(&KeyId::Gemini);
        self.request_keys();
        self.note_gemini_key();
    }

    /// Autre clé, autre projet Google : les modèles proposés peuvent changer.
    fn note_gemini_key(&mut self) {
        let tail = self.gemini_tail();
        if tail != self.seen_key_tail {
            self.models.invalidate();
        }
        self.seen_key_tail = tail;
        self.key_env = secrets::env_key_present();
        if self.gemini_source().is_some() {
            self.assistant_back_on();
        }
    }

    /// D'où vient la clé Gemini ; `None` : pas de clé lue.
    fn gemini_source(&self) -> Option<KeySource> {
        self.keys.known(&KeyId::Gemini).map(|(_, source)| *source)
    }

    /// 4 derniers caractères de la clé utilisée (la reconnaître sans
    /// l'afficher).
    fn gemini_tail(&self) -> Option<String> {
        self.keys
            .known(&KeyId::Gemini)
            .map(|(key, _)| secrets::key_tail(key))
    }

    fn gemini_value(&self) -> Option<String> {
        self.keys.known(&KeyId::Gemini).map(|(key, _)| key.clone())
    }

    /// Messages de la fenêtre, en tête de chaque page.
    fn notices(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal();
        let before = ui.cursor().top();
        if self.pw_lost.load(Ordering::Relaxed) {
            kit::callout(ui, p.live, &AudioError::Lost.to_string());
        }
        if let Some(e) = &self.save_error {
            kit::callout(ui, p.live, &tr!("window.settings_not_saved"));
        }
        let close = |ui: &mut egui::Ui| {
            kit::button(ui, "", tr!("common.close"), kit::Button::Quiet, true).clicked()
        };
        // Toujours vrai tant que rien ne s'enregistre : sans « Fermer ».
        let lasting = self.stored.frozen();
        if let Some(warning) = &self.load_warning {
            let mut read = false;
            kit::callout_with(ui, p.warn, warning, |ui| read = !lasting && close(ui));
            if read {
                self.load_warning = None;
            }
        }
        if self.stale_cleaned > 0 {
            let n = self.stale_cleaned;
            let text = tr!("window.redirection_s_left_by_an_earlier");
            let mut read = false;
            kit::callout_with(ui, p.warn, &text, |ui| read = close(ui));
            if read {
                self.stale_cleaned = 0;
            }
        }
        self.record_notices(ui);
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
            Page::Reading => self.reading_page(ui, ctx),
            Page::Files => self.analysis_page(ui, ctx),
            Page::Workflows => self.workflows_page(ui, ctx),
            Page::Models => self.models_page(ui, ctx),
            Page::Welcome => self.welcome_page(ui, ctx),
        }
    }

    /// Pied de page : sur une page d'activité, ce qui sort de l'ordinateur,
    /// d'après les moteurs choisis et les clés trouvées, prête ou non à
    /// démarrer.
    fn footer(&mut self) -> Option<Footer> {
        let sent = |(reach, text)| Some(Footer::Privacy(reach, text));
        // Conversation : l'assistant compte avant le départ (il part avec
        // elle) ou s'il tourne ; le résumé toujours (« Résumer » reste à
        // portée).
        let idle = self.subtitles.phase() == subtitles::Phase::Idle;
        let conversation = if idle || self.assistant.launched() {
            [CONVERSATION_USAGES, ASSISTANT_USAGES].concat()
        } else {
            [CONVERSATION_USAGES, &[usages::RECAP]].concat()
        };
        match self.page {
            Page::Voice => sent(self.flow_privacy(Activity::MyVoice)),
            Page::App => sent(self.flow_privacy(Activity::AppAudio)),
            // Avant même « Activer » : ce qui partira en dictant.
            Page::Dictation => {
                let mut list = usages::usages_once_dictating(&self.cfg, &self.chains);
                // Et ce qu'un profil d'application envoie de son côté.
                let added = self.app_profile_usages(&list);
                list.extend(added.into_iter().map(|(_, u)| u));
                sent(self.online_sentence(list, DICTATION_USAGES))
            }
            Page::Reading => sent(self.online_text(&[usages::READING])),
            // Deux chaînes sur la page (ou la séance en cours) : une seule
            // phrase pour les deux.
            Page::Conversation => sent(self.online_text(&conversation)),
            Page::Files => sent(self.online_text(&[usages::ANALYSIS])),
            // Ce que le workflow montré enverrait.
            Page::Workflows => {
                let selected = self.workflows.selected().map(std::slice::from_ref);
                let list = usages::of_workflows(selected.unwrap_or_default(), &self.cfg.services);
                sent(self.online_sentence(list, &[usages::WORKFLOWS]))
            }
            Page::Settings => Some(Footer::Note(tr!("window.settings_are_saved_automatically"))),
            // « Modèles et services » le dit en tête des services.
            Page::Models | Page::Welcome => None,
        }
    }

    /// Ce qui part en ligne pour ces usages ([`usages`]), clés et relais
    /// compris : jusqu'où, et la phrase qui le dit.
    pub(super) fn online_text(&mut self, names: &[&str]) -> (Reach, String) {
        let list = usages::usages(&self.cfg, &self.chains);
        self.online_sentence(list, names)
    }

    /// [`Self::online_text`] sur des usages déjà établis (ceux d'un
    /// enchaînement).
    pub(super) fn online_sentence(
        &mut self,
        list: Vec<usages::Usage>,
        names: &[&str],
    ) -> (Reach, String) {
        let ready = self.engine_ready();
        let online = usages::online_among(list, &self.cfg.services, names, ready);
        (online.reach(), online_phrase(&online))
    }
}

/// Ce que dit le pied de page.
enum Footer {
    /// Ce qui part en ligne, et jusqu'où.
    Privacy(Reach, String),
    Note(&'static str),
}

impl Footer {
    fn show(&self, ui: &mut egui::Ui) {
        let p = theme::pal();
        match self {
            // Le bouclier ne dit que « rien ne part ».
            Footer::Privacy(Reach::Local, text) => {
                kit::status_line(ui, icons::SHIELD_CHECK, p.local, text);
            }
            Footer::Privacy(_, text) => kit::status_line(ui, icons::CLOUD, p.cloud, text),
            Footer::Note(text) => kit::hint(ui, text),
        }
    }
}

/// La phrase de ce qui part en ligne. Chaque secours relaie son propre choix,
/// pas forcément le premier nommé : dit sans le nommer.
fn online_phrase(online: &usages::Online) -> String {
    let comma = tr!("common.list_comma");
    let (main, backup) = (online.main.join(comma), online.backup.join(comma));
    match online.reach() {
        Reach::Local => tr!("common.nothing_leaves_this_computer").to_owned(),
        Reach::Backup => tr!("window.sent_online_as_a_backup_only"),
        Reach::Sent if backup.is_empty() => tr!("window.sent_online"),
        Reach::Sent => tr!("window.sent_online_only_as_a_backup"),
    }
}

impl VoxApp {
    /// Un moteur peut servir au lancement : il est réglé, sa clé est trouvée
    /// (Gemini, ou celle de son service) ; d3-mini est téléchargé (sinon il
    /// est écarté et son secours reçoit chaque réplique).
    pub(super) fn engine_ready(&mut self) -> impl Fn(&usages::Engine) -> bool + use<> {
        // Ce que ceci décrit part peut-être : une clé pas encore lue (ou
        // illisible) compte comme là.
        self.service_keys();
        let keys: HashMap<String, bool> = self
            .cfg
            .services
            .iter()
            .map(|s| {
                let id = KeyId::Service(s.id.clone());
                (s.id.clone(), s.keyless || self.keys.may_exist(&id))
            })
            .collect();
        let gemini = self.keys.may_exist(&KeyId::Gemini);
        // Celles d'un autre programme comptent : ce sont elles qui sont lancées.
        let d3_mini = LocalModel::of_part(LocalPart::D3Mini)
            .into_iter()
            .all(|m| self.local_model_present(m));
        move |e| {
            // Mal réglé (service retiré, adresse ou modèle manquant).
            if e.sink == Sink::Nowhere {
                return false;
            }
            if e.parts.contains(&LocalPart::D3Mini) && !d3_mini {
                return false;
            }
            match &e.service {
                Some(id) => keys.get(id).copied().unwrap_or(false),
                None => e.sink != Sink::Google || gemini,
            }
        }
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

/// Développement : une heure, `name` secondes après le lancement.
fn dev_time(name: &str) -> Option<Instant> {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .map(|s| Instant::now() + Duration::from_secs_f64(s))
}

/// Montre la fenêtre principale, quelle que soit la fenêtre qui le demande.
fn raise_main(ctx: &egui::Context) {
    use egui::ViewportCommand::{Focus, Minimized, Visible};
    for command in [Visible(true), Minimized(false), Focus] {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un signal arrivé pendant la fermeture attend qu'elle finisse ; avant
    /// qu'elle commence, il n'attend rien.
    #[test]
    fn a_signal_waits_for_a_close_under_way() {
        let state = Arc::new(AtomicU8::new(OPEN));
        let t = Instant::now();
        wait_for_the_close(&state, Duration::from_secs(5), Duration::ZERO);
        assert!(t.elapsed() < Duration::from_secs(1));
        state.store(ENDING, Ordering::SeqCst);
        let s = state.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            s.store(ENDED, Ordering::SeqCst);
        });
        let t = Instant::now();
        wait_for_the_close(&state, Duration::from_secs(5), Duration::ZERO);
        assert!(t.elapsed() >= Duration::from_millis(250));
        assert_eq!(state.load(Ordering::SeqCst), ENDED);
    }

    /// Un réglage remis avant l'échéance n'attend plus rien, et le suivant
    /// attend le même délai.
    #[test]
    fn a_setting_put_back_leaves_nothing_to_save() {
        let start = Instant::now();
        let mut since = None;
        assert_eq!(save_due(true, &mut since, start), Some(SAVE_DELAY));
        assert_eq!(
            save_due(false, &mut since, start + SAVE_DELAY / 2),
            None,
            "remis comme au fichier"
        );
        assert_eq!(since, None);
        let later = start + SAVE_DELAY * 4;
        assert_eq!(save_due(true, &mut since, later), Some(SAVE_DELAY));
        assert_eq!(
            save_due(true, &mut since, later + SAVE_DELAY),
            Some(Duration::ZERO)
        );
        // Après un échec : l'essai suivant dans dix secondes.
        since = Some(later + SAVE_RETRY - SAVE_DELAY);
        assert_eq!(save_due(true, &mut since, later), Some(SAVE_RETRY));
    }

    #[test]
    fn restart_key_ignores_live_level_and_the_other_side() {
        let base = AppConfig::default();
        let key = |cfg: &AppConfig, side| restart_key(cfg, side);

        // Niveau de l'original : appliqué en direct, pas de redémarrage.
        let mut level = base.clone();
        level.incoming.original_mix = OriginalMix::Ducked { level: 0.55 };
        assert_eq!(key(&level, Side::Incoming), key(&base, Side::Incoming));

        // Sous-titres à l'écran : réglés en marche, pas de redémarrage.
        for side in [Side::Incoming, Side::Outgoing] {
            let mut screen = base.clone();
            *screen.on_screen_mut(side) = OnScreen::WithOriginal;
            assert_eq!(key(&screen, side), key(&base, side));
        }

        // Micro et sortie communs : suivis par le flux qui n'a pas les siens.
        let mut common = base.clone();
        common.audio.mic = Some("alsa_input.usb".into());
        common.audio.output = Some("alsa_output.usb".into());
        for side in [Side::Incoming, Side::Outgoing] {
            assert_ne!(key(&common, side), key(&base, side));
        }
        let mut own = base.clone();
        own.outgoing.mic = Some("alsa_input.usb".into());
        assert_eq!(key(&own, Side::Outgoing), key(&common, Side::Outgoing));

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
        // celui des sous-titres : aucun.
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
    }

    /// Demandé depuis la fenêtre « Séance » : les commandes visent la
    /// principale, où la question est posée.
    #[test]
    fn the_main_window_is_raised_from_another_one() {
        let ctx = egui::Context::default();
        let other = egui::ViewportId::from_hash_of("seance");
        let mut input = egui::RawInput {
            viewport_id: other,
            ..Default::default()
        };
        input.viewports.insert(other, Default::default());
        let mut output = ctx.run_ui(input, |ui| super::raise_main(ui.ctx()));
        output.textures_delta.clear();
        let main = &output.viewport_output[&egui::ViewportId::ROOT];
        assert_eq!(main.commands.len(), 3);
    }
}
