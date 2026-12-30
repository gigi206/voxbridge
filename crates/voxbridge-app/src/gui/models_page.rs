//! Page « Modèles et services » : ce qui fait tourner voxbridge. En ligne,
//! Gemini (la clé, ses modèles) et les services ajoutés ; sur cet
//! ordinateur, les modèles rangés par rôle, à télécharger ou supprimer.

use std::path::{Path, PathBuf};

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{self, Align, Layout, Margin, RichText, Ui, vec2};
use voxbridge_core::catalog::Activity;
use voxbridge_core::config::{HibikiWeights, LocalVoice};
use voxbridge_core::usages::{self, Sink, Usage};
use voxbridge_fetch::Old;
use voxbridge_pocket::Language;
use voxbridge_sherpa::asr::AsrModel;

use super::VoxApp;
use super::declared::RowView;
use super::local_models::{Delete, Fetch, LocalModel};
use super::models::ago;
use super::profiles::Uses;
use super::shell::Page;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Badge, Button};
use crate::language_names::pocket_title;
use crate::llama::{Foreign, foreign_server_now};
use crate::nvidia::{self, Copies, Libraries};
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
            Role::Listen => tr!("models_page.listening"),
            Role::Translate => tr!("common.translation"),
            Role::Voice => tr!("models_page.voices"),
            Role::Assistant => tr!("common.assistant"),
            Role::Shared => tr!("models_page.shared"),
        }
    }

    fn sub(self) -> &'static str {
        match self {
            Role::Listen => tr!("models_page.speech_becomes_text"),
            Role::Translate => tr!("models_page.a_text_or_a_voice_goes"),
            Role::Voice => tr!("models_page.text_is_read_aloud"),
            Role::Assistant => tr!("models_page.what_helps_the_conversation_assistant"),
            Role::Shared => tr!("models_page.what_several_models_need"),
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
            Role::Shared => &[LocalModel::LlamaCpp, LocalModel::NvidiaLibraries],
        }
    }
}

/// Ce que fait le modèle, en quelques mots (des comparaisons, pas de
/// chiffres propres à cet ordinateur).
fn about(model: LocalModel) -> &'static str {
    match model {
        LocalModel::Asr(AsrModel::Nemotron) => tr!("common.the_fastest_the_text_comes_almost"),
        LocalModel::Asr(AsrModel::Cohere) => tr!("common.more_accurate_a_little_slower_more"),
        LocalModel::Asr(AsrModel::CohereNano) => {
            tr!("models_page.lighter_than_cohere_transcribe_the_live")
        }
        LocalModel::Asr(AsrModel::Silero) => tr!("models_page.spots_when_someone_speaks_the_other"),
        LocalModel::Asr(AsrModel::Speakers) => {
            tr!("models_page.tells_speakers_apart_light_one_voice")
        }
        LocalModel::Asr(AsrModel::Diarizer) => {
            tr!("models_page.tells_speakers_apart_precise_voices_followed")
        }
        LocalModel::HyMt3 => tr!("models_page.translates_text_subtitles_dictation_on_this"),
        LocalModel::Hibiki(HibikiWeights::Q8) => {
            tr!("models_page.translates_your_voice_on_this_computer")
        }
        LocalModel::Hibiki(HibikiWeights::Q6k) => {
            tr!("models_page.the_same_smaller_less_memory_on")
        }
        LocalModel::Voice(LocalVoice::Pocket) => {
            tr!("models_page.natural_voice_no_limit_the_other")
        }
        LocalModel::Voice(LocalVoice::Siwis) => {
            tr!("models_page.french_only_lighter_more_mechanical")
        }
        LocalModel::D3Mini => tr!("models_page.sorts_the_lines_for_the_assistant"),
        LocalModel::LlamaCpp => tr!("models_page.runs_hy_mt3_and_d3_mini"),
        LocalModel::NvidiaLibraries => tr!("nvidia.what_they_run"),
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
        LocalModel::Voice(LocalVoice::Pocket) => tr!("models_page.pocket_french").to_owned(),
        LocalModel::PocketLanguage(l) => pocket_title(l),
        // Sous sa langue : son nom seul.
        LocalModel::PocketVoice(_, v) => voxbridge_pocket::voice_label(v),
        _ => model.title(),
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
        usages::OUTGOING => Activity::MyVoice.title(),
        usages::INCOMING => Activity::AppAudio.title(),
        usages::DICTATION => tr!("common.dictation"),
        usages::DICTATION_FIX => tr!("models_page.dictation_correction"),
        usages::DICTATION_TRANSLATE => tr!("models_page.dictation_translation"),
        usages::READING => tr!("common.read_aloud"),
        usages::SUBTITLES => Activity::Conversation.title(),
        usages::SUBTITLES_TRANSLATED => tr!("models_page.conversation_translation"),
        usages::SPEAKERS => tr!("models_page.conversation_speakers"),
        usages::ANALYSIS => tr!("common.files"),
        usages::WORKFLOWS => tr!("common.workflows"),
        usages::RECAP => tr!("common.summary_and_questions"),
        usages::ASSISTANT_TEXT => tr!("common.assistant"),
        usages::ASSISTANT_CARDS => tr!("models_page.assistant_cards"),
        usages::ASSISTANT_ASK => tr!("models_page.assistant_to_say"),
        usages::ASSISTANT_TRIAGE => tr!("models_page.assistant_triage"),
        other => other,
    }
}

