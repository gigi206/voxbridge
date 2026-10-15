//! Interface graphique (eframe/egui) : une colonne par sens de traduction.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, Color32, RichText};
use voxbridge_audio_pw::{NodeInfo, PwThread, REDIRECT_SINK};
use voxbridge_core::config::{
    AppConfig, AppSelector, EngineKind, HIBIKI_CFG_RANGE, HibikiWeights, Lang, OWN_APP_NAME,
    OriginalMix, Side, VIRTUAL_MIC_DESCRIPTION, VIRTUAL_MIC_NODE_NAME,
};
use voxbridge_core::engine::{EngineEvent, EngineStatus, TranscriptKind};
use voxbridge_core::latency::Percentiles;
use voxbridge_core::validate::{Issue, Severity, ValidationContext, validate};

use crate::flows::{self, FlowEvent, FlowHandle, FlowMsg, FlowStats, SharedPw};
use crate::secrets::{self, KeySource};
use crate::weights_dl::{self, DownloadMsg};
use crate::{monitor, settings};

/// Langues proposées (codes BCP-47) ; Gemini en accepte plus de 70.
const LANGUAGES: &[(&str, &str)] = &[
    ("fr", "français"),
    ("en", "anglais"),
    ("es", "espagnol"),
    ("de", "allemand"),
    ("it", "italien"),
    ("pt", "portugais"),
    ("nl", "néerlandais"),
    ("pl", "polonais"),
    ("ru", "russe"),
    ("ar", "arabe"),
    ("zh", "chinois"),
    ("ja", "japonais"),
    ("ko", "coréen"),
    ("hi", "hindi"),
];
const REFRESH_PERIOD: Duration = Duration::from_secs(2);
/// Réglage modifié pendant la traduction : redémarrage après ce délai sans
/// nouveau changement (on ne redémarre pas à chaque clic).
const RESTART_DEBOUNCE: Duration = Duration::from_millis(600);

/// Nombre décimal à la française (virgule).
fn fr(value: f64, decimals: usize) -> String {
    format!("{value:.decimals$}").replace('.', ",")
}
const SAVE_DELAY: Duration = Duration::from_millis(800);
const TRANSCRIPT_LINES: usize = 200;
/// Tarif payant Gemini (page pricing, vérifié S-a) : $ par million de jetons.
const PRICE_INPUT: f64 = 3.50;
const PRICE_OUTPUT: f64 = 21.0;

