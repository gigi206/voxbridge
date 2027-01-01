//! Page « Lecture à voix haute » : le texte et « Lire » en tête (ce qui sert
//! à chaque fois), puis la langue du texte et la chaîne Voix →
//! Relais → Sortie (réglée une fois). La voix est celle d'un service
//! (Gemini, ou le modèle de voix d'un service déclaré, en ligne ou sur cet
//! ordinateur) avec ses relais, ou une voix téléchargée (Pocket, siwis). Les
//! voix se choisissent et s'écoutent dans la liste de leur étape.

use std::time::Instant;

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke, Ui};
use voxbridge_core::catalog::{
    self, Activity, Availability, EngineId, GeminiFamily, Pick, Place, Slot, Step,
};
use voxbridge_core::config::{AppConfig, Lang, LocalVoice, POCKET_LANGUAGES, ServiceConfig};
use voxbridge_pocket::Language;

use super::VoxApp;
use super::chain::{
    ChainState, Need, Part, SearchedList, Tile, TileKind, relay_choices, relay_search_hint,
    selectable,
};
use super::languages;
use super::local_models::{self, LocalModel, voices_for};
use super::reading::{
    ReadingUi, Status, VoiceList, preview_text, voice_for, voice_name, voice_traits, voices_in,
};
use super::words;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::local_voice::{self, Speaker};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Reading;

/// Le modèle Gemini des voix de la bibliothèque.
fn gemini_speech() -> Pick {
    Pick::engine(EngineId::Gemini(GeminiFamily::Speech))
}

/// La voix lit avec Gemini en tête.
fn gemini_first(step: &Step) -> bool {
    step.pick.engine == EngineId::Gemini(GeminiFamily::Speech)
}

/// Voix d'un service (Gemini ou un service déclaré, même sur cet
/// ordinateur), pas une voix téléchargée : elle peut ne plus lire (quota,
/// réseau, serveur arrêté), d'où ses relais.
fn by_service(pick: &Pick) -> bool {
    pick.engine.place() != Place::Local
}

/// Voix des services de l'étape, dans l'ordre : en tête, puis ses relais.
fn service_picks(step: &Step) -> Vec<Pick> {
    step.picks().filter(|p| by_service(p)).cloned().collect()
}

/// Modèles Gemini de la voix, dans l'ordre.
fn gemini_models(step: &Step) -> Vec<String> {
    step.picks()
        .filter(|p| p.engine == EngineId::Gemini(GeminiFamily::Speech))
        .filter_map(|p| p.model.clone())
        .collect()
}

/// Voix téléchargée de la chaîne, en tête ou en dernier relais ; aucune : la
/// lecture s'arrête quand les voix des services ne peuvent plus lire.
fn local_choice(step: &Step) -> Option<LocalVoice> {
    step.picks().find_map(|p| p.engine.local_voice())
}

/// Relais de la voix d'un service : la voix d'un autre service ou aucune,
/// puis la voix téléchargée.
fn set_service_relay(step: &mut Step, relay: Option<Pick>) {
    let local = step
        .picks()
        .find(|p| p.engine.local_voice().is_some())
        .cloned();
    step.backups = relay.into_iter().chain(local).collect();
}

/// Voix locale : remplace celle de l'étape à sa place (en tête ou en
/// relais), ou devient le dernier relais.
fn set_local(step: &mut Step, voice: LocalVoice) {
    let pick = Pick::engine(voice.into());
    let local = std::iter::once(&mut step.pick)
        .chain(step.backups.iter_mut())
        .find(|p| p.engine.local_voice().is_some());
    match local {
        Some(p) => *p = pick,
        None => step.backups.push(pick),
    }
}

impl VoxApp {
    /// L'étape Voix de la lecture.
    fn reading_step(&self) -> Step {
        let chain = self.chain(ACTIVITY);
        chain.step(Slot::Voice).cloned().unwrap_or_else(|| {
            let start = catalog::from_config(&AppConfig::default(), ACTIVITY);
            start
                .steps
                .into_iter()
                .next()
                .expect("la lecture a sa voix")
        })
    }

    /// Retouche l'étape Voix de la lecture (la lecture garde toute chaîne).
    fn edit_reading(&mut self, edit: impl FnOnce(&mut Step)) {
        let mut chain = self.chain(ACTIVITY);
        if let Some(step) = chain.steps.iter_mut().find(|s| s.slot == Slot::Voice) {
            edit(step);
            let _ = self.set_chain(ACTIVITY, chain);
        }
    }

    /// Voix Gemini choisie.
    fn gemini_voice(&self) -> String {
        self.reading_step()
            .voice_or_default(&gemini_speech(), &self.cfg.services)
            .unwrap_or_default()
    }

    /// La voix locale qui lirait : celle de la chaîne (Pocket si elle n'en a
    /// pas encore), et Pocket à la place de siwis hors du français.
    fn local_voice_used(&self) -> LocalVoice {
        local_choice(&self.reading_step())
            .unwrap_or(LocalVoice::Pocket)
            .for_language(&self.cfg.reader.language)
    }

