//! Page « Modèles et services » : ce qui fait tourner voxbridge. En ligne,
//! Gemini (la clé, ses modèles) et les services ajoutés ; sur cet
//! ordinateur, les modèles rangés par rôle, à télécharger ou supprimer.

use eframe::egui::{self, Align, Layout, Margin, RichText, Ui, vec2};
use voxbridge_core::config::{HibikiWeights, LocalVoice};
use voxbridge_core::usages::{self, Sink, Usage};
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::local_models::{Fetch, LocalModel};
use super::models::ago;
use super::profiles::Uses;
use super::shell::Page;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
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
            Role::Listen => tr!("Écoute", "Listening", "语音识别"),
            Role::Translate => tr!("Traduction", "Translation", "翻译"),
            Role::Voice => tr!("Voix", "Voices", "语音"),
            Role::Assistant => tr!("Assistant", "Assistant", "助手"),
            Role::Shared => tr!("En commun", "Shared", "共用"),
        }
    }

    fn sub(self) -> &'static str {
        match self {
            Role::Listen => tr!(
                "La parole devient du texte.",
                "Speech becomes text.",
                "把语音变成文字。",
            ),
            Role::Translate => tr!(
                "Un texte ou une voix passe dans une autre langue.",
                "A text or a voice goes into another language.",
                "把文字或声音译成另一种语言。",
            ),
            Role::Voice => tr!(
                "Le texte est lu à voix haute.",
                "Text is read aloud.",
                "朗读文字。",
            ),
            Role::Assistant => tr!(
                "Ce qui aide l'assistant de la conversation.",
                "What helps the conversation assistant.",
                "协助对话助手。",
            ),
            Role::Shared => tr!(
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
        LocalModel::Asr(AsrModel::Nemotron) => tr!(
            "Le plus rapide : le texte arrive presque aussitôt.",
            "The fastest: the text comes almost at once.",
            "最快：文字几乎立即出现。",
        ),
        LocalModel::Asr(AsrModel::Cohere) => tr!(
            "Plus juste, un peu plus lent ; plus de mémoire.",
            "More accurate, a little slower; more memory.",
            "更准确，稍慢；占用更多内存。",
        ),
        LocalModel::Asr(AsrModel::CohereNano) => tr!(
            "Plus léger que Cohere Transcribe : le brouillon en direct des sous-titres.",
            "Lighter than Cohere Transcribe: the live draft of the subtitles.",
            "比 Cohere Transcribe 更轻：用于字幕的实时草稿。",
        ),
        LocalModel::Asr(AsrModel::Silero) => tr!(
            "Repère quand quelqu'un parle ; les autres modèles d'écoute s'en servent.",
            "Spots when someone speaks; the other listening models use it.",
            "检测何时有人说话；其他识别模型会用到它。",
        ),
        LocalModel::Asr(AsrModel::Speakers) => tr!(
            "Distingue les interlocuteurs, légère : une voix par phrase.",
            "Tells speakers apart, light: one voice per sentence.",
            "区分说话人（轻量）：每句一个声音。",
        ),
        LocalModel::Asr(AsrModel::Diarizer) => tr!(
            "Distingue les interlocuteurs, précise : voix suivies en continu.",
            "Tells speakers apart, precise: voices followed continuously.",
            "区分说话人（精确）：持续跟踪声音。",
        ),
        LocalModel::HyMt3 => tr!(
            "Traduit du texte (sous-titres, dictée) sur cet ordinateur, sur la carte graphique.",
            "Translates text (subtitles, dictation) on this computer, on the graphics card.",
            "在本机显卡上翻译文字（字幕、听写）。",
        ),
        LocalModel::Hibiki(HibikiWeights::Q8) => tr!(
            "Traduit votre voix sur cet ordinateur, du français vers l'anglais ; la plus grande version.",
            "Translates your voice on this computer, from French to English; the larger version.",
            "在本机把您的声音从法语译成英语；较大的版本。",
        ),
        LocalModel::Hibiki(HibikiWeights::Q6k) => tr!(
            "La même, plus petite : moins de mémoire sur la carte graphique.",
            "The same, smaller: less memory on the graphics card.",
            "同上，较小：占用更少显存。",
        ),
        LocalModel::Voice(LocalVoice::Pocket) => tr!(
            "Voix naturelle, sans limite ; les autres langues se téléchargent à part.",
            "Natural voice, no limit; the other languages download separately.",
            "自然语音，无次数限制；其他语言需单独下载。",
        ),
        LocalModel::Voice(LocalVoice::Siwis) => tr!(
            "Français seulement ; plus légère, plus mécanique.",
            "French only; lighter, more mechanical.",
            "仅限法语；更轻，更机械。",
        ),
        LocalModel::D3Mini => tr!(
            "Trie les répliques pour l'assistant, sur cet ordinateur.",
            "Sorts the lines for the assistant, on this computer.",
            "在本机为助手筛选语句。",
        ),
        LocalModel::LlamaCpp => tr!(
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
            tr!("Pocket, français", "Pocket, French", "Pocket，法语").to_owned()
        }
        LocalModel::PocketLanguage(l) => pocket_language(l).to_owned(),
        // Sous sa langue : son nom seul.
        LocalModel::PocketVoice(_, v) => voxbridge_pocket::voice_label(v),
        _ => model.title(),
    }
}