/// Rien ne s'en sert (pour [`used_by`]).
pub(super) fn unused() -> &'static str {
    tr!("models_page.no_activity_uses_it_for_now")
}

/// « Sert à : Dictée, Conversation (relais). » : les pages dont un usage
/// actif passe par ce que `matches` reconnaît ; « (relais) » quand ce n'est
/// que leur secours. Aucune : `None`.
pub(super) fn used_by(list: &[Usage], matches: impl Fn(&usages::Engine) -> bool) -> Option<String> {
    used_pages(list, matches).map(|pages| serves(&pages))
}

/// « Sert à : Dictée, Conversation (relais). »
fn serves(pages: &str) -> String {
    tr!("models_page.used_by")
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
                tr!("models_page.backup", page.label())
            } else {
                page.label().to_owned()
            }
        })
        .collect();
    Some(names.join(tr!("common.list_comma")))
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
            tr!("models_page.what_runs_voxbridge_the_online_services"),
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
            tr!("common.online"),
            tr!("models_page.what_goes_through_these_services_leaves"),
            200.0,
            |ui| {
                add = kit::button(
                    ui,
                    icons::PLUS,
                    tr!("common.add_a_service"),
                    Button::Quiet,
                    true,
                )
                .on_hover_text(tr!("models_page.google_gemini_an_openai_or_anthropic"))
                .clicked();
            },
        );
        if add {
            self.open_add_service();
        }
        ui.add_space(12.0);
        // Trousseau pas lu : on ne sait pas ce qui est déclaré.
        let hidden = self.keyring_notice(ui);
        // Choisi dans une activité sans être déclaré : le dire, et l'offrir.
        let wanted = (!hidden && self.gemini_source().is_none())
            .then(|| used_pages(&uses.list, |e| e.sink == Sink::Google))
            .flatten();
        if let Some(pages) = &wanted {
            let text = tr!("models_page.google_gemini_isnt_declared_but_these");
            kit::callout_with(ui, pal().warn, &text, |ui| {
                let label = super::declared::add_gemini_label();
                if kit::button(ui, icons::KEY, label, Button::Quiet, true).clicked() {
                    self.open_add_gemini();
                }
            });
            ui.add_space(12.0);
        }
        let rows = self.online_rows();
        // Rien de déclaré : ce qu'on peut ajouter (déjà dit si une activité
        // attend Google Gemini).
        let said = rows.is_empty() && wanted.is_some();
        if !said {
            let empty = (
                icons::CLOUD,
                tr!("models_page.no_service_yet"),
                tr!("models_page.add_a_service_google_gemini_with"),
            );
            self.service_group(ui, ctx, &rows, uses, empty);
        }
        self.failures(ui, false);
    }

    /// Ce qui a échoué, sous les lignes des services concernés.
    fn failures(&self, ui: &mut Ui, here: bool) {
        for m in self.services_messages(here) {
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
                line(ui, tr!("models_page.reading_googles_models"), p.sub);
                return;
            }
            let text = match known {
                Some((n, age)) => {
                    let age = ago(age);
                    tr!("models_page.google_models_open_to_this_key")
                }
                None => tr!("models_page.googles_model_list_not_read_yet").to_owned(),
            };
            line(ui, &text, p.sub);
        });
        if let Some(e) = error {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(icons::WARNING)
                        .font(regular(14.0))
                        .color(p.warn),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(tr!("models_page.model_list_not_read_again_details"))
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
            tr!("common.on_this_computer"),
            tr!("models_page.what_they_process_doesnt_leave_this"),
            220.0,
            |ui| {
                if total > 0 {
                    let size = crate::i18n::size(total);
                    ui.label(
                        RichText::new(tr!("models_page.on_disk"))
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
                let models = role.models().iter().filter(|m| m.offered());
                for (i, &model) in models.enumerate() {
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
                RichText::new(tr!("models_page.your_servers"))
                    .font(semibold(14.5))
                    .color(pal().text),
            );
            ui.label(
                RichText::new(tr!("models_page.started_by_you_they_serve_their"))
                    .font(regular(12.8))
                    .color(pal().sub),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add = kit::button(
                    ui,
                    icons::PLUS,
                    super::declared::add_server_label(),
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
        let empty = (
            icons::DESKTOP,
            tr!("models_page.no_server_yet"),
            tr!("models_page.add_a_server_an_openai_or"),
        );
        self.service_group(ui, ctx, &rows, uses, empty);
        self.failures(ui, true);
    }

    /// Place prise par les modèles de voxbridge (pas ceux d'un autre
    /// programme).
    fn local_disk_total(&mut self) -> u64 {
        let others = POCKET_OTHERS.map(LocalModel::PocketLanguage);
        let listed = ROLES.iter().flat_map(|r| r.models()).copied();
        let models: Vec<LocalModel> = listed.chain(others).collect();
        self.local_models.taken(&models)
    }

    /// Un modèle de cette page est sur cet ordinateur (copie d'un autre
    /// programme comprise ; les bibliothèques de NVIDIA n'en sont pas un).
    pub(super) fn any_local_model(&mut self) -> bool {
        let listed: Vec<LocalModel> = ROLES.iter().flat_map(|r| r.models()).copied().collect();
        listed
            .into_iter()
            .filter(|&m| m != LocalModel::NvidiaLibraries)
            .any(|m| self.local_model_present(m))
            || POCKET_OTHERS
                .iter()
                .any(|&l| self.local_models.present(LocalModel::PocketLanguage(l)))
    }

    /// Les services de `rows`, ou `empty` (icône, titre, explication) quand
    /// il n'y en a pas.
    fn service_group(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        rows: &[RowView],
        uses: &Uses,
        (icon, title, detail): (&str, &str, &str),
    ) {
        kit::group(ui, |ui| {
            if rows.is_empty() {
                block(ui, icon, title, detail, None, |_| {});
            }
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                self.online_row(ui, ctx, row, uses);
            }
        });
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
                        RichText::new(tr!("models_page.other_pocket_languages"))
                            .font(regular(14.0))
                            .color(p.text),
                    );
                    let count = tr!("models_page.of_downloaded", POCKET_OTHERS.len());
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
        // Fermé sans qu'on l'ait demandé : rien à retenir, une langue qui
        // viendrait à manquer le dépliera.
        if toggle.clicked() || open {
            ui.data_mut(|d| d.insert_temp(id, open));
        }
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
        let view = self.line_view(model, uses);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(18, if depth > 0 { 9 } else { 12 }))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_min_height(28.0);
                    ui.add_space(INDENT * f32::from(depth));
                    let control = 250.0;
                    let width = (ui.available_width() - control - 16.0).max(160.0);
                    line_text(ui, model, &view, depth, width);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        self.line_control(ui, ctx, model, &view);
                    });
                });
                line_note(ui, &view, depth);
                if model == LocalModel::NvidiaLibraries {
                    self.nvidia_note(ui, ctx);
                }
            });
    }

    /// Bibliothèques de NVIDIA téléchargées, dont voxbridge ne se sert pas
    /// encore : ce qu'il y a à faire.
    fn nvidia_note(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let warn = pal().warn;
        let libraries = nvidia::libraries();
        if libraries == Libraries::NextLaunch || nvidia::copies() == Copies::OursNext {
            ui.add_space(6.0);
            kit::callout_with(ui, warn, tr!("nvidia.quit_and_reopen"), |ui| {
                if kit::button(ui, "", tr!("tray.quit"), Button::Quiet, true).clicked() {
                    self.ask_to_quit(ctx);
                }
            });
        } else if libraries == Libraries::Unusable {
            ui.add_space(6.0);
            kit::callout(ui, warn, tr!("nvidia.driver_missing"));
        }
    }

    /// Ce que la ligne d'un modèle montre.
    fn line_view(&mut self, model: LocalModel, uses: &Uses) -> LineView {
        let state = self.fetch_state(model);
        let used = uses.with_others(
            self.model_pages(model, &uses.list)
                .map(|pages| match model {
                    LocalModel::NvidiaLibraries => tr!("nvidia.speed_up"),
                    _ => serves(&pages),
                }),
            |o| super::local_models::other_model_pages(o, model).is_some(),
        );
        let size = match model {
            LocalModel::PocketLanguage(_) | LocalModel::Voice(LocalVoice::Pocket)
                if matches!(state, Fetch::Present) =>
            {
                Some(self.local_models.removable(model))
            }
            _ => model.sizes().map(|(_, disk)| disk),
        };
        let leftover = if matches!(state, Fetch::Running { .. }) {
            0
        } else {
            self.local_models.leftover(model)
        };
        LineView {
            in_use: self.local_model_in_use(model),
            foreign: model.foreign(),
            used,
            size,
            leftover,
            old: self.local_models.old(model),
            error: self.local_error(model),
            notice: self.local_notice(model),
            state,
        }
    }

    /// Le contrôle au bout de la ligne, de droite à gauche.
    fn line_control(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        model: LocalModel,
        view: &LineView,
    ) {
        let p = pal();
        let small = |text: &str| RichText::new(text).font(regular(12.8)).color(p.sub);
        match (&view.foreign, &view.state) {
            (_, Fetch::Running { fraction, done }) => {
                if kit::button(ui, "", tr!("common.cancel"), Button::Small, true).clicked() {
                    self.cancel_local_download(model);
                }
                let text = super::local_models::progress_text(*done);
                let size = vec2(150.0, 30.0);
                ui.allocate_ui_with_layout(size, Layout::top_down(Align::Max), |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(RichText::new(text).font(regular(12.0)).color(p.sub));
                    kit::progress_bar(ui, *fraction, 150.0);
                });
            }
            // Celles du système servent : celles de voxbridge restent un choix.
            _ if model == LocalModel::NvidiaLibraries && nvidia::system_chosen() => {
                let size = model.sizes().map(|(download, _)| download);
                self.get_button(ui, ctx, model, view, size, model.unusable());
                self.delete_leftover_button(ui, model, view.removable());
            }
            (Some((path, checked)), _) => {
                let aside = matches!(foreign_server_now(), Foreign::Aside(_));
                let text = if model == LocalModel::LlamaCpp && aside {
                    let size = model.sizes().map(|(download, _)| download);
                    self.get_button(ui, ctx, model, view, size, model.unusable());
                    tr!("models_page.another_programs_copy_failed")
                } else if *checked {
                    tr!("models_page.another_programs_copy_reused")
                } else {
                    tr!("models_page.checking")
                };
                ui.label(small(text))
                    .on_hover_text(super::local_models::home_relative(path));
                self.delete_leftover_button(ui, model, view.removable());
            }
            (None, Fetch::Present) => {
                if view.outdated() {
                    let size = model.sizes().map(|(download, _)| download);
                    self.get_button(ui, ctx, model, view, size, None);
                }
                let freed = crate::i18n::size(self.local_models.removable(model));
                let delete = kit::button(
                    ui,
                    icons::TRASH,
                    tr!("common.delete"),
                    Button::Small,
                    view.in_use.is_none(),
                )
                .on_hover_text(tr!("models_page.frees_after_confirmation"))
                .on_disabled_hover_text(view.in_use.unwrap_or_default());
                if delete.clicked() {
                    self.ask_local_delete(model, Delete::All);
                }
                if let Some(old) = view.old.as_ref().filter(|old| !old.serves) {
                    let freed = crate::i18n::size(old.size);
                    let label = tr!("models_page.delete_old");
                    if kit::button(ui, "", label, Button::Small, true)
                        .on_hover_text(tr!("models_page.frees_after_confirmation"))
                        .clicked()
                    {
                        self.ask_local_delete(model, Delete::Old);
                    }
                } else if let Some(size) = view.size.filter(|_| !view.outdated()) {
                    ui.label(small(&crate::i18n::size(size)));
                }
            }
            (
                None,
                Fetch::Absent {
                    size,
                    blocked,
                    busy,
                    ..
                },
            ) => {
                let busy = || {
                    busy.then(|| tr!("models_page.another_download_of_this_language_is").to_owned())
                };
                let why = blocked.clone().or_else(busy);
                self.get_button(ui, ctx, model, view, *size, why);
                self.delete_leftover_button(ui, model, view.removable());
            }
        }
    }

    /// « Télécharger », ou « Mettre à jour » quand une version précédente est
    /// là ; `why` : ce qui l'empêche.
    fn get_button(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        model: LocalModel,
        view: &LineView,
        size: Option<u64>,
        why: Option<String>,
    ) {
        let label = match size.map(crate::i18n::size) {
            Some(size) if view.old.is_some() => tr!("models_page.update", size),
            Some(size) => tr!("models_page.download", size),
            None => tr!("models_page.download_2").to_owned(),
        };
        let enabled = size.is_some() && why.is_none();
        let hint = if model == LocalModel::NvidiaLibraries && nvidia::system_chosen() {
            tr!("nvidia.instead_of_the_system")
        } else {
            tr!("models_page.checked_on_arrival_free_space_is")
        };
        let get = kit::button(ui, icons::DOWNLOAD_SIMPLE, &label, Button::Small, enabled)
            .on_hover_text(hint)
            .on_disabled_hover_text(why.unwrap_or_else(|| {
                tr!("models_page.not_downloadable_in_this_version_of").to_owned()
            }));
        if get.clicked() {
            self.start_local_download(model, ctx);
        }
    }

    /// « Supprimer » ce qu'un téléchargement arrêté ou une ancienne version a
    /// laissé.
    fn delete_leftover_button(&mut self, ui: &mut Ui, model: LocalModel, leftover: u64) {
        if leftover == 0 {
            return;
        }
        let freed = crate::i18n::size(leftover);
        let busy = self.local_models.shares_a_download(model);
        let delete = kit::button(ui, icons::TRASH, tr!("common.delete"), Button::Small, !busy)
            .on_hover_text(tr!("models_page.frees_after_confirmation"))
            .on_disabled_hover_text(tr!("models_page.another_download_of_this_language_is"));
        if delete.clicked() {
            self.ask_local_delete(model, Delete::All);
        }
    }
}

