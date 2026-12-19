//! Page « Modèles et services » : ce qui fait tourner voxbridge. En ligne,
//! Gemini (la clé, ses modèles) et les services ajoutés ; sur cet
//! ordinateur, les modèles rangés par rôle, à télécharger ou supprimer.

use eframe::egui::{self, Align, Layout, Margin, RichText, Ui, vec2};
use voxbridge_core::config::{HibikiWeights, LocalVoice};
use voxbridge_core::usages::{self, Sink, Usage};
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::local_models::{Fetch, LocalModel};
use super::models::ago;
use super::shell::Page;
use super::{KeyCheck, VoxApp};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::secrets::{self, KeySource};
use crate::theme::{pal, regular, semibold};

/// Ce que fait un modèle de cet ordinateur.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Listen,
    Translate,
    Voice,
    Assistant,
    Shared,
}

const ROLES: [Role; 5] = [
    Role::Listen,
    Role::Translate,
    Role::Voice,
    Role::Assistant,
    Role::Shared,
];

/// Langues de Pocket autres que le français (repliées sous sa ligne).
const POCKET_OTHERS: [Language; 6] = [
    Language::English,
    Language::German,
    Language::Spanish,
    Language::Italian,
    Language::Portuguese,
    Language::Dutch,
];

impl Role {
    fn title(self) -> &'static str {
        match self {
            Role::Listen => tr("Écoute", "Listening", "语音识别"),
            Role::Translate => tr("Traduction", "Translation", "翻译"),
            Role::Voice => tr("Voix", "Voices", "语音"),
            Role::Assistant => tr("Assistant", "Assistant", "助手"),
            Role::Shared => tr("En commun", "Shared", "共用"),
        }
    }

    fn sub(self) -> &'static str {
        match self {
            Role::Listen => tr(
                "La parole devient du texte.",
                "Speech becomes text.",
                "把语音变成文字。",
            ),
            Role::Translate => tr(
                "Un texte ou une voix passe dans une autre langue.",
                "A text or a voice goes into another language.",
                "把文字或声音译成另一种语言。",
            ),
            Role::Voice => tr(
                "Le texte est lu à voix haute.",
                "Text is read aloud.",
                "朗读文字。",
            ),
            Role::Assistant => tr(
                "Ce qui aide l'assistant de la conversation.",
                "What helps the conversation assistant.",
                "协助对话助手。",
            ),
            Role::Shared => tr(
                "Ce dont plusieurs modèles ont besoin.",
                "What several models need.",
                "多个模型都需要的组件。",
            ),
        }
    }

    /// Ses modèles, dans l'ordre de la page (Pocket : le français seul, les
    /// autres langues se déplient sous lui).
    fn models(self) -> &'static [LocalModel] {
        match self {
            Role::Listen => &[
                LocalModel::Asr(AsrModel::Nemotron),
                LocalModel::Asr(AsrModel::Cohere),
                LocalModel::Asr(AsrModel::CohereNano),
                LocalModel::Asr(AsrModel::Silero),
                LocalModel::Asr(AsrModel::Speakers),
                LocalModel::Asr(AsrModel::Diarizer),
            ],
            Role::Translate => &[
                LocalModel::HyMt3,
                LocalModel::Hibiki(HibikiWeights::Q8),
                LocalModel::Hibiki(HibikiWeights::Q6k),
            ],
            Role::Voice => &[
                LocalModel::Voice(LocalVoice::Pocket),
                LocalModel::Voice(LocalVoice::Siwis),
            ],
            Role::Assistant => &[LocalModel::D3Mini],
            Role::Shared => &[LocalModel::LlamaCpp],
        }
    }
}

/// Ce que fait le modèle, en quelques mots (des comparaisons, pas de
/// chiffres propres à cet ordinateur).
fn about(model: LocalModel) -> &'static str {
    match model {
        LocalModel::Asr(AsrModel::Nemotron) => tr(
            "Le plus rapide : le texte arrive presque aussitôt.",
            "The fastest: the text comes almost at once.",
            "最快：文字几乎立即出现。",
        ),
        LocalModel::Asr(AsrModel::Cohere) => tr(
            "Plus juste, un peu plus lent ; plus de mémoire.",
            "More accurate, a little slower; more memory.",
            "更准确，稍慢；占用更多内存。",
        ),
        LocalModel::Asr(AsrModel::CohereNano) => tr(
            "Plus léger que Cohere Transcribe : le brouillon en direct des sous-titres.",
            "Lighter than Cohere Transcribe: the live draft of the subtitles.",
            "比 Cohere Transcribe 更轻：用于字幕的实时草稿。",
        ),
        LocalModel::Asr(AsrModel::Silero) => tr(
            "Repère quand quelqu'un parle ; les autres modèles d'écoute s'en servent.",
            "Spots when someone speaks; the other listening models use it.",
            "检测何时有人说话；其他识别模型会用到它。",
        ),
        LocalModel::Asr(AsrModel::Speakers) => tr(
            "Distingue les interlocuteurs, légère : une voix par phrase.",
            "Tells speakers apart, light: one voice per sentence.",
            "区分说话人（轻量）：每句一个声音。",
        ),
        LocalModel::Asr(AsrModel::Diarizer) => tr(
            "Distingue les interlocuteurs, précise : voix suivies en continu.",
            "Tells speakers apart, precise: voices followed continuously.",
            "区分说话人（精确）：持续跟踪声音。",
        ),
        LocalModel::HyMt3 => tr(
            "Traduit les sous-titres sur cet ordinateur, sur la carte graphique.",
            "Translates subtitles on this computer, on the graphics card.",
            "在本机显卡上翻译字幕。",
        ),
        LocalModel::Hibiki(HibikiWeights::Q8) => tr(
            "Traduit votre voix sur cet ordinateur, du français vers l'anglais ; la plus grande version.",
            "Translates your voice on this computer, from French to English; the larger version.",
            "在本机把您的声音从法语译成英语；较大的版本。",
        ),
        LocalModel::Hibiki(HibikiWeights::Q6k) => tr(
            "La même, plus petite : moins de mémoire sur la carte graphique.",
            "The same, smaller: less memory on the graphics card.",
            "同上，较小：占用更少显存。",
        ),
        LocalModel::Voice(LocalVoice::Pocket) => tr(
            "Voix naturelle, sans limite ; les autres langues se téléchargent à part.",
            "Natural voice, no limit; the other languages download separately.",
            "自然语音，无次数限制；其他语言需单独下载。",
        ),
        LocalModel::Voice(LocalVoice::Siwis) => tr(
            "Français seulement ; plus légère, plus mécanique.",
            "French only; lighter, more mechanical.",
            "仅限法语；更轻，更机械。",
        ),
        LocalModel::D3Mini => tr(
            "Trie les répliques pour l'assistant, sur cet ordinateur.",
            "Sorts the lines for the assistant, on this computer.",
            "在本机为助手筛选语句。",
        ),
        LocalModel::LlamaCpp => tr(
            "Fait tourner Hy-MT3 et d3-mini.",
            "Runs Hy-MT3 and d3-mini.",
            "运行 Hy-MT3 和 d3-mini。",
        ),
        LocalModel::PocketLanguage(_) | LocalModel::PocketVoice(..) => "",
    }
}

