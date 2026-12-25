//! Accueil du premier lancement (ni clé, ni modèle, ni service) : deux
//! chemins côte à côte. En ligne : la clé Google, et tout est prêt. Sur cet
//! ordinateur : les activités qui le peuvent y passent
//! ([`catalog::keep_local`]), l'assistant s'éteint (aucun modèle de texte ne
//! tourne ici), et leurs modèles se téléchargent. Rien ne démarre. L'accueil
//! ne revient plus une fois un choix fait ou « Passer ».

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use voxbridge_core::catalog::{self, Activity, Availability, NotLocal};
use voxbridge_core::config::HibikiWeights;

use super::VoxApp;
use super::chain::{card_trouble, fetch_row, stage_name};
use super::local_models::{Fetch, LocalModel};
use super::shell::Page;
use crate::i18n::{self, colon, tr};
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::settings::Live;
use crate::theme::{pal, regular, semibold};

/// Activités qui peuvent passer sur cet ordinateur, dans l'ordre de la barre.
const LOCAL: [Activity; 4] = [
    Activity::AppAudio,
    Activity::Conversation,
    Activity::Dictation,
    Activity::Reading,
];

/// Marge intérieure d'une carte.
const CARD_MARGIN: f32 = 22.0;
/// Sous chaque ligne d'une carte et sa note : serré, pour que la page tienne
/// dans la fenêtre par défaut (1180 × 800).
const ROW_GAP: f32 = 4.0;

/// Largeur à partir de laquelle les deux cartes tiennent côte à côte (une
/// petite fenêtre, barre repliée, en est là).
const SIDE_BY_SIDE: f32 = 720.0;

/// Hauteurs d'une carte, sans ses espaces d'alignement.
#[derive(Clone, Copy, Default, PartialEq)]
struct Heights {
    /// Jusqu'aux deux phrases d'introduction comprises.
    intro: f32,
    card: f32,
}

/// L'accueil se montre au lancement tant que rien n'est prêt : ni clé, ni
/// modèle sur cet ordinateur, ni service ajouté, et pas encore passé.
pub(super) fn should_welcome(welcomed: bool, key: bool, models: bool, services: bool) -> bool {
    !welcomed && !key && !models && !services
}

#[derive(Default)]
pub(super) struct WelcomeUi {
    /// Ce que ferait « sur cet ordinateur », pour la configuration `from`.
    plan: Option<LocalPlan>,
    /// Modèles lancés par « sur cet ordinateur » (leurs lignes restent,
    /// cochées une fois là).
    chosen: Option<Vec<LocalModel>>,
    /// Hauteurs de chaque carte (image précédente).
    heights: [Heights; 2],
    /// « Sur cet ordinateur » a éteint l'assistant faute de clé : une clé
    /// enregistrée ensuite le rallume (avant la fermeture : ce n'est pas
    /// gardé d'un lancement à l'autre).
    assistant_off: bool,
}

struct LocalPlan {
    from: Live,
    /// Ce qu'on savait de la machine ([`VoxApp::machine_facts`]).
    facts: (u64, u64),
    /// Une clé Gemini était là : l'assistant garde son modèle en ligne.
    key: bool,
    /// Les réglages une fois tout passé sur cet ordinateur.
    next: Live,
    /// Activités qui y passent, et leurs moteurs.
    local: Vec<(Activity, Vec<String>)>,
    /// Celles qui restent en ligne, et pourquoi (aucune raison : la
    /// configuration ne sait pas le dire).
    online: Vec<(Activity, Option<NotLocal>)>,
    /// Modèles à télécharger, sans doublon.
    models: Vec<LocalModel>,
}

fn activity_name(activity: Activity) -> (&'static str, &'static str) {
    match activity {
        Activity::MyVoice => (icons::MICROPHONE, Page::Voice.label()),
        Activity::AppAudio => (icons::HEADPHONES, Page::App.label()),
        Activity::Conversation => (icons::CHATS, Page::Conversation.label()),
        Activity::Dictation => (icons::KEYBOARD, Page::Dictation.label()),
        Activity::Reading => (icons::SPEAKER_HIGH, Page::Reading.label()),
    }
}

