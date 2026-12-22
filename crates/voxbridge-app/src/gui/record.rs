//! L'enregistrement du son dans l'interface : l'interrupteur de la barre de
//! titre, qui sert aussi de voyant ; la question posée avant de le mettre ; ce
//! qui a été écrit ; les réglages.

use std::path::PathBuf;

use eframe::egui::{self, Align, Layout, RichText, Ui};
use voxbridge_core::config::{RecordFormat, RecordingConfig, Side};
use voxbridge_media::Format;

use super::VoxApp;
use super::keep::file_stem;
use crate::files::documents;
use crate::flow_text;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{Recorder, Wanted, mic_label};
use crate::subtitles::Source;
use crate::theme::{self, pal, regular};

/// Fenêtre où la question a été posée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    Main,
    Seance,
}

#[derive(Default)]
pub(super) struct Recording {
    /// `Some` : l'interrupteur est mis.
    recorder: Option<Recorder>,
    asking: Option<Asked>,
    /// Le dernier enregistrement terminé, à dire jusqu'à « × ».
    last: Vec<PathBuf>,
    errors: Vec<String>,
    open_error: Option<String>,
}

/// Format du réglage, avec son débit.
fn format(cfg: &RecordingConfig) -> Format {
    // Un débit écrit à la main et hors liste : le plus proche qui existe.
    let nearest = |wanted: u32, list: &[u32]| {
        list.iter()
            .copied()
            .min_by_key(|&k| k.abs_diff(wanted))
            .unwrap_or(wanted)
    };
    match cfg.format {
        RecordFormat::Opus => Format::Opus(nearest(cfg.opus_kbps, &Format::OPUS_KBPS)),
        RecordFormat::Mp3 => Format::Mp3(nearest(cfg.mp3_kbps, &Format::MP3_KBPS)),
        RecordFormat::Flac => Format::Flac,
    }
}

fn format_name(format: Format) -> String {
    match format {
        Format::Opus(k) => format!("Opus {k} kbit/s"),
        Format::Mp3(k) => format!("MP3 {k} kbit/s"),
        Format::Flac => "FLAC".to_owned(),
    }
}

/// Dossier des enregistrements : celui choisi, sinon Documents.
pub(super) fn folder(cfg: &RecordingConfig) -> Option<PathBuf> {
    cfg.folder
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .or_else(documents)
}

