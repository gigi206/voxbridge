//! Page « Lecture à voix haute », refaite : le texte et « Lire » en tête (ce
//! qui sert à chaque fois), puis la langue du texte et la chaîne Voix →
//! Relais → Sortie (réglée une fois). Les voix se choisissent et s'écoutent
//! dans la liste de leur étape.

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke, Ui};
use voxbridge_core::catalog::{Activity, Availability, EngineId, GeminiFamily, Pick, Slot};
use voxbridge_core::config::{LocalVoice, POCKET_LANGUAGES, ReaderEngine};
use voxbridge_gemini::tts::{self, MAX_CHUNK_CHARS, Voice};
use voxbridge_pocket::Language;

use super::VoxApp;
use super::chain::{ChainState, Need, Part, Tile, TileKind, selectable};
use super::languages;
use super::local_models::{self, LocalModel, voices_for};
use super::reading::{Status, VoiceList, preview_text, speaks, voice_name, voice_traits};
use super::text_models::fold;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::local_voice::{self, Speaker};
use crate::theme::{pal, regular, semibold};

const ACTIVITY: Activity = Activity::Reading;
const LANG_W: f32 = 190.0;
/// Au-delà de ce nombre de voix, la liste a un champ de recherche.
const SEARCH_FROM: usize = 8;

impl VoxApp {
    /// La page entière.
    pub(super) fn reading_page(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if matches!(self.reading.voices, VoiceList::Idle) && self.key.is_some() {
            self.load_voices(ctx);
        }
        self.settle_gemini_voice();
        let running = self.reading.running();
        let mut cs = self.registry_state(ACTIVITY, false, running);
        if self.reading_output_absent() {
            cs.block(
                tr(
                    "La sortie choisie n'est pas branchée : rebranchez-la, ou choisissez-en une autre dans « Sortie ».",
                    "The chosen output isn't plugged in: plug it back in, or pick another one in “Output”.",
                    "所选输出设备未连接：请重新连接，或在“输出”中选择其他设备。",
                )
                .to_owned(),
            );
        }
        let blocked = cs.blocked;
        self.page_title(
            ui,
            (
                tr("Lecture à voix haute", "Read aloud", "朗读"),
                tr(
                    "Collez un texte : voxbridge le lit avec la voix choisie.",
                    "Paste a text: voxbridge reads it with the chosen voice.",
                    "粘贴文字：voxbridge 用所选声音朗读。",
                ),
            ),
            300.0,
            |app, ui| app.read_button(ui, ctx, blocked),
        );
        ui.add_space(20.0);
        self.text_card(ui, ctx, blocked);
        ui.add_space(22.0);
        // Une lecture en cours garde ses réglages jusqu'au bout.
        ui.add_enabled_ui(!running, |ui| {
            self.reading_language(ui);
            ui.add_space(14.0);
            let tiles = self.reading_tiles(&cs);
            self.draw_chain(ui, &cs, &tiles, VoxApp::reading_list);
        });
        ui.add_space(12.0);
        self.reading_status(ui, ctx, &cs);
    }