/// Pourquoi une activité reste en ligne, en mots simples ; `hibiki` : les
/// poids choisis, dont dépend la carte qu'il faut.
fn stays_online(why: Option<&NotLocal>, hibiki: HibikiWeights) -> String {
    let Some(why) = why else {
        return tr!("welcome_page.it_cant_move_to_this_computer").to_owned();
    };
    let stage = stage_name(why.slot);
    match &why.local {
        Some(Availability::Gpu) => {
            let engine = why.engine.as_ref();
            let reason = engine.and_then(|e| card_trouble(e, hibiki));
            format!("{stage}{}{}", colon(), reason.unwrap_or_default())
        }
        Some(Availability::Language) => tr!("welcome_page.these_languages_arent_available_on_this"),
        _ => tr!("welcome_page.no_engine_runs_on_this_computer"),
    }
}

impl VoxApp {
    /// « Sur cet ordinateur » essayé sur une copie de la configuration :
    /// chaque activité à son tour (comme les pages l'écriraient), puis
    /// l'assistant éteint s'il n'a pas de clé, puis les modèles qui
    /// manqueraient.
    fn local_plan(&mut self) -> LocalPlan {
        // Lus avant : une réponse arrivée pendant le calcul le fera refaire.
        let facts = self.machine_facts();
        let from = Live {
            cfg: self.cfg.clone(),
            chains: self.chains.clone(),
        };
        let mut chains = Vec::new();
        let mut online = Vec::new();
        for activity in LOCAL {
            match self.keep_local(activity) {
                Ok(chain) => match self.set_chain(activity, chain.clone()) {
                    Ok(()) => chains.push((activity, chain)),
                    Err(_) => online.push((activity, None)),
                },
                Err(why) => online.push((activity, Some(why))),
            }
        }
        let key = self.gemini_source().is_some();
        if !key {
            self.cfg.assistant.solicited = false;
            self.cfg.assistant.auto = false;
        }
        let app = self.cfg.subtitles.app.is_some();
        let mut models: Vec<LocalModel> = Vec::new();
        let mut local = Vec::new();
        for (activity, chain) in &chains {
            for m in self.models_missing(*activity) {
                if !models.contains(&m) {
                    models.push(m);
                }
            }
            let langs = catalog::langs(&self.cfg, *activity);
            let mut names: Vec<String> = Vec::new();
            for step in catalog::active(*activity, chain, &langs, app) {
                let name = self.pick_name(&step.pick);
                if !step.slot.is_assistant() && !names.contains(&name) {
                    names.push(name);
                }
            }
            local.push((*activity, names));
        }
        let next = Live {
            cfg: std::mem::replace(&mut self.cfg, from.cfg.clone()),
            chains: std::mem::replace(&mut self.chains, from.chains.clone()),
        };
        LocalPlan {
            from,
            facts,
            key,
            next,
            local,
            online,
            models,
        }
    }

    /// Quitte l'accueil vers `page` ; il ne reviendra plus.
    fn leave_welcome(&mut self, page: Page) {
        self.cfg.interface.welcomed = true;
        self.page = page;
    }

    /// Une clé Gemini est là : l'assistant éteint faute d'elle se rallume, à
    /// moins qu'un de ses modes n'ait été choisi depuis.
    pub(super) fn assistant_back_on(&mut self) {
        let a = &mut self.cfg.assistant;
        if std::mem::take(&mut self.welcome.assistant_off) && !a.solicited && !a.auto {
            let start = voxbridge_core::config::AssistantConfig::default();
            a.solicited = start.solicited;
            a.auto = start.auto;
        }
    }

