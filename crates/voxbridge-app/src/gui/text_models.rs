//! Modèles de texte de l'assistant : ceux de Google (liste lue avec la clé)
//! et ceux que « Tester et découvrir » a reconnus chez les services des
//! Options. Un choix est un modèle et son service, écrits ensemble (un nom
//! de Google ne part jamais chez un autre service). La liste se trie par
//! fournisseur puis par modèle, et se filtre par un champ de recherche.
//! « Tester » essaie le choix sur une conversation d'essai fixe.

use std::cmp::Ordering;
use std::iter::Peekable;
use std::str::Chars;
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

/// Fournisseur des modèles de Google, pour l'affichage et le tri.
const GOOGLE: &str = "Google";
/// Hauteur de la liste sous le champ de recherche, qui reste en haut.
const LIST_HEIGHT: f32 = 200.0;

/// Modèle de la liste.
#[derive(Debug)]
struct Entry<'a> {
    id: &'a str,
    /// Nom affiché (Google), sinon l'identifiant.
    text: String,
    aliases: &'a [String],
    refused: bool,
}

/// Un fournisseur et ses modèles.
#[derive(Debug)]
struct Group<'a> {
    /// Aucun : Google.
    service: Option<&'a ServiceConfig>,
    entries: Vec<Entry<'a>>,
}

impl Group<'_> {
    fn provider(&self) -> &str {
        self.service.map_or(GOOGLE, |s| s.name.as_str())
    }
}

/// Minuscules sans accents, pour trier et chercher.
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        })
        .collect()
}

/// Ordre alphabétique, les nombres par leur valeur (« 3b » avant « 14b »).
fn natural(a: &str, b: &str) -> Ordering {
    fn number(chars: &mut Peekable<Chars>) -> u64 {
        let mut n = 0u64;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d.into());
            chars.next();
        }
        n
    }
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                number(&mut a).cmp(&number(&mut b))
            }
            (Some(&x), Some(&y)) => {
                a.next();
                b.next();
                x.cmp(&y)
            }
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Groupes de la liste, fournisseurs puis modèles par ordre alphabétique ;
/// `query` non vide : seulement les modèles dont le nom, l'identifiant, un
/// alias ou le fournisseur contient chacun de ses mots, et les groupes qui en
/// gardent.
fn arrange<'a>(
    google: Vec<(&'a str, String)>,
    services: &'a [ServiceConfig],
    query: &str,
) -> Vec<Group<'a>> {
    let mut groups = vec![Group {
        service: None,
        entries: google
            .into_iter()
            .map(|(id, text)| Entry {
                id,
                text,
                aliases: &[],
                refused: false,
            })
            .collect(),
    }];
    groups.extend(
        services
            .iter()
            .filter(|s| s.protocol == TriageProtocol::Chat)
            .map(|s| Group {
                service: Some(s),
                entries: s
                    .models
                    .iter()
                    .filter(|m| m.refused || m.capability == Capability::Text)
                    .map(|m| Entry {
                        id: &m.id,
                        text: m.id.clone(),
                        aliases: &m.aliases,
                        refused: m.refused,
                    })
                    .collect(),
            }),
    );
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_owned).collect();
    for g in &mut groups {
        let provider = fold(g.provider());
        g.entries.retain(|e| {
            let haystack = format!(
                "{} {} {} {provider}",
                fold(&e.text),
                fold(e.id),
                fold(&e.aliases.join(" "))
            );
            words.iter().all(|w| haystack.contains(w.as_str()))
        });
        g.entries
            .sort_by(|a, b| natural(&fold(&a.text), &fold(&b.text)).then(a.id.cmp(b.id)));
    }
    if !words.is_empty() {
        groups.retain(|g| !g.entries.is_empty());
    }
    groups.sort_by(|a, b| {
        natural(&fold(a.provider()), &fold(b.provider()))
            .then_with(|| a.service.map(|s| &s.id).cmp(&b.service.map(|s| &s.id)))
    });
    groups
}

