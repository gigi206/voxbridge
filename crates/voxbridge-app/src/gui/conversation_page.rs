//! Page « Conversation » : ce qui se dit pendant un appel (le son d'une
//! appli, votre micro), écrit en direct et traduit si on le veut ; et
//! l'assistant, qui lit la conversation. Chaîne et listes de choix :
//! [`super::chain`].

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2,
};
use voxbridge_core::catalog::{Activity, EngineId, GeminiFamily, Slot};
use voxbridge_core::config::TranslatedView;
use voxbridge_core::transcript::{Track, Voice, Wording};
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::chain::{ChainState, Part, Tile, TileKind};
use super::subtitles::{HistoryView, Line, PartialLine, Phase, VoiceView, clock, shown_texts};
use super::{VoxApp, languages};
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::seance::lock_transcript;
use crate::subtitles::Source;
use crate::subtitles::colors::{speaker_colors, voice_color};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Conversation;
/// Largeur des listes ouvertes par un bouton.
const POPUP_WIDTH: f32 = 360.0;
/// Largeur d'une liste de langues.
const LANG_W: f32 = 190.0;
/// Largeur à partir de laquelle l'assistant se met à côté de la conversation.
pub(super) const TWO_COLUMNS: f32 = 860.0;
const COLUMN_GAP: f32 = 16.0;
/// Hauteur minimale de la liste des phrases.
const HISTORY_MIN: f32 = 140.0;

/// Où la séance se montre : dans la page, ou détachée dans sa fenêtre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Page,
    Window,
}

impl Place {
    /// Marge gardée sous la séance (la page a la sienne ; dans la fenêtre,
    /// elle est autour des panneaux).
    pub(super) fn margin(self) -> f32 {
        match self {
            Place::Page => f32::from(super::PAGE_BOTTOM),
            Place::Window => 0.0,
        }
    }
}

/// Marges intérieures des deux cadres de la séance.
pub(super) const CARD: Margin = Margin::symmetric(18, 14);