pub fn run() -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("voxbridge")
            .with_inner_size([1040.0, 760.0])
            .with_min_inner_size([760.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "voxbridge",
        options,
        Box::new(|cc| Ok(Box::new(VoxApp::new(cc)?))),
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
}

impl Slots {
    fn get(&mut self, side: Side) -> &mut Option<FlowHandle> {
        match side {
            Side::Outgoing => &mut self.outgoing,
            Side::Incoming => &mut self.incoming,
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

/// Téléchargement des poids Hibiki en cours ou terminé.
struct DownloadUi {
    weights: HibikiWeights,
    rx: mpsc::Receiver<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    progress: Option<(String, u64, u64)>,
    error: Option<String>,
    running: bool,
}

struct VoxApp {
    cfg: AppConfig,
    saved_cfg: AppConfig,
    changed_at: Option<Instant>,
    save_error: Option<String>,
    pw: SharedPw,
    stale_cleaned: usize,
    tx: mpsc::Sender<FlowMsg>,
    rx: mpsc::Receiver<FlowMsg>,
    outgoing: FlowUi,
    incoming: FlowUi,
    nodes: Vec<NodeInfo>,
    default_source: Option<String>,
    last_refresh: Option<Instant>,
    key: Option<KeySource>,
    key_input: String,
    key_message: Option<String>,
    /// Poids Hibiki choisis et leur présence, recalculée quand le choix change.
    hibiki_present: (HibikiWeights, bool),
    download: Option<DownloadUi>,
    screenshot: Option<(String, Instant, bool)>,
    /// Développement : démarre `outgoing` ou `incoming` au lancement.
    autostart: Option<String>,
    slots: Arc<Mutex<Slots>>,
}

impl VoxApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        // SIGINT/SIGTERM : arrêt des flux depuis le thread du signal (les applis
        // redirigées retrouvent leur sortie), puis sortie du processus.
        let slots: Arc<Mutex<Slots>> = Arc::default();
        let s = slots.clone();
        ctrlc::set_handler(move || {
            let handles = {
                let mut guard = lock_slots(&s);
                [guard.outgoing.take(), guard.incoming.take()]
            };
            for handle in handles.into_iter().flatten() {
                handle.stop();
            }
            std::process::exit(0);
        })?;
        let pw = PwThread::spawn()?;
        let stale_cleaned = pw.stale_redirects_cleaned;
        let cfg = settings::load();
        let weights = cfg.hibiki.weights;
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            saved_cfg: cfg.clone(),
            cfg,
            changed_at: None,
            save_error: None,
            pw: Arc::new(Mutex::new(pw)),
            stale_cleaned,
            tx,
            rx,
            outgoing: FlowUi::default(),
            incoming: FlowUi::default(),
            nodes: Vec::new(),
            default_source: None,
            last_refresh: None,
            key: secrets::gemini_api_key().map(|(_, source)| source),
            key_input: String::new(),
            key_message: None,
            hibiki_present: (weights, flows::hibiki_weights_present(weights)),
            download: None,
            // Capture d'écran de développement : VOXBRIDGE_SCREENSHOT=fichier.ppm
            // (après VOXBRIDGE_SCREENSHOT_DELAY secondes, 1,5 par défaut).
            screenshot: std::env::var("VOXBRIDGE_SCREENSHOT")
                .ok()
                .map(|p| (p, Instant::now(), false)),
            autostart: std::env::var("VOXBRIDGE_AUTOSTART").ok(),
            slots,
        };
        // Développement : VOXBRIDGE_AUTOSTART=outgoing|incoming. Ici plutôt que
        // dans `logic` : la création a lieu même quand la fenêtre est masquée.
        match app.autostart.take().as_deref() {
            Some("outgoing") => app.start(Side::Outgoing, &cc.egui_ctx),
            Some("incoming") => app.start(Side::Incoming, &cc.egui_ctx),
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
        self.last_refresh = Some(Instant::now());
        if let Ok(pw) = self.pw.lock() {
            if let Ok(nodes) = pw.list_nodes() {
                self.nodes = nodes;
            }
            if let Ok(default) = pw.default_source() {
                self.default_source = default;
            }
        }
    }

    fn drain_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            if matches!(msg.event, FlowEvent::Finished) {
                // Fin naturelle (erreur du moteur) : le thread est terminé.
                drop(lock_slots(&self.slots).get(msg.side).take());
            }
            let flow = self.flow_mut(msg.side);
            match msg.event {
                FlowEvent::Engine(event) => flow.on_engine(event),
                FlowEvent::Started(stats) => flow.stats = Some(stats),
                FlowEvent::Failed(message) => flow.error = Some(message),
                FlowEvent::Finished => {
                    flow.running = false;
                    flow.stopping = false;
                    flow.stats = None;
                    flow.status = Some(EngineStatus::Stopped);
                }
            }
        }
    }

    fn drain_download(&mut self) {
        let Some(dl) = &mut self.download else {
            return;
        };
        while let Ok(msg) = dl.rx.try_recv() {
            match msg {
                DownloadMsg::Progress { file, done, total } => {
                    dl.progress = Some((file, done, total))
                }
                DownloadMsg::Done(result) => {
                    dl.running = false;
                    dl.error = result.err();
                }
            }
        }
        if !dl.running && dl.error.is_none() {
            self.download = None;
            self.refresh_hibiki_present(true);
        }
    }

    fn refresh_hibiki_present(&mut self, force: bool) {
        let weights = self.cfg.hibiki.weights;
        if force || self.hibiki_present.0 != weights {
            self.hibiki_present = (weights, flows::hibiki_weights_present(weights));
        }
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx = ctx.clone();
        let weights = self.cfg.hibiki.weights;
        weights_dl::spawn(
            weights,
            tx,
            cancel.clone(),
            Arc::new(move || ctx.request_repaint()),
        );
        self.download = Some(DownloadUi {
            weights,
            rx,
            cancel,
            progress: None,
            error: None,
            running: true,
        });
    }

    fn autosave(&mut self) {
        if self.cfg != self.saved_cfg {
            match self.changed_at {
                None => self.changed_at = Some(Instant::now()),
                Some(t) if t.elapsed() >= SAVE_DELAY => {
                    self.save_error = settings::save(&self.cfg).err();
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
            },
        )
        .into_iter()
        .filter(|i| !matches!(i, Issue::BothFlowsOnGemini | Issue::NoFlowEnabled))
        .collect()
    }

    fn start(&mut self, side: Side, ctx: &egui::Context) {
        let api_key = secrets::gemini_api_key().map(|(key, _)| key);
        let ctx = ctx.clone();
        let handle = flows::start(
            side,
            flows::single_flow(&self.cfg, side),
            api_key,
            self.pw.clone(),
            self.tx.clone(),
            Arc::new(move || ctx.request_repaint()),
        );
        *lock_slots(&self.slots).get(side) = Some(handle);
        let key = restart_key(&self.cfg, side);
        let flow = self.flow_mut(side);
        flow.reset_live();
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
            let key = restart_key(&self.cfg, side);
            let blocked = self
                .issues(side)
                .iter()
                .any(|i| i.severity() == Severity::Error);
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
            std::thread::spawn(move || handle.stop());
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
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Some(image) = image {
            let [w, h] = image.size;
            let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
            for p in &image.pixels {
                ppm.extend_from_slice(&[p.r(), p.g(), p.b()]);
            }
            let _ = std::fs::write(&*path, ppm);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

impl Drop for VoxApp {
    fn drop(&mut self) {
        if let Some(dl) = &self.download {
            dl.cancel.store(true, Ordering::Relaxed);
        }
        // Arrête proprement les flux (rend aux applis leur routage) avant PipeWire.
        let handles = {
            let mut guard = lock_slots(&self.slots);
            [guard.outgoing.take(), guard.incoming.take()]
        };
        drop(handles);
    }
}

impl eframe::App for VoxApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_messages();
        self.drain_download();
        self.refresh_hibiki_present(false);
        self.refresh_nodes();
        self.autosave();
        self.apply_settings_changes(ctx);
        self.handle_screenshot(ctx);
        let downloading = self.download.as_ref().is_some_and(|d| d.running);
        if self.outgoing.running()
            || self.incoming.running()
            || self.changed_at.is_some()
            || self.outgoing.restart_pending
            || self.incoming.restart_pending
            || downloading
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else {
            ctx.request_repaint_after(REFRESH_PERIOD);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("entete").show(ui, |ui| self.header(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            ui.columns(2, |cols| {
                self.outgoing_column(&mut cols[0], &ctx);
                self.incoming_column(&mut cols[1], &ctx);
            });
        });
    }
}

// ------------------------------------------------------------------ vues

fn db_bar(ui: &mut egui::Ui, label: &str, dbfs: f32) {
    let level = ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0);
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(
            egui::ProgressBar::new(level)
                .desired_width(160.0)
                .text(if dbfs <= -199.0 {
                    "—".to_owned()
                } else {
                    format!("{dbfs:.0} dB")
                }),
        );
    });
}

