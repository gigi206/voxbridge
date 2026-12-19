//! Accueil du premier lancement (ni clé, ni modèle, ni service) : deux
//! chemins côte à côte. En ligne : la clé Google, et tout est prêt. Sur cet
//! ordinateur : les activités qui le peuvent y passent
//! ([`catalog::keep_local`]), l'assistant s'éteint (aucun modèle de texte ne
//! tourne ici), et leurs modèles se téléchargent. Rien ne démarre. L'accueil
//! ne revient plus une fois un choix fait ou « Passer ».

use eframe::egui::{self, Align, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use voxbridge_core::catalog::{self, Activity, Availability, NotLocal};

use super::VoxApp;
use super::chain::{fetch_row, stage_name};
use super::local_models::{Fetch, LocalModel};
use super::shell::Page;
use crate::i18n::{self, tr};
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::settings::Live;
use crate::theme::{pal, regular, semibold};

/// Où se crée une clé Gemini (vérifié le 2026-12-19 dans la documentation
/// de Google, lien « Get API key »).
const KEY_PAGE: &str = "https://aistudio.google.com/apikey";

/// Activités qui peuvent passer sur cet ordinateur, dans l'ordre de la barre.
const LOCAL: [Activity; 4] = [
    Activity::AppAudio,
    Activity::Conversation,
    Activity::Dictation,
    Activity::Reading,
];

/// Marge intérieure d'une carte.
const CARD_MARGIN: f32 = 22.0;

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
    /// Hauteur de chaque carte sans son espace vide (image précédente).
    naturals: [f32; 2],
    /// Le navigateur n'a pas pu s'ouvrir.
    link_error: Option<String>,
    /// « Sur cet ordinateur » a éteint l'assistant faute de clé : une clé
    /// enregistrée ensuite le rallume.
    assistant_off: bool,
}