impl VoxApp {
    /// La page entière.
    pub(super) fn conversation_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        // Les listes des applis et des micros se relisent d'elles-mêmes.
        ctx.request_repaint_after(std::time::Duration::from_secs(2));
        let cs = self.conversation_state();
        let title = (
            ACTIVITY.title(),
            tr(
                "Ce qui se dit pendant un appel, écrit en direct ; l'assistant vous aide à répondre.",
                "What is said during a call, written live; the assistant helps you answer.",
                "实时写下通话中所说的话；助手帮您回答。",
            ),
        );
        let blocked = cs.blocked;
        let tiles = self.conversation_tiles(&cs);
        if cs.frozen {
            // Session ouverte : la chaîne (figée) tient sur une ligne sous le
            // titre, la conversation prend la place.
            self.frozen_title(ui, ctx, title.0, &tiles);
            ui.add_space(18.0);
            self.page_seance(ui, ctx);
            return;
        }
        // L'assistant peut tourner sans la conversation (sur une traduction).
        let buttons = self.title_buttons();
        self.page_title(ui, ACTIVITY, title, buttons, |app, ui| {
            app.conversation_button(ui, ctx, blocked, Place::Page);
            app.ask_button(ui);
        });
        // Séance arrêtée : elle reste devant (résumé, questions,
        // enregistrement) jusqu'à « Nouvelle séance » ; les réglages suivent.
        if self.seance.started_at().is_some() || self.seance_window.is_open() {
            ui.add_space(18.0);
            self.page_seance(ui, ctx);
            ui.add_space(30.0);
            ui.label(
                RichText::new(if self.conversation_wrote() {
                    tr(
                        "Reprendre la conversation",
                        "Resume the conversation",
                        "继续对话",
                    )
                } else {
                    tr(
                        "Démarrer la conversation",
                        "Start the conversation",
                        "开始对话",
                    )
                })
                .font(semibold(18.0))
                .color(pal().text),
            );
            ui.add_space(12.0);
        } else {
            ui.add_space(22.0);
        }
        self.conversation_languages(ui);
        ui.add_space(14.0);
        self.draw_chain(ui, &cs, &tiles, VoxApp::conversation_list);
        ui.add_space(12.0);
        self.chain_status(ui, ctx, &cs);
        self.assistant_section(ui, ctx);
    }

    /// La chaîne de la conversation, et ce qui l'empêche de démarrer.
    fn conversation_state(&mut self) -> ChainState {
        let phase = self.subtitles.phase();
        let app = self.cfg.subtitles.app.is_some();
        let mut cs = self.registry_state(ACTIVITY, app, phase == Phase::Running);
        cs.frozen = phase != Phase::Idle;
        if !app && !self.cfg.subtitles.mic_enabled {
            cs.block(
                tr(
                    "Choisissez qui écouter : cliquez sur « Qui ».",
                    "Choose who to listen to: click “Who”.",
                    "请选择要听的声音：点击“谁”。",
                )
                .to_owned(),
            );
        }
        if self.conversation_mic_absent() {
            cs.block(
                tr(
                    "Le micro choisi n'est pas branché : rebranchez-le, ou choisissez-en un autre dans « Qui ».",
                    "The chosen microphone isn't plugged in: plug it back in, or pick another one in “Who”.",
                    "所选麦克风未连接：请重新连接，或在“谁”中选择其他麦克风。",
                )
                .to_owned(),
            );
        }
        cs
    }

    /// Il manque quelque chose à la conversation pour démarrer.
    pub(super) fn conversation_blocked(&mut self) -> bool {
        self.conversation_state().blocked
    }

    /// La séance dans la page, ou, détachée, le moyen de la retrouver et
    /// ce qui a empêché ou arrêté la conversation (on vient de cliquer ici).
    fn page_seance(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if !self.seance_window.is_open() {
            self.live_area(ui, ctx);
            return;
        }
        self.conversation_failures(ui);
        // Ce que la séance dirait dans ses propres cadres.
        let assistant = self.assistant.errors();
        let screen = self.subtitles.overlay_error().map(str::to_owned);
        for e in assistant.iter().chain(&screen) {
            kit::callout(ui, pal().warn, e);
            ui.add_space(6.0);
        }
        self.detached_row(ui, ctx);
    }

    /// La conversation, et l'assistant à côté (en dessous si la page est
    /// étroite).
    fn live_area(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let width = ui.available_width();
        if width < TWO_COLUMNS {
            self.conversation_live(ui, Place::Page);
            ui.add_space(14.0);
            self.assistant_panel(ui, ctx, None);
            return;
        }
        let right = (width * 0.4).clamp(300.0, 460.0);
        let left = width - right - COLUMN_GAP;
        let top = ui.cursor().min;
        let column = |x: f32, w: f32| {
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_size(
                    egui::pos2(x, top.y),
                    egui::vec2(w, f32::MAX / 4.0),
                ))
                .layout(Layout::top_down(Align::Min))
        };
        let a = ui
            .scope_builder(column(top.x, left), |ui| {
                self.conversation_live(ui, Place::Page)
            })
            .response
            .rect;
        let b = ui
            .scope_builder(column(top.x + left + COLUMN_GAP, right), |ui| {
                self.assistant_panel(ui, ctx, Some(Place::Page))
            })
            .response
            .rect;
        ui.advance_cursor_after_rect(a.union(b));
    }

    /// Titre pendant la session : la chaîne en cours sur une ligne, à la
    /// place de ce que fait la page.
    fn frozen_title(&mut self, ui: &mut Ui, ctx: &egui::Context, title: &str, tiles: &[Tile]) {
        let p = pal();
        let buttons = self.title_buttons();
        ui.horizontal(|ui| {
            let room = (ui.available_width() - buttons).max(200.0);
            ui.vertical(|ui| {
                ui.set_max_width(room);
                ui.label(RichText::new(title).font(semibold(25.0)).color(p.text));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let shown = tiles.iter().filter(|t| t.kind != TileKind::Output);
                    for (n, tile) in shown.enumerate() {
                        // Flèche, icône et nom d'un bloc : passent à la ligne
                        // ensemble.
                        let mut item = egui::text::LayoutJob::default();
                        let format = |size, color| egui::TextFormat {
                            font_id: regular(size),
                            color,
                            valign: Align::Center,
                            ..Default::default()
                        };
                        if n > 0 {
                            item.append(icons::CARET_RIGHT, 0.0, format(11.0, p.faint));
                        }
                        let gap = if n > 0 { 6.0 } else { 0.0 };
                        item.append(tile.icon, gap, format(13.5, p.faint));
                        item.append(&tile.name, 6.0, format(13.5, p.sub));
                        ui.add(egui::Label::new(item).extend())
                            .on_hover_text(&tile.stage);
                    }
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.conversation_button(ui, ctx, false, Place::Page);
                self.ask_button(ui);
            });
        });
    }

    // ---- La conversation en direct ----

    /// Pourquoi la conversation n'a pas démarré, ou pourquoi une voie s'est
    /// arrêtée (session finie ; en marche, sa ligne le dit).
    fn conversation_failures(&self, ui: &mut Ui) {
        let p = pal();
        if let Some(e) = self.subtitles.start_error() {
            kit::callout(ui, p.warn, e);
            ui.add_space(10.0);
        }
        if self.subtitles.phase() != Phase::Idle {
            return;
        }
        for v in &self.subtitles.voice_views(&self.seance) {
            if let Some(e) = &v.failed {
                kit::callout(ui, p.warn, &format!("{} : {e}", self.voice_name(v)));
                ui.add_space(6.0);
            }
        }
    }

    pub(super) fn conversation_live(&mut self, ui: &mut Ui, place: Place) {
        let p = pal();
        let phase = self.subtitles.phase();
        self.conversation_failures(ui);
        let voices = self.subtitles.voice_views(&self.seance);
        let view = self.cfg.subtitles.translated_view;
        let history = self.subtitles.history(&self.seance, view, p);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(CARD)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.live_header(ui, phase, history.translated, place);
                if phase != Phase::Idle {
                    ui.add_space(6.0);
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for v in &voices {
                            self.voice_row(ui, v);
                        }
                    });
                }
                self.speaker_names_row(ui);
                ui.add_space(8.0);
                let mut fill = kit::Fill::new(ui, "sous_les_phrases");
                let room = fill.room(ui, f32::from(CARD.bottom) + place.margin());
                self.history_list(ui, &history, room, place);
                fill.listed(ui);
                ui.add_space(10.0);
                self.save_row(ui, phase, &history);
                fill.done(ui);
            });
    }

    /// La Conversation a écrit dans la séance (sinon, seules des
    /// traductions l'ont commencée).
    fn conversation_wrote(&self) -> bool {
        let t = self.seance.transcript();
        let t = lock_transcript(&t);
        t.entries()
            .iter()
            .any(|e| matches!(e.track, Track::Conversation(_)))
    }

    fn live_header(&mut self, ui: &mut Ui, phase: Phase, translated: bool, place: Place) {
        let p = pal();
        ui.horizontal(|ui| {
            if phase == Phase::Running {
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.0, p.live);
            }
            let title = match phase {
                // Une traduction peut écrire dans la séance sans elle.
                Phase::Idle if self.outgoing.running || self.incoming.running => {
                    tr("Séance en cours", "Session in progress", "会话进行中")
                }
                Phase::Idle if self.seance.started_at().is_none() => {
                    tr("Séance vide", "Empty session", "空会话")
                }
                Phase::Idle => tr("Séance en pause", "Session paused", "会话已暂停"),
                Phase::Starting => tr("Démarrage…", "Starting…", "正在启动…"),
                Phase::Running => tr("En direct", "Live", "实时"),
                Phase::Stopping => tr("Arrêt…", "Stopping…", "正在停止…"),
            };
            ui.label(RichText::new(title).font(semibold(16.0)).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = kit::button(
                    ui,
                    icons::SUBTITLES,
                    tr("Affichage", "Display", "显示"),
                    Button::Quiet,
                    true,
                );
                popup_under(&resp, |ui| self.display_options(ui, translated));
                if place == Place::Page {
                    self.detach_button(ui);
                }
            });
        });
        if let Some(why) = self.subtitles.overlay_error() {
            ui.add_space(6.0);
            kit::callout(ui, p.warn, why);
        }
    }

    /// L'affichage : à l'écran ou non, et le texte des phrases traduites.
    fn display_options(&mut self, ui: &mut Ui, translated: bool) {
        self.display_list(ui);
        if !translated {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(
            ui,
            tr("Phrases traduites", "Translated sentences", "已翻译的句子"),
        );
        let view = &mut self.cfg.subtitles.translated_view;
        for (value, name, detail) in [
            (
                TranslatedView::Both,
                tr("Les deux", "Both", "两者"),
                tr(
                    "Ce qui est dit, et sa traduction dessous.",
                    "What is said, and its translation below.",
                    "原话，下方附译文。",
                ),
            ),
            (
                TranslatedView::Translated,
                tr("La traduction", "The translation", "译文"),
                tr(
                    "Seulement la traduction.",
                    "Only the translation.",
                    "只显示译文。",
                ),
            ),
            (
                TranslatedView::Original,
                tr("L'original", "The original", "原文"),
                tr(
                    "Ce qui est dit, sans traduction.",
                    "What is said, without translation.",
                    "只显示原话。",
                ),
            ),
        ] {
            if kit::choice(ui, *view == value, name, detail, None, None, true).clicked() {
                *view = value;
            }
        }
    }

    /// Nom d'une voie : l'appli, ou vous.
    fn voice_name(&self, v: &VoiceView) -> String {
        match &v.source {
            Source::App(app) => app.clone(),
            Source::Mic(_) => tr("Vous", "You", "您").to_owned(),
        }
    }

    /// Une voie : qui, d'où, le moteur, le son ; ce qu'elle signale dessous.
    fn voice_row(&self, ui: &mut Ui, v: &VoiceView) {
        let p = pal();
        let color = voice_color(v.voice, p);
        let detail = match &v.source {
            Source::App(_) if self.cfg.subtitles.speakers => match v.speakers {
                0 => tr(
                    "aucune voix reconnue pour l'instant",
                    "no voice recognised yet",
                    "尚未识别出声音",
                )
                .to_owned(),
                1 => tr("1 voix reconnue", "1 voice recognised", "已识别 1 个声音").to_owned(),
                n => tr(
                    format!("{n} voix reconnues"),
                    format!("{n} voices recognised"),
                    format!("已识别 {n} 个声音"),
                ),
            },
            Source::App(_) => String::new(),
            Source::Mic(Some(mic)) => self
                .nodes
                .iter()
                .find(|n| &n.name == mic)
                .map_or_else(|| mic.clone(), |n| n.description.clone()),
            Source::Mic(None) => {
                tr("micro par défaut", "default microphone", "默认麦克风").to_owned()
            }
        };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.0, color);
            ui.label(
                RichText::new(self.voice_name(v))
                    .font(semibold(13.5))
                    .color(p.text),
            );
            if !detail.is_empty() {
                ui.label(RichText::new(detail).font(regular(12.8)).color(p.sub));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, tone) = match (&v.failed, v.engine) {
                    (Some(_), _) => (tr("arrêtée", "stopped", "已停止").to_owned(), p.warn),
                    (None, Some(engine)) => (engine.to_owned(), p.sub),
                    (None, None) => (tr("chargement…", "loading…", "加载中…").to_owned(), p.warn),
                };
                if let Some(db) = v.db.filter(|_| v.failed.is_none()) {
                    mini_meter(ui, db);
                    ui.add_space(4.0);
                }
                ui.label(RichText::new(text).font(regular(12.8)).color(tone));
            });
        });
        let hint = |ui: &mut Ui, text: &str, color| {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.add(
                    egui::Label::new(RichText::new(text).font(regular(12.5)).color(color)).wrap(),
                );
            });
        };
        if let Some(e) = &v.failed {
            hint(ui, e, p.warn);
        } else if v.no_stream {
            hint(
                ui,
                tr(
                    "Aucun son de cette appli pour l'instant : lecture arrêtée, ou appli fermée.",
                    "No sound from this app for now: playback stopped, or app closed.",
                    "该应用暂时没有声音：播放已停止，或应用已关闭。",
                ),
                p.warn,
            );
        } else if v.silent && v.engine.is_some() {
            hint(ui, tr("Silence.", "Silence.", "静音。"), p.faint);
        }
        if let Some(notice) = &v.notice {
            hint(ui, notice, p.faint);
        }
    }

    /// Un champ par voix reconnue de l'appli, pour lui donner un nom.
    fn speaker_names_row(&mut self, ui: &mut Ui) {
        let p = pal();
        let t = self.seance.transcript();
        let mut names: Vec<String> = {
            let t = lock_transcript(&t);
            (1..=t.speakers(Voice::Them))
                .map(|n| t.speaker_name(Voice::Them, n).to_owned())
                .collect()
        };
        if names.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr("Noms", "Names", "名字")).font(regular(13.0)).color(p.sub))
                .on_hover_text(tr(
                    "Le nom remplace « Interlocuteur 1 » partout : dans la conversation, à l'écran, dans l'enregistrement et sur les fiches de l'assistant. Il n'est jamais envoyé en ligne. Le même nom donné à deux voix les réunit.",
                    "The name replaces “Interlocuteur 1” everywhere: in the conversation, on screen, in the saved file and on the assistant's cards. It is never sent online. Giving two voices the same name merges them.",
                    "名字会在所有地方替换“Interlocuteur 1”：对话中、屏幕上、保存的文件和助手的提示卡上。名字从不发送到网上。给两个声音起同一个名字会将它们合并。",
                ));
            let colors = speaker_colors(p);
            for (i, name) in names.iter_mut().enumerate() {
                let color = colors[i % colors.len()];
                let visuals = ui.visuals_mut();
                visuals.weak_text_color = Some(kit::mix(p.surface, color, 0.7));
                visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, kit::mix(p.surface, color, 0.5));
                visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, color);
                visuals.widgets.active.bg_stroke = Stroke::new(1.0, color);
                visuals.selection.stroke.color = color;
                visuals.selection.bg_fill = kit::mix(p.surface, color, 0.25);
                let field = egui::TextEdit::singleline(name)
                    .id_salt(("conv_nom", i))
                    .hint_text(tr(
                        format!("Interlocuteur {}", i + 1),
                        format!("Speaker {}", i + 1),
                        format!("发言人 {}", i + 1),
                    ))
                    .char_limit(40)
                    .desired_width(130.0)
                    .text_color(color);
                if ui.add(field).changed() {
                    lock_transcript(&t).name_speaker(Voice::Them, i + 1, name);
                }
            }
        });
    }

    /// Les phrases : heure, voix quand elle change, texte et traduction ;
    /// sur `room` points de haut, passage cité et cadre compris.
    fn history_list(&mut self, ui: &mut Ui, h: &HistoryView, room: f32, place: Place) {
        let p = pal();
        let view = self.cfg.subtitles.translated_view;
        let cited = self.subtitles.cited();
        let top = ui.cursor().top();
        let mut back = false;
        if cited {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr("Passage cité", "Quoted passage", "引用的段落"))
                        .font(regular(12.8))
                        .color(p.sub),
                );
                back = kit::button(
                    ui,
                    "",
                    tr(
                        "Revenir aux dernières phrases",
                        "Back to the latest sentences",
                        "回到最新的句子",
                    ),
                    Button::Quiet,
                    true,
                )
                .clicked();
            });
            ui.add_space(4.0);
        }
        if back {
            self.subtitles.cite(None);
        }
        // Sur le passage cité ou, sans lui (« Revenir » vient de le
        // retirer), en bas et d'un coup : en chemin, la liste ne suivrait
        // plus les nouvelles phrases.
        let to_place = self.subtitles.take_place();
        let to_end = to_place && !self.subtitles.cited();
        let margin = Margin::symmetric(14, 10);
        let room = room - (ui.cursor().top() - top) - margin.sum().y;
        egui::Frame::new()
            .fill(p.well)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(margin)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("conv_historique")
                    .max_height(room.max(HISTORY_MIN))
                    .min_scrolled_height(HISTORY_MIN)
                    .stick_to_bottom(!cited)
                    .animated(!to_end)
                    // Dans la fenêtre, le cadre va toujours jusqu'en bas.
                    .auto_shrink([false, place == Place::Page])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if h.before > 0 {
                            faint(
                                ui,
                                &tr(
                                    format!(
                                        "{} phrases plus anciennes : dans l'enregistrement.",
                                        h.before
                                    ),
                                    format!("{} older sentences: in the saved file.", h.before),
                                    format!("还有 {} 句更早的句子：见保存的文件。", h.before),
                                ),
                            );
                        }
                        if h.lines.is_empty() && h.partials.is_empty() {
                            faint(
                                ui,
                                tr(
                                    "Les phrases s'écrivent ici, au fil de la conversation.",
                                    "Sentences are written here as the conversation goes.",
                                    "对话进行时，句子会写在这里。",
                                ),
                            );
                        }
                        history_lines(ui, h, view, to_place && !to_end);
                        let after = h.total - h.before - h.lines.len();
                        if after > 0 {
                            faint(
                                ui,
                                &tr(
                                    format!("{after} phrases plus récentes."),
                                    format!("{after} more recent sentences."),
                                    format!("还有 {after} 句更新的句子。"),
                                ),
                            );
                        }
                        if to_end {
                            ui.scroll_to_cursor(Some(Align::BOTTOM));
                        }
                    });
            });
    }

    /// Enregistrer (.txt ou .srt), « Nouvelle séance », le nombre de
    /// phrases, le résultat.
    fn save_row(&mut self, ui: &mut Ui, phase: Phase, h: &HistoryView) {
        let p = pal();
        // Pendant l'ouverture ou l'arrêt, la transcription n'est pas complète.
        let can_save = h.total > 0 && matches!(phase, Phase::Idle | Phase::Running);
        let mut wanted = None;
        let mut renew = false;
        ui.horizontal(|ui| {
            let resp = kit::button(
                ui,
                icons::FLOPPY_DISK,
                tr("Enregistrer", "Save", "保存"),
                Button::Quiet,
                can_save,
            );
            popup_under(&resp, |ui| {
                kit::popup_title(
                    ui,
                    tr("Enregistrer", "Save", "保存"),
                    tr(
                        "Dans Documents (sinon le dossier personnel), sans rien remplacer.",
                        "In Documents (or else the home folder), without replacing anything.",
                        "保存在“文档”中（否则为主目录），不会覆盖任何文件。",
                    ),
                );
                for (ext, name, detail) in [
                    (
                        "txt",
                        tr("Texte (.txt)", "Text (.txt)", "文本 (.txt)"),
                        tr(
                            "Une ligne par phrase, avec l'heure et la voix.",
                            "One line per sentence, with time and voice.",
                            "每句一行，包含时间和说话人。",
                        ),
                    ),
                    (
                        "srt",
                        tr("Sous-titres (.srt)", "Subtitles (.srt)", "字幕 (.srt)"),
                        tr(
                            "Horodatés, pour un lecteur vidéo.",
                            "Timed, for a video player.",
                            "带时间轴，适用于视频播放器。",
                        ),
                    ),
                ] {
                    if kit::choice(ui, false, name, detail, None, None, true).clicked() {
                        wanted = Some(ext);
                        ui.close();
                    }
                }
                if h.translated {
                    ui.add_space(6.0);
                    let s = &mut self.cfg.subtitles;
                    if kit::check(
                        ui,
                        s.export_translated,
                        tr("Avec la traduction", "With the translation", "使用译文"),
                        tr(
                            "Sinon, ce qui a été dit, sans traduction.",
                            "Otherwise, what was said, untranslated.",
                            "否则保存原话，不含译文。",
                        ),
                        true,
                    )
                    .clicked()
                    {
                        s.export_translated = !s.export_translated;
                    }
                }
            });
            let started = self.seance.started_at().is_some();
            renew = started && new_seance_button(ui, !self.seance_busy());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let count = match h.total {
                    0 => String::new(),
                    1 => tr("1 phrase", "1 sentence", "1 句").to_owned(),
                    n => tr(
                        format!("{n} phrases"),
                        format!("{n} sentences"),
                        format!("{n} 句"),
                    ),
                };
                ui.label(RichText::new(count).font(regular(12.8)).color(p.faint));
            });
        });
        if let Some(ext) = wanted {
            let wording = if self.cfg.subtitles.export_translated {
                Wording::Translated
            } else {
                Wording::Original
            };
            self.subtitles.save_as(&self.seance, ext, wording);
        }
        // Une traduction a pu démarrer pendant que la bulle était ouverte.
        if renew && !self.seance_busy() {
            self.new_seance();
            return;
        }
        match self.subtitles.saved() {
            Some(Ok(path)) => {
                ui.add_space(6.0);
                kit::hint(
                    ui,
                    &tr(
                        format!("Enregistré : {}", path.display()),
                        format!("Saved: {}", path.display()),
                        format!("已保存：{}", path.display()),
                    ),
                );
            }
            Some(Err(e)) => {
                ui.add_space(6.0);
                kit::callout(ui, p.warn, e);
            }
            None => {}
        }
        if phase == Phase::Idle && h.total > 0 {
            ui.add_space(4.0);
            kit::hint(
                ui,
                tr(
                    "Gardée en mémoire jusqu'à « Nouvelle séance », arrêts et reprises compris : rien n'est écrit sur le disque sans « Enregistrer ».",
                    "Kept in memory until “New session”, through stops and restarts: nothing is written to disk without “Save”.",
                    "保留在内存中直到点“新会话”，停止和重新开始都不影响：不点“保存”就不会写入磁盘。",
                ),
            );
        }
    }

    /// « Démarrer » : l'assistant part avec la conversation s'il le peut ;
    /// sinon elle démarre seule (la raison est dite sous l'assistant). Déjà
    /// lancé sur la séance (une traduction), il lira aussi la conversation.
    pub(super) fn start_conversation(&mut self, ctx: &egui::Context) {
        if !self.assistant.busy() {
            if self.assistant_ready() {
                self.start_assistant();
            } else {
                self.assistant.forget();
            }
        }
        self.start_subtitles(ctx);
    }

    /// « Demander », à portée même quand le panneau de l'assistant est sous
    /// la conversation ; rien si l'assistant n'est pas lancé en mode
    /// sollicité.
    pub(super) fn ask_button(&mut self, ui: &mut Ui) {
        if !self.can_ask() {
            return;
        }
        let asked = kit::button(
            ui,
            icons::LIGHTBULB,
            tr("Demander", "Ask", "询问"),
            Button::Quiet,
            self.assistant.view().running,
        )
        .on_hover_text(tr(
            "Ce que vous pouvez répondre à la dernière réplique, aussi à l'écran.",
            "What you could answer to the last line, also on screen.",
            "可以如何回答最后一句话，也会显示在屏幕上。",
        ))
        .clicked();
        if asked {
            self.assistant.ask();
        }
    }

    fn can_ask(&self) -> bool {
        self.assistant.launched() && self.cfg.assistant.solicited
    }

    /// Place des boutons du titre.
    fn title_buttons(&self) -> f32 {
        if self.can_ask() { 310.0 } else { 170.0 }
    }

    /// Démarrer ou arrêter la conversation ; dans la barre de titre de la
    /// Séance, aux dimensions des autres boutons.
    pub(super) fn conversation_button(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        blocked: bool,
        place: Place,
    ) {
        let (start_look, stop_look) = match place {
            Place::Page => (Button::Primary, Button::Stop),
            Place::Window => (Button::Confirm, Button::Danger),
        };
        match self.subtitles.phase() {
            Phase::Idle => {
                let start = kit::button(
                    ui,
                    icons::PLAY,
                    tr("Démarrer", "Start", "开始"),
                    start_look,
                    !blocked,
                );
                let start = if blocked {
                    start.on_disabled_hover_text(match place {
                        Place::Page => tr(
                            "Il manque quelque chose : voir sous la chaîne.",
                            "Something is missing: see below the chain.",
                            "还缺少一些设置：请看流程下方。",
                        ),
                        Place::Window => tr(
                            "Il manque quelque chose : voir la page Conversation.",
                            "Something is missing: see the Conversation page.",
                            "还缺少一些设置：请看“对话”页面。",
                        ),
                    })
                } else {
                    start
                };
                if start.clicked() {
                    self.start_conversation(ctx);
                }
            }
            Phase::Starting => {
                kit::button(
                    ui,
                    icons::PLAY,
                    tr("Démarrage…", "Starting…", "正在启动…"),
                    start_look,
                    false,
                );
            }
            Phase::Running => {
                let stop = kit::button(
                    ui,
                    icons::STOP,
                    tr("Arrêter", "Stop", "停止"),
                    stop_look,
                    true,
                );
                if stop.clicked() {
                    self.subtitles.request_stop();
                }
            }
            Phase::Stopping => {
                kit::button(
                    ui,
                    icons::STOP,
                    tr("Arrêt…", "Stopping…", "正在停止…"),
                    stop_look,
                    false,
                );
            }
        }
    }

    fn conversation_mic_absent(&self) -> bool {
        let s = &self.cfg.subtitles;
        let mics = self.mics();
        s.mic_enabled
            && s.mic
                .as_ref()
                .is_some_and(|m| !mics.iter().any(|(n, _)| n == m))
    }

    // ---- Langues ----

    /// Sa langue, la vôtre, et la traduction de ce qu'il dit : sur une
    /// ligne si la place suffit, sinon la traduction dessous.
    fn conversation_languages(&mut self, ui: &mut Ui) {
        let p = pal();
        let s = &self.cfg.subtitles;
        let (app, mic) = (s.app.is_some(), s.mic_enabled);
        if !app && !mic {
            return;
        }
        let labels = [
            tr("Sa langue", "Their language", "对方语言"),
            tr("Votre langue", "Your language", "您的语言"),
            tr("Traduire en", "Translate into", "翻译成"),
        ];
        let width = |ui: &Ui, text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), regular(13.5), Color32::WHITE)
                .size()
                .x
        };
        let group = |ui: &Ui, i: usize| width(ui, labels[i]) + 8.0 + LANG_W;
        let shown: Vec<usize> = [(0, app), (1, mic), (2, app)]
            .into_iter()
            .filter_map(|(i, on)| on.then_some(i))
            .collect();
        let total: f32 = shown.iter().map(|&i| group(ui, i)).sum::<f32>()
            + 24.0 * (shown.len().saturating_sub(1)) as f32;
        let one_row = total <= ui.available_width();
        let engines = self.cfg.subtitles.engine.local();
        let label = |ui: &mut Ui, text: &str| {
            ui.label(egui::RichText::new(text).font(regular(13.5)).color(p.sub));
        };
        let draw = |ui: &mut Ui, i: usize, s: &mut voxbridge_core::config::SubtitlesConfig| {
            label(ui, labels[i]);
            ui.allocate_ui(vec2(LANG_W, 30.0), |ui| match i {
                0 => {
                    languages::speech_lang_combo(ui, "conv_sa_langue", &mut s.app_language, engines)
                }
                1 => languages::speech_lang_combo(
                    ui,
                    "conv_votre_langue",
                    &mut s.mic_language,
                    engines,
                ),
                _ => {
                    let mut choice = s.translate.then(|| s.translate_language.clone());
                    languages::optional_lang_combo(
                        ui,
                        "conv_traduire_en",
                        &mut choice,
                        tr("pas de traduction", "No translation", "不翻译"),
                    );
                    s.translate = choice.is_some();
                    if let Some(lang) = choice {
                        s.translate_language = lang;
                    }
                }
            });
        };
        let s = &mut self.cfg.subtitles;
        if one_row {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (n, &i) in shown.iter().enumerate() {
                    if n > 0 {
                        ui.add_space(16.0);
                    }
                    draw(ui, i, s);
                }
            });
        } else {
            let (spoken, translation): (Vec<usize>, Vec<usize>) =
                shown.iter().partition(|&&i| i < 2);
            for row in [spoken, translation] {
                if row.is_empty() {
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (n, &i) in row.iter().enumerate() {
                        if n > 0 {
                            ui.add_space(16.0);
                        }
                        draw(ui, i, s);
                    }
                });
                ui.add_space(6.0);
            }
        }
    }

    // ---- La chaîne ----

    fn conversation_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let s = &self.cfg.subtitles;
        let apps = self.apps_playing();
        let mics = self.mics();
        let app_state = |app: &str| {
            if apps.iter().any(|a| a == app) {
                tr("Joue du son.", "Playing sound.", "正在播放声音。")
            } else {
                tr(
                    "Silencieuse pour l'instant.",
                    "Silent for now.",
                    "暂时没有声音。",
                )
            }
        };
        let mic_name = || match &s.mic {
            None => self.default_mic(&mics).unwrap_or_else(|| {
                tr("Micro par défaut", "Default microphone", "默认麦克风").into()
            }),
            Some(m) => mics.iter().find(|(n, _)| n == m).map_or_else(
                || tr("Micro absent", "Microphone missing", "麦克风未连接").to_owned(),
                |(_, d)| d.clone(),
            ),
        };
        let (name, detail) = match (&s.app, s.mic_enabled) {
            (Some(app), true) => (
                tr(
                    format!("{app} et vous"),
                    format!("{app} and you"),
                    format!("{app} 和您"),
                ),
                app_state(app).to_owned(),
            ),
            (Some(app), false) => (app.clone(), app_state(app).to_owned()),
            (None, true) => (tr("Vous", "You", "您").to_owned(), mic_name()),
            (None, false) => (
                tr("À choisir", "Pick one", "请选择").to_owned(),
                tr(
                    "L'appli de l'appel, votre micro, ou les deux.",
                    "The call app, your microphone, or both.",
                    "通话应用、您的麦克风，或两者。",
                )
                .to_owned(),
            ),
        };
        let wanting = (s.app.is_none() && !s.mic_enabled) || self.conversation_mic_absent();
        let mut tiles = vec![Tile {
            kind: TileKind::Source,
            icon: icons::CHATS,
            stage: tr("Qui", "Who", "谁").into(),
            name,
            detail,
            badge: None,
            wanting,
        }];
        tiles.extend(self.engine_tiles(cs));
        let overlay = self.cfg.subtitles.overlay;
        tiles.push(Tile {
            kind: TileKind::Output,
            icon: icons::SUBTITLES,
            stage: tr("Affichage", "Display", "显示").into(),
            name: if overlay {
                tr("Fenêtre et écran", "Window and screen", "窗口和屏幕")
            } else {
                tr("Cette fenêtre", "This window", "本窗口")
            }
            .into(),
            detail: if overlay {
                tr(
                    "Aussi en bas de l'écran.",
                    "Also at the bottom of the screen.",
                    "也显示在屏幕底部。",
                )
            } else {
                tr(
                    "Seulement dans voxbridge.",
                    "Only in voxbridge.",
                    "只在 voxbridge 中。",
                )
            }
            .into(),
            badge: None,
            wanting: false,
        });
        tiles
    }

    /// Listes des extrémités, et ce qui s'ajoute sous celles des moteurs.
    fn conversation_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        if part == Part::Top {
            return;
        }
        match kind {
            TileKind::Source => self.who_list(ui),
            TileKind::Output => self.display_list(ui),
            TileKind::Engine(Slot::Listen) => self.listen_extras(ui),
            TileKind::Engine(Slot::Speakers) => self.speakers_extras(ui),
            TileKind::Engine(_) | TileKind::Backup(_) => {}
        }
    }

    fn who_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Qui écouter", "Who to listen to", "要听谁"),
            tr(
                "Les voix à écrire : l'appli de l'appel, votre micro, ou les deux.",
                "The voices to write: the call app, your microphone, or both.",
                "要写下的声音：通话应用、您的麦克风，或两者。",
            ),
        );
        let apps = self.apps_playing();
        let mics = self.mics();
        let default = self.default_mic(&mics).unwrap_or_default();
        let s = &mut self.cfg.subtitles;
        let max = ui.ctx().content_rect().height() * 0.6;
        egui::ScrollArea::vertical()
            .id_salt("conv_qui")
            .max_height(max)
            .show(ui, |ui| {
                kit::list_label(
                    ui,
                    tr(
                        "L'interlocuteur · le son d'une appli",
                        "The other side · an app's sound",
                        "对方 · 应用的声音",
                    ),
                );
                if kit::choice(
                    ui,
                    s.app.is_none(),
                    tr("Personne", "No one", "无"),
                    tr(
                        "Seulement votre micro.",
                        "Only your microphone.",
                        "只用您的麦克风。",
                    ),
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.app = None;
                }
                if let Some(current) = s.app.clone().filter(|a| !apps.contains(a)) {
                    kit::choice(
                        ui,
                        true,
                        &current,
                        tr(
                            "Silencieuse pour l'instant.",
                            "Silent for now.",
                            "暂时没有声音。",
                        ),
                        None,
                        None,
                        true,
                    );
                }
                for app in &apps {
                    let selected = s.app.as_deref() == Some(app.as_str());
                    if kit::choice(
                        ui,
                        selected,
                        app,
                        tr("Joue du son.", "Playing sound.", "正在播放声音。"),
                        None,
                        None,
                        true,
                    )
                    .clicked()
                    {
                        s.app = Some(app.clone());
                    }
                }
                if apps.is_empty() && s.app.is_none() {
                    kit::hint(
                        ui,
                        tr(
                            "Aucune appli ne joue de son : lancez l'appel, la liste se met à jour.",
                            "No app is playing sound: start the call, the list updates itself.",
                            "没有应用在播放声音：开始通话后列表会自动更新。",
                        ),
                    );
                }
                if s.app.is_some() {
                    ui.add_space(4.0);
                    if kit::check(
                        ui,
                        s.speakers,
                        tr("Plusieurs personnes", "Several people", "多人"),
                        tr(
                            "Visio à plusieurs : les voix sont distinguées.",
                            "Group call: the voices are told apart.",
                            "多人视频通话：区分不同的声音。",
                        ),
                        true,
                    )
                    .clicked()
                    {
                        s.speakers = !s.speakers;
                    }
                }
                ui.add_space(6.0);
                kit::list_label(
                    ui,
                    tr("Vous · votre micro", "You · your microphone", "您 · 您的麦克风"),
                );
                if kit::choice(
                    ui,
                    !s.mic_enabled,
                    tr("Pas mon micro", "Not my microphone", "不用我的麦克风"),
                    "",
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.mic_enabled = false;
                }
                if let Some(absent) = s
                    .mic
                    .clone()
                    .filter(|m| s.mic_enabled && !mics.iter().any(|(n, _)| n == m))
                {
                    kit::choice(
                        ui,
                        true,
                        tr("Micro absent", "Microphone missing", "麦克风未连接"),
                        &absent,
                        None,
                        None,
                        true,
                    );
                }
                if kit::choice(
                    ui,
                    s.mic_enabled && s.mic.is_none(),
                    tr("Micro par défaut", "Default microphone", "默认麦克风"),
                    &default,
                    None,
                    None,
                    true,
                )
                .clicked()
                {
                    s.mic_enabled = true;
                    s.mic = None;
                }
                for (name, description) in &mics {
                    let selected = s.mic_enabled && s.mic.as_deref() == Some(name.as_str());
                    if kit::choice(ui, selected, description, "", None, None, true).clicked() {
                        s.mic_enabled = true;
                        s.mic = Some(name.clone());
                    }
                }
                if s.mic_enabled && s.app.is_some() {
                    ui.add_space(4.0);
                    kit::hint(
                        ui,
                        tr(
                            "Gardez un casque : sinon votre micro entend aussi l'interlocuteur.",
                            "Keep headphones on: otherwise your microphone also hears the other side.",
                            "请戴耳机：否则您的麦克风也会听到对方。",
                        ),
                    );
                }
            });
    }

    fn display_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Affichage", "Display", "显示"),
            tr(
                "Où les phrases s'écrivent ; se change aussi en marche.",
                "Where the sentences are written; can change while running.",
                "句子显示的位置；运行中也可更改。",
            ),
        );
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.overlay,
            tr("Cette fenêtre", "This window", "本窗口"),
            tr(
                "Les phrases s'écrivent seulement dans voxbridge.",
                "Sentences are written only in voxbridge.",
                "句子只显示在 voxbridge 中。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.overlay = false;
            ui.close();
        }
        if kit::choice(
            ui,
            s.overlay,
            tr("Aussi à l'écran", "Also on screen", "也显示在屏幕上"),
            tr(
                "Les dernières phrases en bas de l'écran, par-dessus les fenêtres.",
                "The latest sentences at the bottom of the screen, over the windows.",
                "最新的句子显示在屏幕底部，位于所有窗口之上。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.overlay = true;
            ui.close();
        }
        if let Some(why) = self.subtitles.overlay_error() {
            ui.add_space(6.0);
            kit::callout(ui, pal().warn, why);
        }
    }

    /// Sous la liste de l'écoute : le relais sur cet ordinateur, derrière
    /// Gemini.
    fn listen_extras(&mut self, ui: &mut Ui) {
        let gemini = catalog_listen(self) == Some(EngineId::Gemini(GeminiFamily::Transcribe));
        if !gemini {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr("Relais", "Backup", "备用"));
        let s = &mut self.cfg.subtitles;
        if kit::check(
            ui,
            s.fallback,
            tr(
                "Sur cet ordinateur si Gemini échoue",
                "On this computer if Gemini fails",
                "Gemini 出错时改用本机",
            ),
            tr(
                "Cohere, sinon Nemotron, prend la suite s'il est installé.",
                "Cohere, or else Nemotron, takes over if installed.",
                "如已安装，由 Cohere（或 Nemotron）接替。",
            ),
            true,
        )
        .clicked()
        {
            s.fallback = !s.fallback;
        }
    }

    /// Sous la liste des interlocuteurs : où calculer la distinction
    /// précise.
    fn speakers_extras(&mut self, ui: &mut Ui) {
        let precise =
            self.cfg.subtitles.speaker_engine == voxbridge_core::config::SpeakerEngine::Precise;
        if !(precise && GPU_BUILD) {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr("Calcul", "Computed on", "计算位置"));
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.speakers_gpu,
            tr("Processeur", "Processor", "处理器"),
            tr(
                "Quatre cœurs de plus que l'écoute ; avec Cohere, le texte peut arriver plus tard.",
                "Four more cores than listening; with Cohere, text may arrive later.",
                "比识别多占用四个核心；使用 Cohere 时文字可能更晚出现。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.speakers_gpu = false;
        }
        if kit::choice(
            ui,
            s.speakers_gpu,
            tr("Carte graphique", "Graphics card", "显卡"),
            tr(
                "NVIDIA ; un peu de sa mémoire.",
                "NVIDIA; a little of its memory.",
                "NVIDIA；占用少量显存。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            s.speakers_gpu = true;
        }
    }
}