    /// La page entière.
    pub(super) fn reading_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        self.load_voices(ctx);
        self.settle_gemini_voice();
        let running = self.reading.running();
        let mut cs = self.registry_state(ACTIVITY, false, running);
        if self.reading_output_absent() {
            cs.block(tr!("common.the_chosen_output_isnt_plugged_in").to_owned());
        }
        let ready = |pick: &Pick| cs.availability(Slot::Voice, pick).usable();
        if voice_to_pick(&cs.steps, &self.cfg.services, ready) {
            cs.block(tr!("reading_page.write_the_name_of_the_voice").to_owned());
        }
        let blocked = cs.blocked;
        self.page_title(
            ui,
            ACTIVITY,
            (
                ACTIVITY.title(),
                tr!("reading_page.paste_a_text_voxbridge_reads_it"),
            ),
            300.0,
            |app, ui| app.read_button(ui, ctx, blocked),
        );
        ui.add_space(20.0);
        let chain = |app: &mut VoxApp, ui: &mut Ui| {
            app.text_card(ui, ctx, blocked);
            ui.add_space(22.0);
            // Une lecture en cours garde ses réglages jusqu'au bout.
            ui.add_enabled_ui(!running, |ui| {
                app.reading_language(ui);
                ui.add_space(14.0);
                let tiles = app.reading_tiles(&cs);
                app.draw_chain(ui, &cs, &tiles, VoxApp::reading_list);
            });
        };
        self.chain_and_status(ui, ctx, blocked, chain, |app, ui| {
            app.chain_status(ui, ctx, &cs);
        });
        self.reading_status(ui, ctx);
        words::section(ui, words::List::Reading, &mut self.cfg.words.reading);
    }

    /// La voix Gemini parle la langue du texte : sinon, la première qui la
    /// parle (la langue vient de changer).
    fn settle_gemini_voice(&mut self) {
        let VoiceList::Ready(voices) = &self.reading.voices else {
            return;
        };
        let lang = &self.cfg.reader.language;
        let voice = voice_for(voices, lang, &self.gemini_voice()).map(str::to_owned);
        if let Some(voice) = voice {
            self.edit_reading(|s| s.set_voice(&gemini_speech(), voice));
        }
    }

    // ---- En-tête ----

    /// Lire, ou Arrêter et où en est la lecture.
    fn read_button(&mut self, ui: &mut Ui, ctx: &egui::Context, blocked: bool) {
        let p = pal();
        if !self.reading.running() {
            let empty = self.reading.text.trim().is_empty();
            let read = kit::button(
                ui,
                icons::PLAY,
                tr!("reading_page.read"),
                Button::Primary,
                !blocked && !empty,
            );
            let read = if empty {
                read.on_disabled_hover_text(tr!("reading_page.paste_a_text_below_first"))
            } else {
                read.on_disabled_hover_text(tr!("common.whats_missing_is_shown_under_the"))
            };
            if read.clicked() {
                let text = self.reading.text.clone();
                self.start_reading(&text, None, ctx);
            }
            return;
        }
        let stop = kit::button(ui, icons::STOP, tr!("common.stop"), Button::Stop, true);
        if stop.clicked() {
            self.reading.stop();
        }
        ui.add_space(10.0);
        let text = if self.reading.preview {
            tr!("reading_page.trying_the_voice")
        } else {
            tr!("reading_page.reading")
        };
        ui.label(RichText::new(text).font(semibold(14.0)).color(p.live));
        let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, p.live);
    }

    // ---- Texte ----

    /// Le texte à lire, et sous lui sa taille ou où en est la lecture.
    fn text_card(&mut self, ui: &mut Ui, ctx: &egui::Context, blocked: bool) {
        let p = pal();
        let mut submit = false;
        egui::Frame::new()
            .fill(p.well)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("texte_lecture")
                    .max_height(280.0)
                    .show(ui, |ui| {
                        let edit = ui.add(
                            egui::TextEdit::multiline(&mut self.reading.text)
                                // Fixe : le curseur reste dans le champ quand
                                // un avertissement apparaît au-dessus.
                                .id_salt("champ")
                                .hint_text(tr!("reading_page.paste_the_text_to_read_here"))
                                .font(regular(15.0))
                                .desired_rows(9)
                                .desired_width(f32::INFINITY)
                                .frame(egui::Frame::NONE),
                        );
                        submit = edit.has_focus()
                            && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
                    });
            });
        let running = self.reading.running();
        if submit && !running && !blocked && !self.reading.text.trim().is_empty() {
            let text = self.reading.text.clone();
            self.start_reading(&text, None, ctx);
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let line = match (self.reading.status, running) {
                (Some(status), true) => (status_text(status, self.reading.preview), p.text),
                _ => (self.text_size(), p.sub),
            };
            ui.label(RichText::new(line.0).font(regular(13.0)).color(line.1));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let clear = kit::button(
                    ui,
                    icons::ERASER,
                    tr!("reading_page.clear"),
                    Button::Quiet,
                    !self.reading.text.is_empty(),
                );
                if clear.clicked() {
                    self.reading.text.clear();
                }
            });
        });
    }

    /// « 1240 caractères · 2 lectures du quota Gemini » : un morceau, une
    /// lecture du quota (même découpe que la lecture).
    fn text_size(&mut self) -> String {
        let chars = self.reading.text.chars().count();
        if chars == 0 {
            return tr!("reading_page.ctrl_enter_reads_the_text_without").into();
        }
        let reads = if gemini_first(&self.reading_step()) {
            let ReadingUi { text, reads, .. } = &mut self.reading;
            reads.of(text, &self.cfg.words.reading)
        } else {
            1
        };
        if reads > 1 {
            tr!("reading_page.characters_reads_of_the_gemini_quota")
        } else {
            tr!("reading_page.characters")
        }
    }

    // ---- Langue ----

    /// Langue du texte ; une autre langue prend la voix Pocket de son pays.
    fn reading_language(&mut self, ui: &mut Ui) {
        let p = pal();
        languages::lang_row(ui, |ui| {
            ui.label(
                RichText::new(tr!("reading_page.text_language"))
                    .font(regular(13.5))
                    .color(p.sub),
            );
            languages::lang_field(ui, |ui| {
                let lang = &mut self.cfg.reader.language;
                let before = Language::from_code(lang.as_str());
                languages::lang_combo_among(ui, "lecture_langue", lang, &POCKET_LANGUAGES);
                let after = Language::from_code(lang.as_str());
                if let Some(language) = after
                    && after != before
                {
                    let native = voxbridge_pocket::native_voice(language);
                    let pocket = Pick::engine(EngineId::Pocket);
                    self.edit_reading(|s| s.set_voice(&pocket, native));
                }
            });
        });
    }

    // ---- Chaîne ----

    fn reading_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = self.engine_tiles(cs);
        let step = self.reading_step();
        let gemini = gemini_first(&step);
        let service = matches!(step.pick.engine, EngineId::Service(_));
        // siwis en tête ne lit que le français : Pocket lit à sa place.
        let swapped =
            step.pick.engine == EngineId::Siwis && self.local_voice_used() != LocalVoice::Siwis;
        for tile in &mut tiles {
            if tile.kind != TileKind::Engine(Slot::Voice) {
                continue;
            }
            if gemini {
                tile.detail = self.gemini_voice_line();
            } else if service {
                tile.detail = match step.voice_or_default(&step.pick, &self.cfg.services) {
                    Some(voice) => tr!("reading_page.voice"),
                    None => tr!("reading_page.write_the_name_of_the_voice").into(),
                };
            } else if swapped {
                tile.detail = tr!("reading_page.siwis_only_reads_french_pocket_reads").into();
            }
        }
        if by_service(&step.pick) {
            tiles.push(self.relay_tile(cs));
        }
        tiles.push(self.reading_output_tile());
        tiles
    }

    /// « advisor-1 · femme, 36 ans · médium », ou ce qu'on sait de la voix.
    fn gemini_voice_line(&self) -> String {
        let id = &self.gemini_voice();
        match &self.reading.voices {
            VoiceList::Ready(voices) => match voices.iter().find(|v| &v.id == id) {
                Some(v) => format!("{} · {}", voice_name(v, false), voice_traits(v)),
                None => tr!("reading_page.no_gemini_voice_in_this_language").into(),
            },
            _ => short_voice_id(id).to_owned(),
        }
    }

    /// Le relais tel que la chaîne le dit : la voix d'un autre service (un
    /// autre modèle Gemini a son quota à part), puis la voix téléchargée.
    fn relay_tile(&mut self, cs: &ChainState) -> Tile {
        let step = self.reading_step();
        let relay = service_picks(&step).get(1).cloned();
        let local = local_choice(&step).map(|_| self.local_relay_pick());
        // La pastille du premier relais ; la voix locale passe devant s'il
        // lui manque quelque chose (à télécharger).
        let badge = match (&relay, &local) {
            (Some(_), Some(local))
                if cs.availability(Slot::Voice, local) != Availability::Ready =>
            {
                self.pick_badge(cs, Slot::Voice, local)
            }
            (Some(pick), _) => self.pick_badge(cs, Slot::Voice, pick),
            (None, Some(local)) => self.pick_badge(cs, Slot::Voice, local),
            (None, None) => None,
        };
        let local_name = local.as_ref().map(|_| self.local_relay_name());
        let (name, detail) = match (&relay, local_name) {
            (Some(pick), Some(local_name)) => (
                self.pick_name(pick),
                tr!("reading_page.then_on_this_computer"),
            ),
            (Some(pick), None) => (
                self.pick_name(pick),
                tr!("reading_page.the_last_one_no_downloaded_voice").into(),
            ),
            (None, Some(local_name)) => (
                local_name,
                tr!("reading_page.when_the_chosen_voice_can_no").into(),
            ),
            (None, None) => (
                tr!("common.none").into(),
                tr!("reading_page.if_the_chosen_voice_can_no").into(),
            ),
        };
        Tile {
            kind: TileKind::Backup(Slot::Voice),
            icon: icons::ARROWS_CLOCKWISE,
            stage: tr!("common.backup").into(),
            name,
            detail,
            badge,
            wanting: false,
        }
    }

    /// La voix locale qui lit vraiment (siwis hors du français : Pocket).
    fn local_relay_pick(&self) -> Pick {
        Pick::engine(self.local_voice_used().into())
    }

    /// « Pocket · Estelle » ou « siwis ».
    fn local_relay_name(&self) -> String {
        match self.local_voice_used() {
            LocalVoice::Pocket => format!(
                "Pocket · {}",
                voxbridge_pocket::voice_label(&self.reading_pocket_voice())
            ),
            LocalVoice::Siwis => "siwis".into(),
        }
    }

    fn reading_output_tile(&self) -> Tile {
        let system = tr!("common.the_systems");
        self.output_tile(
            icons::SPEAKER_HIGH,
            self.cfg.reader.output.as_ref(),
            "",
            system,
        )
    }

    /// La sortie de la lecture est choisie et pas branchée.
    pub(super) fn reading_output_absent(&self) -> bool {
        self.output_unplugged(self.cfg.reader.output.as_ref())
    }

    // ---- Listes ----

    fn reading_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        match (kind, part) {
            (_, Part::Top) => {}
            (TileKind::Engine(Slot::Voice), _) => {
                let step = self.reading_step();
                if gemini_first(&step) {
                    self.gemini_voices(ui);
                } else if matches!(step.pick.engine, EngineId::Service(_)) {
                    self.service_voices(ui, &step);
                } else if step.pick.engine.local_voice().is_some() {
                    self.local_voices(ui);
                }
            }
            (TileKind::Backup(Slot::Voice), _) => self.relay_list(ui),
            (TileKind::Output, _) => self.reading_output_list(ui),
            _ => {}
        }
    }

    /// Les voix Gemini de la langue du texte, cherchables, et « Écouter ».
    fn gemini_voices(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        kit::list_label(ui, tr!("common.voice"));
        let lang = self.cfg.reader.language.clone();
        let current = self.gemini_voice();
        let Some(chosen) = self.gemini_voice_list(ui, "voix_gemini", &lang, &current) else {
            return;
        };
        if let Some(id) = chosen {
            self.edit_reading(|s| s.set_voice(&gemini_speech(), id));
        }
        self.preview_row(
            ui,
            Place::Google,
            self.gemini_source().is_some(),
            tr!("reading_page.a_test_sentence_one_read_of"),
        );
    }

    /// Les voix Google qui lisent `lang`, cherchables, `current` en vue ; la
    /// voix cliquée. Rien (`None`) tant que la liste n'est pas là.
    pub(super) fn gemini_voice_list(
        &mut self,
        ui: &mut Ui,
        key: &str,
        lang: &Lang,
        current: &str,
    ) -> Option<Option<String>> {
        self.load_voices(ui.ctx());
        let voices = match &self.reading.voices {
            VoiceList::Ready(voices) => voices,
            VoiceList::Failed(e) => {
                kit::list_note(ui, &tr!("reading_page.the_voice_list_couldnt_be_read"));
                let retry = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr!("common.try_again"),
                    Button::Quiet,
                    true,
                );
                if retry.clicked() {
                    self.reading.voices = VoiceList::Idle;
                }
                return None;
            }
            VoiceList::Idle | VoiceList::Loading(_) => {
                let trouble = self.keys.any_trouble();
                kit::list_note(
                    ui,
                    match &trouble {
                        _ if self.gemini_source().is_some() => {
                            tr!("reading_page.reading_the_voice_list")
                        }
                        Some(trouble) => trouble.short(),
                        None => tr!("reading_page.google_voices_are_chosen_with_a"),
                    },
                );
                return None;
            }
        };
        let shown = voices_in(voices, lang);
        if shown.is_empty() {
            kit::list_note(ui, tr!("reading_page.no_gemini_voice_in_this_language"));
            return None;
        }
        let regions = shown
            .iter()
            .any(|v| v.language_code != shown[0].language_code);
        let rows: Vec<(String, String, String, String)> = shown
            .iter()
            .map(|v| {
                (
                    v.id.clone(),
                    voice_name(v, regions),
                    voice_traits(v),
                    v.description.clone(),
                )
            })
            .collect();
        let hint = tr!("reading_page.search_woman_low_advisor");
        let chosen = voice_list(key, hint).show(
            ui,
            &rows,
            |(_, name, traits, description)| format!("{name} {traits} {description}"),
            |(id, ..)| *id == current,
            |_| true,
            |ui, (_, name, traits, description), line| {
                kit::choice_lit(ui, line.selected, line.lit, name, traits, None, None, true)
                    .on_hover_text(description)
            },
        );
        Some(chosen.map(|(id, ..)| id.clone()))
    }

    /// Les voix du modèle d'un service en tête : sa liste, cherchable, ou le
    /// nom à écrire quand il ne la donne pas ; et « Écouter ».
    fn service_voices(&mut self, ui: &mut Ui, step: &Step) {
        ui.add_space(6.0);
        let pick = step.pick.clone();
        // Nommée d'après le modèle, sous le titre « Voix » de la liste.
        let model = pick.model.as_deref().unwrap_or_default();
        let short = model.rsplit('/').next().unwrap_or(model);
        kit::list_label(ui, &tr!("reading_page.voice_2"));
        let current = step.voice_or_default(&pick, &self.cfg.services);
        if let Some(voice) = self.service_voice_list(ui, "voix_service", step, &pick) {
            self.edit_reading(|s| s.set_voice(&pick, voice));
        }
        let cs = self.registry_state(ACTIVITY, false, false);
        let ready = current.is_some() && selectable(&cs.availability(Slot::Voice, &pick));
        self.preview_row(
            ui,
            Place::Service,
            ready,
            tr!("reading_page.a_test_sentence_read_by_the"),
        );
    }

    /// Les voix d'un modèle de service pour `step` : sa liste, cherchable, ou
    /// le nom à écrire quand il ne la donne pas ; la voix prise.
    pub(super) fn service_voice_list(
        &mut self,
        ui: &mut Ui,
        key: &str,
        step: &Step,
        pick: &Pick,
    ) -> Option<String> {
        let listed = catalog::service_model(pick, &self.cfg.services)
            .map(|m| m.voices.clone())
            .unwrap_or_default();
        let current = step.voice_or_default(pick, &self.cfg.services);
        if listed.is_empty() {
            kit::list_note(ui, tr!("reading_page.the_service_doesnt_list_its_voices"));
            let mut text = step.voice(pick).unwrap_or_default().to_owned();
            // La marge de la note et des champs de recherche des listes.
            let field = egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 2))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut text)
                            .id_salt((key, &pick.engine, &pick.model))
                            .desired_width(f32::INFINITY)
                            .hint_text(tr!("reading_page.voice_name")),
                    )
                })
                .inner;
            ui.add_space(4.0);
            return field.changed().then_some(text);
        }
        let hint = tr!("reading_page.search_a_voice");
        voice_list(key, hint)
            .show(
                ui,
                &listed,
                String::clone,
                |voice| current.as_deref() == Some(voice.as_str()),
                |_| true,
                |ui, voice, line| {
                    kit::choice_lit(ui, line.selected, line.lit, voice, "", None, None, true)
                },
            )
            .cloned()
    }

    /// Voix sur cet ordinateur : celles de Pocket (toutes lisent les sept
    /// langues), ou siwis seule.
    fn local_voices(&mut self, ui: &mut Ui) {
        if self.local_voice_used() == LocalVoice::Pocket {
            self.pocket_voices_rows(ui);
        }
        let ready = self.local_voice_ready();
        self.preview_row(
            ui,
            Place::Local,
            ready,
            if ready {
                tr!("reading_page.a_test_sentence_on_this_computer")
            } else {
                tr!("reading_page.download_the_voice_first_under_the")
            },
        );
    }

    /// Les 27 voix Pocket, celles de la langue du texte d'abord.
    fn pocket_voices_rows(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        kit::list_label(ui, tr!("reading_page.pocket_voice"));
        kit::list_note(ui, tr!("reading_page.each_keeps_its_speakers_accent_all"));
        let language = Language::from_code(self.cfg.reader.language.as_str());
        let current = self.reading_pocket_voice();
        if let Some(voice) = pocket_voice_list(ui, "voix_pocket_lecture", language, &current) {
            self.edit_reading(|s| s.set_voice(&Pick::engine(EngineId::Pocket), voice));
        }
    }

    /// La voix locale choisie est téléchargée.
    fn local_voice_ready(&mut self) -> bool {
        self.local_voice_model()
            .is_some_and(|m| self.local_model_present(m))
    }

    /// Le modèle de la voix locale qui lit vraiment (langue et voix Pocket,
    /// ou siwis).
    fn local_voice_model(&self) -> Option<LocalModel> {
        let (lang, pocket) = (&self.cfg.reader.language, self.reading_pocket_voice());
        let choice = local_choice(&self.reading_step()).unwrap_or(LocalVoice::Pocket);
        Some(match local_voice::chosen(choice, lang, &pocket)? {
            Speaker::Pocket(language, voice) => LocalModel::PocketVoice(language, voice),
            Speaker::Siwis => LocalModel::Voice(LocalVoice::Siwis),
        })
    }

    /// « Écouter » la voix choisie de ce lieu, et ce que ça coûte.
    fn preview_row(&mut self, ui: &mut Ui, place: Place, ready: bool, note: &str) {
        let unplugged = self.reading_output_absent();
        ui.add_space(8.0);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let listen = kit::button(
                        ui,
                        icons::PLAY,
                        tr!("reading_page.listen"),
                        Button::Quiet,
                        ready && !self.reading.running() && !unplugged,
                    );
                    let listen = if unplugged {
                        listen
                            .on_disabled_hover_text(tr!("common.the_chosen_output_isnt_plugged_in"))
                    } else {
                        listen
                    };
                    if listen.clicked() {
                        let text = preview_text(&self.cfg.reader.language);
                        let ctx = ui.ctx().clone();
                        self.start_reading(text, Some(place), &ctx);
                    }
                    ui.add(
                        egui::Label::new(RichText::new(note).font(regular(12.8)).color(pal().sub))
                            .wrap(),
                    );
                });
            });
    }

    /// Le relais entier : la voix d'un autre service, puis la voix
    /// téléchargée (et sa voix Pocket).
    fn relay_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr!("common.backup"),
            tr!("reading_page.when_the_chosen_voice_can_no_2"),
        );
        let cs = self.registry_state(ACTIVITY, false, false);
        let step = self.reading_step();
        let picks = service_picks(&step);
        let relay = picks.get(1).cloned();
        kit::list_label(ui, tr!("reading_page.first_a_voice_from_another_service"));
        if gemini_first(&step) {
            kit::list_note(ui, tr!("reading_page.another_gemini_model_has_its_own"));
        }
        let mut chosen: Option<Option<Pick>> = None;
        if kit::choice(
            ui,
            relay.is_none(),
            tr!("common.none"),
            "",
            None,
            None,
            true,
        )
        .clicked()
        {
            chosen = Some(None);
        }
        // Les voix des autres services : un service peut en avoir des dizaines.
        let others: Vec<(Pick, bool, String, String)> = relay_choices(
            cs.offers(Slot::Voice),
            Some(&step.pick),
            relay.as_ref(),
            |p| by_service(p) && p.model.is_some(),
        )
        .into_iter()
        .map(|(pick, usable)| {
            let name = self.pick_name(&pick);
            let searched = self.searched(&pick);
            (pick, usable, name, searched)
        })
        .collect();
        let list = SearchedList {
            key: "relais_lecture",
            hint: relay_search_hint(),
            none: tr!("reading_page.no_voice_matches"),
            height: 240.0,
            take_focus: true,
        };
        let clicked = list.show(
            ui,
            &others,
            |(.., searched)| searched.clone(),
            |(pick, ..)| relay.as_ref().is_some_and(|r| r.same_choice(pick)),
            |(_, usable, ..)| *usable,
            |ui, (pick, usable, name, _), line| {
                let badge = self.pick_badge(&cs, Slot::Voice, pick);
                kit::choice_lit(
                    ui,
                    line.selected,
                    line.lit,
                    name,
                    "",
                    badge.as_ref(),
                    None,
                    line.selected || *usable,
                )
            },
        );
        if let Some((pick, ..)) = clicked {
            chosen = Some(Some(pick.clone()));
        }
        if let Some(choice) = chosen {
            self.edit_reading(|s| set_service_relay(s, choice));
        }
        ui.add_space(6.0);
        kit::list_label(ui, tr!("reading_page.then_on_this_computer_2"));
        let current = local_choice(&step);
        for voice in [LocalVoice::Pocket, LocalVoice::Siwis] {
            let engine = EngineId::from(voice);
            let pick = Pick::engine(engine.clone());
            let usable = voice.for_language(&self.cfg.reader.language) == voice;
            let badge = if usable {
                self.pick_badge(&cs, Slot::Voice, &pick)
            } else {
                None
            };
            let note = (!usable).then(|| tr!("reading_page.only_reads_french"));
            let name = self.pick_name(&pick);
            let detail = super::chain::engine_detail(ACTIVITY, &engine);
            if kit::choice(
                ui,
                current == Some(voice),
                &name,
                detail,
                badge.as_ref(),
                note,
                usable,
            )
            .clicked()
            {
                self.edit_reading(|s| set_local(s, voice));
            }
        }
        self.local_voices(ui);
    }

    fn reading_output_list(&mut self, ui: &mut Ui) {
        self.output_list(
            ui,
            tr!("reading_page.reading_output"),
            tr!("reading_page.speakers_or_headphones"),
            |cfg| &mut cfg.reader.output,
        );
    }

    // ---- Sous la chaîne ----

    fn reading_status(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let p = pal();
        // La voix du relais, si elle manque : la lecture s'arrêterait quand
        // la voix en ligne ne peut plus lire.
        let step = self.reading_step();
        if by_service(&step.pick)
            && local_choice(&step).is_some()
            && let Some(model) = self.local_voice_model()
            && !self.local_model_present(model)
        {
            ui.add_space(8.0);
            self.download_box(ui, ctx, &[model], Need::VoiceRelay);
        }
        // Vérifié le 2026-10-16 : `gemini-3.1-flash-tts-preview` refuse les
        // voix de la bibliothèque (« No matching speaker voice found »).
        // Derrière une voix locale, les modèles dorment.
        if by_service(&step.pick) {
            let recommended = GeminiFamily::Speech.recommended();
            let untried: Vec<String> = gemini_models(&step)
                .iter()
                .filter(|m| !recommended.contains(&m.as_str()))
                .map(|m| self.models.name(m))
                .collect();
            if !untried.is_empty() {
                let names = untried.join(tr!("common.list_comma"));
                ui.add_space(8.0);
                kit::callout(
                    ui,
                    p.warn,
                    &tr!("reading_page.not_tried_with_these_voices_it"),
                );
            }
        }
        let r = &self.reading;
        if let Some(n) = &r.notice {
            ui.add_space(8.0);
            kit::callout(ui, p.sub, n);
        }
        if let Some(e) = &r.error {
            ui.add_space(8.0);
            kit::callout(ui, p.warn, e);
        }
    }
}

