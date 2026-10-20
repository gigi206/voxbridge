//! Modèles locaux (poids Hibiki, voix siwis, reconnaissance vocale) :
//! présence, Télécharger ou
//! Supprimer à côté de leur choix. La suppression demande confirmation et
//! n'est pas proposée pendant que le modèle sert ; la place libérée ne compte
//! pas les fichiers partagés avec une autre variante (liens physiques).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use eframe::egui::{self, RichText};
use voxbridge_core::config::{DictationEngine, EngineKind, HibikiWeights, LocalAsr};
use voxbridge_fetch::{DownloadProgress, EXTRACTING, human_size};
use voxbridge_sherpa::asr::AsrModel;
use voxbridge_sherpa::piper;

use super::VoxApp;
use crate::weights_dl::{self, DownloadMsg};
use crate::{flows, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum LocalModel {
    Hibiki(HibikiWeights),
    Siwis,
    /// Reconnaissance vocale (dictée) : Nemotron, Cohere, détecteur Silero.
    Asr(AsrModel),
}

impl LocalModel {
    fn name(self) -> String {
        match self {
            LocalModel::Hibiki(w) => format!("poids Hibiki {}", w.label()),
            LocalModel::Siwis => "voix siwis".to_owned(),
            LocalModel::Asr(AsrModel::Nemotron) => "modèle Nemotron".to_owned(),
            LocalModel::Asr(AsrModel::Cohere) => "modèle Cohere Transcribe".to_owned(),
            LocalModel::Asr(AsrModel::Silero) => "détecteur de parole Silero".to_owned(),
            LocalModel::Asr(AsrModel::Speakers) => "modèle d'empreinte de voix TitaNet".to_owned(),
        }
    }

    /// Article et pronom accordés : « les poids… » / « la voix… ».
    fn the(self) -> (&'static str, &'static str) {
        match self {
            LocalModel::Hibiki(_) => ("les", "les"),
            LocalModel::Siwis => ("la", "la"),
            LocalModel::Asr(_) => ("le", "le"),
        }
    }

    /// « supprimés » / « supprimée ».
    fn removed(self) -> &'static str {
        match self {
            LocalModel::Hibiki(_) => "supprimés",
            LocalModel::Siwis => "supprimée",
            LocalModel::Asr(_) => "supprimé",
        }
    }

    fn present(self) -> bool {
        match self {
            LocalModel::Hibiki(w) => flows::hibiki_weights_present(w),
            LocalModel::Siwis => piper::local_dir().is_some(),
            LocalModel::Asr(m) => m.local_dir().is_some(),
        }
    }

    /// À télécharger, puis occupé sur le disque une fois installé (octets).
    fn sizes(self) -> Option<(u64, u64)> {
        match self {
            // Fichiers posés tels quels : même taille sur le disque.
            LocalModel::Hibiki(w) => weights_dl::download_size(w).map(|s| (s, s)),
            LocalModel::Siwis => Some((piper::DOWNLOAD_SIZE, piper::DISK_SIZE)),
            LocalModel::Asr(m) => Some(m.sizes()),
        }
    }

    fn removable(self) -> u64 {
        match self {
            LocalModel::Hibiki(w) => weights_dl::removable_size(w),
            LocalModel::Siwis => piper::removable_size(),
            LocalModel::Asr(m) => m.removable_size(),
        }
    }

    fn remove(self) -> Result<u64, String> {
        match self {
            LocalModel::Hibiki(w) => weights_dl::remove(w),
            LocalModel::Siwis => piper::remove(),
            LocalModel::Asr(m) => m.remove(),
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
                let d = &self.cfg.dictation;
                let local = |kind: LocalAsr| match kind {
                    LocalAsr::Cohere => AsrModel::Cohere,
                    LocalAsr::Nemotron => AsrModel::Nemotron,
                };
                let engine = d.engine.local().map(local);
                let fallback = d
                    .fallback
                    .map(local)
                    .filter(|_| d.engine == DictationEngine::Gemini);
                let used = engine == Some(m)
                    || fallback == Some(m)
                    || (m == AsrModel::Silero
                        && (engine == Some(AsrModel::Cohere)
                            || fallback == Some(AsrModel::Cohere)));
                if self.dictation.running() && used {
                    Some("la dictée s'en sert : la désactiver d'abord")
                } else {
                    self.subtitles_use(m)
                        .then_some("les sous-titres s'en servent : les arrêter d'abord")
                }
            }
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
                    let button = ui
                        .add_enabled(in_use.is_none(), theme::danger_button("Supprimer"))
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
                let delete = ui.add(theme::danger_button("Supprimer")).clicked();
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