/// Liste qui s'ouvre sous un bouton.
fn popup_under(resp: &egui::Response, add: impl FnOnce(&mut Ui)) {
    egui::Popup::from_toggle_button_response(resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::BOTTOM_START)
        .gap(6.0)
        .frame(kit::popup_frame())
        .width(POPUP_WIDTH)
        .show(|ui| {
            ui.set_width(POPUP_WIDTH);
            ui.spacing_mut().item_spacing.y = 2.0;
            add(ui);
        });
}

/// Jauge du son d'une voie, en petit (−60 à 0 dBFS).
fn mini_meter(ui: &mut Ui, db: f32) {
    let p = pal();
    let (r, _) = ui.allocate_exact_size(vec2(90.0, 6.0), Sense::hover());
    ui.painter().rect_filled(r, CornerRadius::same(3), p.well);
    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = r;
        fill.set_width(r.width() * fraction);
        ui.painter()
            .rect_filled(fill, CornerRadius::same(3), p.local);
    }
}

fn faint(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(regular(12.8)).color(pal().faint)).wrap());
}

/// Une phrase : l'heure (de la session), la voix si elle change, le texte
/// et, dessous, sa traduction.
/// Phrases d'un historique, le nom de la voix quand elle change (ou après
/// un long silence), puis les phrases en cours ; `scroll` : la liste se
/// place sur le passage cité. Conversation et pages de traduction.
pub(super) fn history_lines(ui: &mut Ui, h: &HistoryView, view: TranslatedView, scroll: bool) {
    let mut previous: Option<(&str, f64)> = None;
    for line in &h.lines {
        let Some((text, below)) = shown_texts(&line.entry, view) else {
            continue;
        };
        let at = line.entry.at();
        let named = previous.is_none_or(|(label, t)| label != line.label || at - t > 60.0);
        previous = Some((&line.label, at));
        let resp = sentence(ui, line, named, text, below);
        if line.cited && scroll {
            resp.scroll_to_me(Some(Align::Center));
        }
    }
    for partial in &h.partials {
        partial_sentence(ui, partial);
    }
}