    pub(super) fn welcome_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        let facts = self.machine_facts();
        if self.welcome.plan.as_ref().is_none_or(|plan| {
            plan.facts != facts
                || plan.from.cfg != self.cfg
                || plan.from.chains != self.chains
                || plan.key != self.gemini_source().is_some()
        }) {
            self.welcome.plan = Some(self.local_plan());
        }
        // Une clé enregistrée ici est un choix fait.
        if self.gemini_source().is_some() {
            self.cfg.interface.welcomed = true;
        }
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 140.0).max(300.0));
                ui.label(
                    RichText::new(tr!("welcome_page.welcome_to_voxbridge"))
                        .font(semibold(25.0))
                        .color(p.text),
                );
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(tr!("welcome_page.to_translate_subtitle_dictate_and_read"))
                            .font(regular(14.5))
                            .color(p.sub),
                    )
                    .wrap(),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let skip = kit::button(ui, "", tr!("welcome_page.skip"), Button::Quiet, true)
                    .on_hover_text(tr!("welcome_page.go_to_the_activities_each_one"));
                if skip.clicked() {
                    self.leave_welcome(Page::Voice);
                }
            });
        });
        ui.add_space(20.0);
        // Côte à côte, les deux cartes s'alignent sur la plus haute (mesurée à
        // l'image précédente) : leurs boutons sont à la même hauteur.
        let side_by_side = ui.available_width() >= SIDE_BY_SIDE;
        let heights = self.welcome.heights;
        // Fenêtre basse : le bouton suit l'introduction, qu'on égalise.
        let intro_pad = |i: usize| {
            if side_by_side && super::short_window(ctx) {
                heights[0].intro.max(heights[1].intro) - heights[i].intro
            } else {
                0.0
            }
        };
        let body = |i: usize| heights[i].card + intro_pad(i);
        let pad = |i: usize| Heights {
            intro: intro_pad(i),
            card: if side_by_side {
                (body(0).max(body(1)) - body(i)).max(0.0)
            } else {
                0.0
            },
        };
        let (pad_online, pad_local) = (pad(0), pad(1));
        let measured = if side_by_side {
            ui.columns_const(|[left, right]| {
                [
                    self.online_card(left, pad_online),
                    self.local_card(right, ctx, pad_local),
                ]
            })
        } else {
            let online = self.online_card(ui, Heights::default());
            ui.add_space(16.0);
            [online, self.local_card(ui, ctx, Heights::default())]
        };
        if measured
            .iter()
            .zip(heights)
            .any(|(a, b)| (a.card - b.card).abs() > 0.5 || (a.intro - b.intro).abs() > 0.5)
        {
            self.welcome.heights = measured;
            ctx.request_repaint();
        }
        ui.add_space(14.0);
        // Le bouton reste à côté de la phrase, qui passe à la ligne si la
        // langue est longue : la page tient ainsi dans la fenêtre par défaut.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let models = Page::Models.label();
            let room = ui.available_width()
                - kit::button_width(ui, icons::CUBE, models, Button::Quiet)
                - 10.0;
            ui.vertical(|ui| {
                ui.set_max_width(room);
                let text = tr!("welcome_page.another_service_openai_compatible_add_it");
                let text = RichText::new(text).font(regular(13.0)).color(p.sub);
                ui.add(egui::Label::new(text).wrap());
            });
            if kit::button(ui, icons::CUBE, models, Button::Quiet, true).clicked() {
                self.leave_welcome(Page::Models);
            }
        });
    }

    /// Une carte : pastille de l'icône teintée d'`accent`, titre et badge ;
    /// les deux phrases d'`intro`, `list`, puis `footer` (le bouton). Fenêtre
    /// basse : le bouton suit les phrases et le détail vient dessous, les
    /// deux choix se voient sans défiler. `pad` aligne les deux cartes ; rend
    /// les hauteurs sans lui.
    #[allow(clippy::too_many_arguments)]
    fn welcome_card(
        ui: &mut Ui,
        icon: &str,
        accent: egui::Color32,
        title: &str,
        badge: Badge,
        intro: [&str; 2],
        pad: Heights,
        list: impl FnOnce(&mut Ui),
        footer: impl FnOnce(&mut Ui),
    ) -> Heights {
        let p = pal();
        let short = super::short_window(ui.ctx());
        let mut intro_height = 0.0;
        let card = egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(CARD_MARGIN as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Les colonnes justifient leur texte : ici, à gauche.
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(10),
                            kit::mix(p.surface, accent, 0.16),
                        );
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            icon,
                            regular(21.0),
                            accent,
                        );
                        ui.add_space(6.0);
                        ui.label(RichText::new(title).font(semibold(18.0)).color(p.text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            badge.show(ui);
                        });
                    });
                    ui.add_space(14.0);
                    lead(ui, intro[0], intro[1]);
                    intro_height = ui.min_rect().height();
                    ui.add_space(pad.intro);
                    if short {
                        footer(ui);
                        ui.add_space(14.0);
                        list(ui);
                        ui.add_space(pad.card);
                    } else {
                        list(ui);
                        ui.add_space(pad.card);
                        ui.add_space(10.0);
                        footer(ui);
                    }
                });
            })
            .response
            .rect
            .height();
        Heights {
            intro: intro_height,
            card: card - pad.card - pad.intro,
        }
    }

    /// En ligne : chaque activité y marche ; la clé, puis « Commencer ».
    fn online_card(&mut self, ui: &mut Ui, pad: Heights) -> Heights {
        let p = pal();
        let badge = Badge::new(icons::CLOUD, "Google", p.cloud);
        let title = tr!("welcome_page.online_with_google");
        // Après « sur cet ordinateur » : ce qu'une clé ajoute.
        let here: Vec<Activity> = match (&self.welcome.chosen, &self.welcome.plan) {
            (Some(_), Some(plan)) => plan.local.iter().map(|(a, _)| *a).collect(),
            _ => Vec::new(),
        };
        let intro = [
            if here.is_empty() {
                tr!("welcome_page.the_most_accurate_in_our_tests")
            } else {
                tr!("welcome_page.a_key_adds_what_doesnt_run")
            },
            tr!("welcome_page.your_voice_and_your_texts_are"),
        ];
        let list = |ui: &mut Ui| {
            for activity in ROWS {
                let (icon, name) = row_name(activity);
                let end = if activity.is_some_and(|a| here.contains(&a)) {
                    let text = tr!("welcome_page.on_this_computer");
                    End::Text(text.into(), p.local)
                } else {
                    End::Check(p.cloud)
                };
                activity_row(ui, icon, name, end);
            }
        };
        let footer = |ui: &mut Ui| {
            if self.gemini_source().is_some() {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::CHECK_CIRCLE)
                            .font(regular(17.0))
                            .color(p.local),
                    );
                    ui.label(
                        RichText::new(if here.is_empty() {
                            tr!("welcome_page.key_saved_everything_is_ready")
                        } else {
                            tr!("welcome_page.key_saved_what_doesnt_run_here")
                        })
                        .font(regular(14.0))
                        .color(p.text),
                    );
                });
                ui.add_space(12.0);
                if kit::button(
                    ui,
                    icons::ARROW_RIGHT,
                    tr!("welcome_page.get_started"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    self.leave_welcome(Page::Voice);
                }
                return;
            }
            // La clé s'ajoute comme tout service : même fenêtre, même essai.
            if kit::button(
                ui,
                icons::KEY,
                super::declared::add_gemini_label(),
                Button::Primary,
                true,
            )
            .clicked()
            {
                self.open_add_gemini();
            }
        };
        Self::welcome_card(
            ui,
            icons::CLOUD,
            p.cloud,
            title,
            badge,
            intro,
            pad,
            list,
            footer,
        )
    }

    /// Sur cet ordinateur : ce qui y passe (et avec quoi), ce qui reste en
    /// ligne, les modèles à télécharger, puis le bouton.
    fn local_card(&mut self, ui: &mut Ui, ctx: &egui::Context, pad: Heights) -> Heights {
        let p = pal();
        let badge = Badge::new(icons::DESKTOP, tr!("welcome_page.local"), p.local);
        let title = tr!("welcome_page.on_this_computer_2");
        let Some(plan) = self.welcome.plan.take() else {
            return Heights::default();
        };
        let chosen = self.welcome.chosen.clone();
        let models = chosen.clone().unwrap_or_else(|| plan.models.clone());
        let states: Vec<(LocalModel, Fetch)> =
            models.iter().map(|&m| (m, self.fetch_state(m))).collect();
        let total: u64 = states.iter().map(|(_, f)| f.missing_bytes()).sum();
        let running = states.iter().any(|(_, f)| f.running());
        let left = states.iter().any(|(_, f)| f.startable());
        let mut go = false;
        let mut retry = false;
        let mut start: Option<Page> = None;
        let key = plan.key;
        // Hibiki n'est proposé que là où il tourne.
        let weights = self.cfg.hibiki.weights;
        let hibiki = crate::flows::hibiki_fits(weights).is_ok();
        let intro = if key {
            [
                tr!("welcome_page.what_can_runs_here_the_rest"),
                tr!("welcome_page.the_models_are_downloaded_only_once"),
            ]
        } else {
            [
                tr!("welcome_page.what_runs_here_stays_here"),
                tr!("welcome_page.the_models_are_downloaded_only_once_2"),
            ]
        };
        let list = |ui: &mut Ui| {
            let (online, online_color) = if key {
                (tr!("welcome_page.with_your_key"), p.cloud)
            } else {
                (tr!("welcome_page.needs_a_key"), p.faint)
            };
            for activity in ROWS {
                let (icon, name) = row_name(activity);
                let local = activity.and_then(|a| plan.local.iter().find(|(l, _)| *l == a));
                let stuck = activity.and_then(|a| plan.online.iter().find(|(o, _)| *o == a));
                match (activity, local, stuck) {
                    (_, Some((_, names)), _) => {
                        activity_row(
                            ui,
                            icon,
                            name,
                            End::Text(names.join(tr!("common.list_comma")), p.sub),
                        );
                    }
                    (Some(Activity::MyVoice), ..) => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                        if !key && hibiki {
                            note(
                                ui,
                                tr!("welcome_page.here_hibiki_only_translates_from_french"),
                            );
                        }
                    }
                    (Some(_), None, why) => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                        note(
                            ui,
                            &stays_online(why.and_then(|(_, w)| w.as_ref()), weights),
                        );
                    }
                    // L'assistant : aucun modèle de texte ne tourne ici.
                    (None, ..) if key => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                    }
                    (None, ..) => {
                        let off = tr!("welcome_page.off");
                        activity_row(ui, icon, name, End::Text(off.into(), p.faint));
                        note(ui, tr!("welcome_page.it_needs_an_online_text_model"));
                    }
                }
            }
            if !states.is_empty() {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("welcome_page.to_download"))
                            .font(semibold(13.5))
                            .color(p.text),
                    );
                    if total > 0 {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(i18n::size(total))
                                    .font(regular(12.8))
                                    .color(p.sub),
                            );
                        });
                    }
                });
                ui.add_space(4.0);
                for (i, (model, fetch)) in states.iter().enumerate() {
                    if i > 0 {
                        kit::divider(ui);
                    }
                    ui.add_space(5.0);
                    fetch_row(ui, *model, fetch, 0.0);
                    ui.add_space(5.0);
                }
            }
        };
        let footer = |ui: &mut Ui| {
            if chosen.is_none() {
                let label = if total > 0 {
                    format!("{} · {}", tr!("common.download_all"), i18n::size(total))
                } else {
                    tr!("welcome_page.choose_this_computer").to_owned()
                };
                go = kit::button(
                    ui,
                    icons::DOWNLOAD_SIMPLE,
                    &label,
                    Button::Primary,
                    !plan.local.is_empty(),
                )
                .clicked();
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if kit::button(
                    ui,
                    icons::ARROW_RIGHT,
                    tr!("welcome_page.get_started"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    start = Some(
                        plan.local
                            .first()
                            .map_or(Page::Voice, |(a, _)| Page::of(*a)),
                    );
                }
                if !running && left {
                    retry = kit::button(
                        ui,
                        icons::ARROWS_CLOCKWISE,
                        tr!("common.try_again"),
                        Button::Quiet,
                        true,
                    )
                    .clicked();
                }
            });
            if running {
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(tr!(
                            "welcome_page.downloads_continue_while_you_browse_voxbridge"
                        ))
                        .font(regular(12.5))
                        .color(p.sub),
                    )
                    .wrap(),
                );
            }
        };
        let height = Self::welcome_card(
            ui,
            icons::DESKTOP,
            p.local,
            title,
            badge,
            intro,
            pad,
            list,
            footer,
        );
        if go {
            // Les chaînes passent ici, l'assistant s'éteint ; rien ne démarre.
            self.cfg = plan.next.cfg.clone();
            self.chains = plan.next.chains.clone();
            self.cfg.interface.welcomed = true;
            self.welcome.chosen = Some(plan.models.clone());
            self.welcome.assistant_off = !plan.key;
        }
        self.welcome.plan = Some(plan);
        if go || retry {
            self.start_downloads(states.iter().map(|(m, _)| *m), ctx);
        }
        if let Some(page) = start {
            self.leave_welcome(page);
        }
        height
    }
}