/// Décalage d'une ligne dépliée, par niveau.
const INDENT: f32 = 31.0;

/// Ce que la ligne d'un modèle de cet ordinateur montre.
struct LineView {
    state: Fetch,
    /// Pourquoi il ne peut pas être supprimé maintenant.
    in_use: Option<&'static str>,
    /// Copie d'un autre programme : son chemin, et si elle est vérifiée.
    foreign: Option<(PathBuf, bool)>,
    /// « Sert à : … ».
    used: Option<String>,
    size: Option<u64>,
    /// Place prise par un téléchargement arrêté avant la fin.
    leftover: u64,
    /// Une ancienne version, encore sur le disque.
    old: Option<Old>,
    error: Option<String>,
    notice: Option<String>,
}

impl LineView {
    /// Place que « Supprimer » rend d'un modèle absent.
    fn removable(&self) -> u64 {
        self.leftover + self.old.as_ref().map_or(0, |old| old.size)
    }

    /// Une version précédente sert, faute de la nouvelle.
    fn outdated(&self) -> bool {
        self.old.as_ref().is_some_and(|old| old.serves)
    }

    /// Ce qui sert, ou se téléchargerait, est la version attendue : ni une
    /// précédente, ni la copie d'un autre programme.
    fn is_expected(&self) -> bool {
        self.foreign.is_none() && !self.outdated()
    }

