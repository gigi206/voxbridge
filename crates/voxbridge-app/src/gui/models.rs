//! Modèles Gemini proposés dans les réglages : liste lue chez Google avec la
//! clé (au lancement, à chaque changement de clé et sur demande), gardée en
//! cache pour démarrer hors ligne. Le choix de l'utilisateur est gardé même
//! si Google ne le propose plus : un avertissement l'invite à en changer.

use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;
use voxbridge_gemini::models::{self, ModelCache};

use super::VoxApp;
use crate::{secrets, theme};

pub(super) struct ModelList {
    /// Dernière liste connue (lue chez Google ou relue du cache).
    cache: Option<ModelCache>,
    loading: Option<mpsc::Receiver<Result<ModelCache, String>>>,
    error: Option<String>,
    /// Liste déjà demandée pour la clé actuelle.
    requested: bool,
}

impl Default for ModelList {
    fn default() -> Self {
        Self {
            cache: models::load_cache(),
            loading: None,
            error: None,
            requested: false,
        }
    }
}

impl ModelList {
    /// La clé a changé : relire la liste.
    pub(super) fn invalidate(&mut self) {
        self.requested = false;
    }

    /// Nom affiché d'un modèle : celui de Google s'il est connu.
    pub(super) fn name(&self, id: &str) -> String {
        self.cache
            .as_ref()
            .and_then(|c| c.models.iter().find(|m| m.id == id))
            .map(|m| m.display_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| models::label(id))
    }

    /// Modèles lus chez Google, vus du registre ([`catalog::Context`]) ;
    /// aucun : liste pas encore lue.
    pub(super) fn catalog(&self) -> Option<Vec<voxbridge_core::catalog::GeminiModel>> {
        let cache = self.cache.as_ref()?;
        Some(
            cache
                .models
                .iter()
                .filter_map(|m| {
                    m.family()
                        .map(|family| voxbridge_core::catalog::GeminiModel {
                            id: m.id.clone(),
                            family,
                        })
                })
                .collect(),
        )
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// « à l'instant », « il y a 12 min », « il y a 3 h », « il y a 2 j ».
fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "à l'instant".to_owned(),
        60..3600 => format!("il y a {} min", seconds / 60),
        3600..86400 => format!("il y a {} h", seconds / 3600),
        _ => format!("il y a {} j", seconds / 86400),
    }
}

impl VoxApp {
    /// Liste des modèles : lecture au lancement et après un changement de
    /// clé, résultat d'une lecture en cours (appelé à chaque image).
    pub(super) fn drain_models(&mut self, ctx: &egui::Context) {
        if self.key.is_some() && !self.models.requested {
            self.refresh_models(ctx);
        }
        let Some(rx) = &self.models.loading else {
            return;
        };
        let Ok(result) = rx.try_recv() else {
            return;
        };
        self.models.loading = None;
        match result {
            Ok(cache) => {
                // La liste sert quand même ; seul le démarrage hors ligne en pâtit.
                self.models.error = models::save_cache(&cache)
                    .err()
                    .map(|e| format!("lue, mais cache non enregistré ({e})"));
                self.models.cache = Some(cache);
            }
            Err(e) => self.models.error = Some(e),
        }
    }

    fn refresh_models(&mut self, ctx: &egui::Context) {
        self.models.requested = true;
        let Some((key, _)) = secrets::gemini_api_key() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = models::list_models(&key).map(|models| ModelCache {
                fetched_at: unix_now(),
                models,
            });
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.models.loading = Some(rx);
    }

    /// État de la liste des modèles (panneau de la clé) et « actualiser ».
    pub(super) fn models_status(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let list = &self.models;
            let text = match (&list.cache, list.loading.is_some()) {
                (_, true) => "Modèles Google : lecture…".to_owned(),
                (Some(c), false) => format!(
                    "Modèles Google : {} lus {}",
                    c.models.len(),
                    ago(unix_now().saturating_sub(c.fetched_at))
                ),
                (None, false) => "Modèles Google : liste pas encore lue".to_owned(),
            };
            ui.label(theme::sub(text));
            if list.loading.is_some() {
                ui.spinner();
            } else if ui
                .add_enabled(self.key.is_some(), egui::Button::new("actualiser").small())
                .on_hover_text("relit chez Google les modèles que ta clé peut utiliser")
                .clicked()
            {
                self.refresh_models(ui.ctx());
            }
        });
        if let Some(e) = &self.models.error {
            theme::callout(
                ui,
                theme::col::warning(),
                &format!("liste des modèles : {e}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_are_short_and_in_french() {
        assert_eq!(ago(5), "à l'instant");
        assert_eq!(ago(12 * 60 + 5), "il y a 12 min");
        assert_eq!(ago(3 * 3600), "il y a 3 h");
        assert_eq!(ago(2 * 86400 + 7), "il y a 2 j");
    }
}
