//! Micros et sorties : ce qui est branché, ce que suit une activité qui n'a
//! pas choisi (le réglage commun, sinon le système), et les tuiles et listes
//! des pages et des Réglages.

use eframe::egui::{self, Ui};
use voxbridge_audio_pw::REDIRECT_SINK;
use voxbridge_core::catalog::Activity;
use voxbridge_core::config::{AppConfig, AudioConfig, OWN_APP_NAME, VIRTUAL_MIC_NODE_NAME};

use super::VoxApp;
use super::chain::{Tile, TileKind};
use crate::i18n::tr;
use crate::icons;
use crate::kit;

/// Largeur d'un choix de périphérique dans les Réglages.
const CONTROL: f32 = 300.0;

/// `node.name` et nom lisible d'un micro ou d'une sortie.
type Devices = [(String, String)];

fn described<'a>(devices: &'a Devices, name: &str) -> Option<&'a str> {
    devices
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, description)| description.as_str())
}

fn mic_missing() -> &'static str {
    tr!("Micro absent", "Microphone missing", "麦克风未连接")
}

fn output_missing() -> &'static str {
    tr!("Appareil absent", "Device missing", "设备未连接")
}

fn default_mic_name() -> &'static str {
    tr!("Micro par défaut", "Default microphone", "默认麦克风")
}

fn default_output_name() -> &'static str {
    tr!("Sortie par défaut", "Default output", "默认输出")
}

fn system_output() -> &'static str {
    tr!("Celle du système.", "The system's.", "系统默认的输出。")
}

/// Ce que suit « par défaut » quand un choix commun est fait.
fn from_settings(description: &str) -> String {
    tr!(
        format!("{description} (Réglages)"),
        format!("{description} (Settings)"),
        format!("{description}（设置）"),
    )
}

/// Périphériques à choisir : celui qui manque, « par défaut », puis les
/// branchés. Rend le nouveau choix (`Some(None)` : par défaut).
fn choices(
    ui: &mut Ui,
    current: Option<&str>,
    devices: &Devices,
    missing: &str,
    default: (&str, &str),
) -> Option<Option<String>> {
    let mut chosen = None;
    if let Some(absent) = current.filter(|c| described(devices, c).is_none()) {
        kit::choice(ui, true, missing, absent, None, None, true);
    }
    if kit::choice(
        ui,
        current.is_none(),
        default.0,
        default.1,
        None,
        None,
        true,
    )
    .clicked()
    {
        chosen = Some(None);
    }
    for (name, description) in devices {
        let selected = current == Some(name.as_str());
        if kit::choice(ui, selected, description, "", None, None, true).clicked() {
            chosen = Some(Some(name.clone()));
        }
    }
    chosen
}

/// Liste déroulante d'un périphérique, au nom abrégé s'il est long.
fn device_combo(ui: &mut Ui, id: &str, shown: &str, list: impl FnOnce(&mut Ui)) {
    egui::ComboBox::from_id_salt(id)
        .width(CONTROL - 20.0)
        .height(420.0)
        .truncate()
        .selected_text(shown)
        .show_ui(ui, list);
}

impl VoxApp {
    /// Micros de cette machine (le micro virtuel de voxbridge exclu).
    pub(super) fn mics(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .filter(|n| {
                n.class.starts_with("Audio/Source")
                    && n.name != VIRTUAL_MIC_NODE_NAME
                    && n.app != OWN_APP_NAME
            })
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect()
    }

    pub(super) fn outputs(&self) -> Vec<(String, String)> {
        self.nodes
            .iter()
            .filter(|n| n.class == "Audio/Sink" && n.name != REDIRECT_SINK && n.app != OWN_APP_NAME)
            .map(|n| (n.name.clone(), n.description.clone()))
            .collect()
    }

    /// Nom du micro par défaut du système, s'il est connu.
    fn system_mic(&self, mics: &Devices) -> Option<String> {
        self.default_source
            .as_deref()
            .and_then(|d| described(mics, d))
            .map(str::to_owned)
    }

    /// Ce qu'écoute une activité sans micro à elle, tel qu'il se lit.
    pub(super) fn followed_mic(&self, mics: &Devices) -> String {
        match &self.cfg.audio.mic {
            Some(m) => from_settings(described(mics, m).unwrap_or(mic_missing())),
            None => self.system_mic(mics).unwrap_or_default(),
        }
    }