fn status_text(status: Option<&EngineStatus>, stopping: bool) -> RichText {
    if stopping {
        return RichText::new("arrêt…").color(Color32::GRAY);
    }
    match status {
        None | Some(EngineStatus::Stopped) => RichText::new("arrêté").color(Color32::GRAY),
        Some(EngineStatus::Connecting) => RichText::new("démarrage…").color(Color32::YELLOW),
        Some(EngineStatus::Ready) => RichText::new("en cours").color(Color32::LIGHT_GREEN),
        Some(EngineStatus::Reconnecting { attempt }) => {
            RichText::new(format!("reconnexion ({attempt})…")).color(Color32::YELLOW)
        }
    }
}

fn lang_combo(ui: &mut egui::Ui, id: &str, value: &mut Lang) {
    let label = LANGUAGES
        .iter()
        .find(|(c, _)| *c == value.as_str())
        .map_or_else(|| value.to_string(), |(c, l)| format!("{l} ({c})"));
    egui::ComboBox::from_id_salt(id)
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (code, name) in LANGUAGES {
                ui.selectable_value(value, Lang::new(*code), format!("{name} ({code})"));
            }
        });
}

/// Réglages d'un sens dont le changement impose de redémarrer le flux. Le
/// niveau de l'original (mode Baissé) n'en fait pas partie : réglé en direct.
fn restart_key(cfg: &AppConfig, side: Side) -> String {
    match side {
        Side::Incoming => {
            let mut inc = cfg.incoming.clone();
            if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                *level = 0.0;
            }
            format!("{inc:?} {:?}", cfg.gemini)
        }
        Side::Outgoing => format!("{:?} {:?} {:?}", cfg.outgoing, cfg.hibiki, cfg.gemini),
    }
}

