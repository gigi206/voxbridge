//! Modèles de texte de l'assistant : ceux de Google (liste lue avec la clé)
//! et ceux que « Tester et découvrir » a reconnus chez les services des
//! Options. Un choix est un modèle et son service, écrits ensemble (un nom
//! de Google ne part jamais chez un autre service). « Tester » essaie le
//! choix sur une conversation d'essai fixe.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{self, RichText};
use voxbridge_core::config::{Capability, ServiceConfig, TextEndpoint, TriageProtocol};
use voxbridge_core::usages::{Sink, sink_of};
use voxbridge_gemini::models::Family;
use voxbridge_gemini::text::TextError;

use super::models::ModelList;
use crate::assistant::trial::{self, Trial};
use crate::theme;

/// Modèle et service (aucun : Gemini).
pub(super) type TextChoice = (String, Option<String>);

/// Titre d'un groupe de la liste (fournisseur).
fn group(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(title.to_uppercase())
            .font(theme::semibold(10.5))
            .extra_letter_spacing(1.0)
            .color(theme::TEXT_FAINT),
    );
}

/// Liste des modèles de texte, groupés par fournisseur ; choisir écrit
/// `model` et `service` ensemble. `none` : libellé d'une entrée « aucun »
/// (valeur vide), pour le secours. Vrai si « Gérer les services et les
/// modèles… » a été cliqué.
pub(super) fn text_model_combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    model: &mut String,
    service: &mut Option<String>,
    list: &ModelList,
    services: &[ServiceConfig],
    none: Option<&str>,
) -> bool {
    let selected = match (none, service.as_ref()) {
        (Some(label), _) if model.trim().is_empty() => label.to_owned(),
        (_, None) => format!("{} · Google", list.name(model)),
        (_, Some(id)) => match services.iter().find(|s| &s.id == id) {
            Some(s) => format!("{model} · {}", s.name),
            None => format!("{model} · service retiré"),
        },
    };
    let mut manage = false;
    egui::ComboBox::from_id_salt(id_salt)
        .width(theme::field_width(ui))
        .selected_text(selected)
        .show_ui(ui, |ui| {
            if let Some(label) = none
                && ui
                    .selectable_label(model.trim().is_empty(), label)
                    .clicked()
            {
                model.clear();
                *service = None;
            }
            group(ui, "Google Gemini");
            let found = list.of(Family::Text);
            if found.is_empty() {
                ui.label(theme::hint("liste des modèles de Google indisponible"));
            }
            for m in found {
                let mut text = list.name(&m.id);
                if Family::Text.recommended().contains(&m.id.as_str()) {
                    text.push_str(" · conseillé");
                }
                let current = service.is_none() && *model == m.id;
                if ui
                    .selectable_label(current, text)
                    .on_hover_text(format!("{}\nle texte part chez Google", m.id))
                    .clicked()
                {
                    *model = m.id.clone();
                    *service = None;
                }
            }
            for s in services
                .iter()
                .filter(|s| s.protocol == TriageProtocol::Chat)
            {
                group(ui, &format!("{} · ajouté par toi", s.name));
                let host = match sink_of(&s.base_url) {
                    Sink::Remote(h) => h,
                    _ => "cette machine".to_owned(),
                };
                let shown: Vec<_> = s
                    .models
                    .iter()
                    .filter(|m| m.refused || m.capability == Capability::Text)
                    .collect();
                if shown.is_empty() {
                    ui.label(theme::hint(
                        "aucun modèle de texte reconnu : « Tester et découvrir » dans Options",
                    ));
                }
                for m in shown {
                    let mut hover = Vec::new();
                    if !m.aliases.is_empty() {
                        hover.push(format!("alias {}", m.aliases.join(", ")));
                    }
                    hover.push(format!("le texte part chez {} ({host})", s.name));
                    if m.refused {
                        ui.add_enabled(
                            false,
                            egui::Button::selectable(
                                false,
                                format!("{} · refusé pour cette clé", m.id),
                            ),
                        )
                        .on_disabled_hover_text(format!(
                            "{} refuse ce modèle pour ta clé (0 requête par minute permise)",
                            s.name
                        ));
                        continue;
                    }
                    let current = service.as_ref() == Some(&s.id)
                        && (*model == m.id || m.aliases.contains(model));
                    if ui
                        .selectable_label(current, &m.id)
                        .on_hover_text(hover.join("\n"))
                        .clicked()
                    {
                        *model = m.id.clone();
                        *service = Some(s.id.clone());
                    }
                }
            }
            ui.separator();
            manage = ui.link("Gérer les services et les modèles…").clicked();
        });
    manage
}

