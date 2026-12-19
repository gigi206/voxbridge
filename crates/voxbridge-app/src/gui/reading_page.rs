//! Page « Lecture à voix haute », refaite : le texte et « Lire » en tête (ce
//! qui sert à chaque fois), puis la langue du texte et la chaîne Voix →
//! Relais → Sortie (réglée une fois). La voix lit en ligne (Gemini, ou le
//! modèle de voix d'un service) avec ses relais, ou sur cet ordinateur. Les
//! voix se choisissent et s'écoutent dans la liste de leur étape.

use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke, Ui};
use voxbridge_core::catalog::{
    self, Activity, Availability, EngineId, GeminiFamily, Pick, Place, Slot, Step,
};
use voxbridge_core::config::{AppConfig, LocalVoice, POCKET_LANGUAGES};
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

/// Le modèle Gemini des voix de la bibliothèque.
fn gemini_speech() -> Pick {
    Pick::engine(EngineId::Gemini(GeminiFamily::Speech))
}

/// La voix lit avec Gemini en tête.
fn gemini_first(step: &Step) -> bool {
    step.pick.engine == EngineId::Gemini(GeminiFamily::Speech)
}

/// Voix en ligne (Gemini ou service), pas sur cet ordinateur.
fn online(pick: &Pick) -> bool {
    pick.engine.place() != Place::Local
}

/// Voix en ligne de l'étape, dans l'ordre : en tête, puis ses relais.
fn online_picks(step: &Step) -> Vec<Pick> {
    step.picks().filter(|p| online(p)).cloned().collect()
}

/// Modèles Gemini de la voix, dans l'ordre.
fn gemini_models(step: &Step) -> Vec<String> {
    step.picks()
        .filter(|p| p.engine == EngineId::Gemini(GeminiFamily::Speech))
        .filter_map(|p| p.model.clone())
        .collect()
}

/// Voix locale de la chaîne, en tête ou en dernier relais ; aucune : la
/// lecture s'arrête quand les voix en ligne ne peuvent plus lire.
fn local_choice(step: &Step) -> Option<LocalVoice> {
    step.picks().find_map(|p| p.engine.local_voice())
}

