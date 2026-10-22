//! Modèles locaux (poids Hibiki, voix siwis, reconnaissance vocale, d3-mini
//! du tri) : présence, Télécharger ou
//! Supprimer à côté de leur choix. La suppression demande confirmation et
//! n'est pas proposée pendant que le modèle sert ; la place libérée ne compte
//! pas les fichiers partagés avec une autre variante (liens physiques).
//! d3-mini est celui d'un autre programme, réutilisé tel quel : ni
//! téléchargé ni supprimé ici.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{EngineKind, HibikiWeights};
use voxbridge_core::local_decision::GGUF_SIZE;
use voxbridge_core::usages::{self, LocalPart};
use voxbridge_fetch::{DownloadProgress, EXTRACTING, human_size};
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::piper;

use super::VoxApp;
use crate::assistant::local_server;
use crate::weights_dl::{self, DownloadMsg};
use crate::{flows, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum LocalModel {
    Hibiki(HibikiWeights),
    Siwis,
    /// Reconnaissance vocale (dictée) : Nemotron, Cohere, détecteur Silero.
    Asr(AsrModel),
    /// Modèle de décision du tri de l'assistant, trouvé sur cette machine.
    D3Mini,
}

impl LocalModel {
    pub(super) fn name(self) -> String {
        match self {
            LocalModel::Hibiki(w) => format!("poids Hibiki {}", w.label()),
            LocalModel::Siwis => "voix siwis".to_owned(),
            LocalModel::Asr(AsrModel::Nemotron) => "modèle Nemotron".to_owned(),
            LocalModel::Asr(AsrModel::Cohere) => "modèle Cohere Transcribe".to_owned(),
            LocalModel::Asr(AsrModel::Silero) => "détecteur de parole Silero".to_owned(),
            LocalModel::Asr(AsrModel::Speakers) => "modèle d'empreinte de voix TitaNet".to_owned(),
            LocalModel::D3Mini => "modèle d3-mini".to_owned(),
        }
    }

    /// Article et pronom accordés : « les poids… » / « la voix… ».
    fn the(self) -> (&'static str, &'static str) {
        match self {
            LocalModel::Hibiki(_) => ("les", "les"),
            LocalModel::Siwis => ("la", "la"),
            LocalModel::Asr(_) | LocalModel::D3Mini => ("le", "le"),
        }
    }

    /// « supprimés » / « supprimée ».
    fn removed(self) -> &'static str {
        match self {
            LocalModel::Hibiki(_) => "supprimés",
            LocalModel::Siwis => "supprimée",
            LocalModel::Asr(_) | LocalModel::D3Mini => "supprimé",
        }
    }

    /// Le même modèle, vu des usages (`voxbridge_core::usages`).
    pub(super) fn part(self) -> LocalPart {
        match self {
            LocalModel::Hibiki(w) => LocalPart::Hibiki(w),
            LocalModel::Siwis => LocalPart::Siwis,
            LocalModel::Asr(AsrModel::Nemotron) => LocalPart::Nemotron,
            LocalModel::Asr(AsrModel::Cohere) => LocalPart::Cohere,
            LocalModel::Asr(AsrModel::Silero) => LocalPart::Silero,
            LocalModel::Asr(AsrModel::Speakers) => LocalPart::Speakers,
            LocalModel::D3Mini => LocalPart::D3Mini,
        }
    }

    fn present(self) -> bool {
        match self {
            LocalModel::Hibiki(w) => flows::hibiki_weights_present(w),
            LocalModel::Siwis => piper::local_dir().is_some(),
            LocalModel::Asr(m) => m.local_dir().is_some(),
            LocalModel::D3Mini => local_server::find_gguf().is_some(),
        }
    }

    /// À télécharger, puis occupé sur le disque une fois installé (octets).
    pub(super) fn sizes(self) -> Option<(u64, u64)> {
        match self {
            // Fichiers posés tels quels : même taille sur le disque.
            LocalModel::Hibiki(w) => weights_dl::download_size(w).map(|s| (s, s)),
            LocalModel::Siwis => Some((piper::DOWNLOAD_SIZE, piper::DISK_SIZE)),
            LocalModel::Asr(m) => Some(m.sizes()),
            LocalModel::D3Mini => Some((GGUF_SIZE, GGUF_SIZE)),
        }
    }

    /// Fichiers à voxbridge (comptés sur son disque, supprimables).
    pub(super) fn owned(self) -> bool {
        self != LocalModel::D3Mini
    }

    fn removable(self) -> u64 {
        match self {
            LocalModel::Hibiki(w) => weights_dl::removable_size(w),
            LocalModel::Siwis => piper::removable_size(),
            LocalModel::Asr(m) => m.removable_size(),
            LocalModel::D3Mini => 0,
        }
    }

    fn remove(self) -> Result<u64, String> {
        match self {
            LocalModel::Hibiki(w) => weights_dl::remove(w),
            LocalModel::Siwis => piper::remove(),
            LocalModel::Asr(m) => m.remove(),
            LocalModel::D3Mini => {
                Err("fichier d'un autre programme : voxbridge ne le supprime pas".into())
            }
        }
    }

    fn spawn_download(
        self,
        tx: mpsc::Sender<DownloadMsg>,
        cancel: Arc<AtomicBool>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) {
        match self {
            LocalModel::Hibiki(w) => weights_dl::spawn(w, tx, cancel, notify),
            LocalModel::Siwis => spawn_fetch(tx, cancel, notify, |progress, cancel| {
                piper::download(progress, cancel).map(|_| ())
            }),
            LocalModel::Asr(m) => spawn_fetch(tx, cancel, notify, move |progress, cancel| {
                m.download(progress, cancel).map(|_| ())
            }),
            LocalModel::D3Mini => spawn_fetch(tx, cancel, notify, |_, _| {
                Err("téléchargement de d3-mini pas encore proposé".into())
            }),
        }
    }
}