/// Où en est la lecture, en une ligne.
fn status_text(status: Status, preview: bool) -> String {
    let text = match status {
        Status::Connecting => tr!("common.connecting").to_owned(),
        Status::Reading { index, total } if total > 1 => tr!("reading_page.reading_part_of"),
        Status::Reading { .. } => tr!("reading_page.reading_2").to_owned(),
        Status::Waiting(until) => {
            let left = until.saturating_duration_since(Instant::now());
            let seconds = left.as_secs_f32().ceil().max(1.0);
            tr!("reading_page.per_minute_quota_reached_resuming_in")
        }
    };
    if preview {
        tr!("reading_page.trying_the_voice_2")
    } else {
        text
    }
}

/// « fr-fr-advisor-1 » → « advisor-1 ».
fn short_voice_id(id: &str) -> &str {
    let mut parts = id.splitn(3, '-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(rest)) if a.len() == 2 && b.len() <= 3 => rest,
        _ => id,
    }
}

/// Les 27 voix Pocket, cherchables, celles de `language` d'abord ; la voix
/// cliquée.
pub(super) fn pocket_voice_list(
    ui: &mut Ui,
    key: &str,
    language: Option<Language>,
    current: &str,
) -> Option<&'static str> {
    let voices: Vec<(&'static str, String, &str)> = voices_for(language)
        .into_iter()
        .map(|voice| {
            let here = language.is_some_and(|l| voxbridge_pocket::installed(l, voice).is_some());
            let detail = if here {
                tr!("reading_page.downloaded")
            } else {
                ""
            };
            (voice, local_models::pocket_voice_label(voice), detail)
        })
        .collect();
    let list = voice_list(key, tr!("reading_page.search_a_voice"));
    let clicked = list.show(
        ui,
        &voices,
        |(_, label, detail)| format!("{label} {detail}"),
        |(voice, ..)| current == *voice,
        |_| true,
        |ui, (_, label, detail), line| {
            kit::choice_lit(ui, line.selected, line.lit, label, detail, None, None, true)
        },
    );
    clicked.map(|&(voice, ..)| voice)
}