fn show_issues(ui: &mut egui::Ui, issues: &[Issue]) {
    for issue in issues {
        let color = match issue.severity() {
            Severity::Error => Color32::LIGHT_RED,
            Severity::Warning => Color32::YELLOW,
        };
        ui.label(RichText::new(format!("⚠ {issue}")).color(color));
    }
}

fn transcripts(ui: &mut egui::Ui, id: &str, flow: &FlowUi) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(180.0)
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if flow.transcripts.is_empty() {
                ui.label(RichText::new("(transcriptions de Gemini)").color(Color32::GRAY));
            }
            for (kind, line) in &flow.transcripts {
                let (prefix, color) = match kind {
                    TranscriptKind::Source => ("entendu", Color32::GRAY),
                    TranscriptKind::Translation => ("traduit", Color32::WHITE),
                };
                ui.label(RichText::new(format!("{prefix} : {line}")).color(color));
            }
        });
}

fn live_stats(ui: &mut egui::Ui, flow: &FlowUi, output_rate: u32, engine: EngineKind) {
    if !flow.running() && flow.offsets.is_none() && flow.tokens.0 == 0 {
        return;
    }
    if flow.running() {
        let (input, output) = flow.levels.unwrap_or((-200.0, -200.0));
        db_bar(ui, "entrée ", input);
        db_bar(ui, "sortie ", output);
    }
    let ms = |p: &Option<Percentiles>, q| {
        p.as_ref()
            .and_then(|p| p.percentile(q))
            .map_or("—".to_owned(), |d| {
                format!("{} s", fr(d.as_secs_f64(), 1))
            })
    };
    ui.label(format!(
        "latence de fin de phrase (médiane) : {}",
        ms(&flow.offsets, 0.5)
    ));
    if let Some(steps) = &flow.steps {
        ui.label(format!(
            "temps par pas : {} ms (p99 {} ms, budget 80 ms)",
            steps.percentile(0.5).map_or(0, |d| d.as_millis()),
            steps.percentile(0.99).map_or(0, |d| d.as_millis())
        ));
    }
    if let Some(stats) = &flow.stats {
        if let FlowStats::Outgoing { capture, .. } = stats
            && flow.running()
            && capture.unplugged.load(Ordering::Relaxed)
        {
            ui.label(
                RichText::new("micro débranché : la traduction reprendra à son retour")
                    .color(Color32::LIGHT_RED),
            );
        }
        ui.label(RichText::new(monitor::stats_line(stats, output_rate)).small());
    }
    if engine == EngineKind::Gemini && flow.tokens.0 > 0 {
        let cost =
            flow.tokens.0 as f64 * PRICE_INPUT / 1e6 + flow.tokens.1 as f64 * PRICE_OUTPUT / 1e6;
        ui.label(format!(
            "jetons {} / {} (≈ {} $ au tarif payant)",
            flow.tokens.0,
            flow.tokens.1,
            fr(cost, 3)
        ));
    }
}