/// Téléchargement dans son thread ; au plus 10 messages de progression par seconde.
fn spawn_fetch(
    tx: mpsc::Sender<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    notify: Arc<dyn Fn() + Send + Sync>,
    fetch: impl FnOnce(&mut dyn FnMut(&DownloadProgress), &AtomicBool) -> Result<(), String>
    + Send
    + 'static,
) {
    std::thread::spawn(move || {
        let mut last = std::time::Instant::now();
        let mut progress = |p: &DownloadProgress| {
            if last.elapsed().as_millis() >= 100 || p.done == p.total {
                last = std::time::Instant::now();
                let _ = tx.send(DownloadMsg::Progress {
                    file: p.file.clone(),
                    done: p.done,
                    total: p.total,
                });
                notify();
            }
        };
        let result = fetch(&mut progress, &cancel);
        let _ = tx.send(DownloadMsg::Done(result));
        notify();
    });
}

struct Download {
    rx: mpsc::Receiver<DownloadMsg>,
    cancel: Arc<AtomicBool>,
    progress: Option<(String, u64, u64)>,
}

#[derive(Default)]
pub(super) struct LocalModels {
    downloads: HashMap<LocalModel, Download>,
    /// Présence et place libérable, relues après un téléchargement ou une
    /// suppression.
    status: HashMap<LocalModel, (bool, u64)>,
    errors: HashMap<LocalModel, String>,
    /// « supprimés : 1,5 Go libérés ».
    notices: HashMap<LocalModel, String>,
    /// Modèle dont la suppression attend confirmation.
    confirm: Option<LocalModel>,
}

impl LocalModels {
    fn status(&mut self, model: LocalModel) -> (bool, u64) {
        *self
            .status
            .entry(model)
            .or_insert_with(|| (model.present(), model.removable()))
    }

    pub(super) fn present(&mut self, model: LocalModel) -> bool {
        self.status(model).0
    }

    pub(super) fn downloading(&self) -> bool {
        !self.downloads.is_empty()
    }