/// Liste des modèles de texte, groupés par fournisseur, avec un champ de
/// recherche ; choisir écrit `model` et `service` ensemble. `none` : libellé
/// d'une entrée « aucun » (valeur vide), pour le secours. Vrai si « Gérer les
/// services et les modèles… » a été cliqué.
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
        (_, None) => format!("{} · {GOOGLE}", list.name(model)),
        (_, Some(id)) => match services.iter().find(|s| &s.id == id) {
            Some(s) => format!("{model} · {}", s.name),
            None => format!("{model} · service retiré"),
        },
    };
    // Texte cherché, tant que la liste est ouverte.
    let search_id = ui.make_persistent_id((id_salt, "recherche"));
    let width = theme::field_width(ui);
    let mut manage = false;
    let open = egui::ComboBox::from_id_salt(id_salt)
        .width(width)
        // Plus haute que son contenu : seule la liste défile, pas le champ.
        .height(LIST_HEIGHT + 200.0)
        // Un clic dans le champ ne ferme pas la liste ; un choix la ferme.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            let mut query = ui.data(|d| d.get_temp::<String>(search_id));
            let opening = query.is_none();
            let query = query.get_or_insert_default();
            let field = ui.add(
                theme::field(query)
                    .hint_text("rechercher un modèle, un fournisseur")
                    .desired_width(width),
            );
            if opening {
                field.request_focus();
            }
            ui.data_mut(|d| d.insert_temp(search_id, query.clone()));
            if let Some(label) = none
                && ui
                    .selectable_label(model.trim().is_empty(), label)
                    .clicked()
            {
                model.clear();
                *service = None;
                ui.close();
            }
            let google = list
                .of(Family::Text)
                .into_iter()
                .map(|m| (m.id.as_str(), list.name(&m.id)))
                .collect();
            let groups = arrange(google, services, query);
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    if groups.is_empty() {
                        ui.label(theme::hint(format!(
                            "aucun modèle ne correspond à « {} »",
                            query.trim()
                        )));
                    }
                    for g in &groups {
                        match g.service {
                            None => google_group(ui, g, model, service),
                            Some(s) => service_group(ui, s, g, model, service),
                        }
                    }
                });
            ui.separator();
            if ui.link("Gérer les services et les modèles…").clicked() {
                manage = true;
                ui.close();
            }
        });
    if open.inner.is_none() {
        ui.data_mut(|d| d.remove::<String>(search_id));
    }
    manage
}

fn google_group(ui: &mut egui::Ui, g: &Group, model: &mut String, service: &mut Option<String>) {
    group(ui, "Google Gemini");
    if g.entries.is_empty() {
        ui.label(theme::hint("liste des modèles de Google indisponible"));
    }
    for e in &g.entries {
        let mut text = e.text.clone();
        if Family::Text.recommended().contains(&e.id) {
            text.push_str(" · conseillé");
        }
        let current = service.is_none() && *model == e.id;
        if ui
            .selectable_label(current, text)
            .on_hover_text(format!("{}\nle texte part chez {GOOGLE}", e.id))
            .clicked()
        {
            *model = e.id.to_owned();
            *service = None;
            ui.close();
        }
    }
}