/// Durée affichée : « 3:07 », « 1:02:09 ».
fn clock(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

impl VoxApp {
    /// L'interrupteur est mis.
    pub(super) fn recording_on(&self) -> bool {
        self.recording.recorder.is_some()
    }

    /// Ce qui s'écoute en ce moment : chaque son une fois, quel que soit le
    /// nombre d'activités qui l'entendent.
    fn heard_sounds(&self) -> Vec<Wanted> {
        let flows = [Side::Outgoing, Side::Incoming]
            .into_iter()
            .filter(|&side| {
                let f = self.flow_ui(side);
                f.running || f.restart_pending
            })
            .filter_map(|side| flow_text::heard(&self.cfg, side));
        let conversation = self.subtitles.heard();
        let mut wanted: Vec<Wanted> = Vec::new();
        for source in flows.chain(conversation) {
            let (source, label) = match source {
                Source::App(app) => (Source::App(app.clone()), app),
                Source::Mic(mic) => {
                    let Some(mic) = mic.or_else(|| self.default_source.clone()) else {
                        continue;
                    };
                    (Source::Mic(Some(mic)), mic_label().to_owned())
                }
            };
            let Some(key) = source.key(None) else {
                continue;
            };
            if !wanted.iter().any(|w| w.key == key) {
                wanted.push(Wanted { key, source, label });
            }
        }
        wanted
    }

    /// À chaque image : les captures suivent ce qui s'écoute.
    pub(super) fn follow_recording(&mut self) {
        if !self.recording_on() {
            return;
        }
        let wanted = self.heard_sounds();
        if let Some(recorder) = &mut self.recording.recorder {
            recorder.follow(&self.pw, &wanted);
        }
    }

    pub(super) fn start_recording(&mut self) {
        if self.recording_on() {
            return;
        }
        let Some(folder) = folder(&self.cfg.recording) else {
            self.recording.errors = vec![
                tr(
                    "Aucun dossier où enregistrer.",
                    "No folder to record into.",
                    "没有可用于录音的文件夹。",
                )
                .to_owned(),
            ];
            return;
        };
        let started = self.seance.started_at().unwrap_or_else(chrono::Local::now);
        self.recording.last.clear();
        self.recording.errors.clear();
        self.recording.open_error = None;
        self.recording.recorder = Some(Recorder::new(
            format(&self.cfg.recording),
            folder,
            file_stem(Some(started)),
        ));
        self.follow_recording();
    }

    /// Ferme les fichiers et dit où ils sont.
    pub(super) fn stop_recording(&mut self) {
        self.recording.asking = None;
        if let Some(recorder) = self.recording.recorder.take() {
            (self.recording.last, self.recording.errors) = recorder.finish();
        }
    }

    /// Le bouton de la barre de titre : « Enregistrer le son », puis, mis, le
    /// voyant avec la durée, qui arrête.
    pub(super) fn record_button(&mut self, ui: &mut Ui, place: Asked) {
        let Some(recorder) = &self.recording.recorder else {
            let resp = kit::button(
                ui,
                icons::RECORD,
                tr("Enregistrer le son", "Record the sound", "录音"),
                Button::Small,
                true,
            )
            .on_hover_text(tr(
                "Garde le son écouté (micro, application) dans des fichiers, pour le retravailler plus tard.",
                "Keeps the sound being listened to (microphone, app) in files, to work on it later.",
                "将正在收听的声音（麦克风、应用）保存为文件，供以后处理。",
            ));
            if resp.clicked() {
                self.recording.asking = Some(place);
            }
            return;
        };
        let text = match recorder.since() {
            Some(since) if recorder.live() > 0 => clock(since.elapsed().as_secs()),
            _ => tr("En attente d'un son", "Waiting for sound", "等待声音").to_owned(),
        };
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
        let resp = kit::button(ui, icons::STOP, &text, Button::SmallStop, true).on_hover_text(tr(
            "Le son s'enregistre. Cliquer pour arrêter.",
            "The sound is being recorded. Click to stop.",
            "正在录音。点击停止。",
        ));
        if resp.clicked() {
            self.stop_recording();
        }
    }

    /// La question avant d'enregistrer : où, et la mise en garde.
    pub(super) fn record_question(&mut self, ctx: &egui::Context, place: Asked) {
        if self.recording.asking != Some(place) {
            return;
        }
        let format = format_name(format(&self.cfg.recording));
        let folder =
            folder(&self.cfg.recording).map_or_else(String::new, |f| f.display().to_string());
        let ((yes, no), closed) = kit::modal(
            ctx,
            "enregistrer_le_son",
            420.0,
            tr("Enregistrer le son ?", "Record the sound?", "要录音吗？"),
            |ui| {
                kit::modal_text(
                    ui,
                    tr(
                        "Tout ce qui est écouté (micro, application) s'enregistre, un fichier par son, jusqu'à ce que vous arrêtiez.",
                        "Everything listened to (microphone, app) is recorded, one file per sound, until you stop.",
                        "所有正在收听的声音（麦克风、应用）都会录下，每个声音一个文件，直到您停止。",
                    ),
                    false,
                );
                kit::modal_text(
                    ui,
                    &tr(
                        format!("{format}, dans {folder} (modifiable dans Réglages)."),
                        format!("{format}, in {folder} (can be changed in Settings)."),
                        format!("{format}，保存在 {folder}（可在“设置”中修改）。"),
                    ),
                    true,
                );
                kit::modal_warning(
                    ui,
                    tr(
                        "Prévenez les personnes enregistrées : dans beaucoup de pays, dont la France, enregistrer une conversation privée sans leur accord est interdit.",
                        "Tell the people being recorded: in many countries, including France, recording a private conversation without their consent is illegal.",
                        "请告知被录音的人：在包括法国在内的许多国家，未经同意录制私人谈话是违法的。",
                    ),
                );
            },
            |ui| {
                let yes = kit::button(
                    ui,
                    icons::RECORD,
                    tr("Enregistrer", "Record", "开始录音"),
                    Button::Confirm,
                    true,
                )
                .clicked();
                let no = kit::button(ui, "", tr("Annuler", "Cancel", "取消"), Button::Quiet, true)
                    .clicked();
                (yes, no)
            },
        );
        if yes {
            self.recording.asking = None;
            self.start_recording();
        } else if no || closed {
            self.recording.asking = None;
        }
    }

    /// Ce qui vient d'être enregistré, et ce qui n'a pas marché ; sur toutes
    /// les pages.
    pub(super) fn record_notices(&mut self, ui: &mut Ui) {
        let p = pal();
        for e in &self.recording.errors {
            kit::callout(ui, p.warn, e);
        }
        if let Some(recorder) = &self.recording.recorder {
            for e in recorder.errors() {
                kit::callout(ui, p.warn, e);
            }
            return;
        }
        if self.recording.last.is_empty() {
            return;
        }
        let names: Vec<String> = self
            .recording
            .last
            .iter()
            .filter_map(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        let folder = self.recording.last[0]
            .parent()
            .map(|f| f.display().to_string())
            .unwrap_or_default();
        let text = tr(
            format!("Son enregistré : {}", names.join(", ")),
            format!("Sound recorded: {}", names.join(", ")),
            format!("已录音：{}", names.join("、")),
        );
        let mut open = false;
        let mut dismiss = false;
        let mut analyze = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                dismiss = kit::button(ui, "", tr("Fermer", "Dismiss", "关闭"), Button::Small, true)
                    .clicked();
                open = kit::button(
                    ui,
                    "",
                    tr("Ouvrir le dossier", "Open the folder", "打开文件夹"),
                    Button::Small,
                    true,
                )
                .clicked();
                analyze = kit::button(
                    ui,
                    "",
                    tr("Analyser", "Analyze", "分析"),
                    Button::Small,
                    !self.analysis.running(),
                )
                .clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = RichText::new(text).font(regular(13.0)).color(p.sub);
                    ui.add(egui::Label::new(text).truncate())
                        .on_hover_text(format!("{folder}\n{}", names.join("\n")));
                });
            });
        });
        if analyze {
            self.analyze_files(self.recording.last.clone());
        }
        if open {
            self.recording.open_error = crate::open_outside(&folder).err();
        }
        if let Some(e) = &self.recording.open_error {
            kit::callout(ui, p.warn, e);
        }
        if dismiss {
            self.recording.last.clear();
            self.recording.errors.clear();
            self.recording.open_error = None;
        }
    }

    /// Les réglages de l'enregistrement : format, débit et dossier.
    pub(super) fn recording_section(&mut self, ui: &mut Ui) {
        kit::section_head(
            ui,
            tr("Enregistrement du son", "Sound recording", "录音"),
            tr(
                "L'interrupteur est dans la barre de titre ; rien ne s'enregistre de lui-même.",
                "The switch is in the title bar; nothing records by itself.",
                "开关位于标题栏；不会自动录音。",
            ),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let mut cfg = self.cfg.recording.clone();
        kit::group(ui, |ui| {
            let sub = match cfg.format {
                RecordFormat::Opus => tr(
                    "Les fichiers les plus petits, fait pour la voix.",
                    "The smallest files, made for speech.",
                    "文件最小，专为语音设计。",
                ),
                RecordFormat::Mp3 => tr(
                    "Lisible partout, fichiers plus gros qu'en Opus.",
                    "Plays everywhere, files larger than Opus.",
                    "到处都能播放，文件比 Opus 大。",
                ),
                RecordFormat::Flac => tr(
                    "Sans perte : les fichiers les plus gros.",
                    "Lossless: the largest files.",
                    "无损：文件最大。",
                ),
            };
            kit::row(
                ui,
                icons::RECORD,
                tr("Format", "Format", "格式"),
                sub,
                340.0,
                |ui| {
                    if cfg.format != RecordFormat::Flac {
                        bitrate(ui, &mut cfg);
                    }
                    let name = |f| match f {
                        RecordFormat::Opus => "Opus",
                        RecordFormat::Mp3 => "MP3",
                        RecordFormat::Flac => "FLAC",
                    };
                    egui::ComboBox::from_id_salt("format_enregistrement")
                        .width(110.0)
                        .selected_text(name(cfg.format))
                        .show_ui(ui, |ui| {
                            for f in RecordFormat::ALL {
                                ui.selectable_value(&mut cfg.format, f, name(f));
                            }
                        });
                },
            );
            kit::divider(ui);
            let default = documents()
                .map(|d| d.display().to_string())
                .unwrap_or_default();
            let mut folder = cfg.folder.clone().unwrap_or_default();
            kit::row(
                ui,
                icons::HARD_DRIVES,
                tr("Dossier", "Folder", "文件夹"),
                tr(
                    "Vide : le dossier Documents. Rien n'y est jamais remplacé.",
                    "Empty: the Documents folder. Nothing there is ever replaced.",
                    "留空：“文档”文件夹。其中的文件永远不会被覆盖。",
                ),
                340.0,
                |ui| {
                    ui.add(
                        theme::field(&mut folder)
                            .hint_text(default)
                            .desired_width(340.0),
                    );
                },
            );
            cfg.folder = Some(folder).filter(|f| !f.is_empty());
        });
        self.cfg.recording = cfg;
    }

    /// Développement : l'interrupteur mis au lancement (`VOXBRIDGE_RECORD`).
    pub(super) fn record_at_launch(&mut self) {
        if std::env::var_os("VOXBRIDGE_RECORD").is_some() {
            self.start_recording();
        }
    }
}