/// Lignes des deux cartes, dans l'ordre de la barre ; aucune : l'assistant.
const ROWS: [Option<Activity>; 6] = [
    Some(Activity::MyVoice),
    Some(Activity::AppAudio),
    Some(Activity::Conversation),
    Some(Activity::Dictation),
    Some(Activity::Reading),
    None,
];

fn row_name(activity: Option<Activity>) -> (&'static str, &'static str) {
    match activity {
        Some(a) => activity_name(a),
        None => (icons::LIGHTBULB, tr!("common.assistant")),
    }
}

/// Fin d'une ligne d'activité : une coche, ou un texte.
enum End {
    Check(egui::Color32),
    Text(String, egui::Color32),
}

/// Les deux phrases du haut d'une carte : ce qu'elle promet, puis ce
/// qu'elle coûte.
fn lead(ui: &mut Ui, first: &str, second: &str) {
    let p = pal();
    for (text, color) in [(first, p.text), (second, p.sub)] {
        ui.add(egui::Label::new(RichText::new(text).font(regular(13.5)).color(color)).wrap());
        ui.add_space(4.0);
    }
    ui.add_space(10.0);
}

fn activity_row(ui: &mut Ui, icon: &str, name: &str, end: End) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(icon).font(regular(16.0)).color(p.sub));
        ui.label(RichText::new(name).font(regular(14.0)).color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| match end {
            End::Check(color) => {
                ui.label(RichText::new(icons::CHECK).font(regular(15.0)).color(color));
            }
            End::Text(text, color) => {
                ui.label(RichText::new(text).font(regular(13.0)).color(color));
            }
        });
    });
    ui.add_space(ROW_GAP);
}

/// Pourquoi, sous la ligne d'une activité.
fn note(ui: &mut Ui, text: &str) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        ui.add(egui::Label::new(RichText::new(text).font(regular(12.5)).color(p.faint)).wrap());
    });
    ui.add_space(ROW_GAP);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_welcome_shows_only_while_nothing_is_ready() {
        assert!(should_welcome(false, false, false, false));
        // Une clé, un modèle, un service, ou l'accueil déjà passé : non.
        assert!(!should_welcome(false, true, false, false));
        assert!(!should_welcome(false, false, true, false));
        assert!(!should_welcome(false, false, false, true));
        assert!(!should_welcome(true, false, false, false));
    }
}