/// Une langue de Pocket, en titre de ligne.
fn pocket_language(l: Language) -> &'static str {
    match l {
        Language::English => tr!("Anglais", "English", "英语"),
        Language::French => tr!("Français", "French", "法语"),
        Language::German => tr!("Allemand", "German", "德语"),
        Language::Spanish => tr!("Espagnol", "Spanish", "西班牙语"),
        Language::Italian => tr!("Italien", "Italian", "意大利语"),
        Language::Portuguese => tr!("Portugais", "Portuguese", "葡萄牙语"),
        Language::Dutch => tr!("Néerlandais", "Dutch", "荷兰语"),
    }
}

/// Page de l'usage `name` (nom de [`usages`]).
pub(super) fn usage_page(name: &str) -> Option<Page> {
    Some(match name {
        usages::OUTGOING => Page::Voice,
        usages::INCOMING => Page::App,
        usages::DICTATION | usages::DICTATION_FIX | usages::DICTATION_TRANSLATE => Page::Dictation,
        usages::READING => Page::Reading,
        usages::ANALYSIS => Page::Files,
        usages::WORKFLOWS => Page::Workflows,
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
        usages::OUTGOING => tr!(
            "Traduction de ma voix",
            "My voice translated",
            "翻译我的声音",
        ),
        usages::INCOMING => tr!(
            "Traduction d'une appli",
            "An app translated",
            "翻译应用声音",
        ),
        usages::DICTATION => tr!("Dictée", "Dictation", "听写"),
        usages::DICTATION_FIX => tr!(
            "Correction de la dictée",
            "Dictation correction",
            "听写校正",
        ),
        usages::DICTATION_TRANSLATE => tr!(
            "Traduction de la dictée",
            "Dictation translation",
            "听写翻译",
        ),
        usages::READING => tr!("Lecture à voix haute", "Read aloud", "朗读"),
        usages::SUBTITLES => tr!("Sous-titres", "Subtitles", "字幕"),
        usages::SUBTITLES_TRANSLATED => {
            tr!("Sous-titres traduits", "Translated subtitles", "翻译字幕")
        }
        usages::SPEAKERS => tr!("Interlocuteurs", "Speakers", "说话人"),
        usages::ANALYSIS => tr!("Analyse de fichiers", "File analysis", "文件分析"),
        usages::WORKFLOWS => tr!("Workflows", "Workflows", "工作流"),
        usages::RECAP => tr!("Résumé et questions", "Summary and questions", "摘要与提问"),
        usages::ASSISTANT_TEXT => tr!("Assistant", "Assistant", "助手"),
        usages::ASSISTANT_CARDS => tr!("Assistant : fiches", "Assistant: cards", "助手：卡片"),
        usages::ASSISTANT_ASK => tr!("Assistant : à dire", "Assistant: to say", "助手：建议说法"),
        usages::ASSISTANT_TRIAGE => tr!("Assistant : tri", "Assistant: triage", "助手：筛选"),
        other => other,
    }
}

/// Rien ne s'en sert (pour [`used_by`]).
pub(super) fn unused() -> &'static str {
    tr!(
        "Aucune activité ne s'en sert pour l'instant.",
        "No activity uses it for now.",
        "目前没有功能使用它。",
    )
}

/// « Sert à : Dictée, Conversation (relais). » : les pages dont un usage
/// actif passe par ce que `matches` reconnaît ; « (relais) » quand ce n'est
/// que leur secours. Aucune : `None`.
pub(super) fn used_by(list: &[Usage], matches: impl Fn(&usages::Engine) -> bool) -> Option<String> {
    used_pages(list, matches).map(|pages| serves(&pages))
}