/// Liste des débits du format choisi.
fn bitrate(ui: &mut Ui, cfg: &mut RecordingConfig) {
    let (value, list): (&mut u32, &[u32]) = match cfg.format {
        RecordFormat::Opus => (&mut cfg.opus_kbps, &Format::OPUS_KBPS),
        _ => (&mut cfg.mp3_kbps, &Format::MP3_KBPS),
    };
    egui::ComboBox::from_id_salt("debit_enregistrement")
        .width(120.0)
        .selected_text(format!("{value} kbit/s"))
        .show_ui(ui, |ui| {
            for &k in list {
                ui.selectable_value(value, k, format!("{k} kbit/s"));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_picks_a_bitrate_that_exists() {
        let cfg = |format, opus_kbps, mp3_kbps| RecordingConfig {
            format,
            opus_kbps,
            mp3_kbps,
            folder: None,
        };
        assert_eq!(format(&cfg(RecordFormat::Opus, 32, 128)), Format::Opus(32));
        assert_eq!(format(&cfg(RecordFormat::Opus, 20, 128)), Format::Opus(16));
        assert_eq!(format(&cfg(RecordFormat::Mp3, 32, 9999)), Format::Mp3(320));
        assert_eq!(format(&cfg(RecordFormat::Flac, 0, 0)), Format::Flac);
    }

    #[test]
    fn durations_read_like_a_clock() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(187), "3:07");
        assert_eq!(clock(3729), "1:02:09");
    }

    #[test]
    fn an_empty_folder_means_documents() {
        let mut cfg = RecordingConfig {
            folder: Some("  ".into()),
            ..RecordingConfig::default()
        };
        assert_eq!(folder(&cfg), documents());
        cfg.folder = Some("/srv/sons".into());
        assert_eq!(folder(&cfg), Some(PathBuf::from("/srv/sons")));
    }
}