fn service_group(
    ui: &mut egui::Ui,
    s: &ServiceConfig,
    g: &Group,
    model: &mut String,
    service: &mut Option<String>,
) {
    group(ui, &format!("{} · ajouté par toi", s.name));
    if g.entries.is_empty() {
        ui.label(theme::hint(
            "aucun modèle de texte reconnu : « Tester et découvrir » dans Options",
        ));
    }
    let host = match sink_of(&s.base_url) {
        Sink::Remote(h) => h,
        _ => "cette machine".to_owned(),
    };
    for e in &g.entries {
        let mut hover = Vec::new();
        if !e.aliases.is_empty() {
            hover.push(format!("alias {}", e.aliases.join(", ")));
        }
        hover.push(format!("le texte part chez {} ({host})", s.name));
        if e.refused {
            ui.add_enabled(
                false,
                egui::Button::selectable(false, format!("{} · refusé pour cette clé", e.id)),
            )
            .on_disabled_hover_text(format!(
                "{} refuse ce modèle pour ta clé (0 requête par minute permise)",
                s.name
            ));
            continue;
        }
        let current =
            service.as_ref() == Some(&s.id) && (*model == e.id || e.aliases.contains(model));
        if ui
            .selectable_label(current, e.id)
            .on_hover_text(hover.join("\n"))
            .clicked()
        {
            *model = e.id.to_owned();
            *service = Some(s.id.clone());
            ui.close();
        }
    }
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

    use voxbridge_core::config::ServiceModel;

    fn service(id: &str, name: &str, models: &[(&str, &[&str], bool)]) -> ServiceConfig {
        ServiceConfig {
            id: id.into(),
            name: name.into(),
            protocol: TriageProtocol::Chat,
            base_url: "https://api.mistral.ai/v1".into(),
            models: models
                .iter()
                .map(|(id, aliases, refused)| ServiceModel {
                    id: (*id).into(),
                    capability: Capability::Text,
                    aliases: aliases.iter().map(|a| (*a).into()).collect(),
                    refused: *refused,
                })
                .collect(),
        }
    }

    fn google() -> Vec<(&'static str, String)> {
        [
            ("gemini-3.5-flash-lite", "Gemini 3.5 Flash Lite"),
            ("gemma-4-31b-it", "Gemma 4 31B IT"),
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
        ]
        .into_iter()
        .map(|(id, name)| (id, name.to_owned()))
        .collect()
    }

    /// (fournisseur, identifiants) de chaque groupe.
    fn shape(groups: &[Group]) -> Vec<(String, Vec<String>)> {
        groups
            .iter()
            .map(|g| {
                let ids = g.entries.iter().map(|e| e.id.to_owned()).collect();
                (g.provider().to_owned(), ids)
            })
            .collect()
    }

    fn services() -> Vec<ServiceConfig> {
        vec![
            service(
                "m1",
                "Mistral",
                &[
                    ("ministral-14b-2512", &["ministral-14b-latest"], false),
                    ("ministral-3b-2512", &[], false),
                    ("mistral-large-2512", &[], true),
                    ("ministral-8b-2512", &[], false),
                ],
            ),
            service("e1", "Éole", &[("brise-1", &[], false)]),
            service("a1", "Albert", &[]),
            ServiceConfig {
                protocol: TriageProtocol::SystemOne,
                ..service("d1", "Décision", &[("d3-mini", &[], false)])
            },
        ]
    }

    #[test]
    fn providers_then_models_in_alphabetical_order() {
        let services = services();
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            shape(&arrange(google(), &services, "")),
            [
                // Service sans modèle de texte : gardé, avec son conseil.
                ("Albert".to_owned(), ids(&[])),
                // Accents ignorés : Éole entre Albert et Google.
                ("Éole".to_owned(), ids(&["brise-1"])),
                (
                    "Google".to_owned(),
                    ids(&["gemini-2.5-pro", "gemini-3.5-flash-lite", "gemma-4-31b-it"])
                ),
                // Nombres par leur valeur ; refusé trié avec les autres ;
                // service de décision absent.
                (
                    "Mistral".to_owned(),
                    ids(&[
                        "ministral-3b-2512",
                        "ministral-8b-2512",
                        "ministral-14b-2512",
                        "mistral-large-2512"
                    ])
                ),
            ]
        );
    }

    #[test]
    fn the_search_keeps_models_matching_every_word() {
        let services = services();
        let found = |q| shape(&arrange(google(), &services, q));
        // Nom affiché, majuscules ignorées.
        assert_eq!(
            found("FLASH lite"),
            [(
                "Google".to_owned(),
                vec!["gemini-3.5-flash-lite".to_owned()]
            )]
        );
        // Identifiant (tirets).
        assert_eq!(found("flash-lite"), found("FLASH lite"));
        // Alias.
        assert_eq!(
            found("latest"),
            [("Mistral".to_owned(), vec!["ministral-14b-2512".to_owned()])]
        );
        // Fournisseur (aucun identifiant ne contient « mistral »), accents
        // ignorés.
        assert_eq!(found("mistral")[0].1.len(), 4);
        assert_eq!(
            found("eole"),
            [("Éole".to_owned(), vec!["brise-1".to_owned()])]
        );
        assert_eq!(found("mistral 8b")[0].1, ["ministral-8b-2512"]);
        // Groupes vides cachés ; rien ne correspond.
        assert!(found("introuvable").is_empty());
        assert_eq!(found("  "), found(""));
    }

    #[test]
    fn natural_order_and_folding() {
        assert_eq!(natural("ministral-3b", "ministral-14b"), Ordering::Less);
        assert_eq!(
            natural("gemini 3 flash", "gemini 3.1 flash"),
            Ordering::Less
        );
        assert_eq!(
            natural("gemini 2.5 flash", "gemini 2.5 flash-lite"),
            Ordering::Less
        );
        assert_eq!(natural("a10", "a10"), Ordering::Equal);
        assert_eq!(natural("b", "a99"), Ordering::Greater);
        assert_eq!(fold("Éole À Ça"), "eole a ca");
    }

    #[test]
    fn durations_are_short_and_in_french() {
        assert_eq!(seconds(Duration::from_millis(1520)), "1,5 s");
        assert_eq!(seconds(Duration::from_millis(334)), "0,33 s");
    }
}
