//! Page « Conversation » : ce qui se dit pendant un appel (le son d'une
//! appli, votre micro), écrit en direct et traduit si on le veut ; et
//! l'assistant, qui lit la conversation. Chaîne et listes de choix :
//! [`super::chain`].

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, RichText, Sense, Stroke, Ui, vec2,
};
use voxbridge_core::catalog::{self, Activity, EngineId, GeminiFamily, Slot};
use voxbridge_core::config::TranslatedView;
use voxbridge_core::transcript::{Track, Voice, clock, label_separator};
use voxbridge_sherpa::diarize::GPU_BUILD;

use super::chain::{ChainState, Part, Tile, TileKind};
use super::shell::Page;
use super::subtitles::{HistoryView, Line, PartialLine, Phase, VoiceView};
use super::{VoxApp, languages};
use crate::gpu;
use crate::i18n::{colon, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::nvidia;
use crate::seance::lock_transcript;
use crate::subtitles::Source;
use crate::subtitles::colors::{speaker_colors, voice_color};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Conversation;
/// Largeur des listes ouvertes par un bouton.
const POPUP_WIDTH: f32 = 360.0;
/// Largeur de page à partir de laquelle l'assistant se met à côté de la
/// conversation. La fenêtre principale l'atteint, sauf barre latérale
/// dépliée à la main dans une petite fenêtre.
const TWO_COLUMNS: f32 = 740.0;
const COLUMN_GAP: f32 = 16.0;
/// Hauteur minimale de la liste des phrases.
const HISTORY_MIN: f32 = 140.0;
/// Hauteur du texte d'un fichier analysé, sous ses réglages.
const FILE_TEXT: f32 = 420.0;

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

impl VoxApp {
    /// La page entière.
    pub(super) fn conversation_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let cs = self.conversation_state();
        let title = (
            ACTIVITY.title(),
            tr!("conversation_page.what_is_said_during_a_call"),
        );
        let blocked = cs.blocked;
        let tiles = self.conversation_tiles(&cs);
        if self.subtitles.phase() != Phase::Idle {
            // Session ouverte : la chaîne (figée) tient sur une ligne sous le
            // titre, la conversation prend la place.
            self.frozen_title(ui, ctx, title.0, &tiles);
            self.profile_error(ui, ACTIVITY);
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
                    tr!("conversation_page.resume_the_conversation")
                } else {
                    tr!("conversation_page.start_the_conversation")
                })
                .font(semibold(18.0))
                .color(pal().text),
            );
            ui.add_space(12.0);
        } else {
            // La précédente, toute enregistrée, vient d'être effacée.
            self.saved_line(ui);
            ui.add_space(22.0);
        }
        let chain = |app: &mut VoxApp, ui: &mut Ui| {
            app.conversation_languages(ui);
            ui.add_space(14.0);
            app.draw_chain(ui, &cs, &tiles, VoxApp::conversation_list);
        };
        self.chain_and_status(ui, ctx, cs.blocked, chain, |app, ui| {
            app.chain_status(ui, ctx, &cs);
        });
        self.assistant_section(ui, ctx);
    }

    /// La chaîne de la conversation, et ce qui l'empêche de démarrer.
    fn conversation_state(&mut self) -> ChainState {
        let running = self.subtitles.phase() == Phase::Running;
        let app = self.cfg.subtitles.app.is_some();
        let mut cs = self.registry_state(ACTIVITY, app, running);
        if !app && !self.cfg.subtitles.mic_enabled {
            cs.block(tr!("conversation_page.choose_who_to_listen_to_click").to_owned());
        }
        if self.conversation_mic_absent() {
            cs.block(tr!("conversation_page.the_chosen_microphone_isnt_plugged_in").to_owned());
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
                // Fenêtre basse : la barre latérale dit déjà la page, la
                // hauteur va aux phrases.
                if super::short_window(ctx) {
                    ui.add_space(8.0);
                } else {
                    ui.label(RichText::new(title).font(semibold(25.0)).color(p.text));
                    ui.add_space(4.0);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let line = ui.available_width();
                    let shown = tiles.iter().filter(|t| t.kind != TileKind::Output);
                    for (n, tile) in shown.enumerate() {
                        // Flèche, icône et nom d'un bloc : passent à la ligne
                        // ensemble ; plus long qu'une ligne, le nom est coupé.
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
                        item.wrap = egui::text::TextWrapping::truncate_at_width(line);
                        let item = ui.painter().layout_job(item);
                        let about = if item.elided {
                            format!("{}{}{}", tile.stage, colon(), tile.name)
                        } else {
                            tile.stage.clone()
                        };
                        ui.add(egui::Label::new(item)).on_hover_text(about);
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
                let text = format!("{}{}{e}", self.voice_name(v), label_separator());
                kit::callout(ui, p.warn, &text);
                ui.add_space(6.0);
            }
            for why in &v.late {
                let name = self.voice_name(v);
                kit::callout(ui, p.warn, &tr!("conversation_page.said_while_stopping"));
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
        kit::card(ui, |ui| {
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
            // Page d'une fenêtre basse, conversation en cours : les
            // phrases vont jusqu'en bas, « Enregistrer » s'atteint en
            // défilant. À l'arrêt, il reste en vue.
            let short =
                place == Place::Page && phase != Phase::Idle && super::short_window(ui.ctx());
            let mut fill = kit::Fill::new(ui, "sous_les_phrases").covering(short);
            let below = if short { 0.0 } else { place.margin() };
            let room = fill.room(ui, f32::from(kit::CARD.bottom) + below);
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
                Phase::Idle if self.analysis.running() => {
                    tr!("conversation_page.analyzing")
                }
                Phase::Idle if self.seance.holds_file() => {
                    tr!("conversation_page.text_of_the_file")
                }
                // Une traduction peut écrire dans la séance sans elle.
                Phase::Idle if self.flow_writes(false) => {
                    tr!("conversation_page.session_in_progress")
                }
                Phase::Idle if self.seance.started_at().is_none() => {
                    tr!("conversation_page.empty_session")
                }
                Phase::Idle => tr!("conversation_page.session_paused"),
                Phase::Starting => tr!("common.starting"),
                Phase::Running => tr!("common.live"),
                Phase::Stopping => tr!("common.stopping"),
            };
            ui.label(RichText::new(title).font(semibold(16.0)).color(p.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = kit::button(
                    ui,
                    icons::SUBTITLES,
                    tr!("conversation_page.display"),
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
        kit::list_label(ui, tr!("common.translated_sentences"));
        let view = &mut self.cfg.subtitles.translated_view;
        for (value, name, detail) in [
            (
                TranslatedView::Both,
                tr!("common.both"),
                tr!("conversation_page.what_is_said_and_its_translation"),
            ),
            (
                TranslatedView::Translated,
                tr!("common.the_translation"),
                tr!("conversation_page.only_the_translation"),
            ),
            (
                TranslatedView::Original,
                tr!("common.the_original"),
                tr!("conversation_page.what_is_said_without_translation"),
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
            Source::Mic(_) => tr!("common.you").to_owned(),
        }
    }

    /// Une voie : qui, d'où, le moteur, le son ; ce qu'elle signale dessous.
    fn voice_row(&self, ui: &mut Ui, v: &VoiceView) {
        let p = pal();
        let color = voice_color(v.voice, p);
        let detail = match &v.source {
            Source::App(_) if self.cfg.subtitles.speakers => match v.speakers {
                0 => tr!("conversation_page.no_voice_recognised_yet").to_owned(),
                1 => tr!("conversation_page.1_voice_recognised").to_owned(),
                n => tr!("conversation_page.voices_recognised"),
            },
            Source::App(_) => String::new(),
            Source::Mic(Some(mic)) => self
                .nodes
                .iter()
                .find(|n| &n.name == mic)
                .map_or_else(|| mic.clone(), |n| n.description.clone()),
            Source::Mic(None) => tr!("conversation_page.default_microphone").to_owned(),
        };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.0, color);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, tone) = match (&v.failed, v.engine) {
                    (Some(_), _) => (tr!("conversation_page.stopped").to_owned(), p.warn),
                    (None, Some(engine)) => (engine.to_owned(), p.sub),
                    (None, None) => (tr!("conversation_page.loading").to_owned(), p.warn),
                };
                if let Some(db) = v.db.filter(|_| v.failed.is_none()) {
                    kit::level_meter(ui, db, 90.0, p.local);
                    ui.add_space(4.0);
                }
                ui.label(RichText::new(text).font(regular(12.8)).color(tone));
                // Le reste de la ligne : un long nom d'appli ou de micro y est
                // coupé, entier au survol.
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let room = ui.available_width();
                    let font = regular(12.8);
                    let wanted = ui
                        .painter()
                        .layout_no_wrap(detail.clone(), font.clone(), p.sub)
                        .size()
                        .x;
                    let name = RichText::new(self.voice_name(v))
                        .font(semibold(13.5))
                        .color(p.text);
                    ui.scope(|ui| {
                        ui.set_max_width((room - wanted - 8.0).max(room / 2.0));
                        ui.add(egui::Label::new(name).truncate());
                    });
                    if !detail.is_empty() {
                        let detail = RichText::new(detail).font(font).color(p.sub);
                        ui.add(egui::Label::new(detail).truncate());
                    }
                });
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
                tr!("conversation_page.no_sound_from_this_app_for"),
                p.warn,
            );
        } else if v.silent && v.engine.is_some() {
            hint(ui, tr!("conversation_page.silence"), p.faint);
        }
        if let Some(relay) = &v.relay {
            hint(ui, relay, p.sub);
        }
        if let Some(notice) = &v.notice {
            hint(ui, notice, p.faint);
        }
        // Une voie tombée finit avant les autres.
        for late in &v.late {
            hint(ui, late, p.warn);
        }
    }

    /// Un champ par voix reconnue de l'appli, pour lui donner un nom.
    fn speaker_names_row(&mut self, ui: &mut Ui) {
        let p = pal();
        let t = self.seance.transcript();
        // L'historique (Ctrl+Z) d'un nom ne passe pas à la séance suivante.
        let seance = self.seance.started_at();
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
            ui.label(
                RichText::new(tr!("conversation_page.names"))
                    .font(regular(13.0))
                    .color(p.sub),
            )
            .on_hover_text(tr!(
                "conversation_page.the_name_replaces_interlocuteur_1_everywhere"
            ));
            let colors = speaker_colors(p);
            for (i, name) in names.iter_mut().enumerate() {
                let color = colors[i % colors.len()];
                let visuals = ui.visuals_mut();
                visuals.weak_text_color = Some(kit::mix(p.surface, color, 0.7));
                visuals.widgets.inactive.bg_stroke =
                    Stroke::new(1.0, kit::mix(p.surface, color, 0.5));
                visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, color);
                visuals.widgets.active.bg_stroke = Stroke::new(1.0, color);
                visuals.selection.stroke.color = color;
                visuals.selection.bg_fill = kit::mix(p.surface, color, 0.25);
                let field = egui::TextEdit::singleline(name)
                    .id_salt(("conv_nom", seance, i))
                    .hint_text(tr!("conversation_page.speaker", i + 1))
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
                    RichText::new(tr!("conversation_page.quoted_passage"))
                        .font(regular(12.8))
                        .color(p.sub),
                );
                back = kit::button(
                    ui,
                    "",
                    tr!("conversation_page.back_to_the_latest_sentences"),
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
        // Sous les réglages d'un fichier, hors de l'écran, le texte garde sa
        // place.
        let floor = if place == Place::Page && self.page == Page::Files {
            FILE_TEXT
        } else {
            HISTORY_MIN
        };
        egui::Frame::new()
            .fill(p.well)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(margin)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("conv_historique")
                    .max_height(room.max(floor))
                    .min_scrolled_height(floor)
                    .stick_to_bottom(!cited)
                    .animated(!to_end)
                    // Dans la fenêtre, le cadre va toujours jusqu'en bas.
                    .auto_shrink([false, place == Place::Page])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if h.before > 0 {
                            kit::hint(
                                ui,
                                &tr!(
                                    "conversation_page.older_sentences_in_the_saved_file",
                                    h.before
                                ),
                            );
                        }
                        if h.lines.is_empty() && h.partials.is_empty() {
                            kit::hint(
                                ui,
                                tr!("conversation_page.sentences_are_written_here_as_the"),
                            );
                        }
                        history_lines(ui, h, view, to_place && !to_end);
                        let after = h.total - h.before - h.lines.len();
                        if after > 0 {
                            kit::hint(ui, &tr!("conversation_page.more_recent_sentences"));
                        }
                        if to_end {
                            ui.scroll_to_cursor(Some(Align::BOTTOM));
                        }
                    });
            });
    }

    /// « Enregistrer », « Nouvelle séance », le nombre de phrases, et où en
    /// est l'enregistrement.
    fn save_row(&mut self, ui: &mut Ui, phase: Phase, h: &HistoryView) {
        let p = pal();
        ui.horizontal(|ui| {
            self.save_button(ui, h.total, h.translated);
            self.new_seance_button(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let count = match h.total {
                    0 => String::new(),
                    1 => tr!("conversation_page.1_sentence").to_owned(),
                    n => tr!("conversation_page.sentences"),
                };
                ui.label(RichText::new(count).font(regular(12.8)).color(p.faint));
            });
        });
        self.saved_line(ui);
        if phase == Phase::Idle && h.total > 0 && !self.saved_once() {
            ui.add_space(4.0);
            kit::hint(
                ui,
                tr!("conversation_page.kept_in_memory_until_new_session"),
            );
        }
    }

    /// « Démarrer » : l'assistant part avec la conversation s'il le peut ;
    /// sinon elle démarre seule (la raison est dite sous l'assistant). Déjà
    /// lancé sur la séance (une traduction), il lira aussi la conversation.
    pub(super) fn start_conversation(&mut self, ctx: &egui::Context) {
        if self.leaves_file(super::keep::Then::Converse, ctx) {
            return;
        }
        if !self.assistant.busy() {
            if self.assistant_ready() {
                self.start_assistant();
            } else {
                self.assistant.forget_errors();
            }
        }
        self.start_subtitles(ctx);
    }

    /// « Demander », à portée même quand le panneau de l'assistant est sous
    /// la conversation ; rien si l'assistant n'est pas lancé en mode
    /// sollicité.
    pub(super) fn ask_button(&mut self, ui: &mut Ui) {
        if !self.assistant.answers_requests() {
            return;
        }
        let asked = kit::button(
            ui,
            icons::LIGHTBULB,
            tr!("conversation_page.ask"),
            Button::Quiet,
            self.assistant.read_view(|v| v.running),
        )
        .on_hover_text(tr!("conversation_page.what_you_could_answer_to_the"))
        .clicked();
        if asked {
            self.assistant.ask();
        }
    }

    /// Place des boutons du titre.
    fn title_buttons(&self) -> f32 {
        if self.assistant.answers_requests() {
            310.0
        } else {
            170.0
        }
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
                let start = kit::button(ui, icons::PLAY, tr!("common.start"), start_look, !blocked);
                let start = if blocked {
                    start.on_disabled_hover_text(match place {
                        Place::Page => tr!("common.something_is_missing_see_below_the"),
                        Place::Window => {
                            tr!("conversation_page.something_is_missing_see_the_conversation")
                        }
                    })
                } else {
                    start
                };
                if start.clicked() {
                    self.start_conversation(ctx);
                }
            }
            Phase::Starting => {
                kit::button(ui, icons::PLAY, tr!("common.starting"), start_look, false);
            }
            Phase::Running => {
                let stop = kit::button(ui, icons::STOP, tr!("common.stop"), stop_look, true);
                if stop.clicked() {
                    self.subtitles.request_stop();
                }
            }
            Phase::Stopping => {
                kit::button(ui, icons::STOP, tr!("common.stopping"), stop_look, false);
            }
        }
    }

    fn conversation_mic_absent(&self) -> bool {
        let s = &self.cfg.subtitles;
        s.mic_enabled && self.mic_unplugged(s.mic.as_ref())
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
            tr!("conversation_page.their_language"),
            tr!("conversation_page.your_language"),
            tr!("conversation_page.translate_into"),
        ];
        let width = |ui: &Ui, text: &str| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), regular(13.5), Color32::WHITE)
                .size()
                .x
        };
        let group = |ui: &Ui, i: usize| width(ui, labels[i]) + 8.0 + languages::LANG_W;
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
            languages::lang_field(ui, |ui| match i {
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
                        tr!("conversation_page.no_translation"),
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
            languages::lang_row(ui, |ui| {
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
                languages::lang_row(ui, |ui| {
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
                tr!("common.playing_sound")
            } else {
                tr!("common.silent_for_now")
            }
        };
        let started = self.subtitles.heard().into_iter().find_map(|s| match s {
            Source::Mic(mic) => mic,
            Source::App(_) => None,
        });
        let mic_name = || match &s.mic {
            None => Some(self.followed_mic(&mics, started.as_deref()))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| tr!("common.default_microphone").into()),
            Some(m) => mics.iter().find(|(n, _)| n == m).map_or_else(
                || tr!("common.microphone_missing").to_owned(),
                |(_, d)| d.clone(),
            ),
        };
        let (name, detail) = match (&s.app, s.mic_enabled) {
            (Some(app), true) => (tr!("conversation_page.and_you"), app_state(app).to_owned()),
            (Some(app), false) => (app.clone(), app_state(app).to_owned()),
            (None, true) => (tr!("common.you").to_owned(), mic_name()),
            (None, false) => (
                tr!("common.pick_one").to_owned(),
                tr!("conversation_page.the_call_app_your_microphone_or").to_owned(),
            ),
        };
        let wanting = (s.app.is_none() && !s.mic_enabled) || self.conversation_mic_absent();
        let mut tiles = vec![Tile {
            kind: TileKind::Source,
            icon: icons::CHATS,
            stage: tr!("conversation_page.who").into(),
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
            stage: tr!("conversation_page.display").into(),
            name: if overlay {
                tr!("conversation_page.window_and_screen")
            } else {
                tr!("conversation_page.this_window")
            }
            .into(),
            detail: if overlay {
                tr!("conversation_page.also_at_the_bottom_of_the")
            } else {
                tr!("conversation_page.only_in_voxbridge")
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
            let translate = kind == TileKind::Engine(Slot::Translate);
            if translate && catalog::idle(&self.cfg, Activity::Conversation, Slot::Translate) {
                kit::list_note(ui, tr!("common.already_in_this_language_nothing_to"));
            }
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
            tr!("conversation_page.who_to_listen_to"),
            tr!("conversation_page.the_voices_to_write_the_call"),
        );
        let apps = self.apps_playing();
        let mics = self.mics();
        let default = self.followed_mic(&mics, None);
        let max = ui.ctx().content_rect().height() * 0.6;
        egui::ScrollArea::vertical()
            .id_salt("conv_qui")
            .max_height(max)
            .show(ui, |ui| {
                let s = &mut self.cfg.subtitles;
                kit::list_label(ui, tr!("conversation_page.the_other_side_an_apps_sound"));
                if kit::choice(
                    ui,
                    s.app.is_none(),
                    tr!("conversation_page.no_one"),
                    tr!("conversation_page.only_your_microphone"),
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
                        tr!("common.silent_for_now"),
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
                        tr!("common.playing_sound"),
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
                    kit::hint(ui, tr!("conversation_page.no_app_is_playing_sound_start"));
                }
                if s.app.is_some() {
                    ui.add_space(4.0);
                    if kit::check(
                        ui,
                        s.speakers,
                        tr!("conversation_page.several_people"),
                        tr!("conversation_page.group_call_the_voices_are_told"),
                        true,
                    )
                    .clicked()
                    {
                        s.speakers = !s.speakers;
                    }
                }
                ui.add_space(6.0);
                kit::list_label(ui, tr!("conversation_page.you_your_microphone"));
                if kit::choice(
                    ui,
                    !s.mic_enabled,
                    tr!("conversation_page.not_my_microphone"),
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
                        tr!("common.microphone_missing"),
                        &absent,
                        None,
                        None,
                        true,
                    );
                }
                if kit::choice(
                    ui,
                    s.mic_enabled && s.mic.is_none(),
                    tr!("common.default_microphone"),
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
                    let note =
                        tr!("conversation_page.keep_headphones_on_otherwise_your_microphone");
                    kit::in_list(ui, |ui| kit::hint(ui, note));
                }
                if self.cfg.subtitles.mic_enabled {
                    ui.add_space(6.0);
                    let own = self.cfg.subtitles.mic.clone();
                    kit::in_list(ui, |ui| self.mic_test_row(ui, own.as_ref()));
                    ui.add_space(4.0);
                }
            });
    }

    fn display_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr!("conversation_page.display"),
            tr!("conversation_page.where_the_sentences_are_written_can"),
        );
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.overlay,
            tr!("conversation_page.this_window"),
            tr!("conversation_page.sentences_are_written_only_in_voxbridge"),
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
            tr!("common.also_on_screen"),
            tr!("conversation_page.the_latest_sentences_at_the_bottom"),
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
        kit::list_label(ui, tr!("common.backup"));
        let s = &mut self.cfg.subtitles;
        if kit::check(
            ui,
            s.fallback,
            tr!("conversation_page.on_this_computer_if_gemini_fails"),
            tr!("conversation_page.cohere_or_else_nemotron_takes_over"),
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
        // La carte peut servir, ou le pourrait avec les bibliothèques de NVIDIA.
        let without = nvidia::trouble().filter(|_| gpu::card_here().is_ok());
        if !precise || (!GPU_BUILD && without.is_none()) {
            return;
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr!("conversation_page.computed_on"));
        // Une carte qui ne convient pas : le choix reste gardé, le processeur
        // sert.
        let card = gpu::card_code()
            .and_then(|()| gpu::voices_driver())
            .and(without.map_or(Ok(()), |why| Err(why.to_owned())));
        let s = &mut self.cfg.subtitles;
        if kit::choice(
            ui,
            !s.speakers_gpu || card.is_err(),
            tr!("conversation_page.processor"),
            tr!("conversation_page.four_more_cores_than_listening_with"),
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
            s.speakers_gpu && card.is_ok(),
            tr!("conversation_page.graphics_card"),
            tr!("conversation_page.nvidia_a_little_of_its_memory"),
            None,
            card.as_ref().err().map(String::as_str),
            card.is_ok(),
        )
        .clicked()
        {
            s.speakers_gpu = true;
        }
    }
}

/// Liste qui s'ouvre sous un bouton.
pub(super) fn popup_under(resp: &egui::Response, add: impl FnOnce(&mut Ui)) {
    kit::popup(resp, egui::RectAlign::BOTTOM_START, POPUP_WIDTH, add);
}

/// Phrases d'un historique, le nom de la voix quand elle change (ou après
/// un long silence), puis les phrases en cours ; `scroll` : la liste se
/// place sur le passage cité. Conversation et pages de traduction.
pub(super) fn history_lines(ui: &mut Ui, h: &HistoryView, view: TranslatedView, scroll: bool) {
    let mut previous: Option<(&str, f64)> = None;
    for line in &h.lines {
        let Some((text, below)) = line.entry.reading(view) else {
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

/// Une phrase : l'heure (de la session), la voix si elle change, le texte
/// et, dessous, sa traduction.
fn sentence(
    ui: &mut Ui,
    line: &Line,
    named: bool,
    text: &str,
    below: Option<&str>,
) -> egui::Response {
    let p = pal();
    let e = &line.entry;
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
            // Le passage cité se repère à son premier texte.
            let mut cited = line.cited;
            let mut write = |text: &str, size, color| {
                let mut rich = RichText::new(text).font(regular(size)).color(color);
                if std::mem::take(&mut cited) {
                    rich = rich.background_color(kit::mix(p.well, p.warn, 0.3));
                }
                ui.add(egui::Label::new(rich).wrap());
            };
            if !text.is_empty() {
                write(text, size, color);
            }
            if let Some(t) = below {
                write(t, 14.0, p.text);
            }
        });
    });
    resp.response
}

/// Phrase en cours d'une voie, en italique.
fn partial_sentence(ui: &mut Ui, l: &PartialLine) {
    let p = pal();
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

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::Pick;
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