impl VoxApp {
    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.heading("voxbridge");
            ui.separator();
            match self.key {
                Some(KeySource::Environment) => {
                    ui.label("clé Gemini : variable GEMINI_API_KEY ✔");
                }
                Some(KeySource::Keyring) => {
                    ui.label("clé Gemini : trousseau système ✔");
                    if ui.small_button("oublier").clicked() {
                        self.key_message = secrets::delete_gemini_api_key().err();
                        self.key = secrets::gemini_api_key().map(|(_, s)| s);
                    }
                }
                None => {
                    ui.label(RichText::new("clé Gemini absente").color(Color32::LIGHT_RED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.key_input)
                            .password(true)
                            .hint_text("coller la clé API")
                            .desired_width(220.0),
                    );
                    if ui.button("enregistrer dans le trousseau").clicked()
                        && !self.key_input.trim().is_empty()
                    {
                        self.key_message = secrets::save_gemini_api_key(&self.key_input).err();
                        self.key_input.clear();
                        self.key = secrets::gemini_api_key().map(|(_, s)| s);
                    }
                }
            }
            ui.separator();
            let (weights, present) = self.hibiki_present;
            if present {
                ui.label(format!("{} : poids présents ✔", weights.label()));
            } else {
                ui.label(
                    RichText::new(format!("{} : poids absents", weights.label()))
                        .color(Color32::YELLOW),
                );
                let ctx = ui.ctx().clone();
                match &self.download {
                    Some(dl) if dl.running => {
                        if dl.weights != weights {
                            ui.label(format!("téléchargement de {}", dl.weights.label()));
                        }
                        let (file, done, total) = dl.progress.clone().unwrap_or_default();
                        let fraction = if total > 0 {
                            done as f32 / total as f32
                        } else {
                            0.0
                        };
                        ui.add(egui::ProgressBar::new(fraction).desired_width(220.0).text(
                            format!(
                                "{file} {}/{} Go",
                                fr(done as f64 / 1e9, 2),
                                fr(total as f64 / 1e9, 2)
                            ),
                        ));
                        if ui.small_button("annuler").clicked() {
                            dl.cancel.store(true, Ordering::Relaxed);
                        }
                    }
                    _ => {
                        let size = weights_dl::download_size(weights).map_or(String::new(), |s| {
                            format!(" ({} Go)", fr(s as f64 / 1e9, 1))
                        });
                        if ui.button(format!("télécharger les poids{size}")).clicked() {
                            self.start_download(&ctx);
                        }
                    }
                }
            }
        });
        if let Some(DownloadUi { error: Some(e), .. }) = &self.download {
            ui.label(RichText::new(format!("téléchargement : {e}")).color(Color32::LIGHT_RED));
        }
        if let Some(message) = &self.key_message {
            ui.label(RichText::new(format!("trousseau : {message}")).color(Color32::LIGHT_RED));
        }
        if let Some(e) = &self.save_error {
            ui.label(
                RichText::new(format!("configuration non enregistrée : {e}"))
                    .color(Color32::LIGHT_RED),
            );
        }
        if self.stale_cleaned > 0 {
            ui.label(format!(
                "{} redirection(s) laissée(s) par un arrêt brutal précédent : effacée(s)",
                self.stale_cleaned
            ));
        }
        ui.label(
            RichText::new("Casque obligatoire. Avec Gemini, l'audio est envoyé à Google.")
                .small()
                .color(Color32::GRAY),
        );
    }

    fn start_stop(&mut self, ui: &mut egui::Ui, side: Side, ctx: &egui::Context, issues: &[Issue]) {
        let blocked = issues.iter().any(|i| i.severity() == Severity::Error);
        let flow = self.flow_mut(side);
        let (running, stopping) = (flow.running(), flow.stopping);
        ui.horizontal(|ui| {
            if running {
                if ui.button("⏹ Arrêter").clicked() {
                    self.flow_mut(side).restart_pending = false;
                    self.stop(side);
                }
            } else {
                let enabled = !blocked && !stopping;
                if ui
                    .add_enabled(enabled, egui::Button::new("▶ Démarrer"))
                    .clicked()
                {
                    self.start(side, ctx);
                }
            }
            let flow = self.flow_mut(side);
            ui.label(status_text(flow.status.as_ref(), flow.stopping));
        });
        let flow = self.flow_mut(side);
        if flow.restart_pending || flow.changed_since.is_some() {
            ui.label(
                RichText::new("redémarrage pour appliquer le changement…")
                    .small()
                    .color(Color32::GRAY),
            );
        } else if let Some(message) = flow.notice.as_ref().filter(|_| flow.running) {
            ui.label(RichText::new(message).small().color(Color32::GRAY));
        }
        if let Some(e) = &flow.error {
            ui.label(RichText::new(e).color(Color32::LIGHT_RED));
        }
    }

    fn outgoing_column(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Ma voix vers « Micro traduit »");
        ui.label(
            RichText::new(format!(
                "Choisir « {VIRTUAL_MIC_DESCRIPTION} » comme micro dans l'appli de visio."
            ))
            .small(),
        );
        ui.add_space(4.0);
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

        ui.add_enabled_ui(!locked, |ui| {
            egui::Grid::new("reglages_sortant")
                .num_columns(2)
                .show(ui, |ui| {
                    let out = &mut self.cfg.outgoing;
                    ui.label("Moteur");
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut out.flow.engine,
                            EngineKind::Hibiki,
                            "Hibiki (local, fr vers en)",
                        );
                        ui.selectable_value(
                            &mut out.flow.engine,
                            EngineKind::Gemini,
                            "Gemini (cloud)",
                        );
                    });
                    ui.end_row();

                    ui.label("Micro");
                    let selected = out
                        .mic
                        .as_ref()
                        .and_then(|m| mics.iter().find(|(n, _)| n == m))
                        .map_or(default_label.clone(), |(_, d)| d.clone());
                    egui::ComboBox::from_id_salt("micro")
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut out.mic, None, default_label.clone());
                            for (name, desc) in &mics {
                                ui.selectable_value(&mut out.mic, Some(name.clone()), desc);
                            }
                        });
                    ui.end_row();

                    ui.label("Je parle");
                    if out.flow.engine == EngineKind::Hibiki {
                        out.flow.source_lang = Some(Lang::new("fr"));
                        out.flow.target_lang = Lang::new("en");
                        ui.label("français");
                    } else {
                        let mut auto = out.flow.source_lang.is_none();
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut auto, "détection automatique");
                            if auto {
                                out.flow.source_lang = None;
                            } else {
                                let lang =
                                    out.flow.source_lang.get_or_insert_with(|| Lang::new("fr"));
                                lang_combo(ui, "langue_parlee", lang);
                            }
                        });
                    }
                    ui.end_row();

                    ui.label("Traduire en");
                    if out.flow.engine == EngineKind::Hibiki {
                        ui.label("anglais");
                    } else {
                        lang_combo(ui, "langue_cible_sortant", &mut out.flow.target_lang);
                    }
                    ui.end_row();

                    if out.flow.engine == EngineKind::Hibiki {
                        ui.label("Modèle");
                        let weights = &mut self.cfg.hibiki.weights;
                        egui::ComboBox::from_id_salt("poids_hibiki")
                            .selected_text(weights.label())
                            .show_ui(ui, |ui| {
                                for w in HibikiWeights::ALL {
                                    let size = weights_dl::download_size(w)
                                        .map_or(String::new(), |s| {
                                            format!(" — {} Go", fr(s as f64 / 1e9, 1))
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

                        ui.label("Ressemblance de ma voix");
                        ui.add(
                            egui::Slider::new(&mut self.cfg.hibiki.cfg_alpha, HIBIKI_CFG_RANGE)
                                .step_by(0.5)
                                .text("1 = sans, 3 = conseillé"),
                        );
                        ui.end_row();
                    }
                });
        });
        let issues = self.issues(Side::Outgoing);
        show_issues(ui, &issues);
        ui.separator();
        self.start_stop(ui, Side::Outgoing, ctx, &issues);
        let engine = self.cfg.outgoing.flow.engine;
        live_stats(ui, &self.outgoing, engine.caps().output_rate, engine);
        if engine == EngineKind::Gemini {
            transcripts(ui, "transcriptions_sortant", &self.outgoing);
        }
    }

    fn incoming_column(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Son d'une appli vers le casque");
        ui.label(RichText::new("Traduit par Gemini.").small());
        ui.add_space(4.0);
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

        ui.add_enabled_ui(!locked, |ui| {
            egui::Grid::new("reglages_entrant")
                .num_columns(2)
                .show(ui, |ui| {
                    let inc = &mut self.cfg.incoming;
                    ui.label("Application");
                    let current = match &inc.app {
                        Some(AppSelector::Name(n) | AppSelector::Binary(n)) => n.clone(),
                        None => String::new(),
                    };
                    egui::ComboBox::from_id_salt("appli")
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

                    ui.label("Traduire en");
                    lang_combo(ui, "langue_cible_entrant", &mut inc.flow.target_lang);
                    ui.end_row();

                    ui.label("Son original");
                    let mut mode = match inc.original_mix {
                        OriginalMix::Ducked { .. } => 0,
                        OriginalMix::Unchanged => 1,
                        OriginalMix::Muted => 2,
                    };
                    let level = match inc.original_mix {
                        OriginalMix::Ducked { level } => level,
                        _ => 0.2,
                    };
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut mode, 0, "baissé pendant la traduction");
                        ui.selectable_value(&mut mode, 1, "inchangé");
                        ui.selectable_value(&mut mode, 2, "coupé");
                    });
                    inc.original_mix = match mode {
                        0 => OriginalMix::Ducked { level },
                        1 => OriginalMix::Unchanged,
                        _ => OriginalMix::Muted,
                    };
                    ui.end_row();

                    if let OriginalMix::Ducked { level } = &mut inc.original_mix {
                        ui.label("Niveau de l'original");
                        let mut percent = *level * 100.0;
                        ui.add(egui::Slider::new(&mut percent, 0.0..=100.0).suffix(" %"));
                        *level = percent / 100.0;
                        ui.end_row();
                    }

                    ui.label("Sortie");
                    let selected = inc
                        .output
                        .as_ref()
                        .and_then(|o| outputs.iter().find(|(n, _)| n == o))
                        .map_or("sortie par défaut".to_owned(), |(_, d)| d.clone());
                    egui::ComboBox::from_id_salt("sortie")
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
        if matches!(
            self.cfg.incoming.original_mix,
            OriginalMix::Ducked { .. } | OriginalMix::Muted
        ) {
            ui.label(
                RichText::new("L'appli est redirigée pendant la traduction ; elle retrouve sa sortie à l'arrêt.")
                    .small()
                    .color(Color32::GRAY),
            );
        }
        let issues = self.issues(Side::Incoming);
        show_issues(ui, &issues);
        ui.separator();
        self.start_stop(ui, Side::Incoming, ctx, &issues);
        live_stats(
            ui,
            &self.incoming,
            EngineKind::Gemini.caps().output_rate,
            EngineKind::Gemini,
        );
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
    }
}
