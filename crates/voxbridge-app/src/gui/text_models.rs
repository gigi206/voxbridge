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
use voxbridge_core::config::{
    Capability, ServiceConfig, ServiceModel, TextEndpoint, TriageProtocol,
};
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
    /// Refusé par le service : pourquoi (vide : essai ancien, sans raison).
    refused: Option<&'a ServiceModel>,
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
pub(super) fn fold(text: &str) -> String {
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
                refused: None,
            })
            .collect(),
    }];
    groups.extend(
        services
            .iter()
            .filter(|s| s.protocol != TriageProtocol::SystemOne)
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
                        refused: m.refused.then_some(m),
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

/// Choix de la liste, dans son ordre : « aucun » (modèle vide), puis les
/// modèles, sans les refusés.
#[derive(Debug, PartialEq)]
struct Choice<'a> {
    model: &'a str,
    service: Option<&'a str>,
    aliases: &'a [String],
}

impl Choice<'_> {
    /// C'est le choix actuel.
    fn is(&self, model: &str, service: Option<&String>) -> bool {
        if self.model.is_empty() {
            return model.trim().is_empty();
        }
        service.map(String::as_str) == self.service
            && (model == self.model || self.aliases.iter().any(|a| a == model))
    }
}

/// `none` : l'entrée « aucun » est montrée (en tête).
fn choices<'a>(groups: &[Group<'a>], none: bool) -> Vec<Choice<'a>> {
    let none = none.then_some(Choice {
        model: "",
        service: None,
        aliases: &[],
    });
    none.into_iter()
        .chain(groups.iter().flat_map(|g| {
            g.entries
                .iter()
                .filter(|e| e.refused.is_none())
                .map(|e| Choice {
                    model: e.id,
                    service: g.service.map(|s| s.id.as_str()),
                    aliases: e.aliases,
                })
        }))
        .collect()
}

/// Ligne en surbrillance au départ : le choix actuel, ou le premier
/// résultat d'une recherche.
fn start(all: &[Choice], model: &str, service: Option<&String>, searching: bool) -> usize {
    if searching {
        return 0;
    }
    all.iter().position(|c| c.is(model, service)).unwrap_or(0)
}

/// Surbrillance après `down` appuis sur ↓ et `up` sur ↑, sans boucler.
pub(super) fn step(cursor: usize, len: usize, down: usize, up: usize) -> usize {
    (cursor + down)
        .saturating_sub(up)
        .min(len.saturating_sub(1))
}

/// Texte cherché et ligne en surbrillance, tant que la liste est ouverte.
#[derive(Clone, Default)]
struct Search {
    query: String,
    /// Aucune : à placer ([`start`]).
    cursor: Option<usize>,
}

/// Lignes choisissables, numérotées dans leur ordre d'affichage.
pub(super) struct Rows {
    next: usize,
    cursor: usize,
    /// Amener la ligne en surbrillance dans la partie visible.
    scroll: bool,
    clicked: Option<usize>,
}

impl Rows {
    /// `scroll` : amener la ligne en surbrillance dans la partie visible.
    pub(super) fn new(cursor: usize, scroll: bool) -> Self {
        Self {
            next: 0,
            cursor,
            scroll,
            clicked: None,
        }
    }

    pub(super) fn clicked(&self) -> Option<usize> {
        self.clicked
    }

    pub(super) fn row(
        &mut self,
        ui: &mut egui::Ui,
        text: impl Into<egui::WidgetText>,
        hover: Option<&str>,
    ) {
        let i = self.next;
        self.next += 1;
        let mut r = ui.selectable_label(i == self.cursor, text);
        if let Some(hover) = hover {
            r = r.on_hover_text(hover);
        }
        if i == self.cursor && self.scroll {
            r.scroll_to_me(Some(egui::Align::Center));
        }
        if r.clicked() {
            self.clicked = Some(i);
        }
    }
}