    /// Le micro d'une activité (le sien, sinon le commun) n'est pas branché.
    pub(super) fn mic_unplugged(&self, own: Option<&String>) -> bool {
        let mics = self.mics();
        own.or(self.cfg.audio.mic.as_ref())
            .is_some_and(|m| described(&mics, m).is_none())
    }

    /// Comme [`Self::mic_unplugged`], pour une sortie.
    pub(super) fn output_unplugged(&self, own: Option<&String>) -> bool {
        let outputs = self.outputs();
        own.or(self.cfg.audio.output.as_ref())
            .is_some_and(|o| described(&outputs, o).is_none())
    }

    /// L'étape « Micro » d'une chaîne : le micro de l'activité.
    pub(super) fn mic_tile(&self, own: Option<&String>) -> Tile {
        let mics = self.mics();
        let wanting = self.mic_unplugged(own);
        let (name, detail) = match own {
            Some(m) => match described(&mics, m) {
                Some(description) => (description.to_owned(), String::new()),
                None => (
                    mic_missing().to_owned(),
                    tr!(
                        "Rebranchez-le, ou choisissez un autre micro.",
                        "Plug it back in, or pick another microphone.",
                        "请重新连接，或选择其他麦克风。",
                    )
                    .to_owned(),
                ),
            },
            None if wanting => (
                mic_missing().to_owned(),
                tr!(
                    "Rebranchez-le, ou changez le micro dans les Réglages.",
                    "Plug it back in, or change the microphone in Settings.",
                    "请重新连接，或在设置中更换麦克风。",
                )
                .to_owned(),
            ),
            None => (default_mic_name().to_owned(), self.followed_mic(&mics)),
        };
        Tile {
            kind: TileKind::Source,
            icon: icons::MICROPHONE,
            stage: tr!("Micro", "Microphone", "麦克风").into(),
            name,
            detail,
            badge: None,
            wanting,
        }
    }

    /// L'étape « Sortie » d'une chaîne ; `advice` : ce qu'on en dit quand
    /// elle est branchée (`default_advice` pour celle du système).
    pub(super) fn output_tile(
        &self,
        icon: &'static str,
        own: Option<&String>,
        advice: &str,
        default_advice: &str,
    ) -> Tile {
        let outputs = self.outputs();
        let wanting = self.output_unplugged(own);
        let (name, detail) = match own {
            Some(o) => match described(&outputs, o) {
                Some(description) => (description.to_owned(), advice.to_owned()),
                None => (
                    output_missing().to_owned(),
                    tr!(
                        "Rebranchez-le, ou choisissez une autre sortie.",
                        "Plug it back in, or pick another output.",
                        "请重新连接，或选择其他输出。",
                    )
                    .to_owned(),
                ),
            },
            None if wanting => (
                output_missing().to_owned(),
                tr!(
                    "Rebranchez-le, ou changez la sortie dans les Réglages.",
                    "Plug it back in, or change the output in Settings.",
                    "请重新连接，或在设置中更换输出。",
                )
                .to_owned(),
            ),
            None => {
                let detail = match &self.cfg.audio.output {
                    Some(o) => from_settings(described(&outputs, o).unwrap_or(output_missing())),
                    None => default_advice.to_owned(),
                };
                (default_output_name().to_owned(), detail)
            }
        };
        Tile {
            kind: TileKind::Output,
            icon,
            stage: tr!("Sortie", "Output", "输出").into(),
            name,
            detail,
            badge: None,
            wanting,
        }
    }

    /// Liste des micros d'une activité : `field` est le réglage qu'elle
    /// change.
    pub(super) fn mic_list(
        &mut self,
        ui: &mut Ui,
        sub: &str,
        field: fn(&mut AppConfig) -> &mut Option<String>,
    ) {
        kit::popup_title(ui, tr!("Votre micro", "Your microphone", "您的麦克风"), sub);
        ui.add_space(4.0);
        let mics = self.mics();
        let followed = self.followed_mic(&mics);
        let current = field(&mut self.cfg).clone();
        if let Some(chosen) = choices(
            ui,
            current.as_deref(),
            &mics,
            mic_missing(),
            (default_mic_name(), &followed),
        ) {
            *field(&mut self.cfg) = chosen;
            ui.close();
        }
    }