/// Nom sur la page : sans le rôle que le groupe dit déjà (« Nemotron » sous
/// « Écoute » plutôt que « Écoute Nemotron »).
fn name(model: LocalModel) -> String {
    match model {
        LocalModel::Asr(AsrModel::Nemotron) => "Nemotron".to_owned(),
        LocalModel::Asr(AsrModel::Cohere) => "Cohere Transcribe".to_owned(),
        LocalModel::Asr(AsrModel::CohereNano) => "Cohere Transcribe Nano".to_owned(),
        LocalModel::HyMt3 => "Hy-MT3".to_owned(),
        LocalModel::D3Mini => "d3-mini".to_owned(),
        LocalModel::Voice(LocalVoice::Siwis) => "siwis".to_owned(),
        LocalModel::Voice(LocalVoice::Pocket) => {
            tr("Pocket, français", "Pocket, French", "Pocket，法语").to_owned()
        }
        LocalModel::PocketLanguage(l) => pocket_language(l).to_owned(),
        _ => model.title(),
    }
}

/// Une langue de Pocket, en titre de ligne.
fn pocket_language(l: Language) -> &'static str {
    match l {
        Language::English => tr("Anglais", "English", "英语"),
        Language::French => tr("Français", "French", "法语"),
        Language::German => tr("Allemand", "German", "德语"),
        Language::Spanish => tr("Espagnol", "Spanish", "西班牙语"),
        Language::Italian => tr("Italien", "Italian", "意大利语"),
        Language::Portuguese => tr("Portugais", "Portuguese", "葡萄牙语"),
        Language::Dutch => tr("Néerlandais", "Dutch", "荷兰语"),
    }
}

/// Page de l'usage `name` (nom de [`usages`]).
fn usage_page(name: &str) -> Option<Page> {
    Some(match name {
        usages::OUTGOING => Page::Voice,
        usages::INCOMING => Page::App,
        usages::DICTATION | usages::DICTATION_FIX => Page::Dictation,
        usages::READING => Page::Reading,
        usages::SUBTITLES
        | usages::SUBTITLES_TRANSLATED
        | usages::SPEAKERS
        | usages::RECAP
        | usages::ASSISTANT_TEXT
        | usages::ASSISTANT_CARDS
        | usages::ASSISTANT_ASK
        | usages::ASSISTANT_TRIAGE => Page::Conversation,
        _ => return None,
    })
}

/// Nom d'un usage de [`usages`] dans la langue de l'interface.
pub(super) fn usage_title(name: &str) -> &str {
    match name {
        usages::OUTGOING => tr(
            "Traduction de ma voix",
            "My voice translated",
            "翻译我的声音",
        ),
        usages::INCOMING => tr(
            "Traduction d'une appli",
            "An app translated",
            "翻译应用声音",
        ),
        usages::DICTATION => tr("Dictée", "Dictation", "听写"),
        usages::DICTATION_FIX => tr(
            "Correction de la dictée",
            "Dictation correction",
            "听写校正",
        ),
        usages::READING => tr("Lecture à voix haute", "Read aloud", "朗读"),
        usages::SUBTITLES => tr("Sous-titres", "Subtitles", "字幕"),
        usages::SUBTITLES_TRANSLATED => {
            tr("Sous-titres traduits", "Translated subtitles", "翻译字幕")
        }
        usages::SPEAKERS => tr("Interlocuteurs", "Speakers", "说话人"),
        usages::RECAP => tr("Résumé et questions", "Summary and questions", "摘要与提问"),
        usages::ASSISTANT_TEXT => tr("Assistant", "Assistant", "助手"),
        usages::ASSISTANT_CARDS => tr("Assistant : fiches", "Assistant: cards", "助手：卡片"),
        usages::ASSISTANT_ASK => tr("Assistant : à dire", "Assistant: to say", "助手：建议说法"),
        usages::ASSISTANT_TRIAGE => tr("Assistant : tri", "Assistant: triage", "助手：筛选"),
        other => other,
    }
}