/// Résultat d'un essai, vide tant qu'il tourne.
type TrialSlot = Arc<Mutex<Option<Result<Trial, String>>>>;

/// Essai du choix (fiches, puis « à dire »), pour les modèles essayés.
pub(super) struct TrialRun {
    tried: (TextChoice, TextChoice),
    slot: TrialSlot,
}

impl TrialRun {
    /// Lance l'essai dans son fil (trousseau, puis deux appels).
    pub(super) fn start(
        cards: TextEndpoint,
        ask: TextEndpoint,
        tried: (TextChoice, TextChoice),
        ctx: &egui::Context,
    ) -> Self {
        let slot: TrialSlot = Arc::default();
        let (out, ctx) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = trial::run(&cards, &ask);
            if let Ok(mut r) = out.lock() {
                *r = Some(result);
            }
            ctx.request_repaint();
        });
        Self { tried, slot }
    }

    pub(super) fn running(&self) -> bool {
        self.slot.lock().is_ok_and(|r| r.is_none())
    }

    /// Avancement ou résultat, s'il porte sur `current` ; si le modèle des
    /// fiches refuse leur format, ce que dit le service.
    pub(super) fn show(
        &self,
        ui: &mut egui::Ui,
        current: &(TextChoice, TextChoice),
    ) -> Option<String> {
        if &self.tried != current {
            return None;
        }
        let result = self.slot.lock().ok()?;
        match result.as_ref() {
            None => {
                ui.spinner();
                ui.label(theme::hint("essai…"));
                None
            }
            Some(Err(e)) => {
                ui.label(theme::hint(e).color(theme::ERROR));
                None
            }
            Some(Ok(t)) => {
                let cards = match &t.cards {
                    Ok((n, d)) => format!(
                        "fiches lues en {} ({n} fiche{})",
                        seconds(*d),
                        if *n > 1 { "s" } else { "" }
                    ),
                    Err(TextError::Unsupported(_)) => "fiches impossibles".to_owned(),
                    Err(e) => format!("fiches en échec : {e}"),
                };
                let ask = match &t.ask {
                    Ok(d) => format!("« à dire » en flux, premier morceau en {}", seconds(*d)),
                    Err(e) => format!("« à dire » en échec : {e}"),
                };
                let color = if t.cards.is_ok() && t.ask.is_ok() {
                    theme::SUCCESS
                } else {
                    theme::WARNING
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{cards} · {ask}"))
                            .size(13.0)
                            .color(color),
                    )
                    .wrap_mode(egui::TextWrapMode::Extend),
                );
                match &t.cards {
                    Err(TextError::Unsupported(why)) => Some(why.clone()),
                    _ => None,
                }
            }
        }
    }
}

/// 1,52 s → « 1,5 s » ; 0,334 s → « 0,33 s ».
fn seconds(d: Duration) -> String {
    let s = d.as_secs_f64();
    let text = if s < 1.0 {
        format!("{s:.2}")
    } else {
        format!("{s:.1}")
    };
    format!("{} s", text.replace('.', ","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_short_and_in_french() {
        assert_eq!(seconds(Duration::from_millis(1520)), "1,5 s");
        assert_eq!(seconds(Duration::from_millis(334)), "0,33 s");
    }
}