struct LocalPlan {
    from: Live,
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

fn activity_page(activity: Activity) -> Page {
    match activity {
        Activity::MyVoice => Page::Voice,
        Activity::AppAudio => Page::App,
        Activity::Conversation => Page::Conversation,
        Activity::Dictation => Page::Dictation,
        Activity::Reading => Page::Reading,
    }
}

/// Pourquoi une activité reste en ligne, en mots simples.
fn stays_online(why: Option<&NotLocal>) -> String {
    let Some(why) = why else {
        return tr(
            "Elle ne peut pas passer sur cet ordinateur telle qu'elle est réglée.",
            "It can't move to this computer as it is set up.",
            "按当前设置无法改为在本机运行。",
        )
        .to_owned();
    };
    let stage = stage_name(why.slot);
    match &why.local {
        Some(Availability::Gpu) => tr(
            format!("{stage} : il faudrait une carte graphique plus grande sur cet ordinateur."),
            format!("{stage}: this computer would need a bigger graphics card."),
            format!("{stage}：本机需要更大的显卡。"),
        ),
        Some(Availability::Language) => tr(
            format!("{stage} : pas ces langues sur cet ordinateur."),
            format!("{stage}: these languages aren't available on this computer."),
            format!("{stage}：本机不支持这些语言。"),
        ),
        _ => tr(
            format!("{stage} : aucun moteur ne tourne sur cet ordinateur pour cela."),
            format!("{stage}: no engine runs on this computer for it."),
            format!("{stage}：本机没有可用的引擎。"),
        ),
    }
}

/// Peut se lancer d'ici (taille connue, rien ne l'en empêche).
fn startable(fetch: &Fetch) -> bool {
    matches!(
        fetch,
        Fetch::Absent {
            blocked: None,
            busy: false,
            size: Some(_),
            ..
        }
    )
}

impl VoxApp {
    /// « Sur cet ordinateur » essayé sur une copie de la configuration :
    /// chaque activité à son tour (comme les pages l'écriraient), puis
    /// l'assistant éteint s'il n'a pas de clé, puis les modèles qui
    /// manqueraient.
    fn local_plan(&mut self) -> LocalPlan {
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
        let key = self.key.is_some();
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

    pub(super) fn welcome_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        if self.welcome.plan.as_ref().is_none_or(|plan| {
            plan.from.cfg != self.cfg
                || plan.from.chains != self.chains
                || plan.key != self.key.is_some()
        }) {
            self.welcome.plan = Some(self.local_plan());
        }
        // Une clé enregistrée ici est un choix fait ; elle rallume
        // l'assistant que « sur cet ordinateur » avait éteint faute d'elle.
        if self.key.is_some() {
            self.cfg.interface.welcomed = true;
            if std::mem::take(&mut self.welcome.assistant_off) {
                let start = voxbridge_core::config::AssistantConfig::default();
                self.cfg.assistant.solicited = start.solicited;
                self.cfg.assistant.auto = start.auto;
            }
        }
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_max_width((ui.available_width() - 140.0).max(300.0));
                ui.label(
                    RichText::new(tr(
                        "Bienvenue dans voxbridge",
                        "Welcome to voxbridge",
                        "欢迎使用 voxbridge",
                    ))
                    .font(semibold(25.0))
                    .color(p.text),
                );
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(tr(
                            "Pour traduire, sous-titrer, dicter et lire à voix haute, voxbridge s'appuie sur des modèles : en ligne chez Google, ou sur cet ordinateur. Par où commencer ?",
                            "To translate, subtitle, dictate and read aloud, voxbridge relies on models: online at Google, or on this computer. Where would you like to start?",
                            "翻译、字幕、听写和朗读都依靠模型：可以在线使用 Google，也可以在本机运行。从哪里开始？",
                        ))
                        .font(regular(14.5))
                        .color(p.sub),
                    )
                    .wrap(),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let skip = kit::button(ui, "", tr("Passer", "Skip", "跳过"), Button::Quiet, true)
                    .on_hover_text(tr(
                        "Aller aux activités : chacune dit ce qui lui manque, et tout se règle aussi dans « Modèles et services ».",
                        "Go to the activities: each one says what it lacks, and everything can also be set in “Models and services”.",
                        "前往各项功能：每项都会说明缺少什么，也可以在“模型与服务”中设置。",
                    ));
                if skip.clicked() {
                    self.leave_welcome(Page::Voice);
                }
            });
        });
        ui.add_space(26.0);
        // Côte à côte, les deux cartes prennent la hauteur de la plus haute
        // (mesurée à l'image précédente) : leurs boutons s'alignent en bas.
        let side_by_side = ui.available_width() >= 820.0;
        let naturals = self.welcome.naturals;
        let tallest = naturals[0].max(naturals[1]);
        let filler = |i: usize| {
            if side_by_side {
                (tallest - naturals[i]).max(0.0)
            } else {
                0.0
            }
        };
        let (fill_online, fill_local) = (filler(0), filler(1));
        let measured = if side_by_side {
            ui.columns_const(|[left, right]| {
                [
                    self.online_card(left, ctx, fill_online),
                    self.local_card(right, ctx, fill_local),
                ]
            })
        } else {
            let online = self.online_card(ui, ctx, 0.0);
            ui.add_space(16.0);
            [online, self.local_card(ui, ctx, 0.0)]
        };
        if measured
            .iter()
            .zip(naturals)
            .any(|(a, b)| (a - b).abs() > 0.5)
        {
            self.welcome.naturals = measured;
            ctx.request_repaint();
        }
        ui.add_space(22.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(
                RichText::new(tr(
                    "Un autre service, compatible OpenAI ? Il s'ajoute dans « Modèles et services ». Tout se change ensuite, activité par activité.",
                    "Another service, OpenAI-compatible? Add it in “Models and services”. Everything can be changed later, activity by activity.",
                    "其他兼容 OpenAI 的服务？可在“模型与服务”中添加。之后各项功能都可以单独更改。",
                ))
                .font(regular(13.0))
                .color(p.sub),
            );
            if kit::button(
                ui,
                icons::CUBE,
                Page::Models.label(),
                Button::Quiet,
                true,
            )
            .clicked()
            {
                self.leave_welcome(Page::Models);
            }
        });
    }

    /// Une carte : pastille de l'icône teintée d'`accent`, titre et
    /// badge ; `body`, puis `filler` points vides, puis `footer` (le
    /// bouton). Rend sa hauteur sans `filler`.
    #[allow(clippy::too_many_arguments)]
    fn welcome_card(
        ui: &mut Ui,
        icon: &str,
        accent: egui::Color32,
        title: &str,
        badge: Badge,
        filler: f32,
        body: impl FnOnce(&mut Ui),
        footer: impl FnOnce(&mut Ui),
    ) -> f32 {
        let p = pal();
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(CARD_MARGIN as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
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
                body(ui);
                ui.add_space(filler);
                footer(ui);
            })
            .response
            .rect
            .height()
            - filler
    }

    /// En ligne : chaque activité y marche ; la clé, puis « Commencer ».
    fn online_card(&mut self, ui: &mut Ui, ctx: &egui::Context, filler: f32) -> f32 {
        let p = pal();
        let badge = Badge::new(icons::CLOUD, "Google", p.cloud);
        let title = tr(
            "En ligne, avec Google",
            "Online, with Google",
            "在线，使用 Google",
        );
        // Après « sur cet ordinateur » : ce qu'une clé ajoute.
        let here: Vec<Activity> = match (&self.welcome.chosen, &self.welcome.plan) {
            (Some(_), Some(plan)) => plan.local.iter().map(|(a, _)| *a).collect(),
            _ => Vec::new(),
        };
        let body = |ui: &mut Ui| {
            lead(
                ui,
                if here.is_empty() {
                    tr(
                        "Le plus juste aux essais. Tout marche dès la clé enregistrée.",
                        "The most accurate in our tests. Everything works once the key is saved.",
                        "测试中最准确。保存密钥后即可使用全部功能。",
                    )
                } else {
                    tr(
                        "Une clé ajoute ce qui ne tourne pas sur cet ordinateur.",
                        "A key adds what doesn't run on this computer.",
                        "密钥可补上本机无法运行的功能。",
                    )
                },
                tr(
                    "Votre voix et vos textes partent chez Google pour y être traités.",
                    "Your voice and your texts are sent to Google to be processed.",
                    "您的语音和文字会发送到 Google 处理。",
                ),
            );
            for activity in ROWS {
                let (icon, name) = row_name(activity);
                let end = if activity.is_some_and(|a| here.contains(&a)) {
                    let text = tr("sur cet ordinateur", "on this computer", "在本机");
                    End::Text(text.into(), p.local)
                } else {
                    End::Check(p.cloud)
                };
                activity_row(ui, icon, name, end);
            }
        };
        let footer = |ui: &mut Ui| {
            if self.key.is_some() {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::CHECK_CIRCLE)
                            .font(regular(17.0))
                            .color(p.local),
                    );
                    ui.label(
                        RichText::new(if here.is_empty() {
                            tr(
                                "Clé enregistrée : tout est prêt.",
                                "Key saved: everything is ready.",
                                "密钥已保存：一切就绪。",
                            )
                        } else {
                            tr(
                                "Clé enregistrée : ce qui ne tourne pas ici passe par elle.",
                                "Key saved: what doesn't run here goes through it.",
                                "密钥已保存：本机无法运行的功能将通过它运行。",
                            )
                        })
                        .font(regular(14.0))
                        .color(p.text),
                    );
                });
                ui.add_space(12.0);
                if kit::button(
                    ui,
                    icons::ARROW_RIGHT,
                    tr("Commencer", "Get started", "开始使用"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    self.leave_welcome(Page::Voice);
                }
                return;
            }
            ui.label(
                RichText::new(tr("Clé Gemini", "Gemini key", "Gemini 密钥"))
                    .font(semibold(13.5))
                    .color(p.text),
            );
            ui.add_space(6.0);
            // Sans curseur posé d'office : il ferait défiler une petite
            // fenêtre jusqu'au champ, loin du titre.
            self.key_form(ui, ctx, false);
            self.key_feedback(ui);
            ui.add_space(10.0);
            let link = ui
                .add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{}  {}",
                            tr(
                                "Pas encore de clé ? En créer une sur Google AI Studio",
                                "No key yet? Create one on Google AI Studio",
                                "还没有密钥？在 Google AI Studio 创建一个",
                            ),
                            icons::ARROW_SQUARE_OUT
                        ))
                        .font(regular(13.0))
                        .color(p.cloud),
                    )
                    .sense(Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(KEY_PAGE);
            if link.clicked() {
                self.welcome.link_error = std::process::Command::new("xdg-open")
                    .arg(KEY_PAGE)
                    .spawn()
                    .err()
                    .map(|e| format!("xdg-open{}{e} ({KEY_PAGE})", crate::i18n::colon()));
            }
            if let Some(e) = &self.welcome.link_error {
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(e).font(regular(12.5)).color(p.warn)).wrap());
            }
        };
        Self::welcome_card(
            ui,
            icons::CLOUD,
            p.cloud,
            title,
            badge,
            filler,
            body,
            footer,
        )
    }

    /// Sur cet ordinateur : ce qui y passe (et avec quoi), ce qui reste en
    /// ligne, les modèles à télécharger, puis le bouton.
    fn local_card(&mut self, ui: &mut Ui, ctx: &egui::Context, filler: f32) -> f32 {
        let p = pal();
        let badge = Badge::new(icons::DESKTOP, tr("Local", "Local", "本机"), p.local);
        let title = tr("Sur cet ordinateur", "On this computer", "在本机");
        let Some(plan) = self.welcome.plan.take() else {
            return 0.0;
        };
        let chosen = self.welcome.chosen.clone();
        let models = chosen.clone().unwrap_or_else(|| plan.models.clone());
        let states: Vec<(LocalModel, Fetch)> =
            models.iter().map(|&m| (m, self.fetch_state(m))).collect();
        let total: u64 = states
            .iter()
            .filter_map(|(_, f)| match f {
                Fetch::Absent {
                    size: Some(s),
                    blocked: None,
                    ..
                } => Some(*s),
                _ => None,
            })
            .sum();
        let running = states
            .iter()
            .any(|(_, f)| matches!(f, Fetch::Running { .. }));
        let left = states.iter().any(|(_, f)| startable(f));
        let mut go = false;
        let mut retry = false;
        let mut start: Option<Page> = None;
        let key = plan.key;
        let body = |ui: &mut Ui| {
            if key {
                lead(
                    ui,
                    tr(
                        "Ce qui le peut tourne ici ; le reste passe par votre clé.",
                        "What can runs here; the rest goes through your key.",
                        "能在本机运行的功能在本机运行，其余通过您的密钥。",
                    ),
                    tr(
                        "Les modèles se téléchargent une seule fois.",
                        "The models are downloaded only once.",
                        "模型只需下载一次。",
                    ),
                );
            } else {
                lead(
                    ui,
                    tr(
                        "Rien ne quitte cet ordinateur.",
                        "Nothing leaves this computer.",
                        "所有内容都留在本机。",
                    ),
                    tr(
                        "Les modèles se téléchargent une seule fois. Ce qui ne tourne pas ici reste en ligne.",
                        "The models are downloaded only once. What can't run here stays online.",
                        "模型只需下载一次。无法在本机运行的功能保持在线。",
                    ),
                );
            }
            let (online, online_color) = if key {
                (
                    tr("avec votre clé", "with your key", "使用您的密钥"),
                    p.cloud,
                )
            } else {
                (tr("reste en ligne", "stays online", "保持在线"), p.faint)
            };
            for activity in ROWS {
                let (icon, name) = row_name(activity);
                let local = activity.and_then(|a| plan.local.iter().find(|(l, _)| *l == a));
                let stuck = activity.and_then(|a| plan.online.iter().find(|(o, _)| *o == a));
                match (activity, local, stuck) {
                    (_, Some((_, names)), _) => {
                        activity_row(ui, icon, name, End::Text(names.join(", "), p.sub));
                    }
                    (Some(Activity::MyVoice), ..) if key => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                    }
                    (Some(Activity::MyVoice), ..) => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                        note(
                            ui,
                            tr(
                                "Ici, Hibiki ne traduit que du français vers l'anglais : il se choisit dans sa page.",
                                "Here, Hibiki only translates from French into English: pick it in its page.",
                                "在本机，Hibiki 只能从法语译成英语：可在其页面中选择。",
                            ),
                        );
                    }
                    (Some(_), None, why) => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                        note(ui, &stays_online(why.and_then(|(_, w)| w.as_ref())));
                    }
                    // L'assistant : aucun modèle de texte ne tourne ici.
                    (None, ..) if key => {
                        activity_row(ui, icon, name, End::Text(online.into(), online_color));
                    }
                    (None, ..) => {
                        let off = tr("éteint", "off", "关闭");
                        activity_row(ui, icon, name, End::Text(off.into(), p.faint));
                        note(
                            ui,
                            tr(
                                "Il lui faut un modèle de texte en ligne, comme au résumé, qui ne se fait qu'à votre demande.",
                                "It needs an online text model, as does the summary, which only runs when you ask.",
                                "它需要在线文本模型，摘要也一样（仅在您请求时生成）。",
                            ),
                        );
                    }
                }
            }
            if !states.is_empty() {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr("À télécharger", "To download", "需下载"))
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
            ui.add_space(14.0);
            if chosen.is_none() {
                let label = if total > 0 {
                    format!(
                        "{} · {}",
                        tr("Tout télécharger", "Download all", "全部下载"),
                        i18n::size(total)
                    )
                } else {
                    tr("Choisir cet ordinateur", "Choose this computer", "选择本机").to_owned()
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
                    tr("Commencer", "Get started", "开始使用"),
                    Button::Primary,
                    true,
                )
                .clicked()
                {
                    start = Some(
                        plan.local
                            .first()
                            .map_or(Page::Voice, |(a, _)| activity_page(*a)),
                    );
                }
                if !running && left {
                    retry = kit::button(
                        ui,
                        icons::ARROWS_CLOCKWISE,
                        tr("Réessayer", "Try again", "重试"),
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
                        RichText::new(tr(
                            "Les téléchargements continuent pendant que vous parcourez voxbridge.",
                            "Downloads continue while you browse voxbridge.",
                            "浏览 voxbridge 时下载会继续进行。",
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
            filler,
            body,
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
            for (m, _) in &states {
                // Deux voix d'une même langue Pocket : une à la fois.
                if startable(&self.fetch_state(*m)) {
                    self.start_local_download(*m, ctx);
                }
            }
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
        None => (icons::LIGHTBULB, tr("Assistant", "Assistant", "助手")),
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
    ui.add_space(6.0);
}

/// Pourquoi, sous la ligne d'une activité.
fn note(ui: &mut Ui, text: &str) {
    let p = pal();
    ui.horizontal(|ui| {
        ui.add_space(24.0);
        ui.add(egui::Label::new(RichText::new(text).font(regular(12.5)).color(p.faint)).wrap());
    });
    ui.add_space(6.0);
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