/// « Sert à : Dictée, Conversation (relais). »
fn serves(pages: &str) -> String {
    tr!(
        format!("Sert à : {pages}."),
        format!("Used by: {pages}."),
        format!("用于：{pages}。"),
    )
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
                tr!(
                    format!("{} (relais)", page.label()),
                    format!("{} (backup)", page.label()),
                    format!("{}（备用）", page.label()),
                )
            } else {
                page.label().to_owned()
            }
        })
        .collect();
    Some(names.join(tr!(", ", ", ", "、")))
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
            tr!(
                "Ce qui fait tourner voxbridge : les services en ligne et les modèles sur cet ordinateur.",
                "What runs voxbridge: the online services and the models on this computer.",
                "驱动 voxbridge 的一切：在线服务和本机模型。",
            ),
        );
        ui.add_space(26.0);
        let uses = self.uses();
        self.online_part(ui, ctx, &uses);
        ui.add_space(34.0);
        self.local_part(ui, ctx, &uses);
    }

    /// En ligne : les services déclarés (Google Gemini compris), chacun sur
    /// sa ligne ; aucun : ce qu'on peut ajouter.
    fn online_part(&mut self, ui: &mut Ui, ctx: &egui::Context, uses: &Uses) {
        let mut add = false;
        kit::section_head(
            ui,
            tr!("En ligne", "Online", "在线"),
            tr!(
                "Ce qui passe par ces services quitte cet ordinateur. Leurs clés restent dans le trousseau du système, jamais dans un fichier.",
                "What goes through these services leaves this computer. Their keys stay in the system keyring, never in a file.",
                "经由这些服务的内容会离开本机。密钥保存在系统密钥环中，绝不写入文件。",
            ),
            200.0,
            |ui| {
                add = kit::button(
                    ui,
                    icons::PLUS,
                    tr!("Ajouter un service", "Add a service", "添加服务"),
                    Button::Quiet,
                    true,
                )
                .on_hover_text(tr!(
                    "Google Gemini, un service compatible OpenAI ou Anthropic, ou un serveur System One : ses modèles pourront écouter, lire, traduire, servir l'assistant et le tri.",
                    "Google Gemini, an OpenAI- or Anthropic-compatible service, or a System One server: its models can then listen, read, translate, and serve the assistant and triage.",
                    "Google Gemini、兼容 OpenAI 或 Anthropic 的服务，或 System One 服务器：其模型可用于听写、朗读、翻译、助手和筛选。",
                ))
                .clicked();
            },
        );
        if add {
            self.open_add_service();
        }
        ui.add_space(12.0);
        self.collect_service_results();
        // Choisi dans une activité sans être déclaré : le dire, et l'offrir.
        let wanted = self
            .key
            .is_none()
            .then(|| used_pages(&uses.list, |e| e.sink == Sink::Google))
            .flatten();
        if let Some(pages) = &wanted {
            kit::callout(
                ui,
                pal().warn,
                &tr!(
                    format!(
                        "Google Gemini n'est pas déclaré, mais ces activités le choisissent : {pages}."
                    ),
                    format!(
                        "Google Gemini isn't declared, but these activities choose it: {pages}."
                    ),
                    format!("Google Gemini 尚未添加，但以下功能选用了它：{pages}。"),
                ),
            );
            ui.add_space(6.0);
            if kit::button(
                ui,
                icons::KEY,
                super::options::add_gemini_label(),
                Button::Quiet,
                true,
            )
            .clicked()
            {
                self.open_add_gemini();
            }
            ui.add_space(12.0);
        }
        let rows = self.online_rows();
        // Rien de déclaré : ce qu'on peut ajouter (déjà dit si une activité
        // attend Google Gemini).
        let said = rows.is_empty() && wanted.is_some();
        if !said {
            kit::group(ui, |ui| {
                if rows.is_empty() {
                    block(
                        ui,
                        icons::CLOUD,
                        tr!("Aucun service pour l'instant", "No service yet", "暂无服务"),
                        tr!(
                            "« Ajouter un service » : Google Gemini avec sa clé, ou un service compatible OpenAI ou Anthropic à son adresse.",
                            "“Add a service”: Google Gemini with its key, or an OpenAI- or Anthropic-compatible service at its address.",
                            "“添加服务”：使用密钥添加 Google Gemini，或按地址添加兼容 OpenAI 或 Anthropic 的服务。",
                        ),
                        None,
                        |_| {},
                    );
                }
                for (i, row) in rows.iter().enumerate() {
                    if i > 0 {
                        kit::divider(ui);
                    }
                    self.online_row(ui, ctx, row, uses);
                }
            });
        }
        if let Some(m) = self.services_message() {
            ui.add_space(8.0);
            kit::callout(ui, pal().warn, &m);
        }
    }

    /// Modèles que la clé ouvre chez Google : combien, depuis quand
    /// (« Relire ses modèles » est sur la ligne).
    pub(super) fn google_models_line(&mut self, ui: &mut Ui) {
        let p = pal();
        let (known, loading, error) = self.models.state();
        let error = error.map(str::to_owned);
        ui.horizontal(|ui| {
            if loading {
                ui.spinner();
                line(
                    ui,
                    tr!(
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
                    tr!(
                        format!("{n} modèles Google ouverts par cette clé, lus {age}."),
                        format!("{n} Google models open to this key, read {age}."),
                        format!("此密钥可用 {n} 个 Google 模型，读取于{age}。"),
                    )
                }
                None => tr!(
                    "Liste des modèles Google pas encore lue.",
                    "Google's model list not read yet.",
                    "尚未读取 Google 模型列表。",
                )
                .to_owned(),
            };
            line(ui, &text, p.sub);
        });
        if let Some(e) = error {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icons::WARNING).font(regular(14.0)).color(p.warn));
                ui.add(
                    egui::Label::new(
                        RichText::new(tr!(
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
    fn local_part(&mut self, ui: &mut Ui, ctx: &egui::Context, uses: &Uses) {
        let total = self.local_disk_total();
        kit::section_head(
            ui,
            tr!("Sur cet ordinateur", "On this computer", "本机"),
            tr!(
                "Ce qu'ils traitent ne quitte pas cet ordinateur. Chaque téléchargement est vérifié à l'arrivée.",
                "What they process doesn't leave this computer. Every download is checked on arrival.",
                "它们处理的内容不会离开本机。每次下载都会在完成后校验。",
            ),
            220.0,
            |ui| {
                if total > 0 {
                    let size = crate::i18n::size(total);
                    ui.label(
                        RichText::new(tr!(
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
                    self.local_line(ui, ctx, model, uses, 0);
                    if model == LocalModel::Voice(LocalVoice::Pocket) {
                        self.downloaded_voices(ui, ctx, Language::French, uses, 1);
                        kit::divider(ui);
                        self.pocket_languages(ui, ctx, uses);
                    }
                }
            });
        }
        self.servers_part(ui, ctx, uses);
    }

    /// Serveurs lancés par l'utilisateur sur cet ordinateur (pas ceux que
    /// voxbridge fait tourner, comme llama.cpp) : des services comme les
    /// autres (même fenêtre, même ligne), à une adresse de cette machine,
    /// souvent sans clé ; ce qu'ils traitent n'en sort pas.
    fn servers_part(&mut self, ui: &mut Ui, ctx: &egui::Context, uses: &Uses) {
        ui.add_space(18.0);
        let mut add = false;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tr!("Vos serveurs", "Your servers", "你的服务器"))
                    .font(semibold(14.5))
                    .color(pal().text),
            );
            ui.label(
                RichText::new(tr!(
                    "Lancés par vous, ils servent leurs modèles à une adresse de cet ordinateur.",
                    "Started by you, they serve their models at an address on this computer.",
                    "由你启动，在本机地址上提供模型。",
                ))
                .font(regular(12.8))
                .color(pal().sub),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add = kit::button(
                    ui,
                    icons::PLUS,
                    super::options::add_server_label(),
                    Button::Quiet,
                    true,
                )
                .clicked();
            });
        });
        if add {
            self.open_add_server();
        }
        ui.add_space(8.0);
        let rows = self.here_rows();
        kit::group(ui, |ui| {
            if rows.is_empty() {
                block(
                    ui,
                    icons::DESKTOP,
                    tr!(
                        "Aucun serveur pour l'instant",
                        "No server yet",
                        "暂无服务器",
                    ),
                    tr!(
                        "« Ajouter un serveur » : un programme compatible OpenAI ou Anthropic qui tourne ici, à son adresse. Ses modèles pourront écouter, lire, traduire et servir l'assistant, sans que voxbridge envoie quoi que ce soit en ligne.",
                        "“Add a server”: an OpenAI- or Anthropic-compatible program running here, at its address. Its models can then listen, read, translate and serve the assistant, without voxbridge sending anything online.",
                        "“添加服务器”：在本机运行、兼容 OpenAI 或 Anthropic 的程序，按其地址添加。其模型可用于听写、朗读、翻译和助手，voxbridge 不会向网上发送任何内容。",
                    ),
                    None,
                    |_| {},
                );
            }
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                self.online_row(ui, ctx, row, uses);
            }
        });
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
    fn pocket_languages(&mut self, ui: &mut Ui, ctx: &egui::Context, uses: &Uses) {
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
            !self.local_models.present(model) && self.model_pages(model, &uses.list).is_some()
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
                        RichText::new(tr!(
                            "Autres langues de Pocket",
                            "Other Pocket languages",
                            "Pocket 的其他语言",
                        ))
                        .font(regular(14.0))
                        .color(p.text),
                    );
                    let count = tr!(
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
                self.local_line(ui, ctx, LocalModel::PocketLanguage(language), uses, 1);
                self.downloaded_voices(ui, ctx, language, uses, 2);
            }
        }
    }

    /// Voix de Pocket téléchargées en plus de celle de la langue (Estelle,
    /// qui vient avec elle) : une ligne chacune, sous la langue (`depth`),
    /// pour voir sa place et la supprimer.
    fn downloaded_voices(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        language: Language,
        uses: &Uses,
        depth: u8,
    ) {
        for voice in voxbridge_pocket::VOICES {
            let model = LocalModel::PocketVoice(language, voice);
            if voice == voxbridge_pocket::DEFAULT_VOICE || !self.local_models.present(model) {
                continue;
            }
            kit::divider(ui);
            self.local_line(ui, ctx, model, uses, depth);
        }
    }

    /// Un modèle de cet ordinateur : nom, ce qu'il fait, qui s'en sert, et à
    /// droite sa taille avec Télécharger, la progression ou Supprimer.
    /// `depth` : ligne dépliée sous une autre (1 : langue de Pocket, ou voix
    /// du français ; 2 : voix d'une autre langue).
    fn local_line(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        model: LocalModel,
        uses: &Uses,
        depth: u8,
    ) {
        let nested = depth > 0;
        let p = pal();
        let state = self.fetch_state(model);
        let in_use = self.local_model_in_use(model);
        let foreign = model.foreign();
        let used = uses.with_others(
            self.model_pages(model, &uses.list)
                .map(|pages| serves(&pages)),
            |o| super::local_models::model_pages(&o.cfg, &o.chains, model, &o.list).is_some(),
        );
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
                    ui.add_space(31.0 * f32::from(depth));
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
                            name.on_hover_text(tr!(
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
                                &tr!(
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
                                tr!(
                                    "Copie d'un autre programme, réutilisée",
                                    "Another program's copy, reused",
                                    "复用其他程序的副本",
                                )
                            } else {
                                tr!("Vérification…", "Checking…", "正在检查…")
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
                                    tr!("Annuler", "Cancel", "取消"),
                                    Button::Small,
                                    true,
                                )
                                .clicked()
                                {
                                    self.cancel_local_download(model);
                                }
                                let text = match done {
                                    None => {
                                        tr!("Décompression…", "Unpacking…", "正在解压…").to_owned()
                                    }
                                    Some((_, 0)) => {
                                        tr!("Connexion…", "Connecting…", "正在连接…").to_owned()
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
                                    tr!("Supprimer", "Delete", "删除"),
                                    Button::Small,
                                    in_use.is_none(),
                                )
                                .on_hover_text(tr!(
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
                                    Some(s) => tr!(
                                        format!("Télécharger · {}", crate::i18n::size(*s)),
                                        format!("Download · {}", crate::i18n::size(*s)),
                                        format!("下载 · {}", crate::i18n::size(*s)),
                                    ),
                                    None => tr!("Télécharger", "Download", "下载").to_owned(),
                                };
                                let why = blocked.clone().or_else(|| {
                                    busy.then(|| {
                                        tr!(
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
                                    .on_hover_text(tr!(
                                        "Vérifié à l'arrivée ; la place libre est contrôlée avant.",
                                        "Checked on arrival; free space is checked first.",
                                        "下载完成后校验；开始前会检查剩余空间。",
                                    ))
                                    .on_disabled_hover_text(why.unwrap_or_else(|| {
                                        tr!(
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
                // Sous le nom, à sa profondeur.
                let indent = |ui: &mut Ui, add: &dyn Fn(&mut Ui)| {
                    ui.horizontal(|ui| {
                        ui.add_space(31.0 * f32::from(depth));
                        ui.vertical(|ui| add(ui));
                    });
                };
                if let Some(e) = error {
                    ui.add_space(6.0);
                    indent(ui, &|ui| kit::callout(ui, p.warn, &e));
                } else if let Some(n) = notice {
                    ui.add_space(4.0);
                    indent(ui, &|ui| line(ui, &n, p.sub));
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
            usages::DICTATION_TRANSLATE,
            usages::READING,
            usages::SUBTITLES,
            usages::SUBTITLES_TRANSLATED,
            usages::SPEAKERS,
            usages::ANALYSIS,
            usages::WORKFLOWS,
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