/// Relais de la voix en ligne : une autre voix en ligne ou aucune, puis la
/// voix locale.
fn set_online_relay(step: &mut Step, relay: Option<Pick>) {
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

    /// La voix locale qui lit vraiment : siwis ne lit que le français,
    /// Pocket lit à sa place ailleurs.
    /// La voix locale qui lirait (Pocket si la chaîne n'en a pas encore).
    fn local_voice_used(&self) -> LocalVoice {
        match local_choice(&self.reading_step()).unwrap_or(LocalVoice::Pocket) {
            LocalVoice::Siwis if self.cfg.reader.language.primary() != "fr" => LocalVoice::Pocket,
            voice => voice,
        }
    }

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
        let lang = &self.cfg.reader.language;
        let current = self.gemini_voice();
        let first = voices
            .iter()
            .find(|v| speaks(v, lang))
            .map(|v| v.id.clone());
        if let Some(first) = first
            && !voices.iter().any(|v| v.id == current && speaks(v, lang))
        {
            self.edit_reading(|s| s.set_voice(&gemini_speech(), first));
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
        let reads = if gemini_first(&self.reading_step()) && chars > MAX_CHUNK_CHARS {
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
                    Some(voice) => tr(
                        format!("Voix : {voice}."),
                        format!("Voice: {voice}."),
                        format!("声音：{voice}。"),
                    ),
                    None => tr(
                        "Voix à choisir dans la liste.",
                        "Voice to pick in the list.",
                        "请在列表中选择声音。",
                    )
                    .into(),
                };
            } else if swapped {
                tile.detail = tr(
                    "siwis ne lit que le français : Pocket lit à sa place.",
                    "siwis only reads French: Pocket reads instead.",
                    "siwis 只能朗读法语：由 Pocket 代读。",
                )
                .into();
            }
        }
        if online(&step.pick) {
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

    /// Le relais tel que la chaîne le dit : une autre voix en ligne (un
    /// autre modèle Gemini a son quota à part), puis la voix sur cet
    /// ordinateur.
    fn relay_tile(&mut self, cs: &ChainState) -> Tile {
        let step = self.reading_step();
        let relay = online_picks(&step).get(1).cloned();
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
                tr(
                    format!("Puis {local_name}, sur cet ordinateur."),
                    format!("Then {local_name}, on this computer."),
                    format!("然后是本机的 {local_name}。"),
                ),
            ),
            (Some(pick), None) => (
                self.pick_name(pick),
                tr(
                    "Le dernier : aucune voix sur cet ordinateur derrière lui.",
                    "The last one: no voice on this computer behind it.",
                    "最后一个：其后没有本机声音。",
                )
                .into(),
            ),
            (None, Some(local_name)) => (
                local_name,
                tr(
                    "Quand la voix en ligne ne peut plus lire.",
                    "When the online voice can no longer read.",
                    "在线声音无法朗读时使用。",
                )
                .into(),
            ),
            (None, None) => (
                tr("Aucun", "None", "无").into(),
                tr(
                    "Si la voix en ligne ne peut plus lire, la lecture s'arrête.",
                    "If the online voice can no longer read, reading stops.",
                    "在线声音无法朗读时，朗读会停止。",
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
                let current = self.gemini_voice();
                for (id, name, traits, description) in &rows {
                    let text = fold(&format!("{name} {traits} {description}"));
                    if !words.iter().all(|w| text.contains(w.as_str())) {
                        continue;
                    }
                    any = true;
                    let selected = *id == current;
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
            self.edit_reading(|s| s.set_voice(&gemini_speech(), id));
        }
        self.preview_row(
            ui,
            Place::Google,
            self.key.is_some(),
            tr(
                "Une phrase d'essai : une lecture du quota du jour.",
                "A test sentence: one read of the daily quota.",
                "试听一句：占用每日配额一次。",
            ),
        );
    }

    /// Les voix du modèle d'un service en tête : sa liste, cherchable, ou le
    /// nom à écrire quand il ne la donne pas ; et « Écouter ».
    fn service_voices(&mut self, ui: &mut Ui, step: &Step) {
        ui.add_space(6.0);
        let pick = step.pick.clone();
        // Nommée d'après le modèle, sous le titre « Voix » de la liste.
        let model = pick.model.as_deref().unwrap_or_default();
        let short = model.rsplit('/').next().unwrap_or(model);
        kit::list_label(
            ui,
            &tr(
                format!("Voix de {short}"),
                format!("{short} voice"),
                format!("{short} 的声音"),
            ),
        );
        let listed = catalog::service_model(&pick, &self.cfg.services)
            .map(|m| m.voices.clone())
            .unwrap_or_default();
        let current = step.voice_or_default(&pick, &self.cfg.services);
        let mut chosen = None;
        if listed.is_empty() {
            kit::list_note(
                ui,
                tr(
                    "Le service ne donne pas la liste de ses voix : écrivez le nom de celle à utiliser.",
                    "The service doesn't list its voices: type the name of the one to use.",
                    "该服务不提供声音列表：请输入要使用的声音名称。",
                ),
            );
            let mut text = step.voice(&pick).unwrap_or_default().to_owned();
            let field = ui.add(
                egui::TextEdit::singleline(&mut text)
                    .id_salt("voix_service_nom")
                    .desired_width(260.0)
                    .hint_text(tr("Nom de la voix", "Voice name", "声音名称")),
            );
            if field.changed() {
                chosen = Some(text);
            }
        } else {
            let (fresh, words) = if listed.len() > SEARCH_FROM {
                voice_search(ui)
            } else {
                (opened_now(ui, "voix_service"), Vec::new())
            };
            egui::ScrollArea::vertical()
                .id_salt("voix_service_liste")
                .max_height(240.0)
                .show(ui, |ui| {
                    let mut any = false;
                    for voice in &listed {
                        if !words.iter().all(|w| fold(voice).contains(w.as_str())) {
                            continue;
                        }
                        any = true;
                        let selected = current.as_deref() == Some(voice.as_str());
                        let row = kit::choice(ui, selected, voice, "", None, None, true);
                        if selected && fresh {
                            row.scroll_to_me(Some(egui::Align::Center));
                        }
                        if row.clicked() {
                            chosen = Some(voice.clone());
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
        }
        if let Some(voice) = chosen {
            self.edit_reading(|s| s.set_voice(&pick, voice));
        }
        let cs = self.registry_state(ACTIVITY, false, false);
        let ready = current.is_some() && selectable(&cs.availability(Slot::Voice, &pick));
        self.preview_row(
            ui,
            Place::Service,
            ready,
            tr(
                "Une phrase d'essai, lue par le service.",
                "A test sentence, read by the service.",
                "试听一句，由该服务朗读。",
            ),
        );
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
        let current = self.reading_pocket_voice();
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
                    let selected = current == voice;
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
                        self.start_reading(text, Some(place), &ctx);
                    }
                    ui.add(
                        egui::Label::new(RichText::new(note).font(regular(12.8)).color(pal().sub))
                            .wrap(),
                    );
                });
            });
    }

    /// Le relais entier : une autre voix en ligne, puis la voix sur cet
    /// ordinateur (et sa voix Pocket).
    fn relay_list(&mut self, ui: &mut Ui) {
        kit::popup_title(
            ui,
            tr("Relais", "Backup", "备用"),
            tr(
                "Quand la voix en ligne ne peut plus lire : quota épuisé, pas de réseau.",
                "When the online voice can no longer read: quota used up, no network.",
                "在线声音无法朗读时：配额用尽或无网络。",
            ),
        );
        let cs = self.registry_state(ACTIVITY, false, false);
        let step = self.reading_step();
        let picks = online_picks(&step);
        let relay = picks.get(1).cloned();
        kit::list_label(
            ui,
            tr(
                "D'abord une autre voix en ligne",
                "First another online voice",
                "先换另一个在线声音",
            ),
        );
        if gemini_first(&step) {
            kit::list_note(
                ui,
                tr(
                    "Un autre modèle Gemini a son propre quota du jour.",
                    "Another Gemini model has its own daily quota.",
                    "另一个 Gemini 模型有单独的每日配额。",
                ),
            );
        }
        let mut chosen: Option<Option<Pick>> = None;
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
        for offer in cs.offers(Slot::Voice) {
            let (pick, availability) = (offer.pick, offer.availability);
            if !online(&pick) || pick.model.is_none() || pick.same_choice(&step.pick) {
                continue;
            }
            let badge = self.pick_badge(&cs, Slot::Voice, &pick);
            let name = self.pick_name(&pick);
            let selected = relay.as_ref().is_some_and(|r| r.same_choice(&pick));
            if kit::choice(
                ui,
                selected,
                &name,
                "",
                badge.as_ref(),
                None,
                selected || selectable(&availability),
            )
            .clicked()
            {
                chosen = Some(Some(pick));
            }
        }
        if let Some(choice) = chosen {
            self.edit_reading(|s| set_online_relay(s, choice));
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
        let current = local_choice(&step);
        for voice in [LocalVoice::Pocket, LocalVoice::Siwis] {
            let engine = EngineId::from(voice);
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
        if self.local_voice_used() == LocalVoice::Pocket {
            self.pocket_voices_rows(ui);
        }
        let ready = self.local_voice_ready();
        self.preview_row(
            ui,
            Place::Local,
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
        let step = self.reading_step();
        if gemini_first(&step)
            && let Some(model) = self.local_voice_model()
            && !self.local_model_present(model)
        {
            ui.add_space(8.0);
            self.download_box(ui, ctx, &[model], Need::VoiceRelay);
        }
        // Vérifié le 2026-10-16 : `gemini-3.1-flash-tts-preview` refuse les
        // voix de la bibliothèque (« No matching speaker voice found »).
        // Derrière une voix locale, les modèles dorment.
        if online(&step.pick) {
            let recommended = GeminiFamily::Speech.recommended();
            let untried: Vec<String> = gemini_models(&step)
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
    use voxbridge_core::catalog::{Context, GeminiModel, Offer};
    use voxbridge_core::config::{Capability, ServiceConfig, ServiceModel, TriageProtocol};

    use crate::reader::{ReadSettings, ReadVoice};

    /// Ce qui lit, en mots : le modèle en ligne et sa voix, ou la voix
    /// locale.
    fn reads(v: &ReadVoice) -> String {
        match v {
            ReadVoice::Gemini { model, voice } => format!("{model} {voice}"),
            ReadVoice::Service(s) => format!("{} {}", s.model, s.voice),
            ReadVoice::Local { speaker, .. } => speaker.label(),
            ReadVoice::Unavailable { why, .. } => why.clone(),
        }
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
        }];
        let hosted = Pick::new(EngineId::Service("s1".into()), Some("tts".into()));
        // Ce que lit chaque voix en ligne : sa voix Gemini, ou la première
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
        set_online_relay(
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
            // Le relais : chaque autre voix en ligne ou aucune, puis chaque
            // voix locale, comme la liste du relais les écrit.
            if online(&step.pick) {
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
                        set_online_relay(step, relay.clone());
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
        set_online_relay(&mut step, None);
        assert!(step.backups.is_empty(), "aucun relais inventé");
        set_local(&mut step, LocalVoice::Siwis);
        assert_eq!(local_choice(&step), Some(LocalVoice::Siwis));
        let gemini = Pick::new(
            EngineId::Gemini(GeminiFamily::Speech),
            Some("gemini-9-flash-tts".into()),
        );
        set_online_relay(&mut step, Some(gemini.clone()));
        assert_eq!(
            step.backups,
            [gemini, Pick::engine(EngineId::Siwis)],
            "la voix locale reste la dernière"
        );
        assert_eq!(step.pick, hosted);
    }

    #[test]
    fn short_voice_ids_drop_their_language() {
        assert_eq!(short_voice_id("fr-fr-advisor-1"), "advisor-1");
        assert_eq!(short_voice_id("es-419-assistant-2"), "assistant-2");
        assert_eq!(short_voice_id("Achernar"), "Achernar");
    }
}