    /// Liste des sorties d'une activité.
    pub(super) fn output_list(
        &mut self,
        ui: &mut Ui,
        title: &str,
        sub: &str,
        field: fn(&mut AppConfig) -> &mut Option<String>,
    ) {
        kit::popup_title(ui, title, sub);
        ui.add_space(4.0);
        let outputs = self.outputs();
        let followed = match &self.cfg.audio.output {
            Some(o) => from_settings(described(&outputs, o).unwrap_or(output_missing())),
            None => system_output().to_owned(),
        };
        let current = field(&mut self.cfg).clone();
        if let Some(chosen) = choices(
            ui,
            current.as_deref(),
            &outputs,
            output_missing(),
            (default_output_name(), &followed),
        ) {
            *field(&mut self.cfg) = chosen;
            ui.close();
        }
    }

    /// Réglages : le micro et la sortie communs.
    pub(super) fn sound_section(&mut self, ui: &mut Ui) {
        kit::section_head(
            ui,
            tr!("Son", "Sound", "声音"),
            tr!(
                "Ce que suivent les activités qui n'ont pas choisi leur micro ou leur sortie.",
                "What activities follow when they haven't picked their own microphone or output.",
                "未单独选择麦克风或输出的功能都使用这里的设置。",
            ),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let [voice, app, conversation, dictation, reading] = [
            Activity::MyVoice,
            Activity::AppAudio,
            Activity::Conversation,
            Activity::Dictation,
            Activity::Reading,
        ]
        .map(Activity::title);
        let (mics, outputs) = (self.mics(), self.outputs());
        let audio = self.cfg.audio.clone();
        let shown = |own: &Option<String>, devices: &Devices, missing: &str| match own {
            Some(name) => described(devices, name).unwrap_or(missing).to_owned(),
            None => tr!("Celui du système", "The system's", "跟随系统").to_owned(),
        };
        let system_mic = self.system_mic(&mics).unwrap_or_default();
        let mic = shown(&audio.mic, &mics, mic_missing());
        let output = match &audio.output {
            Some(_) => shown(&audio.output, &outputs, output_missing()),
            None => tr!("Celle du système", "The system's", "跟随系统").to_owned(),
        };
        let mut chosen = AudioConfig::default();
        let (mut set_mic, mut set_output) = (false, false);
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::MICROPHONE,
                tr!("Micro", "Microphone", "麦克风"),
                &tr!(
                    format!("{voice}, {dictation}, {conversation} et les prises des workflows."),
                    format!("{voice}, {dictation}, {conversation} and workflow recordings."),
                    format!("{voice}、{dictation}、{conversation}和工作流录音。"),
                ),
                CONTROL,
                |ui| {
                    device_combo(ui, "reglages_micro", &mic, |ui| {
                        if let Some(choice) = choices(
                            ui,
                            audio.mic.as_deref(),
                            &mics,
                            mic_missing(),
                            (
                                tr!("Celui du système", "The system's", "跟随系统"),
                                &system_mic,
                            ),
                        ) {
                            (chosen.mic, set_mic) = (choice, true);
                            ui.close();
                        }
                    });
                },
            );
            kit::divider(ui);
            kit::row(
                ui,
                icons::SPEAKER_HIGH,
                tr!("Sortie", "Output", "输出"),
                &tr!(
                    format!("{app}, {reading} et les voix des workflows."),
                    format!("{app}, {reading} and workflow voices."),
                    format!("{app}、{reading}和工作流语音。"),
                ),
                CONTROL,
                |ui| {
                    device_combo(ui, "reglages_sortie", &output, |ui| {
                        if let Some(choice) = choices(
                            ui,
                            audio.output.as_deref(),
                            &outputs,
                            output_missing(),
                            (tr!("Celle du système", "The system's", "跟随系统"), ""),
                        ) {
                            (chosen.output, set_output) = (choice, true);
                            ui.close();
                        }
                    });
                },
            );
        });
        if set_mic {
            self.cfg.audio.mic = chosen.mic;
        }
        if set_output {
            self.cfg.audio.output = chosen.output;
        }
    }
}