    /// Il vient, ou viendrait, d'un téléchargement ; les bibliothèques de
    /// NVIDIA se téléchargent même quand celles du système servent.
    fn is_downloaded(&self, model: LocalModel) -> bool {
        self.foreign.is_none() || model == LocalModel::NvidiaLibraries
    }

    /// La version précédente encore sur le disque, et ce qu'elle devient.
    fn old_version(&self) -> Option<String> {
        let Old {
            names,
            size,
            serves,
        } = self.old.as_ref()?;
        let size = crate::i18n::size(*size);
        let Some((old, version)) = names else {
            return Some(tr!("models_page.old_version_unnamed"));
        };
        Some(if *serves {
            tr!("models_page.old_version_serves")
        } else if self.foreign.is_some() || matches!(self.state, Fetch::Present) {
            tr!("models_page.old_version")
        } else {
            tr!("models_page.old_version_to_replace")
        })
    }

    /// À qui il sert, et la couleur de cette ligne : absent mais attendu, en
    /// orange ; présent et inutilisé, dit (pour décider d'une suppression),
    /// sauf sur une ligne dépliée.
    fn served(&self, nested: bool) -> Option<(&str, egui::Color32)> {
        let p = pal();
        let here = self.foreign.is_some() || !matches!(self.state, Fetch::Absent { .. });
        match &self.used {
            Some(used) if here => Some((used, p.faint)),
            Some(used) => Some((used, p.warn)),
            None if here && !nested => Some((unused(), p.faint)),
            None => None,
        }
    }
}