fn sentence(
    ui: &mut Ui,
    line: &Line,
    named: bool,
    text: &str,
    below: Option<&str>,
) -> egui::Response {
    let p = pal();
    let e = &line.entry;
    for t in std::iter::once(text).chain(below) {
        crate::theme::note_text(ui.ctx(), t);
    }
    if named {
        ui.add_space(8.0);
    }
    let resp = ui.horizontal_top(|ui| {
        ui.add_sized(
            vec2(62.0, 18.0),
            egui::Label::new(
                RichText::new(clock(e.at()))
                    .font(regular(12.0))
                    .color(p.faint),
            ),
        );
        ui.vertical(|ui| {
            if named {
                ui.label(
                    RichText::new(&line.label)
                        .font(semibold(12.8))
                        .color(line.color),
                );
            }
            // Avec sa traduction dessous : le texte d'origine, plus discret.
            let (size, color) = match (below, e.provisional) {
                (Some(_), _) => (13.0, p.sub),
                (None, true) => (14.0, p.sub),
                (None, false) => (14.0, p.text),
            };
            if !text.is_empty() {
                let mut rich = RichText::new(text).font(regular(size)).color(color);
                if line.cited {
                    rich = rich.background_color(kit::mix(p.well, p.warn, 0.3));
                }
                ui.add(egui::Label::new(rich).wrap());
            }
            if let Some(t) = below {
                ui.add(egui::Label::new(RichText::new(t).font(regular(14.0)).color(p.text)).wrap());
            }
        });
    });
    resp.response
}

