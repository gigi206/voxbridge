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
    tr!("common.microphone_missing")
}

fn output_missing() -> &'static str {
    tr!("devices.device_missing")
}

fn default_mic_name() -> &'static str {
    tr!("common.default_microphone")
}

fn default_output_name() -> &'static str {
    tr!("devices.default_output")
}

fn system_output() -> &'static str {
    tr!("common.the_systems")
}

/// Le micro par défaut du système, tel qu'il se lit. `started` : le nœud
/// qu'une capture a pris à son départ ; elle le garde quand le système en
/// change, et l'attend quand il est débranché.
fn default_mic<'a>(mics: &'a Devices, started: Option<&str>, now: Option<&str>) -> &'a str {
    match started {
        Some(mic) => described(mics, mic).unwrap_or(mic_missing()),
        None => now.and_then(|m| described(mics, m)).unwrap_or_default(),
    }
}

/// Ce que suit « par défaut » quand un choix commun est fait.
fn from_settings(description: &str) -> String {
    tr!("devices.settings")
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

    /// Ce qu'écoute une activité sans micro à elle, tel qu'il se lit
    /// (`started` : voir [`default_mic`]).
    pub(super) fn followed_mic(&self, mics: &Devices, started: Option<&str>) -> String {
        match &self.cfg.audio.mic {
            Some(m) => from_settings(described(mics, m).unwrap_or(mic_missing())),
            None => default_mic(mics, started, self.default_source.as_deref()).to_owned(),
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

    /// L'étape « Micro » d'une chaîne : le micro de l'activité (`started` :
    /// voir [`default_mic`]).
    pub(super) fn mic_tile(&self, own: Option<&String>, started: Option<&str>) -> Tile {
        let mics = self.mics();
        let wanting = self.mic_unplugged(own);
        let (name, detail) = match own {
            Some(m) => match described(&mics, m) {
                Some(description) => (description.to_owned(), String::new()),
                None => (
                    mic_missing().to_owned(),
                    tr!("devices.chosen_for_this_page").to_owned(),
                ),
            },
            None if wanting => (
                mic_missing().to_owned(),
                tr!("devices.chosen_in_settings").to_owned(),
            ),
            None => (
                default_mic_name().to_owned(),
                self.followed_mic(&mics, started),
            ),
        };
        Tile {
            kind: TileKind::Source,
            icon: icons::MICROPHONE,
            stage: tr!("devices.microphone").into(),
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
                    tr!("devices.chosen_for_this_page").to_owned(),
                ),
            },
            None if wanting => (
                output_missing().to_owned(),
                tr!("devices.chosen_in_settings").to_owned(),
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
            stage: tr!("devices.output").into(),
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
        kit::popup_title(ui, tr!("devices.your_microphone"), sub);
        ui.add_space(4.0);
        let mics = self.mics();
        let followed = self.followed_mic(&mics, None);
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
        ui.add_space(6.0);
        let mic = self.mic_heard(current.as_ref());
        kit::in_list(ui, |ui| self.mic_test_row(ui, mic));
        ui.add_space(4.0);
    }

    /// `node.name` du micro qu'écoute une activité : le sien, sinon le commun,
    /// sinon celui du système.
    pub(super) fn mic_heard(&self, own: Option<&String>) -> Option<String> {
        own.or(self.cfg.audio.mic.as_ref())
            .or(self.default_source.as_ref())
            .cloned()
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
            tr!("devices.sound"),
            tr!("devices.what_activities_follow_when_they_havent"),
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
            None => tr!("devices.the_systems").to_owned(),
        };
        let system_mic = default_mic(&mics, None, self.default_source.as_deref()).to_owned();
        let mic = shown(&audio.mic, &mics, mic_missing());
        let output = match &audio.output {
            Some(_) => shown(&audio.output, &outputs, output_missing()),
            None => tr!("devices.the_systems_2").to_owned(),
        };
        let mut chosen = AudioConfig::default();
        let (mut set_mic, mut set_output) = (false, false);
        kit::group(ui, |ui| {
            kit::row(
                ui,
                icons::MICROPHONE,
                tr!("devices.microphone"),
                &tr!("devices.and_workflow_recordings"),
                CONTROL,
                |ui| {
                    device_combo(ui, "reglages_micro", &mic, |ui| {
                        if let Some(choice) = choices(
                            ui,
                            audio.mic.as_deref(),
                            &mics,
                            mic_missing(),
                            (tr!("devices.the_systems"), &system_mic),
                        ) {
                            (chosen.mic, set_mic) = (choice, true);
                            ui.close();
                        }
                    });
                },
            );
            let common = self.mic_heard(None);
            kit::under_row(ui, |ui| self.mic_test_row(ui, common));
            kit::divider(ui);
            kit::row(
                ui,
                icons::SPEAKER_HIGH,
                tr!("devices.output"),
                &tr!("devices.and_workflow_voices"),
                CONTROL,
                |ui| {
                    device_combo(ui, "reglages_sortie", &output, |ui| {
                        if let Some(choice) = choices(
                            ui,
                            audio.output.as_deref(),
                            &outputs,
                            output_missing(),
                            (tr!("devices.the_systems_2"), ""),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Parti sur le casque, un flux garde le casque : la page ne nomme pas le
    /// micro que le système désigne ensuite.
    #[test]
    fn the_default_microphone_is_the_one_listened_to() {
        let mics = [("casque", "Casque"), ("webcam", "Webcam")]
            .map(|(name, shown)| (name.to_owned(), shown.to_owned()));
        assert_eq!(default_mic(&mics, None, Some("webcam")), "Webcam");
        assert_eq!(default_mic(&mics, Some("casque"), Some("webcam")), "Casque");
        // Débranché : il est attendu.
        assert_eq!(
            default_mic(&mics[1..], Some("casque"), Some("webcam")),
            mic_missing()
        );
        assert_eq!(default_mic(&mics, None, None), "");
    }
}