/// À gauche : le nom, ce que le modèle fait, d'où vient le fichier, à qui il
/// sert.
fn line_text(ui: &mut Ui, model: LocalModel, view: &LineView, depth: u8, width: f32) {
    let p = pal();
    let nested = depth > 0;
    // Ligne dépliée sans « Sert à » : un seul texte, centré à la main sur le
    // bouton (egui le poserait en haut).
    let single = nested && view.used.is_none() && view.leftover == 0;
    ui.vertical(|ui| {
        ui.set_max_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        if single {
            ui.add_space(5.0);
        }
        let mut title = LayoutJob::default();
        let format = |size, color| TextFormat::simple(regular(size), color);
        let size = if nested { 14.0 } else { 15.0 };
        title.append(&name(model), 0.0, format(size, p.text));
        if let Some(version) = model.version().filter(|_| view.is_expected()) {
            let version = tr!("models_page.version");
            title.append(&version, 8.0, format(12.8, p.faint));
        }
        let title = ui.label(title);
        if let Some(source) = model.source().filter(|_| view.is_downloaded(model)) {
            title.on_hover_text(tr!("models_page.downloaded_from"));
        }
        if !about(model).is_empty() {
            line(ui, about(model), p.sub);
        }
        if let Some(origin) = origin(model, view.foreign.as_ref()) {
            line(ui, &origin, p.faint);
        }
        if view.leftover > 0 {
            let size = crate::i18n::size(view.leftover);
            line(ui, &tr!("models_page.download_started"), p.faint);
        }
        if let Some(text) = view.old_version() {
            line(ui, &text, p.faint);
        }
        if let Some((used, color)) = view.served(nested) {
            line(ui, used, color);
        }
    });
}