/// Liste des modèles de texte, groupés par fournisseur, avec un champ de
/// recherche ; ↑ et ↓ passent d'un modèle à l'autre, Entrée ou un clic
/// choisit, ce qui écrit `model` et `service` ensemble. `none` : libellé
/// d'une entrée « aucun » (valeur vide), pour le secours, cachée pendant une
/// recherche. Vrai si « Gérer les services et les modèles… » a été cliqué.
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
            let mut search = ui.data(|d| d.get_temp::<Search>(search_id));
            let opening = search.is_none();
            let search = search.get_or_insert_default();
            // Avant le champ : il garderait les flèches pour son curseur, et
            // perdrait le focus sur Entrée.
            let (down, up, enter) = ui.input_mut(|i| {
                (
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                    i.count_and_consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                )
            });
            let field = ui.add(
                theme::field(&mut search.query)
                    .hint_text("rechercher un modèle, un fournisseur")
                    .desired_width(width),
            );
            if opening {
                field.request_focus();
            }
            if field.changed() {
                search.cursor = None;
            }
            let searching = !search.query.trim().is_empty();
            let google = list
                .of(Family::Text)
                .into_iter()
                .map(|m| (m.id.as_str(), list.name(&m.id)))
                .collect();
            let groups = arrange(google, services, &search.query);
            let all = choices(&groups, none.is_some() && !searching);
            let cursor = search
                .cursor
                .unwrap_or_else(|| start(&all, model, service.as_ref(), searching));
            let cursor = step(cursor, all.len(), down, up);
            search.cursor = Some(cursor);
            ui.data_mut(|d| d.insert_temp(search_id, search.clone()));
            let mut rows = Rows::new(cursor, opening || field.changed() || down + up > 0);
            if let Some(label) = none
                && !searching
            {
                rows.row(ui, label, None);
            }
            egui::ScrollArea::vertical()
                .max_height(LIST_HEIGHT)
                .show(ui, |ui| {
                    if groups.is_empty() {
                        ui.label(theme::hint(format!(
                            "aucun modèle ne correspond à « {} »",
                            search.query.trim()
                        )));
                    }
                    for g in &groups {
                        match g.service {
                            None => google_group(ui, g, &mut rows),
                            Some(s) => service_group(ui, s, g, &mut rows),
                        }
                    }
                });
            let picked = rows.clicked.or(enter.then_some(cursor));
            if let Some(c) = picked.and_then(|i| all.get(i)) {
                *model = c.model.to_owned();
                *service = c.service.map(str::to_owned);
                ui.close();
            }
            ui.separator();
            if ui.link("Gérer les services et les modèles…").clicked() {
                manage = true;
                ui.close();
            }
        });
    if open.inner.is_none() {
        ui.data_mut(|d| d.remove::<Search>(search_id));
    }
    manage
}

fn google_group(ui: &mut egui::Ui, g: &Group, rows: &mut Rows) {
    group(ui, "Google Gemini");
    if g.entries.is_empty() {
        ui.label(theme::hint("liste des modèles de Google indisponible"));
    }
    for e in &g.entries {
        let mut text = e.text.clone();
        if Family::Text.recommended().contains(&e.id) {
            text.push_str(" · conseillé");
        }
        let hover = format!("{}\nle texte part chez {GOOGLE}", e.id);
        rows.row(ui, text, Some(&hover));
    }
}

fn service_group(ui: &mut egui::Ui, s: &ServiceConfig, g: &Group, rows: &mut Rows) {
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
        if let Some(m) = e.refused {
            let why = match m.short_error() {
                "" => "refusé pour cette clé",
                why => why,
            };
            ui.add_enabled(
                false,
                egui::Button::selectable(false, format!("{} · {why}", e.id)),
            )
            .on_disabled_hover_text(format!("{} refuse ce modèle.\n{}", s.name, m.error));
            continue;
        }
        let mut hover = Vec::new();
        if !e.aliases.is_empty() {
            hover.push(format!("alias {}", e.aliases.join(", ")));
        }
        hover.push(format!("le texte part chez {} ({host})", s.name));
        rows.row(ui, e.id, Some(&hover.join("\n")));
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
                    error: String::new(),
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
    fn arrows_go_from_model_to_model() {
        let services = services();
        let groups = arrange(google(), &services, "");
        let all = choices(&groups, true);
        let names: Vec<_> = all.iter().map(|c| c.model).collect();
        // « aucun » en tête ; le refusé (mistral-large) sauté.
        assert_eq!(
            names,
            [
                "",
                "brise-1",
                "gemini-2.5-pro",
                "gemini-3.5-flash-lite",
                "gemma-4-31b-it",
                "ministral-3b-2512",
                "ministral-8b-2512",
                "ministral-14b-2512"
            ]
        );
        assert_eq!(all[7].service, Some("m1"));
        // Départ : le choix actuel (par un alias aussi), sinon le premier.
        let m1 = Some("m1".to_owned());
        assert_eq!(start(&all, "ministral-14b-latest", m1.as_ref(), false), 7);
        assert_eq!(start(&all, "gemini-2.5-pro", None, false), 2);
        // Même nom chez un autre fournisseur : pas le choix actuel.
        assert_eq!(start(&all, "gemini-2.5-pro", m1.as_ref(), false), 0);
        assert_eq!(start(&all, "", None, false), 0);
        assert_eq!(start(&all, "inconnu", None, true), 0);
        // Une recherche cache « aucun ».
        let found = choices(&arrange(google(), &services, "ministral"), false);
        assert_eq!(found[0].model, "ministral-3b-2512");
        // Butées, sans boucler ; liste raccourcie par la recherche.
        assert_eq!(step(0, 8, 3, 0), 3);
        assert_eq!(step(6, 8, 5, 0), 7);
        assert_eq!(step(1, 8, 0, 4), 0);
        assert_eq!(step(7, 3, 0, 0), 2);
        assert_eq!(step(0, 0, 1, 0), 0);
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