/// Phrase en cours d'une voie, en italique.
fn partial_sentence(ui: &mut Ui, l: &PartialLine) {
    let p = pal();
    for t in std::iter::once(l.text.as_str()).chain(l.below.as_deref()) {
        crate::theme::note_text(ui.ctx(), t);
    }
    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        ui.add_sized(
            vec2(62.0, 18.0),
            egui::Label::new(RichText::new("…").font(regular(12.0)).color(p.faint)),
        );
        ui.vertical(|ui| {
            ui.label(RichText::new(&l.label).font(semibold(12.8)).color(l.color));
            let (size, color) = if l.below.is_some() {
                (13.0, p.sub)
            } else {
                (14.0, p.sub)
            };
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}…", l.text))
                        .font(regular(size))
                        .color(color)
                        .italics(),
                )
                .wrap(),
            );
            if let Some(t) = &l.below {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{t}…"))
                            .font(regular(14.0))
                            .color(p.text)
                            .italics(),
                    )
                    .wrap(),
                );
            }
        });
    });
}

/// Le moteur d'écoute choisi.
fn catalog_listen(app: &VoxApp) -> Option<EngineId> {
    app.chain(ACTIVITY)
        .step(Slot::Listen)
        .map(|s| s.pick.engine.clone())
}

/// « Nouvelle séance », confirmée dans sa bulle ; `idle` : rien ne tourne.
/// Vrai : effacer la séance.
fn new_seance_button(ui: &mut Ui, idle: bool) -> bool {
    let mut confirmed = false;
    let resp = kit::button(
        ui,
        icons::PLUS,
        tr("Nouvelle séance", "New session", "新会话"),
        Button::Quiet,
        idle,
    )
    .on_disabled_hover_text(tr(
        "Arrêtez d'abord la conversation et les traductions : d'ici là, la séance continue.",
        "Stop the conversation and the translations first: until then, the session goes on.",
        "请先停止对话和翻译：在此之前，会话会继续。",
    ));
    popup_under(&resp, |ui| {
        kit::popup_title(
            ui,
            tr("Nouvelle séance", "New session", "新会话"),
            tr(
                "Les phrases, le résumé, les questions et les réponses de l'assistant sont effacés de la mémoire. Enregistrez d'abord ce que vous voulez garder.",
                "The sentences, summary, questions and assistant answers are cleared from memory. Save first what you want to keep.",
                "句子、摘要、提问和助手的回答都会从内存中清除。请先保存想保留的内容。",
            ),
        );
        if kit::choice(
            ui,
            false,
            tr(
                "Effacer et repartir de zéro",
                "Clear and start over",
                "清除并重新开始",
            ),
            tr(
                "La prochaine conversation commence une séance vide.",
                "The next conversation starts an empty session.",
                "下一次对话将从空白会话开始。",
            ),
            None,
            None,
            true,
        )
        .clicked()
        {
            confirmed = true;
            ui.close();
        }
    });
    confirmed
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, Pick};
    use voxbridge_core::config::{AppConfig, SubtitleEngine};

    /// Le relais (case sous Gemini) s'écrit dans la configuration, se relit
    /// derrière Gemini, et survit au passage par un moteur local.
    #[test]
    fn the_relay_is_written_and_read_back() {
        let mut cfg = AppConfig::default();
        cfg.subtitles.app = Some("appli".into());
        let listen = |cfg: &AppConfig| {
            catalog::from_config(cfg, ACTIVITY)
                .step(Slot::Listen)
                .cloned()
                .unwrap()
        };
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let gemini = Pick::engine(EngineId::Gemini(GeminiFamily::Transcribe));
        let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Listen, gemini);
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Gemini);
        for on in [true, false, true] {
            cfg.subtitles.fallback = on;
            let backups: Vec<EngineId> = listen(&cfg)
                .backups
                .iter()
                .map(|p| p.engine.clone())
                .collect();
            let expected = if on {
                vec![EngineId::Cohere, EngineId::Nemotron]
            } else {
                Vec::new()
            };
            assert_eq!(backups, expected);
            // Relu puis réécrit tel quel : la case ne bouge pas.
            let read = catalog::from_config(&cfg, ACTIVITY);
            catalog::apply(&mut cfg, ACTIVITY, &read).unwrap();
            assert_eq!(cfg.subtitles.fallback, on);
        }
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let (next, _) = catalog::choose(
            ACTIVITY,
            &chain,
            Slot::Listen,
            Pick::engine(EngineId::Nemotron),
        );
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert_eq!(cfg.subtitles.engine, SubtitleEngine::Nemotron);
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let gemini = Pick::engine(EngineId::Gemini(GeminiFamily::Transcribe));
        let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Listen, gemini);
        catalog::apply(&mut cfg, ACTIVITY, &next).unwrap();
        assert!(cfg.subtitles.fallback, "relais perdu au retour sur Gemini");
    }
}