    /// Fermeture de la fenêtre : téléchargements interrompus.
    pub(super) fn cancel_all(&self) {
        for dl in self.downloads.values() {
            dl.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl VoxApp {
    /// Progression et fin des téléchargements (appelé à chaque image).
    pub(super) fn drain_local_models(&mut self) {
        let mut finished = Vec::new();
        for (&model, dl) in &mut self.local_models.downloads {
            while let Ok(msg) = dl.rx.try_recv() {
                match msg {
                    DownloadMsg::Progress { file, done, total } => {
                        dl.progress = Some((file, done, total));
                    }
                    DownloadMsg::Done(result) => finished.push((model, result)),
                }
            }
        }
        for (model, result) in finished {
            self.local_models.downloads.remove(&model);
            if let Err(e) = result {
                self.local_models.errors.insert(model, e);
            }
            self.local_model_changed(model);
        }
    }

    fn local_model_changed(&mut self, model: LocalModel) {
        self.local_models.status.remove(&model);
        if let LocalModel::Hibiki(_) = model {
            self.refresh_hibiki_present(true);
        }
    }

    /// Raison pour laquelle le modèle ne peut pas être supprimé maintenant.
    fn local_model_in_use(&self, model: LocalModel) -> Option<&'static str> {
        match model {
            // Le flux tourne avec les poids choisis à son démarrage : aucune
            // variante n'est supprimée pendant qu'Hibiki traduit.
            LocalModel::Hibiki(_) => (self.outgoing.running()
                && self.cfg.outgoing.flow.engine == EngineKind::Hibiki)
                .then_some("Hibiki traduit en ce moment : l'arrêter d'abord"),
            LocalModel::Siwis => self
                .reading
                .running()
                .then_some("une lecture est en cours : l'arrêter d'abord"),
            LocalModel::Asr(m) => {
                let used = usages::dictation_parts(&self.cfg.dictation).contains(&model.part());
                if self.dictation.running() && used {
                    Some("la dictée s'en sert : la désactiver d'abord")
                } else {
                    self.subtitles_use(m)
                        .then_some("les sous-titres s'en servent : les arrêter d'abord")
                }
            }
            LocalModel::D3Mini => None,
        }
    }

    fn start_local_download(&mut self, model: LocalModel, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let ctx = ctx.clone();
        model.spawn_download(tx, cancel.clone(), Arc::new(move || ctx.request_repaint()));
        self.local_models.errors.remove(&model);
        self.local_models.notices.remove(&model);
        self.local_models.downloads.insert(
            model,
            Download {
                rx,
                cancel,
                progress: None,
            },
        );
    }

    /// Ligne d'un modèle local : état, Télécharger (tailles) ou Supprimer.
    pub(super) fn local_model_row(&mut self, ui: &mut egui::Ui, model: LocalModel) {
        if model == LocalModel::D3Mini {
            d3_mini_row(ui);
            return;
        }
        let (present, removable) = self.local_models.status(model);
        let in_use = self.local_model_in_use(model);
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                if let Some(dl) = self.local_models.downloads.get(&model) {
                    let (file, done, total) = dl.progress.clone().unwrap_or_default();
                    let fraction = if total > 0 {
                        done as f32 / total as f32
                    } else {
                        0.0
                    };
                    let text = if file == EXTRACTING {
                        "extraction…".to_owned()
                    } else {
                        format!("{} / {}", human_size(done), human_size(total))
                    };
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .desired_width(220.0)
                            .fill(theme::ACCENT)
                            .text(text),
                    );
                    if ui.small_button("annuler").clicked() {
                        dl.cancel.store(true, Ordering::Relaxed);
                    }
                } else if present {
                    theme::pill(ui, theme::SUCCESS, "présent");
                    let button = theme::danger_button(ui, in_use.is_none(), "Supprimer")
                        .on_hover_text(format!("libère {} sur le disque", human_size(removable)))
                        .on_disabled_hover_text(in_use.unwrap_or_default());
                    if button.clicked() {
                        self.local_models.confirm = Some(model);
                    }
                } else {
                    theme::pill(ui, theme::WARNING, "absent");
                    let label = match model.sizes() {
                        Some((download, disk)) => format!(
                            "Télécharger ({}, {} sur le disque)",
                            human_size(download),
                            human_size(disk)
                        ),
                        None => "Télécharger".to_owned(),
                    };
                    let button = ui
                        .add_enabled(model.sizes().is_some(), egui::Button::new(label))
                        .on_hover_text("téléchargement vérifié (SHA-256), place libre contrôlée")
                        .on_disabled_hover_text("voxbridge a été compilé sans Hibiki");
                    if button.clicked() {
                        self.start_local_download(model, ui.ctx());
                    }
                }
            });
            if let Some(e) = self.local_models.errors.get(&model) {
                theme::callout(ui, theme::ERROR, &format!("{} : {e}", model.name()));
            }
            if let Some(notice) = self.local_models.notices.get(&model) {
                ui.label(theme::hint(notice));
            }
        });
    }

    /// « Supprimer … ? » : la suppression n'a lieu qu'après confirmation.
    pub(super) fn local_delete_modal(&mut self, ctx: &egui::Context) {
        let Some(model) = self.local_models.confirm else {
            return;
        };
        let (_, removable) = self.local_models.status(model);
        let shared = model.sizes().is_some_and(|(_, disk)| removable < disk);
        let response = egui::Modal::new(egui::Id::new("supprimer-modele-local")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(format!("Supprimer {} {} ?", model.the().0, model.name()))
                    .font(theme::semibold(16.0))
                    .color(theme::TEXT),
            );
            let download = model
                .sizes()
                .map_or(String::new(), |(d, _)| format!(" ({})", human_size(d)));
            ui.label(theme::sub(format!(
                "{} seront libérés sur le disque. Il faudra {} télécharger de nouveau{download} \
                 pour s'en servir.",
                human_size(removable),
                model.the().1
            )));
            if shared {
                ui.label(theme::hint(
                    "Les fichiers partagés avec l'autre variante (Mimi, tokenizer) restent.",
                ));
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
            // Revérifié : un flux a pu démarrer pendant que la fenêtre était ouverte.
            let result = match self.local_model_in_use(model) {
                Some(reason) => Err(reason.to_owned()),
                None => model.remove(),
            };
            match result {
                Ok(freed) => {
                    self.local_models.errors.remove(&model);
                    self.local_models.notices.insert(
                        model,
                        format!(
                            "{} {} : {} libérés",
                            model.name(),
                            model.removed(),
                            human_size(freed)
                        ),
                    );
                }
                Err(e) => {
                    self.local_models.errors.insert(model, e);
                }
            }
            self.local_model_changed(model);
        }
        // Échap ou clic hors de la fenêtre : annulation.
        if delete || cancel || response.should_close() {
            self.local_models.confirm = None;
        }
    }
}