/// D'où vient ce qui sert, quand ce n'est pas d'ici ou qu'il y a le choix.
fn origin(model: LocalModel, foreign: Option<&(PathBuf, bool)>) -> Option<String> {
    if model == LocalModel::NvidiaLibraries {
        return nvidia_origin(nvidia::copies(), nvidia::foreign());
    }
    let (path, _) = foreign.filter(|(_, checked)| *checked)?;
    let short = super::local_models::short_path(path);
    Some(tr!("models_page.reused_file"))
}

/// De même pour les bibliothèques de NVIDIA ; `system` : l'une de celles du
/// système, si elles servent.
fn nvidia_origin(copies: Copies, system: Option<&Path>) -> Option<String> {
    // Elles sont plusieurs : leur dossier.
    let folder = system.and_then(Path::parent);
    let short = folder.map_or_else(String::new, super::local_models::short_path);
    match copies {
        Copies::System => Some(tr!("nvidia.system_in_use")),
        Copies::SystemFirst => Some(tr!("nvidia.system_first")),
        Copies::OursThenSystem => Some(tr!("nvidia.ours_in_use").to_owned()),
        Copies::SystemNext => Some(tr!("nvidia.system_takes_over").to_owned()),
        Copies::One | Copies::OursNext => None,
    }
}

