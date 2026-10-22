//! Onglet « Options » : ce qui fait tourner voxbridge. Services en ligne
//! (clé Gemini), modèles sur cette machine (Télécharger, Supprimer) et, pour
//! chaque fonction, le moteur choisi, ses secours et où partent les données
//! (`voxbridge_core::usages`).

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use voxbridge_core::config::HibikiWeights;
use voxbridge_core::usages::{self, Sink, Usage};
use voxbridge_fetch::human_size;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::local_models::LocalModel;
use crate::secrets::KeySource;
use crate::theme;

/// Modèles locaux, dans l'ordre de la page.
const LOCAL_MODELS: [LocalModel; 7] = [
    LocalModel::Asr(AsrModel::Cohere),
    LocalModel::Asr(AsrModel::Nemotron),
    LocalModel::Siwis,
    LocalModel::Asr(AsrModel::Speakers),
    LocalModel::Asr(AsrModel::Silero),
    LocalModel::Hibiki(HibikiWeights::Q8),
    LocalModel::Hibiki(HibikiWeights::Q6k),
];

/// Nom court, pour le tableau.
fn title(model: LocalModel) -> String {
    match model {
        LocalModel::Hibiki(w) => w.label().to_owned(),
        LocalModel::Siwis => "Voix siwis".into(),
        LocalModel::Asr(AsrModel::Nemotron) => "Nemotron 3.5".into(),
        LocalModel::Asr(AsrModel::Cohere) => "Cohere Transcribe".into(),
        LocalModel::Asr(AsrModel::Silero) => "Silero (détection de la parole)".into(),
        LocalModel::Asr(AsrModel::Speakers) => "TitaNet small (empreinte de voix)".into(),
    }
}

/// Encadré d'un service.
fn service_frame(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::SURFACE_2)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            add(ui);
        });
}

/// Petite étiquette (type de service, usage).
fn chip(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .fill(theme::SURFACE_3)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(color));
        });
}

/// Usages actifs qui passent par `matches` : nom, « (secours) » pour un relais.
fn served(list: &[Usage], matches: impl Fn(&usages::Engine) -> bool) -> Vec<String> {
    list.iter()
        .filter(|u| u.active)
        .filter_map(|u| {
            if matches(&u.choice) {
                Some(u.name.to_owned())
            } else if u.backups.iter().any(&matches) {
                Some(format!("{} (secours)", u.name))
            } else {
                None
            }
        })
        .collect()
}

fn sink_text(sink: &Sink) -> (String, egui::Color32) {
    match sink {
        Sink::Google => ("Google".into(), theme::WARNING),
        Sink::Local => ("cette machine".into(), theme::SUCCESS),
        Sink::Remote(host) => (host.clone(), theme::WARNING),
        Sink::Nowhere => ("—".into(), theme::TEXT_FAINT),
    }
}

impl VoxApp {
    pub(super) fn options_card(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Options")
                    .font(theme::semibold(17.0))
                    .color(theme::TEXT),
            );
            ui.add_space(8.0);
            ui.label(theme::sub(
                "Ce qui fait tourner voxbridge : services en ligne, modèles sur cette machine, \
                 et ce qui sert à quoi.",
            ));
        });
        let list = usages::usages(&self.cfg);
        theme::section(ui, "Services en ligne");
        service_frame(ui, |ui| self.gemini_service(ui, &list));
        theme::section(ui, "Modèles sur cette machine");
        self.local_models_table(ui, &list);
        theme::section(ui, "Usages");
        usages_table(ui, &list);
        ui.label(theme::hint(
            "Les onglets gardent leurs choix ; ce tableau montre d'un coup ce qui part sur Internet.",
        ));
    }

    fn gemini_service(&mut self, ui: &mut egui::Ui, list: &[Usage]) {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Gemini")
                    .font(theme::semibold(15.0))
                    .color(theme::TEXT),
            );
            chip(ui, "API Gemini · Google", theme::TEXT_SUB);
            match self.key {
                Some(KeySource::Keyring) => theme::pill(ui, theme::SUCCESS, "clé enregistrée"),
                Some(KeySource::Environment) => {
                    theme::pill(ui, theme::SUCCESS, "clé de la variable")
                }
                None => theme::pill(ui, theme::ERROR, "clé absente"),
            };
        });
        self.key_panel(ui);
        let used = served(list, |e| e.sink == Sink::Google);
        ui.horizontal_wrapped(|ui| {
            ui.label(theme::hint("Sert à"));
            if used.is_empty() {
                ui.label(theme::hint("aucun usage actif"));
            }
            for name in &used {
                chip(ui, name, theme::TEXT);
            }
        });
        ui.label(theme::hint(
            "Avec Gemini, l'audio et le texte de ces usages sont envoyés à Google.",
        ));
    }

    fn local_models_table(&mut self, ui: &mut egui::Ui, list: &[Usage]) {
        let total: u64 = LOCAL_MODELS
            .iter()
            .filter(|&&m| self.local_models.present(m))
            .filter_map(|m| m.sizes().map(|(_, disk)| disk))
            .sum();
        ui.label(theme::hint(format!(
            "≈ {} sur le disque · rien n'est envoyé",
            human_size(total)
        )));
        egui::Grid::new("options_modeles_locaux")
            .num_columns(4)
            .spacing([16.0, 10.0])
            .striped(true)
            .show(ui, |ui| {
                for h in ["Modèle", "Sert à", "Taille", ""] {
                    ui.label(theme::hint(h));
                }
                ui.end_row();
                for model in LOCAL_MODELS {
                    ui.label(
                        RichText::new(title(model))
                            .font(theme::semibold(14.0))
                            .color(theme::TEXT),
                    );
                    let used = served(list, |e| e.parts.contains(&model.part()));
                    if used.is_empty() {
                        ui.label(theme::hint("aucun usage actif"));
                    } else {
                        ui.label(theme::sub(used.join(", ")));
                    }
                    ui.label(theme::sub(
                        model
                            .sizes()
                            .map_or("—".to_owned(), |(_, disk)| human_size(disk)),
                    ));
                    self.local_model_row(ui, model);
                    ui.end_row();
                }
            });
    }
}

fn usages_table(ui: &mut egui::Ui, list: &[Usage]) {
    egui::Grid::new("options_usages")
        .num_columns(4)
        .spacing([16.0, 8.0])
        .striped(true)
        .show(ui, |ui| {
            for h in ["Usage", "Choix", "Secours", "Données"] {
                ui.label(theme::hint(h));
            }
            ui.end_row();
            for u in list {
                let dim = |text: String| {
                    if u.active {
                        RichText::new(text).color(theme::TEXT)
                    } else {
                        RichText::new(text).color(theme::TEXT_FAINT)
                    }
                };
                let name = if u.active {
                    u.name.to_owned()
                } else {
                    format!("{} (désactivé)", u.name)
                };
                ui.label(dim(name).color(if u.active {
                    theme::TEXT_SUB
                } else {
                    theme::TEXT_FAINT
                }));
                ui.label(dim(u.choice.label.clone()));
                let backups: Vec<&str> = u.backups.iter().map(|b| b.label.as_str()).collect();
                ui.label(theme::sub(if backups.is_empty() {
                    "—".to_owned()
                } else {
                    backups.join(", puis ")
                }));
                let (text, color) = sink_text(&u.choice.sink);
                let color = if u.active { color } else { theme::TEXT_FAINT };
                ui.label(RichText::new(text).color(color));
                ui.end_row();
            }
        });
}