/// d3-mini : fichier d'un autre programme réutilisé tel quel, et le
/// llama.cpp qui le sert.
fn d3_mini_row(ui: &mut egui::Ui) {
    // Relus à chaque image (quelques `stat`) : l'autre programme peut
    // ajouter ou retirer ses fichiers à tout moment.
    let server = local_server::find_servers().into_iter().next();
    ui.vertical(|ui| {
        ui.horizontal(|ui| match local_server::find_gguf() {
            Some(path) => {
                theme::pill(ui, theme::SUCCESS, "trouvé");
                ui.label(theme::hint("réutilisé tel quel, jamais supprimé ici"))
                    .on_hover_text(home_relative(&path));
            }
            None => {
                theme::pill(ui, theme::WARNING, "absent");
                ui.label(theme::hint("le tri local ne peut pas démarrer"))
                    .on_hover_text(
                        "cherché dans le dossier du garde d'opencode \
                             (~/.local/share/opencode-guard)",
                    );
            }
        });
        match server {
            Some(bin) => {
                ui.label(theme::hint(format!(
                    "servi par llama.cpp : {}",
                    home_relative(&bin)
                )));
            }
            None => {
                ui.label(theme::hint("llama.cpp (llama-server) introuvable").color(theme::WARNING));
            }
        }
    });
}

/// `~/…` pour un chemin du dossier personnel.
fn home_relative(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").and_then(|h| path.strip_prefix(h).ok().map(|p| p.to_owned())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