/// Sous le nom, à sa profondeur : l'erreur, sinon l'avis.
fn line_note(ui: &mut Ui, view: &LineView, depth: u8) {
    let indent = |ui: &mut Ui, add: &dyn Fn(&mut Ui)| {
        ui.horizontal(|ui| {
            ui.add_space(INDENT * f32::from(depth));
            ui.vertical(|ui| add(ui));
        });
    };
    if let Some(e) = &view.error {
        ui.add_space(6.0);
        indent(ui, &|ui| kit::callout(ui, pal().warn, e));
    } else if let Some(n) = &view.notice {
        ui.add_space(4.0);
        indent(ui, &|ui| line(ui, n, pal().sub));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use voxbridge_core::usages::Engine;

    /// Celles du système servent : leur dossier, et si celles de voxbridge
    /// resteraient derrière.
    #[test]
    fn the_nvidia_line_says_which_copy_serves() {
        let system = Path::new("/usr/lib/cuda/libcublasLt.so.12.4.5.8");
        let said = |copies| nvidia_origin(copies, Some(system)).unwrap();
        let (chosen, first) = (said(Copies::System), said(Copies::SystemFirst));
        assert!(chosen.contains("/usr/lib/cuda") && !chosen.contains("libcublasLt"));
        assert!(first.contains("/usr/lib/cuda") && first.contains("LD_LIBRARY_PATH"));
        assert!(!chosen.contains("LD_LIBRARY_PATH"));
        assert_eq!(nvidia_origin(Copies::One, None), None);
    }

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
        let shown: Vec<LocalModel> = ROLES
            .iter()
            .flat_map(|r| r.models().iter().copied())
            .chain(POCKET_OTHERS.map(LocalModel::PocketLanguage))
            .collect();
        let unique: HashSet<_> = shown.iter().collect();
        assert_eq!(unique.len(), shown.len(), "un modèle en double");
        // Tout ce qui se télécharge, une sorte de modèle par bras : une sorte
        // nouvelle sans bras ne compile pas.
        macro_rules! every {
            ($($kind:pat => $models:expr),+ $(,)?) => {{
                let _: fn(LocalModel) = |model| match model { $($kind => {})+ };
                [$($models),+].concat()
            }};
        }
        let all: Vec<LocalModel> = every!(
            LocalModel::Hibiki(_) => HibikiWeights::ALL.map(LocalModel::Hibiki).to_vec(),
            LocalModel::Voice(_) => LocalVoice::ALL.map(LocalModel::Voice).to_vec(),
            LocalModel::Asr(_) => AsrModel::ALL.map(LocalModel::Asr).to_vec(),
            LocalModel::D3Mini => vec![LocalModel::D3Mini],
            LocalModel::LlamaCpp => vec![LocalModel::LlamaCpp],
            LocalModel::NvidiaLibraries => vec![LocalModel::NvidiaLibraries],
            LocalModel::HyMt3 => vec![LocalModel::HyMt3],
            // Le français est la ligne de Pocket ; les autres langues, dépliées.
            LocalModel::PocketLanguage(_) => Language::ALL
                .into_iter()
                .filter(|&l| l != Language::French)
                .map(LocalModel::PocketLanguage)
                .collect(),
            // Une à une sous leur langue.
            LocalModel::PocketVoice(..) => Vec::new(),
        );
        for model in all {
            assert!(shown.contains(&model), "{model:?}");
        }
        // Chaque modèle d'un rôle dit ce qu'il fait.
        for role in ROLES {
            for &m in role.models() {
                assert!(!about(m).is_empty(), "{m:?}");
            }
        }
    }

    /// Attendu et absent : en orange. Présent et inutile : dit, sauf déplié.
    #[test]
    fn a_line_says_what_its_model_serves() {
        let absent = || Fetch::Absent {
            size: None,
            blocked: None,
            busy: false,
            error: None,
        };
        let view = |state, used: Option<&str>| LineView {
            state,
            in_use: None,
            foreign: None,
            used: used.map(str::to_owned),
            size: None,
            leftover: 0,
            old: None,
            error: None,
            notice: None,
        };
        let p = pal();
        let served = |v: LineView, nested| v.served(nested).map(|(t, c)| (t.to_owned(), c));
        let page = || Some("Dictée");
        assert_eq!(
            served(view(absent(), page()), false),
            Some(("Dictée".into(), p.warn))
        );
        assert_eq!(served(view(absent(), None), false), None);
        assert_eq!(
            served(view(Fetch::Present, page()), true),
            Some(("Dictée".into(), p.faint))
        );
        assert_eq!(
            served(view(Fetch::Present, None), false),
            Some((unused().into(), p.faint))
        );
        assert_eq!(served(view(Fetch::Present, None), true), None);
        let elsewhere = LineView {
            foreign: Some((PathBuf::from("/ailleurs"), true)),
            ..view(absent(), page())
        };
        // Sa version n'est pas celle que voxbridge télécharge.
        assert!(!elsewhere.is_expected());
        assert_eq!(served(elsewhere, false), Some(("Dictée".into(), p.faint)));
    }

    /// Une version précédente : elle sert encore, sera remplacée, ou traîne.
    #[test]
    fn a_line_says_what_becomes_of_the_old_version() {
        let line = |state, serves, named: bool| {
            let names = named.then(|| ("Silero 4".to_owned(), "Silero 6.3".to_owned()));
            let view = LineView {
                state,
                in_use: None,
                foreign: None,
                used: None,
                size: None,
                leftover: 0,
                old: Some(Old {
                    names,
                    size: 644_000,
                    serves,
                }),
                error: None,
                notice: None,
            };
            // Une seule version par ligne : la précédente est nommée dessous.
            assert_eq!(view.is_expected(), !serves);
            (view.outdated(), view.old_version().unwrap())
        };
        let absent = || Fetch::Absent {
            size: Some(1),
            blocked: None,
            busy: false,
            error: None,
        };
        let (old, version, size) = ("Silero 4", "Silero 6.3", crate::i18n::size(644_000));
        let serves = tr!("models_page.old_version_serves");
        assert_eq!(line(Fetch::Present, true, true), (true, serves));
        let replaced = tr!("models_page.old_version_to_replace");
        assert_eq!(line(absent(), false, true), (false, replaced));
        let left = tr!("models_page.old_version");
        assert_eq!(line(Fetch::Present, false, true), (false, left));
        let unnamed = tr!("models_page.old_version_unnamed");
        assert_eq!(line(absent(), false, false), (false, unnamed));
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
            Some("Sert à\u{a0}: Dictée, Lecture à voix haute (relais), Conversation.")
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