/// Rien ne s'en sert (pour [`used_by`]).
pub(super) fn unused() -> &'static str {
    tr(
        "Aucune activité ne s'en sert pour l'instant.",
        "No activity uses it for now.",
        "目前没有功能使用它。",
    )
}

/// « Sert à : Dictée, Conversation (relais). » : les pages dont un usage
/// actif passe par ce que `matches` reconnaît ; « (relais) » quand ce n'est
/// que leur secours. Aucune : `None`.
pub(super) fn used_by(list: &[Usage], matches: impl Fn(&usages::Engine) -> bool) -> Option<String> {
    let list = used_pages(list, matches)?;
    Some(tr(
        format!("Sert à : {list}."),
        format!("Used by: {list}."),
        format!("用于：{list}。"),
    ))
}

/// Les pages de [`used_by`], seules : « Dictée, Conversation (relais) ».
pub(super) fn used_pages(
    list: &[Usage],
    matches: impl Fn(&usages::Engine) -> bool,
) -> Option<String> {
    let mut pages: Vec<(Page, bool)> = Vec::new();
    for u in list.iter().filter(|u| u.active) {
        let main = matches(&u.choice);
        if !main && !u.backups.iter().any(&matches) {
            continue;
        }
        let Some(page) = usage_page(u.name) else {
            continue;
        };
        match pages.iter_mut().find(|(p, _)| *p == page) {
            Some((_, backup)) => *backup &= !main,
            None => pages.push((page, !main)),
        }
    }
    if pages.is_empty() {
        return None;
    }
    let names: Vec<String> = pages
        .iter()
        .map(|(page, backup)| {
            if *backup {
                tr(
                    format!("{} (relais)", page.label()),
                    format!("{} (backup)", page.label()),
                    format!("{}（备用）", page.label()),
                )
            } else {
                page.label().to_owned()
            }
        })
        .collect();
    Some(names.join(tr(", ", ", ", "、")))
}

/// Un service en ligne ou un modèle : icône, nom, ce que c'est, pastille
/// d'état à droite, puis `body` aligné sous le nom.
pub(super) fn block(
    ui: &mut Ui,
    icon: &str,
    title: &str,
    sub: &str,
    badge: Option<&Badge>,
    body: impl FnOnce(&mut Ui),
) {
    let p = pal();
    egui::Frame::new()
        .inner_margin(Margin::symmetric(18, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(RichText::new(icon).font(regular(19.0)).color(p.sub));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.horizontal_top(|ui| {
                        let room = badge.map_or(0.0, |b| b.width(ui) + 12.0);
                        let width = (ui.available_width() - room).max(140.0);
                        ui.vertical(|ui| {
                            ui.set_max_width(width);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new(title).font(semibold(15.0)).color(p.text));
                            if !sub.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(sub).font(regular(12.8)).color(p.sub),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                        if let Some(b) = badge {
                            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                b.show(ui);
                            });
                        }
                    });
                    body(ui);
                });
            });
        });
}

/// Ligne de texte d'un bloc (`color` : sa couleur).
pub(super) fn line(ui: &mut Ui, text: &str, color: egui::Color32) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(color)).wrap());
}