    /// La voix Gemini parle la langue du texte : sinon, la première qui la
    /// parle (la langue vient de changer).
    fn settle_gemini_voice(&mut self) {
        let VoiceList::Ready(voices) = &self.reading.voices else {
            return;
        };
        let r = &mut self.cfg.reader;
        let mut shown = voices.iter().filter(|v| speaks(v, &r.language));
        let first = shown.next().map(|v| v.id.clone());
        if let Some(first) = first
            && !voices
                .iter()
                .any(|v| v.id == r.gemini_voice && speaks(v, &r.language))
        {
            r.gemini_voice = first;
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
                tr("Lire", "Read", "朗读"),
                Button::Primary,
                !blocked && !empty,
            );
            let read = if empty {
                read.on_disabled_hover_text(tr(
                    "Collez d'abord un texte ci-dessous.",
                    "Paste a text below first.",
                    "请先在下方粘贴文字。",
                ))
            } else {
                read.on_disabled_hover_text(tr(
                    "Ce qui manque est dit sous la chaîne.",
                    "What's missing is shown under the chain.",
                    "缺少的内容显示在流程下方。",
                ))
            };
            if read.clicked() {
                let text = self.reading.text.clone();
                self.start_reading(&text, None, ctx);
            }
            return;
        }
        let stop = kit::button(
            ui,
            icons::STOP,
            tr("Arrêter", "Stop", "停止"),
            Button::Stop,
            true,
        );
        if stop.clicked() {
            self.reading.stop();
        }
        ui.add_space(10.0);
        let text = if self.reading.preview {
            tr("Essai de la voix", "Trying the voice", "试听声音")
        } else {
            tr("Lecture", "Reading", "朗读中")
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
                                .hint_text(tr(
                                    "Collez ici le texte à lire…",
                                    "Paste the text to read here…",
                                    "在此粘贴要朗读的文字…",
                                ))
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
                    tr("Effacer", "Clear", "清空"),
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
    fn text_size(&self) -> String {
        let text = &self.reading.text;
        let chars = text.chars().count();
        if chars == 0 {
            return tr(
                "Ctrl+Entrée lit le texte sans quitter le champ.",
                "Ctrl+Enter reads the text without leaving the field.",
                "按 Ctrl+Enter 可直接朗读文字。",
            )
            .into();
        }
        let reads = if self.cfg.reader.engine == ReaderEngine::Gemini && chars > MAX_CHUNK_CHARS {
            tts::split_text(text, MAX_CHUNK_CHARS).len()
        } else {
            1
        };
        if reads > 1 {
            tr(
                format!("{chars} caractères · {reads} lectures du quota Gemini"),
                format!("{chars} characters · {reads} reads of the Gemini quota"),
                format!("{chars} 个字符 · 占用 Gemini 配额 {reads} 次"),
            )
        } else {
            tr(
                format!("{chars} caractères"),
                format!("{chars} characters"),
                format!("{chars} 个字符"),
            )
        }
    }

    // ---- Langue ----

    /// Langue du texte ; une autre langue prend la voix Pocket de son pays.
    fn reading_language(&mut self, ui: &mut Ui) {
        let p = pal();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(tr("Langue du texte", "Text language", "文字语言"))
                    .font(regular(13.5))
                    .color(p.sub),
            );
            ui.allocate_ui(egui::vec2(LANG_W, 30.0), |ui| {
                let r = &mut self.cfg.reader;
                let before = Language::from_code(r.language.as_str());
                languages::lang_combo_among(
                    ui,
                    "lecture_langue",
                    &mut r.language,
                    &POCKET_LANGUAGES,
                );
                let after = Language::from_code(r.language.as_str());
                if let Some(language) = after
                    && after != before
                {
                    r.pocket_voice = voxbridge_pocket::native_voice(language).to_owned();
                }
            });
        });
    }

    // ---- Chaîne ----

    fn reading_tiles(&mut self, cs: &ChainState) -> Vec<Tile> {
        let mut tiles = self.engine_tiles(cs);
        let r = &self.cfg.reader;
        for tile in &mut tiles {
            if tile.kind != TileKind::Engine(Slot::Voice) {
                continue;
            }
            match r.engine {
                ReaderEngine::Gemini => tile.detail = self.gemini_voice_line(),
                // siwis ne lit que le français : Pocket lit à sa place.
                ReaderEngine::Local
                    if r.local_voice == LocalVoice::Siwis && r.language.primary() != "fr" =>
                {
                    tile.detail = tr(
                        "siwis ne lit que le français : Pocket lit à sa place.",
                        "siwis only reads French: Pocket reads instead.",
                        "siwis 只能朗读法语：由 Pocket 代读。",
                    )
                    .into();
                }
                ReaderEngine::Local => {}
            }
        }
        if r.engine == ReaderEngine::Gemini {
            tiles.push(self.relay_tile(cs));
        }
        tiles.push(self.reading_output_tile());
        tiles
    }

    /// « advisor-1 · femme, 36 ans · médium », ou ce qu'on sait de la voix.
    fn gemini_voice_line(&self) -> String {
        let id = &self.cfg.reader.gemini_voice;
        match &self.reading.voices {
            VoiceList::Ready(voices) => match voices.iter().find(|v| &v.id == id) {
                Some(v) => format!("{} · {}", voice_name(v, false), voice_traits(v)),
                None => tr(
                    "Aucune voix Gemini dans cette langue.",
                    "No Gemini voice in this language.",
                    "此语言没有 Gemini 声音。",
                )
                .into(),
            },
            _ => short_voice_id(id).to_owned(),
        }
    }

    /// Le relais : un autre modèle Gemini (son quota à part), puis la voix
    /// sur cet ordinateur.
    fn relay_tile(&mut self, cs: &ChainState) -> Tile {
        let local = self.local_relay_pick();
        // La pastille du premier relais ; la voix locale passe devant s'il
        // lui manque quelque chose (à télécharger).
        let badge = match (
            cs.availability(Slot::Voice, &local),
            self.cfg.gemini.tts_models.get(1),
        ) {
            (Availability::Ready, Some(model)) => {
                let pick = Pick::gemini(GeminiFamily::Speech, model);
                self.pick_badge(cs, Slot::Voice, &pick)
            }
            _ => self.pick_badge(cs, Slot::Voice, &local),
        };
        let local_name = self.local_relay_name();
        let (name, detail) = match self.cfg.gemini.tts_models.get(1) {
            Some(model) => (
                self.models.name(model),
                tr(
                    format!("Puis {local_name}, sur cet ordinateur."),
                    format!("Then {local_name}, on this computer."),
                    format!("然后是本机的 {local_name}。"),
                ),
            ),
            None => (
                local_name,
                tr(
                    "Quand Gemini ne peut plus lire.",
                    "When Gemini can no longer read.",
                    "Gemini 无法朗读时使用。",
                )
                .into(),
            ),
        };
        Tile {
            kind: TileKind::Backup(Slot::Voice),
            icon: icons::ARROWS_CLOCKWISE,
            stage: tr("Relais", "Backup", "备用").into(),
            name,
            detail,
            badge,
            wanting: false,
        }
    }

    /// La voix locale qui lit vraiment (siwis hors du français : Pocket).
    fn local_relay_pick(&self) -> Pick {
        Pick::engine(match self.cfg.reader.preferred_local_voice() {
            LocalVoice::Pocket => EngineId::Pocket,
            LocalVoice::Siwis => EngineId::Siwis,
        })
    }

    /// « Pocket · Estelle » ou « siwis ».
    fn local_relay_name(&self) -> String {
        let r = &self.cfg.reader;
        match r.preferred_local_voice() {
            LocalVoice::Pocket => format!(
                "Pocket · {}",
                voxbridge_pocket::voice_label(&r.pocket_voice)
            ),
            LocalVoice::Siwis => "siwis".into(),
        }
    }

    fn reading_output_tile(&self) -> Tile {
        let outputs = self.outputs();
        let (name, detail, wanting) = match &self.cfg.reader.output {
            None => (
                tr("Sortie par défaut", "Default output", "默认输出").to_owned(),
                tr("Celle du système.", "The system's.", "系统默认的输出。").to_owned(),
                false,
            ),
            Some(o) => match outputs.iter().find(|(n, _)| n == o) {
                Some((_, description)) => (description.clone(), String::new(), false),
                None => (
                    tr("Appareil absent", "Device missing", "设备未连接").to_owned(),
                    tr(
                        "Rebranchez-le, ou choisissez une autre sortie.",
                        "Plug it back in, or pick another output.",
                        "请重新连接，或选择其他输出。",
                    )
                    .to_owned(),
                    true,
                ),
            },
        };
        Tile {
            kind: TileKind::Output,
            icon: icons::SPEAKER_HIGH,
            stage: tr("Sortie", "Output", "输出").into(),
            name,
            detail,
            badge: None,
            wanting,
        }
    }

    fn reading_output_absent(&self) -> bool {
        let outputs = self.outputs();
        self.cfg
            .reader
            .output
            .as_ref()
            .is_some_and(|o| !outputs.iter().any(|(n, _)| n == o))
    }

    // ---- Listes ----

    fn reading_list(&mut self, ui: &mut Ui, kind: TileKind, part: Part) {
        match (kind, part) {
            (_, Part::Top) => {}
            (TileKind::Engine(Slot::Voice), _) => match self.cfg.reader.engine {
                ReaderEngine::Gemini => self.gemini_voices(ui),
                ReaderEngine::Local => self.local_voices(ui),
            },
            (TileKind::Backup(Slot::Voice), _) => self.relay_list(ui),
            (TileKind::Output, _) => self.reading_output_list(ui),
            _ => {}
        }
    }

    /// Les voix Gemini de la langue du texte, cherchables, et « Écouter ».
    fn gemini_voices(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        kit::list_label(ui, tr("Voix", "Voice", "声音"));
        let voices = match &self.reading.voices {
            VoiceList::Ready(voices) => voices,
            VoiceList::Failed(e) => {
                kit::list_note(
                    ui,
                    &tr(
                        format!("La liste des voix n'a pas pu être lue : {e}"),
                        format!("The voice list couldn't be read: {e}"),
                        format!("无法读取声音列表：{e}"),
                    ),
                );
                let retry = kit::button(
                    ui,
                    icons::ARROWS_CLOCKWISE,
                    tr("Réessayer", "Try again", "重试"),
                    Button::Quiet,
                    true,
                );
                if retry.clicked() {
                    self.reading.voices = VoiceList::Idle;
                }
                return;
            }
            VoiceList::Idle | VoiceList::Loading(_) => {
                kit::list_note(
                    ui,
                    if self.key.is_none() {
                        tr(
                            "Les voix de Google se choisissent avec une clé Gemini.",
                            "Google voices are chosen with a Gemini key.",
                            "需要 Gemini 密钥才能选择 Google 声音。",
                        )
                    } else {
                        tr(
                            "Lecture de la liste des voix…",
                            "Reading the voice list…",
                            "正在读取声音列表…",
                        )
                    },
                );
                return;
            }
        };
        let lang = &self.cfg.reader.language;
        let shown: Vec<&Voice> = voices.iter().filter(|v| speaks(v, lang)).collect();
        if shown.is_empty() {
            kit::list_note(
                ui,
                tr(
                    "Aucune voix Gemini dans cette langue.",
                    "No Gemini voice in this language.",
                    "此语言没有 Gemini 声音。",
                ),
            );
            return;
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
        let (fresh, words) = if rows.len() > SEARCH_FROM {
            voice_search(ui)
        } else {
            (opened_now(ui, "voix_gemini"), Vec::new())
        };
        let mut chosen = None;
        egui::ScrollArea::vertical()
            .id_salt("voix_gemini_liste")
            .max_height(240.0)
            .show(ui, |ui| {
                let mut any = false;
                for (id, name, traits, description) in &rows {
                    let text = fold(&format!("{name} {traits} {description}"));
                    if !words.iter().all(|w| text.contains(w.as_str())) {
                        continue;
                    }
                    any = true;
                    let selected = *id == self.cfg.reader.gemini_voice;
                    let row = kit::choice(ui, selected, name, traits, None, None, true)
                        .on_hover_text(description);
                    if selected && fresh {
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                    if row.clicked() {
                        chosen = Some(id.clone());
                    }
                }
                if !any {
                    kit::list_note(
                        ui,
                        tr(
                            "Aucune voix ne correspond.",
                            "No voice matches.",
                            "没有匹配的声音。",
                        ),
                    );
                }
            });
        if let Some(id) = chosen {
            self.cfg.reader.gemini_voice = id;
        }
        self.preview_row(
            ui,
            ReaderEngine::Gemini,
            self.key.is_some(),
            tr(
                "Une phrase d'essai : une lecture du quota du jour.",
                "A test sentence: one read of the daily quota.",
                "试听一句：占用每日配额一次。",
            ),
        );
    }

    /// Voix sur cet ordinateur : celles de Pocket (toutes lisent les sept
    /// langues), ou siwis seule.
    fn local_voices(&mut self, ui: &mut Ui) {
        match self.cfg.reader.preferred_local_voice() {
            LocalVoice::Pocket => self.pocket_voices_rows(ui),
            LocalVoice::Siwis => {}
        }
        let ready = self.local_voice_ready();
        self.preview_row(
            ui,
            ReaderEngine::Local,
            ready,
            if ready {
                tr(
                    "Une phrase d'essai, sur cet ordinateur.",
                    "A test sentence, on this computer.",
                    "在本机试听一句。",
                )
            } else {
                tr(
                    "Téléchargez d'abord la voix (sous la chaîne).",
                    "Download the voice first (under the chain).",
                    "请先下载该声音（见流程下方）。",
                )
            },
        );
    }

    /// Les 27 voix Pocket, celles de la langue du texte d'abord.
    fn pocket_voices_rows(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        kit::list_label(ui, tr("Voix Pocket", "Pocket voice", "Pocket 声音"));
        kit::list_note(
            ui,
            tr(
                "Chacune garde l'accent de son locuteur ; toutes lisent les sept langues.",
                "Each keeps its speaker's accent; all read the seven languages.",
                "每个声音保留其说话人的口音；都能朗读七种语言。",
            ),
        );
        let language = Language::from_code(self.cfg.reader.language.as_str());
        let fresh = opened_now(ui, "voix_pocket_lecture");
        let mut chosen = None;
        egui::ScrollArea::vertical()
            .id_salt("voix_pocket_lecture_liste")
            .max_height(220.0)
            .show(ui, |ui| {
                for voice in voices_for(language) {
                    let here =
                        language.is_some_and(|l| voxbridge_pocket::installed(l, voice).is_some());
                    let detail = if here {
                        tr("Téléchargée", "Downloaded", "已下载")
                    } else {
                        ""
                    };
                    let selected = self.cfg.reader.pocket_voice == voice;
                    let label = local_models::pocket_voice_label(voice);
                    let row = kit::choice(ui, selected, &label, detail, None, None, true);
                    if selected && fresh {
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                    if row.clicked() {
                        chosen = Some(voice);
                    }
                }
            });
        if let Some(voice) = chosen {
            self.cfg.reader.pocket_voice = voice.to_owned();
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
        let r = &self.cfg.reader;
        Some(
            match local_voice::chosen(r.local_voice, &r.language, &r.pocket_voice)? {
                Speaker::Pocket(language, voice) => LocalModel::PocketVoice(language, voice),
                Speaker::Siwis => LocalModel::Voice(LocalVoice::Siwis),
            },
        )
    }

    /// « Écouter » la voix choisie avec `engine`, et ce que ça coûte.
    fn preview_row(&mut self, ui: &mut Ui, engine: ReaderEngine, ready: bool, note: &str) {
        ui.add_space(8.0);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(10, 2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let listen = kit::button(
                        ui,
                        icons::PLAY,
                        tr("Écouter", "Listen", "试听"),
                        Button::Quiet,
                        ready && !self.reading.running(),
                    );
                    if listen.clicked() {
                        let text = preview_text(&self.cfg.reader.language);
                        let ctx = ui.ctx().clone();
                        self.start_reading(text, Some(engine), &ctx);
                    }
                    ui.add(
                        egui::Label::new(RichText::new(note).font(regular(12.8)).color(pal().sub))
                            .wrap(),
                    );
                });
            });
    }

    /// Le relais entier : un autre modèle Gemini, puis la voix sur cet
    /// ordinateur (et sa voix Pocket).
    fn relay_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Relais", "Backup", "备用"),
            tr(
                "Quand Gemini ne peut plus lire : quota du jour épuisé, pas de réseau.",
                "When Gemini can no longer read: daily quota used up, no network.",
                "Gemini 无法朗读时：每日配额用尽或无网络。",
            ),
        );
        let cs = self.registry_state(ACTIVITY, false, false);
        let models = self.cfg.gemini.tts_models.clone();
        let main = models.first().cloned().unwrap_or_default();
        let relay = models.get(1).cloned();
        kit::list_label(
            ui,
            tr(
                "D'abord un autre modèle Gemini",
                "First another Gemini model",
                "先换另一个 Gemini 模型",
            ),
        );
        kit::list_note(
            ui,
            tr(
                "Son quota du jour est à part.",
                "It has its own daily quota.",
                "它有单独的每日配额。",
            ),
        );
        let mut chosen: Option<Option<String>> = None;
        if kit::choice(
            ui,
            relay.is_none(),
            tr("Aucun", "None", "无"),
            "",
            None,
            None,
            true,
        )
        .clicked()
        {
            chosen = Some(None);
        }
        let speech = EngineId::Gemini(GeminiFamily::Speech);
        for offer in cs.offers(Slot::Voice) {
            let Some(model) = offer
                .pick
                .model
                .clone()
                .filter(|_| offer.pick.engine == speech)
            else {
                continue;
            };
            if model == main {
                continue;
            }
            let badge = self.pick_badge(&cs, Slot::Voice, &offer.pick);
            let name = self.models.name(&model);
            let selected = relay.as_deref() == Some(model.as_str());
            if kit::choice(
                ui,
                selected,
                &name,
                "",
                badge.as_ref(),
                None,
                selected || selectable(&offer.availability),
            )
            .clicked()
            {
                chosen = Some(Some(model));
            }
        }
        if let Some(choice) = chosen {
            let mut next = vec![main];
            next.extend(choice);
            self.cfg.gemini.tts_models = next;
        }
        ui.add_space(6.0);
        kit::list_label(
            ui,
            tr(
                "Puis sur cet ordinateur",
                "Then on this computer",
                "然后在本机",
            ),
        );
        let french = self.cfg.reader.language.primary() == "fr";
        for voice in [LocalVoice::Pocket, LocalVoice::Siwis] {
            let engine = match voice {
                LocalVoice::Pocket => EngineId::Pocket,
                LocalVoice::Siwis => EngineId::Siwis,
            };
            let pick = Pick::engine(engine.clone());
            let usable = voice == LocalVoice::Pocket || french;
            let badge = if usable {
                self.pick_badge(&cs, Slot::Voice, &pick)
            } else {
                None
            };
            let note = (!usable).then(|| {
                tr(
                    "Ne lit que le français.",
                    "Only reads French.",
                    "只能朗读法语。",
                )
            });
            let name = self.pick_name(&pick);
            let detail = super::chain::engine_detail(ACTIVITY, &engine);
            if kit::choice(
                ui,
                self.cfg.reader.local_voice == voice,
                &name,
                detail,
                badge.as_ref(),
                note,
                usable,
            )
            .clicked()
            {
                self.cfg.reader.local_voice = voice;
            }
        }
        if self.cfg.reader.preferred_local_voice() == LocalVoice::Pocket {
            self.pocket_voices_rows(ui);
        }
        let ready = self.local_voice_ready();
        self.preview_row(
            ui,
            ReaderEngine::Local,
            ready,
            if ready {
                tr(
                    "Une phrase d'essai, sur cet ordinateur.",
                    "A test sentence, on this computer.",
                    "在本机试听一句。",
                )
            } else {
                tr(
                    "Téléchargez d'abord la voix (sous la chaîne).",
                    "Download the voice first (under the chain).",
                    "请先下载该声音（见流程下方）。",
                )
            },
        );
    }

    fn reading_output_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Sortie de la lecture", "Reading output", "朗读输出"),
            tr(
                "Haut-parleurs ou casque.",
                "Speakers or headphones.",
                "扬声器或耳机。",
            ),
        );
        ui.add_space(4.0);
        let current = self.cfg.reader.output.clone();
        let outputs = self.outputs();
        if let Some(absent) = current
            .as_ref()
            .filter(|c| !outputs.iter().any(|(n, _)| n == *c))
        {
            kit::choice(
                ui,
                true,
                tr("Appareil absent", "Device missing", "设备未连接"),
                absent,
                None,
                None,
                true,
            );
        }
        if kit::choice(
            ui,
            current.is_none(),
            tr("Sortie par défaut", "Default output", "默认输出"),
            tr("Celle du système.", "The system's.", "系统默认的输出。"),
            None,
            None,
            true,
        )
        .clicked()
        {
            self.cfg.reader.output = None;
            ui.close();
        }
        for (name, description) in outputs {
            let selected = current.as_deref() == Some(name.as_str());
            if kit::choice(ui, selected, &description, "", None, None, true).clicked() {
                self.cfg.reader.output = Some(name);
                ui.close();
            }
        }
    }

    // ---- Sous la chaîne ----

    fn reading_status(&mut self, ui: &mut Ui, ctx: &egui::Context, cs: &ChainState) {
        let p = pal();
        self.chain_status(ui, ctx, cs);
        // La voix du relais, si elle manque : la lecture s'arrêterait avec
        // le quota de Gemini.
        if self.cfg.reader.engine == ReaderEngine::Gemini
            && let Some(model) = self.local_voice_model()
            && !self.local_model_present(model)
        {
            ui.add_space(8.0);
            self.download_box(ui, ctx, &[model], Need::VoiceRelay);
        }
        // Vérifié le 2026-10-16 : `gemini-3.1-flash-tts-preview` refuse les
        // voix de la bibliothèque (« No matching speaker voice found »).
        if self.cfg.reader.engine == ReaderEngine::Gemini {
            let recommended = GeminiFamily::Speech.recommended();
            let untried: Vec<String> = self
                .cfg
                .gemini
                .tts_models
                .iter()
                .filter(|m| !recommended.contains(&m.as_str()))
                .map(|m| self.models.name(m))
                .collect();
            if !untried.is_empty() {
                let names = untried.join(", ");
                ui.add_space(8.0);
                kit::callout(
                    ui,
                    p.warn,
                    &tr(
                        format!(
                            "{names} : pas essayé avec ces voix, il peut les refuser. La voix sur cet ordinateur lit alors à sa place (pas pour « Écouter »)."
                        ),
                        format!(
                            "{names}: not tried with these voices, it may refuse them. The voice on this computer then reads instead (not for “Listen”)."
                        ),
                        format!(
                            "{names}：未用这些声音测试过，可能会拒绝。届时由本机语音代读（“试听”除外）。"
                        ),
                    ),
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
        Status::Connecting => tr("Connexion…", "Connecting…", "正在连接…").to_owned(),
        Status::Reading { index, total } if total > 1 => tr(
            format!("Lecture du morceau {index} sur {total}"),
            format!("Reading part {index} of {total}"),
            format!("正在朗读第 {index} 段，共 {total} 段"),
        ),
        Status::Reading { .. } => tr("Lecture…", "Reading…", "正在朗读…").to_owned(),
        Status::Waiting(seconds) => tr(
            format!("Quota par minute atteint : reprise dans {seconds} s"),
            format!("Per-minute quota reached: resuming in {seconds} s"),
            format!("已达每分钟配额：{seconds} 秒后继续"),
        ),
    };
    if preview {
        tr(
            format!("Essai de la voix · {text}"),
            format!("Trying the voice · {text}"),
            format!("试听声音 · {text}"),
        )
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

/// La liste `key` vient de s'ouvrir : vrai à ses deux premières images (la
/// première d'une fenêtre surgissante ne sert qu'à la mesurer, un
/// défilement demandé là se perd).
fn opened_now(ui: &Ui, key: &str) -> bool {
    let id = ui.id().with(("ouverte", key));
    let frame = ui.ctx().cumulative_frame_nr();
    let (first, last): (u64, u64) = ui.data(|d| d.get_temp(id)).unwrap_or((frame, frame));
    let first = if last + 1 < frame { frame } else { first };
    ui.data_mut(|d| d.insert_temp(id, (first, frame)));
    frame <= first + 1
}

/// Champ de recherche des voix Gemini : la liste vient-elle de s'ouvrir, et
/// les mots cherchés.
fn voice_search(ui: &mut Ui) -> (bool, Vec<String>) {
    let fresh = opened_now(ui, "voix_gemini");
    let id = ui.id().with("recherche_voix");
    let mut query: String = if fresh {
        String::new()
    } else {
        ui.data(|d| d.get_temp(id)).unwrap_or_default()
    };
    egui::Frame::new()
        .inner_margin(Margin::symmetric(10, 2))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut query)
                    .hint_text(tr(
                        "Chercher : femme, grave, advisor…",
                        "Search: woman, low, advisor…",
                        "搜索：女声、低音、advisor…",
                    ))
                    .desired_width(f32::INFINITY),
            );
        });
    ui.add_space(4.0);
    let words = fold(&query).split_whitespace().map(str::to_owned).collect();
    ui.data_mut(|d| d.insert_temp(id, query));
    (fresh, words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxbridge_core::catalog::{self, Context, GeminiModel, Offer};
    use voxbridge_core::config::{AppConfig, ServiceConfig};

    /// Tout ce que les listes de la Lecture laissent prendre s'écrit dans la
    /// configuration et s'y relit : la voix, le modèle Gemini du relais, la
    /// voix locale du relais ; Gemini → voix locale → Gemini garde les
    /// modèles et les voix.
    #[test]
    fn every_reading_pick_is_written_and_read_back() {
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
        let services: Vec<ServiceConfig> = Vec::new();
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
        cfg.gemini.tts_models = vec!["gemini-9-flash-tts".into(), "gemini-9-pro-tts".into()];
        cfg.reader.gemini_voice = "fr-fr-advisor-3".into();
        cfg.reader.pocket_voice = "javert".into();
        let chain = catalog::from_config(&cfg, ACTIVITY);
        let langs = catalog::langs(&cfg, ACTIVITY);
        let offers: Vec<Offer> = catalog::offers(ACTIVITY, Slot::Voice, &chain, &langs, false, &cx);
        let mut tried = 0;
        for offer in offers
            .iter()
            .filter(|o| super::super::chain::selectable(&o.availability))
        {
            let (next, _) = catalog::choose(ACTIVITY, &chain, Slot::Voice, offer.pick.clone());
            let mut written = cfg.clone();
            catalog::apply(&mut written, ACTIVITY, &next)
                .unwrap_or_else(|e| panic!("{:?} : {e:?}", offer.pick));
            let read = catalog::from_config(&written, ACTIVITY);
            let step = read.on(Slot::Voice).expect("la voix sert");
            assert!(
                step.pick.same_choice(&offer.pick),
                "{:?} relu {:?}",
                offer.pick,
                step.pick
            );
            assert_eq!(written.reader.gemini_voice, "fr-fr-advisor-3");
            assert_eq!(written.reader.pocket_voice, "javert");
            tried += 1;
            // Le relais : chaque autre modèle Gemini ou aucun, puis chaque
            // voix locale, comme la liste du relais les écrit.
            if written.reader.engine == ReaderEngine::Gemini {
                let main = written.gemini.tts_models[0].clone();
                let others = listing
                    .iter()
                    .map(|m| Some(m.id.clone()))
                    .filter(|m| m.as_ref() != Some(&main));
                for relay in std::iter::once(None).chain(others) {
                    for local in [LocalVoice::Pocket, LocalVoice::Siwis] {
                        let mut set = written.clone();
                        set.gemini.tts_models =
                            std::iter::once(main.clone()).chain(relay.clone()).collect();
                        set.reader.local_voice = local;
                        let read = catalog::from_config(&set, ACTIVITY);
                        let mut again = set.clone();
                        catalog::apply(&mut again, ACTIVITY, &read).unwrap();
                        assert_eq!(again.gemini.tts_models, set.gemini.tts_models);
                        assert_eq!(again.reader.local_voice, local);
                        assert_eq!(again.reader.engine, ReaderEngine::Gemini);
                    }
                }
            }
        }
        assert!(tried >= 5, "{tried} choix essayés");
        // Gemini → Pocket → Gemini : les modèles dorment derrière la voix
        // locale, et reviennent.
        let pocket = Pick::engine(EngineId::Pocket);
        let (local, _) = catalog::choose(ACTIVITY, &chain, Slot::Voice, pocket);
        let mut written = cfg.clone();
        catalog::apply(&mut written, ACTIVITY, &local).unwrap();
        assert_eq!(written.reader.engine, ReaderEngine::Local);
        assert_eq!(written.gemini.tts_models, cfg.gemini.tts_models);
        let back = catalog::from_config(&written, ACTIVITY);
        let flash = Pick::gemini(GeminiFamily::Speech, "gemini-9-flash-tts");
        let (gemini, _) = catalog::choose(ACTIVITY, &back, Slot::Voice, flash);
        catalog::apply(&mut written, ACTIVITY, &gemini).unwrap();
        assert_eq!(written.reader.engine, ReaderEngine::Gemini);
        assert_eq!(written.gemini.tts_models, cfg.gemini.tts_models);
        assert_eq!(written.reader.local_voice, LocalVoice::Pocket);
        assert_eq!(written.reader.gemini_voice, "fr-fr-advisor-3");
    }

    #[test]
    fn short_voice_ids_drop_their_language() {
        assert_eq!(short_voice_id("fr-fr-advisor-1"), "advisor-1");
        assert_eq!(short_voice_id("es-419-assistant-2"), "assistant-2");
        assert_eq!(short_voice_id("Achernar"), "Achernar");
    }
}