/// Liste des voix d'un modèle (Gemini, service), cherchée quand elle est
/// longue.
fn voice_list<'a>(key: &'a str, hint: &'a str) -> SearchedList<'a> {
    SearchedList {
        key,
        hint,
        none: tr!("reading_page.no_voice_matches"),
        height: 240.0,
        // Sous la liste des moteurs, qui a le focus.
        take_focus: false,
    }
}

/// Le modèle de service en tête attend sa voix, et aucun relais prêt (`ready`)
/// ne lirait à sa place. `steps` : telles qu'elles servent ([`catalog::active`]),
/// Pocket y lit à la place de siwis hors du français.
fn voice_to_pick(
    steps: &[Step],
    services: &[ServiceConfig],
    ready: impl Fn(&Pick) -> bool,
) -> bool {
    let Some(step) = steps.iter().find(|s| s.slot == Slot::Voice) else {
        return false;
    };
    let reads = |pick: &Pick| !step.needs_voice(pick, services) && ready(pick);
    step.needs_voice(&step.pick, services) && !step.backups.iter().any(reads)
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{Chain, Context, GeminiModel, Langs, Offer};
    use voxbridge_core::config::{Capability, ServiceModel, TriageProtocol};

    use crate::reader::{ReadSettings, ReadVoice};

    /// Ce qui lit, en mots : le modèle d'un service et sa voix, ou la voix
    /// téléchargée.
    fn reads(v: &ReadVoice) -> String {
        match v {
            ReadVoice::Gemini { model, voice } => format!("{model} {voice}"),
            ReadVoice::Service(s) => format!("{} {}", s.model, s.voice),
            ReadVoice::Local { speaker, .. } => speaker.label(),
            ReadVoice::Unavailable { why, .. } => why.clone(),
        }
    }

    /// « Lire » attend la voix d'un service qui ne liste pas les siennes, sauf
    /// si un relais prêt lit à sa place.
    #[test]
    fn a_service_without_its_voice_cannot_read() {
        let services = [ServiceConfig {
            id: "s1".into(),
            models: vec![ServiceModel {
                id: "tts".into(),
                capability: Capability::Speech,
                ..ServiceModel::default()
            }],
            ..ServiceConfig::default()
        }];
        let tts = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        let mut step = Step::new(Slot::Voice, tts.clone());
        assert!(voice_to_pick(
            std::slice::from_ref(&step),
            &services,
            |_| true
        ));
        step.backups.push(Pick::engine(EngineId::Pocket));
        assert!(
            voice_to_pick(std::slice::from_ref(&step), &services, |_| false),
            "pas téléchargée"
        );
        assert!(!voice_to_pick(
            std::slice::from_ref(&step),
            &services,
            |_| true
        ));
        // Siwis en relais, texte anglais : Pocket lirait à sa place.
        step.backups = vec![Pick::engine(EngineId::Siwis)];
        let langs = Langs {
            target: Some(Lang::new("en")),
            ..Langs::default()
        };
        let chain = Chain {
            steps: vec![step.clone()],
            ..Chain::default()
        };
        let used = catalog::active(ACTIVITY, &chain, &langs, false);
        let pocket = |pick: &Pick| pick.engine == EngineId::Pocket;
        assert!(!voice_to_pick(&used, &services, pocket));
        step.backups.clear();
        step.set_voice(&tts, "nova");
        assert!(!voice_to_pick(
            std::slice::from_ref(&step),
            &services,
            |_| false
        ));
    }

    /// Tout ce que les listes de la Lecture laissent prendre se garde dans
    /// sa chaîne et lit tel quel : la voix, le modèle Gemini du relais, la
    /// voix locale du relais ; Gemini → voix locale → Gemini garde les
    /// modèles et les voix.
    #[test]
    fn every_reading_pick_is_kept_and_read() {
        let listing = [
            GeminiModel {
                id: "gemini-9-flash-tts".into(),
                family: GeminiFamily::Speech,
            },
            GeminiModel {
                id: "gemini-9-pro-tts".into(),
                family: GeminiFamily::Speech,
            },
            GeminiModel {
                id: "gemini-9-lite-tts".into(),
                family: GeminiFamily::Speech,
            },
        ];
        // Un service déclaré avec un modèle de voix qui liste les siennes.
        let services = vec![ServiceConfig {
            id: "s1".into(),
            name: "Hébergeur".into(),
            protocol: TriageProtocol::Chat,
            base_url: "http://127.0.0.1:9/v1".into(),
            models: vec![ServiceModel {
                id: "tts".into(),
                capability: Capability::Speech,
                voices: vec!["alloy".into(), "nova".into()],
                ..ServiceModel::default()
            }],
            keyless: false,
        }];
        let hosted = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        // Ce que lit chaque voix d'un service : sa voix Gemini, ou la première
        // de la liste du service.
        let online_reads = |p: &Pick| match &p.engine {
            EngineId::Service(_) => "tts alloy".to_owned(),
            _ => format!("{} fr-fr-advisor-3", p.model.as_deref().unwrap()),
        };
        let cx = Context {
            gemini_key: true,
            gemini_models: Some(&listing),
            services: &services,
            service_key: &|_| true,
            installed: &|_| true,
            gpu_fits: &|_| true,
            hibiki: Default::default(),
        };
        let mut cfg = AppConfig::default();
        cfg.services.clone_from(&services);
        let mut chains = catalog::Chains::default();
        let flash = Pick::gemini(GeminiFamily::Speech, "gemini-9-flash-tts");
        let pocket = Pick::engine(EngineId::Pocket);
        let mut chain = catalog::chain_of(&cfg, &chains, ACTIVITY);
        chain = catalog::choose(ACTIVITY, &chain, Slot::Voice, flash.clone()).0;
        let step = chain
            .steps
            .iter_mut()
            .find(|s| s.slot == Slot::Voice)
            .unwrap();
        set_service_relay(
            step,
            Some(Pick::gemini(GeminiFamily::Speech, "gemini-9-pro-tts")),
        );
        step.set_voice(&gemini_speech(), "fr-fr-advisor-3");
        step.set_voice(&pocket, "javert");
        catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, chain.clone()).unwrap();
        let langs = catalog::langs(&cfg, ACTIVITY);
        let offers: Vec<Offer> = catalog::offers(ACTIVITY, Slot::Voice, &chain, &langs, false, &cx);
        let lang = cfg.reader.language.clone();
        let local = |v: LocalVoice| {
            let speaker = crate::local_voice::Speaker::new(v, &lang, "javert").unwrap();
            speaker.label()
        };
        let mut tried = 0;
        let mut hosted_read = false;
        for offer in offers
            .iter()
            .filter(|o| super::super::chain::selectable(&o.availability))
        {
            let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Voice, offer.pick.clone());
            catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, next).unwrap();
            let kept = catalog::chain_of(&cfg, &chains, ACTIVITY);
            let step = kept.step(Slot::Voice).expect("la voix sert");
            assert!(
                step.pick.same_choice(&offer.pick),
                "{:?} gardé {:?}",
                offer.pick,
                step.pick
            );
            let voices = ReadSettings::new(&cfg, &kept).voices;
            let first = reads(&voices[0]);
            let expected = match offer.pick.engine.local_voice() {
                Some(v) => local(v),
                None => online_reads(&offer.pick),
            };
            assert_eq!(first, expected);
            hosted_read |= offer.pick.same_choice(&hosted);
            tried += 1;
            // Le relais : chaque voix d'un autre service ou aucune, puis chaque
            // voix locale, comme la liste du relais les écrit.
            if by_service(&step.pick) {
                let main = step.pick.clone();
                let others = listing
                    .iter()
                    .map(|m| Pick::gemini(GeminiFamily::Speech, &m.id))
                    .chain([hosted.clone()])
                    .filter(|p| !p.same_choice(&main))
                    .map(Some);
                for relay in std::iter::once(None).chain(others) {
                    for voice in [LocalVoice::Pocket, LocalVoice::Siwis] {
                        let mut set = kept.clone();
                        let step = set
                            .steps
                            .iter_mut()
                            .find(|s| s.slot == Slot::Voice)
                            .unwrap();
                        set_service_relay(step, relay.clone());
                        set_local(step, voice);
                        catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, set).unwrap();
                        let read = catalog::chain_of(&cfg, &chains, ACTIVITY);
                        let order: Vec<String> = ReadSettings::new(&cfg, &read)
                            .voices
                            .iter()
                            .map(reads)
                            .collect();
                        let mut expected = vec![online_reads(&main)];
                        expected.extend(relay.iter().map(online_reads));
                        expected.push(local(voice));
                        assert_eq!(order, expected);
                    }
                }
            }
        }
        assert!(
            hosted_read,
            "le modèle de voix du service est proposé et lit"
        );
        assert!(tried >= 6, "{tried} choix essayés");
        // Gemini → Pocket → Gemini : les modèles dorment derrière la voix
        // locale, et reviennent.
        let (to_local, _) = catalog::choose(ACTIVITY, &chain, Slot::Voice, pocket.clone());
        catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, to_local).unwrap();
        let asleep = catalog::chain_of(&cfg, &chains, ACTIVITY);
        let step = asleep.step(Slot::Voice).unwrap();
        assert_eq!(step.pick, pocket);
        assert_eq!(
            gemini_models(step),
            ["gemini-9-flash-tts", "gemini-9-pro-tts"]
        );
        // Les modèles dorment : seule la voix locale lit.
        let order: Vec<String> = ReadSettings::new(&cfg, &asleep)
            .voices
            .iter()
            .map(reads)
            .collect();
        assert_eq!(order, [local(LocalVoice::Pocket)]);
        let (back, _) = catalog::choose(ACTIVITY, &asleep, Slot::Voice, flash);
        catalog::set_chain(&mut cfg, &mut chains, ACTIVITY, back).unwrap();
        let order: Vec<String> =
            ReadSettings::new(&cfg, &catalog::chain_of(&cfg, &chains, ACTIVITY))
                .voices
                .iter()
                .map(reads)
                .collect();
        assert_eq!(
            order,
            [
                "gemini-9-flash-tts fr-fr-advisor-3".to_owned(),
                "gemini-9-pro-tts fr-fr-advisor-3".to_owned(),
                local(LocalVoice::Pocket),
            ]
        );
    }

    /// Une chaîne écrite sans voix locale n'en a pas : le relais affiché
    /// est celui de la chaîne, et y ajouter une voix locale la met en
    /// dernier.
    #[test]
    fn the_local_relay_is_the_one_the_chain_has() {
        let hosted = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        let mut step = Step::new(Slot::Voice, hosted.clone());
        assert_eq!(local_choice(&step), None);
        set_service_relay(&mut step, None);
        assert!(step.backups.is_empty(), "aucun relais inventé");
        set_local(&mut step, LocalVoice::Siwis);
        assert_eq!(local_choice(&step), Some(LocalVoice::Siwis));
        let gemini = Pick::new(
            EngineId::Gemini(GeminiFamily::Speech),
            Some("gemini-9-flash-tts".into()),
        );
        set_service_relay(&mut step, Some(gemini.clone()));
        assert_eq!(
            step.backups,
            [gemini, Pick::engine(EngineId::Siwis)],
            "la voix locale reste la dernière"
        );
        assert_eq!(step.pick, hosted);
    }

    /// Le temps restant, et non celui du départ de l'attente.
    #[test]
    fn a_quota_wait_counts_down() {
        for (left, said) in [(39.5, "40 s"), (9.5, "10 s"), (0.0, "1 s")] {
            let until = Instant::now() + std::time::Duration::from_secs_f32(left);
            let text = status_text(Status::Waiting(until), false);
            assert!(text.ends_with(said), "{text}");
        }
    }

    #[test]
    fn short_voice_ids_drop_their_language() {
        assert_eq!(short_voice_id("fr-fr-advisor-1"), "advisor-1");
        assert_eq!(short_voice_id("es-419-assistant-2"), "assistant-2");
        assert_eq!(short_voice_id("Achernar"), "Achernar");
    }
}