impl VoxApp {
    /// La page entière.
    pub(super) fn models_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        kit::page_title(
            ui,
            Page::Models.label(),
            tr(
                "Ce qui fait tourner voxbridge : les services en ligne et les modèles sur cet ordinateur.",
                "What runs voxbridge: the online services and the models on this computer.",
                "驱动 voxbridge 的一切：在线服务和本机模型。",
            ),
        );
        ui.add_space(26.0);
        let list = usages::usages(&self.cfg, &self.chains);
        self.online_part(ui, ctx, &list);
        ui.add_space(34.0);
        self.local_part(ui, ctx, &list);
        self.service_dialog(ctx);
        self.service_remove_modal(ctx);
    }

    /// En ligne : Gemini, puis les services ajoutés.
    fn online_part(&mut self, ui: &mut Ui, ctx: &egui::Context, list: &[Usage]) {
        let mut add = false;
        kit::section_head(
            ui,
            tr("En ligne", "Online", "在线"),
            tr(
                "Ce qui passe par ces services quitte cet ordinateur. Leurs clés restent dans le trousseau du système, jamais dans un fichier.",
                "What goes through these services leaves this computer. Their keys stay in the system keyring, never in a file.",
                "经由这些服务的内容会离开本机。密钥保存在系统密钥环中，绝不写入文件。",
            ),
            200.0,
            |ui| {
                add = kit::button(
                    ui,
                    icons::PLUS,
                    tr("Ajouter un service", "Add a service", "添加服务"),
                    Button::Quiet,
                    true,
                )
                .on_hover_text(tr(
                    "Un service compatible OpenAI ou Anthropic, ou un serveur System One : il pourra servir à l'assistant et au tri.",
                    "A service compatible with OpenAI or Anthropic, or a System One server: it can then serve the assistant and triage.",
                    "兼容 OpenAI 或 Anthropic 的服务，或 System One 服务器：可用于助手和筛选。",
                ))
                .clicked();
            },
        );
        if add {
            self.open_add_service();
        }
        ui.add_space(12.0);
        self.collect_service_results();
        kit::group(ui, |ui| {
            self.gemini_block(ui, ctx, list);
            for service in self.cfg.services.clone() {
                kit::divider(ui);
                self.service_block(ui, ctx, &service, list);
            }
        });
        if let Some(m) = self.services_message() {
            ui.add_space(8.0);
            kit::callout(ui, pal().warn, &m);
        }
    }

    /// Gemini : la clé (où elle est, l'essayer, la remplacer, la
    /// supprimer), les modèles qu'elle ouvre, ce qui s'en sert.
    fn gemini_block(&mut self, ui: &mut Ui, ctx: &egui::Context, list: &[Usage]) {
        let p = pal();
        let focus = std::mem::take(&mut self.key_focus);
        if focus || self.key.is_none() {
            self.key_editing = true;
        }
        let badge = match self.key {
            Some(_) => Badge::new(
                icons::KEY,
                tr("Clé enregistrée", "Key saved", "已保存密钥"),
                p.local,
            ),
            None => Badge::new(icons::KEY, tr("Sans clé", "No key", "无密钥"), p.warn),
        };
        let sub = tr(
            "Traduction en direct, écoute, voix et texte de Google.",
            "Google's live translation, listening, voices and text.",
            "Google 的实时翻译、语音识别、语音和文本。",
        );
        block(ui, icons::CLOUD, "Google Gemini", sub, Some(&badge), |ui| {
            ui.add_space(4.0);
            let tail = self.key_tail.clone().unwrap_or_default();
            match self.key {
                Some(KeySource::Keyring) => {
                    line(
                        ui,
                        &tr(
                            format!(
                                "Clé dans le trousseau du système ; elle se termine par « {tail} »."
                            ),
                            format!("Key in the system keyring; it ends with “{tail}”."),
                            format!("密钥位于系统密钥环中，以“{tail}”结尾。"),
                        ),
                        p.sub,
                    );
                    if self.key_env {
                        line(
                            ui,
                            tr(
                                "La variable GEMINI_API_KEY prendrait le relais si vous supprimiez cette clé.",
                                "The GEMINI_API_KEY variable would take over if you deleted this key.",
                                "如果删除此密钥，将改用 GEMINI_API_KEY 变量。",
                            ),
                            p.faint,
                        );
                    }
                }
                Some(KeySource::Environment) => {
                    line(
                        ui,
                        &tr(
                            format!(
                                "Clé lue dans la variable GEMINI_API_KEY ; elle se termine par « {tail} »."
                            ),
                            format!(
                                "Key read from the GEMINI_API_KEY variable; it ends with “{tail}”."
                            ),
                            format!("密钥读取自 GEMINI_API_KEY 变量，以“{tail}”结尾。"),
                        ),
                        p.sub,
                    );
                    line(
                        ui,
                        tr(
                            "Elle se retire là où la variable est définie ; une clé enregistrée ici passe avant elle.",
                            "It is removed where the variable is set; a key saved here comes first.",
                            "需在定义该变量的地方移除；在此保存的密钥优先使用。",
                        ),
                        p.faint,
                    );
                }
                None => line(
                    ui,
                    tr(
                        "Collez votre clé Gemini : elle ouvre les moteurs de Google dans chaque activité.",
                        "Paste your Gemini key: it opens Google's engines in every activity.",
                        "粘贴您的 Gemini 密钥：所有功能即可使用 Google 引擎。",
                    ),
                    p.sub,
                ),
            }
            ui.add_space(6.0);
            if self.key_editing {
                self.key_form(ui, ctx, focus);
            } else {
                self.key_actions(ui, ctx);
            }
            self.key_feedback(ui);
            if self.key.is_some() {
                ui.add_space(6.0);
                self.google_models_line(ui, ctx);
            }
            ui.add_space(2.0);
            // Choisi sans clé : en orange, ces activités l'attendent.
            match used_by(list, |e| e.sink == Sink::Google) {
                Some(used) if self.key.is_none() => line(ui, &used, p.warn),
                Some(used) => line(ui, &used, p.sub),
                None => line(ui, unused(), p.sub),
            }
        });
    }

    /// Champ de la clé : Enregistrer, Essayer (la clé tapée), Annuler.
    pub(super) fn key_form(&mut self, ui: &mut Ui, ctx: &egui::Context, focus: bool) {
        let typed = !self.key_input.trim().is_empty();
        let testing = matches!(self.key_check, Some(KeyCheck::Running(_)));
        let mut save = false;
        ui.horizontal(|ui| {
            let room = if self.key.is_some() { 330.0 } else { 240.0 };
            let field = ui.add(
                crate::theme::field(&mut self.key_input)
                    .password(true)
                    .hint_text(tr(
                        "Collez la clé ici",
                        "Paste the key here",
                        "在此粘贴密钥",
                    ))
                    .desired_width((ui.available_width() - room).clamp(180.0, 420.0)),
            );
            if focus {
                field.request_focus();
                field.scroll_to_me(Some(Align::Center));
            }
            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && typed {
                save = true;
            }
            save |= kit::button(
                ui,
                icons::FLOPPY_DISK,
                tr("Enregistrer", "Save", "保存"),
                Button::Confirm,
                typed,
            )
            .clicked();
            let test = kit::button(
                ui,
                "",
                tr("Essayer", "Try", "测试"),
                Button::Quiet,
                typed && !testing,
            )
            .on_hover_text(tr(
                "Ouvre une session Gemini avec cette clé, sans son.",
                "Opens a Gemini session with this key, without sound.",
                "用此密钥打开一个 Gemini 会话，不发送声音。",
            ));
            if test.clicked() {
                self.start_key_check(ctx);
            }
            if self.key.is_some()
                && kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                    .clicked()
            {
                self.key_editing = false;
                self.key_input.clear();
                self.key_check = None;
            }
        });
        if save {
            self.key_message = secrets::save_gemini_api_key(&self.key_input).err();
            if self.key_message.is_none() {
                self.key_input.clear();
                self.key_check = None;
                self.key_editing = false;
            }
            self.refresh_key();
        }
    }

    /// Clé enregistrée : l'essayer, la remplacer, la supprimer.
    fn key_actions(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let testing = matches!(self.key_check, Some(KeyCheck::Running(_)));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let test = kit::button(
                ui,
                "",
                tr("Essayer la clé", "Try the key", "测试密钥"),
                Button::Quiet,
                !testing,
            )
            .on_hover_text(tr(
                "Ouvre une session Gemini avec la clé, sans son.",
                "Opens a Gemini session with the key, without sound.",
                "用该密钥打开一个 Gemini 会话，不发送声音。",
            ));
            if test.clicked() {
                self.start_key_check(ctx);
            }
            if kit::button(
                ui,
                icons::KEY,
                tr("Remplacer", "Replace", "更换"),
                Button::Quiet,
                true,
            )
            .clicked()
            {
                self.key_editing = true;
                self.key_focus = true;
                self.key_check = None;
            }
            // Une clé de la variable d'environnement ne se supprime pas d'ici.
            let stored = self.key == Some(KeySource::Keyring);
            let delete = kit::button(
                ui,
                icons::TRASH,
                tr("Supprimer", "Delete", "删除"),
                Button::Quiet,
                stored,
            )
            .on_hover_text(tr(
                "Retire la clé du trousseau du système (après confirmation).",
                "Removes the key from the system keyring (after confirmation).",
                "从系统密钥环中移除密钥（需确认）。",
            ))
            .on_disabled_hover_text(tr(
                "Cette clé vient de la variable GEMINI_API_KEY : elle se retire là où la variable est définie.",
                "This key comes from the GEMINI_API_KEY variable: remove it where the variable is set.",
                "此密钥来自 GEMINI_API_KEY 变量：需在定义该变量的地方移除。",
            ));
            if delete.clicked() {
                self.key_delete_confirm = true;
            }
        });
    }

    /// Résultat de l'essai de la clé, erreur du trousseau.
    pub(super) fn key_feedback(&mut self, ui: &mut Ui) {
        let p = pal();
        match &self.key_check {
            Some(KeyCheck::Running(_)) => {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    line(
                        ui,
                        tr(
                            "Essai auprès de Google…",
                            "Trying with Google…",
                            "正在向 Google 测试…",
                        ),
                        p.sub,
                    );
                });
            }
            Some(KeyCheck::Done(Ok(()))) => {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::CHECK_CIRCLE)
                            .font(regular(15.0))
                            .color(p.local),
                    );
                    line(
                        ui,
                        tr(
                            "Google accepte cette clé.",
                            "Google accepts this key.",
                            "Google 接受此密钥。",
                        ),
                        p.text,
                    );
                });
            }
            Some(KeyCheck::Done(Err(e))) => {
                ui.add_space(4.0);
                let e = e.clone();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(icons::WARNING)
                            .font(regular(15.0))
                            .color(p.warn),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr(
                                "Google refuse cette clé (détail au survol).",
                                "Google refuses this key (details on hover).",
                                "Google 拒绝了此密钥（悬停查看详情）。",
                            ))
                            .font(regular(12.8))
                            .color(p.warn),
                        )
                        .wrap(),
                    )
                    .on_hover_text(e);
                });
            }
            None => {}
        }
        if let Some(message) = &self.key_message {
            ui.add_space(4.0);
            kit::callout(
                ui,
                p.warn,
                &tr(
                    format!("Trousseau du système : {message}"),
                    format!("System keyring: {message}"),
                    format!("系统密钥环：{message}"),
                ),
            );
        }
    }

    /// Modèles que la clé ouvre chez Google : combien, depuis quand, relire.
    fn google_models_line(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        let (known, loading, error) = self.models.state();
        let error = error.map(str::to_owned);
        let mut refresh = false;
        ui.horizontal(|ui| {
            if loading {
                ui.spinner();
                line(
                    ui,
                    tr(
                        "Lecture des modèles Google…",
                        "Reading Google's models…",
                        "正在读取 Google 模型…",
                    ),
                    p.sub,
                );
                return;
            }
            let text = match known {
                Some((n, age)) => {
                    let age = ago(age);
                    tr(
                        format!("{n} modèles Google ouverts par cette clé, lus {age}."),
                        format!("{n} Google models open to this key, read {age}."),
                        format!("此密钥可用 {n} 个 Google 模型，读取于{age}。"),
                    )
                }
                None => tr(
                    "Liste des modèles Google pas encore lue.",
                    "Google's model list not read yet.",
                    "尚未读取 Google 模型列表。",
                )
                .to_owned(),
            };
            line(ui, &text, p.sub);
            refresh = kit::button(
                ui,
                icons::ARROWS_CLOCKWISE,
                tr("Relire", "Reload", "重新读取"),
                Button::Small,
                true,
            )
            .on_hover_text(tr(
                "Relit chez Google les modèles que la clé peut utiliser.",
                "Reads again from Google the models the key can use.",
                "重新从 Google 读取此密钥可用的模型。",
            ))
            .clicked();
        });
        if refresh {
            self.refresh_models(ctx);
        }
        if let Some(e) = error {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icons::WARNING).font(regular(14.0)).color(p.warn));
                ui.add(
                    egui::Label::new(
                        RichText::new(tr(
                            "Liste des modèles pas relue (détail au survol) ; la dernière connue sert.",
                            "Model list not read again (details on hover); the last known one is used.",
                            "模型列表未能重新读取（悬停查看详情）；沿用上次的列表。",
                        ))
                        .font(regular(12.8))
                        .color(p.warn),
                    )
                    .wrap(),
                )
                .on_hover_text(e);
            });
        }
    }

    /// Sur cet ordinateur : les modèles par rôle, la place prise.
    fn local_part(&mut self, ui: &mut Ui, ctx: &egui::Context, list: &[Usage]) {
        let total = self.local_disk_total();
        kit::section_head(
            ui,
            tr("Sur cet ordinateur", "On this computer", "本机"),
            tr(
                "Ce qu'ils traitent ne quitte pas cet ordinateur. Chaque téléchargement est vérifié à l'arrivée.",
                "What they process doesn't leave this computer. Every download is checked on arrival.",
                "它们处理的内容不会离开本机。每次下载都会在完成后校验。",
            ),
            220.0,
            |ui| {
                if total > 0 {
                    let size = crate::i18n::size(total);
                    ui.label(
                        RichText::new(tr(
                            format!("{size} sur le disque"),
                            format!("{size} on disk"),
                            format!("占用磁盘 {size}"),
                        ))
                        .font(regular(13.5))
                        .color(pal().sub),
                    );
                    ui.label(
                        RichText::new(icons::HARD_DRIVES)
                            .font(regular(16.0))
                            .color(pal().sub),
                    );
                }
            },
        );
        for role in ROLES {
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(role.title())
                        .font(semibold(14.5))
                        .color(pal().text),
                );
                ui.label(
                    RichText::new(role.sub())
                        .font(regular(12.8))
                        .color(pal().sub),
                );
            });
            ui.add_space(8.0);
            kit::group(ui, |ui| {
                for (i, &model) in role.models().iter().enumerate() {
                    if i > 0 {
                        kit::divider(ui);
                    }
                    self.local_line(ui, ctx, model, list, false);
                    if model == LocalModel::Voice(LocalVoice::Pocket) {
                        kit::divider(ui);
                        self.pocket_languages(ui, ctx, list);
                    }
                }
            });
        }
    }

    /// Place prise par les modèles de voxbridge (pas ceux d'un autre
    /// programme ; les fichiers communs aux deux Hibiki comptés une fois).
    fn local_disk_total(&mut self) -> u64 {
        let mut hibiki_seen = false;
        let mut total = 0;
        for role in ROLES {
            let models = role.models().iter().copied().chain(
                (role == Role::Voice)
                    .then_some(POCKET_OTHERS.map(LocalModel::PocketLanguage))
                    .into_iter()
                    .flatten(),
            );
            for model in models {
                if model.foreign().is_some() || !self.local_models.present(model) {
                    continue;
                }
                total += match model {
                    LocalModel::Hibiki(w) if hibiki_seen => crate::weights_dl::removable_size(w),
                    LocalModel::Hibiki(_) => {
                        hibiki_seen = true;
                        model.sizes().map_or(0, |(_, disk)| disk)
                    }
                    LocalModel::PocketLanguage(_) => self.local_models.removable(model),
                    _ => model.sizes().map_or(0, |(_, disk)| disk),
                };
            }
        }
        total
    }

    /// Un modèle de cette page est sur cet ordinateur (copie d'un autre
    /// programme comprise).
    pub(super) fn any_local_model(&mut self) -> bool {
        let listed: Vec<LocalModel> = ROLES.iter().flat_map(|r| r.models()).copied().collect();
        listed.into_iter().any(|m| self.local_model_present(m))
            || POCKET_OTHERS
                .iter()
                .any(|&l| self.local_models.present(LocalModel::PocketLanguage(l)))
    }

    /// Les autres langues de Pocket, repliées : le nombre téléchargé, puis
    /// une ligne par langue une fois dépliées.
    fn pocket_languages(&mut self, ui: &mut Ui, ctx: &egui::Context, list: &[Usage]) {
        let p = pal();
        let id = ui.id().with("pocket_autres_langues");
        let present = POCKET_OTHERS
            .iter()
            .filter(|&&l| self.local_models.present(LocalModel::PocketLanguage(l)))
            .count();
        let busy = POCKET_OTHERS.iter().any(|&l| {
            matches!(
                self.fetch_state(LocalModel::PocketLanguage(l)),
                Fetch::Running { .. }
            )
        });
        // Une langue qu'une activité attend sans l'avoir : dépliées d'office,
        // pour que sa ligne orange se voie.
        let needed = POCKET_OTHERS.iter().any(|&l| {
            let model = LocalModel::PocketLanguage(l);
            !self.local_models.present(model)
                && used_by(list, |e| {
                    model.parts().iter().any(|part| e.parts.contains(part))
                })
                .is_some()
        });
        let mut open: bool = ui.data(|d| d.get_temp(id)).unwrap_or(busy || needed);
        let toggle = egui::Frame::new()
            .inner_margin(Margin::symmetric(18, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Textes non sélectionnables : le clic va à la ligne entière.
                ui.style_mut().interaction.selectable_labels = false;
                ui.horizontal(|ui| {
                    ui.add_space(31.0);
                    let caret = if open {
                        icons::CARET_DOWN
                    } else {
                        icons::CARET_RIGHT
                    };
                    ui.label(RichText::new(caret).font(regular(14.0)).color(p.sub));
                    ui.label(
                        RichText::new(tr(
                            "Autres langues de Pocket",
                            "Other Pocket languages",
                            "Pocket 的其他语言",
                        ))
                        .font(regular(14.0))
                        .color(p.text),
                    );
                    let count = tr(
                        format!("{present} sur {} téléchargées", POCKET_OTHERS.len()),
                        format!("{present} of {} downloaded", POCKET_OTHERS.len()),
                        format!("已下载 {present}/{}", POCKET_OTHERS.len()),
                    );
                    ui.label(RichText::new(count).font(regular(12.8)).color(if needed {
                        p.warn
                    } else {
                        p.sub
                    }));
                });
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if toggle.clicked() {
            open = !open;
        }
        ui.data_mut(|d| d.insert_temp(id, open));
        if open {
            for language in POCKET_OTHERS {
                kit::divider(ui);
                self.local_line(ui, ctx, LocalModel::PocketLanguage(language), list, true);
            }
        }
    }

    /// Un modèle de cet ordinateur : nom, ce qu'il fait, qui s'en sert, et à
    /// droite sa taille avec Télécharger, la progression ou Supprimer.
    /// `nested` : ligne dépliée sous une autre (langues de Pocket).
    fn local_line(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        model: LocalModel,
        list: &[Usage],
        nested: bool,
    ) {
        let p = pal();
        let state = self.fetch_state(model);
        let in_use = self.local_model_in_use(model);
        let foreign = model.foreign();
        let used = used_by(list, |e| {
            model.parts().iter().any(|part| e.parts.contains(part))
        });
        let size = match model {
            LocalModel::PocketLanguage(_) if matches!(state, Fetch::Present) => {
                Some(self.local_models.removable(model))
            }
            _ => model.sizes().map(|(_, disk)| disk),
        };
        let delete_error = self.local_error(model);
        let notice = self.local_notice(model);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(18, if nested { 9 } else { 12 }))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_min_height(28.0);
                    ui.add_space(if nested { 31.0 } else { 0.0 });
                    let control = 250.0;
                    let width = (ui.available_width() - control - 16.0).max(160.0);
                    // Ligne dépliée sans « Sert à » : un seul texte, centré
                    // à la main sur le bouton (egui le poserait en haut).
                    let single = nested && used.is_none();
                    ui.vertical(|ui| {
                        ui.set_max_width(width);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if single {
                            ui.add_space(5.0);
                        }
                        let title = name(model);
                        let name = ui.label(
                            RichText::new(title)
                                .font(regular(if nested { 14.0 } else { 15.0 }))
                                .color(p.text),
                        );
                        if let Some(source) = model.source() {
                            name.on_hover_text(tr(
                                format!("Téléchargé depuis : {source}"),
                                format!("Downloaded from: {source}"),
                                format!("下载来源：{source}"),
                            ));
                        }
                        if !about(model).is_empty() {
                            line(ui, about(model), p.sub);
                        }
                        if let Some((path, true)) = &foreign {
                            let short = super::local_models::short_path(path);
                            line(
                                ui,
                                &tr(
                                    format!("Fichier réutilisé : {short}"),
                                    format!("Reused file: {short}"),
                                    format!("复用的文件：{short}"),
                                ),
                                p.faint,
                            );
                        }
                        // Absent mais attendu : en orange. Présent et
                        // inutilisé : dit, pour décider d'une suppression.
                        let here = foreign.is_some() || !matches!(state, Fetch::Absent { .. });
                        match &used {
                            Some(used) if here => line(ui, used, p.faint),
                            Some(used) => line(ui, used, p.warn),
                            None if here && !nested => line(ui, unused(), p.faint),
                            None => {}
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if let Some((path, checked)) = &foreign {
                            let text = if *checked {
                                tr(
                                    "Copie d'un autre programme, réutilisée",
                                    "Another program's copy, reused",
                                    "复用其他程序的副本",
                                )
                            } else {
                                tr("Vérification…", "Checking…", "正在检查…")
                            };
                            ui.label(RichText::new(text).font(regular(12.8)).color(p.sub))
                                .on_hover_text(super::local_models::home_relative(path));
                            return;
                        }
                        match &state {
                            Fetch::Running { fraction, done } => {
                                if kit::button(
                                    ui,
                                    "",
                                    tr("Annuler", "Cancel", "取消"),
                                    Button::Small,
                                    true,
                                )
                                .clicked()
                                {
                                    self.cancel_local_download(model);
                                }
                                let text = match done {
                                    None => {
                                        tr("Décompression…", "Unpacking…", "正在解压…").to_owned()
                                    }
                                    Some((_, 0)) => {
                                        tr("Connexion…", "Connecting…", "正在连接…").to_owned()
                                    }
                                    Some((done, total)) => {
                                        format!(
                                            "{} / {}",
                                            crate::i18n::size(*done),
                                            crate::i18n::size(*total)
                                        )
                                    }
                                };
                                ui.allocate_ui_with_layout(
                                    vec2(150.0, 30.0),
                                    Layout::top_down(Align::Max),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.y = 4.0;
                                        ui.label(
                                            RichText::new(text).font(regular(12.0)).color(p.sub),
                                        );
                                        kit::progress_bar(ui, *fraction, 150.0);
                                    },
                                );
                            }
                            Fetch::Present => {
                                let freed = crate::i18n::size(self.local_models.removable(model));
                                let delete = kit::button(
                                    ui,
                                    icons::TRASH,
                                    tr("Supprimer", "Delete", "删除"),
                                    Button::Small,
                                    in_use.is_none(),
                                )
                                .on_hover_text(tr(
                                    format!("Libère {freed} (après confirmation)."),
                                    format!("Frees {freed} (after confirmation)."),
                                    format!("释放 {freed}（需确认）。"),
                                ))
                                .on_disabled_hover_text(in_use.unwrap_or_default());
                                if delete.clicked() {
                                    self.ask_local_delete(model);
                                }
                                if let Some(size) = size {
                                    ui.label(
                                        RichText::new(crate::i18n::size(size))
                                            .font(regular(12.8))
                                            .color(p.sub),
                                    );
                                }
                            }
                            Fetch::Absent {
                                size,
                                blocked,
                                busy,
                                ..
                            } => {
                                let label = match size {
                                    Some(s) => tr(
                                        format!("Télécharger · {}", crate::i18n::size(*s)),
                                        format!("Download · {}", crate::i18n::size(*s)),
                                        format!("下载 · {}", crate::i18n::size(*s)),
                                    ),
                                    None => tr("Télécharger", "Download", "下载").to_owned(),
                                };
                                let why = blocked.clone().or_else(|| {
                                    busy.then(|| {
                                        tr(
                                            "Un autre téléchargement de cette langue est en cours.",
                                            "Another download of this language is under way.",
                                            "此语言的另一个下载正在进行。",
                                        )
                                        .to_owned()
                                    })
                                });
                                let enabled = size.is_some() && why.is_none();
                                let get =
                                    kit::button(
                                        ui,
                                        icons::DOWNLOAD_SIMPLE,
                                        &label,
                                        Button::Small,
                                        enabled,
                                    )
                                    .on_hover_text(tr(
                                        "Vérifié à l'arrivée ; la place libre est contrôlée avant.",
                                        "Checked on arrival; free space is checked first.",
                                        "下载完成后校验；开始前会检查剩余空间。",
                                    ))
                                    .on_disabled_hover_text(why.unwrap_or_else(|| {
                                        tr(
                                            "Pas téléchargeable dans cette version de voxbridge.",
                                            "Not downloadable in this version of voxbridge.",
                                            "此版本的 voxbridge 无法下载。",
                                        )
                                        .to_owned()
                                    }));
                                if get.clicked() {
                                    self.start_local_download(model, ctx);
                                }
                            }
                        }
                    });
                });
                let error = match &state {
                    Fetch::Absent { error, .. } => error.clone(),
                    _ => None,
                }
                .or(delete_error);
                if let Some(e) = error {
                    ui.add_space(6.0);
                    kit::callout(ui, p.warn, &e);
                } else if let Some(n) = notice {
                    ui.add_space(4.0);
                    line(ui, &n, p.sub);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::usages::Engine;

    fn engine(sink: Sink) -> Engine {
        Engine {
            label: String::new(),
            sink,
            parts: Vec::new(),
            service: None,
        }
    }

    fn usage(name: &'static str, active: bool, choice: Sink, backups: &[Sink]) -> Usage {
        Usage {
            name,
            active,
            choice: engine(choice),
            backups: backups.iter().cloned().map(engine).collect(),
        }
    }

    #[test]
    fn every_downloadable_model_is_on_the_page_once() {
        let mut shown: Vec<LocalModel> = ROLES
            .iter()
            .flat_map(|r| r.models().iter().copied())
            .chain(POCKET_OTHERS.map(LocalModel::PocketLanguage))
            .collect();
        let count = shown.len();
        shown.dedup();
        assert_eq!(shown.len(), count, "un modèle en double");
        for asr in [
            AsrModel::Nemotron,
            AsrModel::Cohere,
            AsrModel::CohereNano,
            AsrModel::Silero,
            AsrModel::Speakers,
            AsrModel::Diarizer,
        ] {
            assert!(shown.contains(&LocalModel::Asr(asr)), "{asr:?}");
        }
        for w in HibikiWeights::ALL {
            assert!(shown.contains(&LocalModel::Hibiki(w)));
        }
        for v in LocalVoice::ALL {
            assert!(shown.contains(&LocalModel::Voice(v)));
        }
        // Le français est la ligne de Pocket ; les autres langues, dépliées.
        for l in Language::ALL {
            let model = match l {
                Language::French => LocalModel::Voice(LocalVoice::Pocket),
                _ => LocalModel::PocketLanguage(l),
            };
            assert!(shown.contains(&model), "{l:?}");
        }
        for m in [LocalModel::HyMt3, LocalModel::D3Mini, LocalModel::LlamaCpp] {
            assert!(shown.contains(&m));
        }
        // Chaque modèle d'un rôle dit ce qu'il fait.
        for role in ROLES {
            for &m in role.models() {
                assert!(!about(m).is_empty(), "{m:?}");
            }
        }
    }

    #[test]
    fn used_by_names_each_page_once_and_marks_backups() {
        let list = [
            usage(usages::DICTATION, true, Sink::Google, &[]),
            usage(usages::READING, true, Sink::Local, &[Sink::Google]),
            // La conversation se sert de Google en premier choix (sous-titres)
            // et en relais (résumé) : premier choix.
            usage(usages::RECAP, true, Sink::Local, &[Sink::Google]),
            usage(usages::SUBTITLES, true, Sink::Google, &[]),
            // Désactivée : pas citée.
            usage(usages::OUTGOING, false, Sink::Google, &[]),
        ];
        let google = |e: &usages::Engine| e.sink == Sink::Google;
        assert_eq!(
            used_pages(&list, google).as_deref(),
            Some("Dictée, Lecture à voix haute (relais), Conversation")
        );
        assert_eq!(
            used_by(&list, google).as_deref(),
            Some("Sert à : Dictée, Lecture à voix haute (relais), Conversation.")
        );
        let nowhere = |e: &usages::Engine| e.sink == Sink::Remote("exemple.org".into());
        assert_eq!(used_by(&list, nowhere), None);
    }

    #[test]
    fn every_usage_leads_to_a_page() {
        for name in [
            usages::OUTGOING,
            usages::INCOMING,
            usages::DICTATION,
            usages::DICTATION_FIX,
            usages::READING,
            usages::SUBTITLES,
            usages::SUBTITLES_TRANSLATED,
            usages::SPEAKERS,
            usages::RECAP,
            usages::ASSISTANT_TEXT,
            usages::ASSISTANT_CARDS,
            usages::ASSISTANT_ASK,
            usages::ASSISTANT_TRIAGE,
        ] {
            assert!(usage_page(name).is_some(), "{name}");
        }
        // Les usages que la configuration produit : tous connus.
        let cfg = voxbridge_core::config::AppConfig::default();
        for u in usages::usages(&cfg, &voxbridge_core::catalog::Chains::default()) {
            assert!(usage_page(u.name).is_some(), "{}", u.name);
        }
    }
}
