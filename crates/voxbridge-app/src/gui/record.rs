//! L'enregistrement du son dans l'interface : l'interrupteur de la barre de
//! titre, qui sert aussi de voyant ; la question posée avant de le mettre ; ce
//! qui a été écrit ; les réglages.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText, Ui};
use voxbridge_core::config::{RecordFormat, RecordingConfig, Side};
use voxbridge_media::Format;

use super::VoxApp;
use crate::files::documents;
use crate::i18n::{colon, tr};
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{Recorder, Wanted, folder, format, mic_label, take_stem};
use crate::subtitles::Source;
use crate::theme::{self, pal, regular};

/// Ce qui reste libre entre le nom d'une fenêtre et ses boutons.
const TITLE_GAP: f32 = 16.0;

/// Fenêtre où la question a été posée.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    Main,
    Seance,
}

/// Une prise arrêtée dont la fin s'écrit encore.
struct Ending {
    recorder: Recorder,
    take: u64,
    stopped: Instant,
}

#[derive(Default)]
pub(super) struct Recording {
    /// `Some` : l'interrupteur est mis.
    recorder: Option<Recorder>,
    /// Prises commencées : le rang de la dernière.
    take: u64,
    /// Arrêtés dont la fin s'écrit encore.
    ending: Vec<Ending>,
    asking: Option<Asked>,
    /// Le dernier enregistrement terminé, à dire jusqu'à « × ».
    last: Vec<PathBuf>,
    errors: Vec<String>,
    open_error: Option<String>,
}

impl Recording {
    /// La prise de rang `take` a fini de s'écrire. Une autre a commencé : ces
    /// fichiers ne sont pas des siens (« Enregistrements récents » les
    /// montre) ; ses échecs se disent toujours.
    fn written(&mut self, take: u64, files: Vec<PathBuf>, errors: Vec<String>) {
        if take == self.take {
            self.last.extend(files);
        }
        self.errors.extend(errors);
    }
}

fn format_name(format: Format) -> String {
    match format {
        Format::Opus(k) => format!("Opus {k} kbit/s"),
        Format::Mp3(k) => format!("MP3 {k} kbit/s"),
        Format::Flac => "FLAC".to_owned(),
    }
}

/// De quoi il s'agit, puis chaque échec : à la suite s'il est seul, sinon un
/// par ligne.
fn errors_text(errors: &[&str]) -> String {
    let (what, colon) = (tr!("gui_record.sound_recording"), colon());
    match errors {
        [one] => format!("{what}{colon}{one}"),
        several => format!("{what}{}\n{}", colon.trim_end(), several.join("\n")),
    }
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

/// L'enregistrement en cours finit-il avec la séance qui s'efface ? Non s'il est
/// pour la suite : mis d'avance (rien encore d'enregistré) ou devant le texte
/// d'un fichier ; ni si une traduction sans texte (Hibiki) parle encore.
fn ends_with_seance(busy: bool, from_file: bool, recorded: bool) -> bool {
    !busy && !from_file && recorded
}

/// Chaque son de `heard` une fois, quel que soit le nombre d'activités qui
/// l'entendent ; `default_mic` : celui d'une activité partie sans le connaître.
fn wanted(heard: impl Iterator<Item = Source>, default_mic: Option<&str>) -> Vec<Wanted> {
    let mut wanted: Vec<Wanted> = Vec::new();
    for source in heard {
        let source = source.named(default_mic);
        let Some(key) = source.key(None) else {
            continue;
        };
        let label = match &source {
            Source::App(app) => app.clone(),
            Source::Mic(_) => mic_label().to_owned(),
        };
        if !wanted.iter().any(|w| w.key == key) {
            wanted.push(Wanted { key, source, label });
        }
    }
    wanted
}

impl VoxApp {
    /// L'interrupteur est mis.
    pub(super) fn recording_on(&self) -> bool {
        self.recording.recorder.is_some()
    }

    /// `path` est un enregistrement dont l'écriture n'est pas finie.
    pub(super) fn being_recorded(&self, path: &Path) -> bool {
        let recording = self.recording.recorder.iter();
        let ending = self.recording.ending.iter().map(|e| &e.recorder);
        recording
            .chain(ending)
            .any(|r| r.writing().any(|p| p == path))
    }

    /// Ce qui s'écoute en ce moment.
    fn heard_sounds(&self) -> Vec<Wanted> {
        let flows = [Side::Outgoing, Side::Incoming]
            .into_iter()
            .filter(|&side| self.flow_ui(side).busy())
            .filter_map(|side| self.flow_hears(side));
        let heard = flows.chain(self.subtitles.heard());
        wanted(heard, self.default_source.as_deref())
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
            self.recording.errors = vec![tr!("gui_record.no_folder_to_record_into").to_owned()];
            return;
        };
        self.recording.take += 1;
        self.recording.last.clear();
        self.recording.errors.clear();
        self.recording.open_error = None;
        self.recording.recorder = Some(Recorder::new(
            format(&self.cfg.recording),
            folder,
            take_stem(crate::clock::now()),
        ));
        self.follow_recording();
    }

    /// La séance s'efface : son enregistrement aussi s'arrête
    /// ([`ends_with_seance`]).
    pub(super) fn end_recording_of_seance(&mut self) {
        let recorder = self.recording.recorder.as_ref();
        let recorded = recorder.is_some_and(|r| r.since().is_some());
        if ends_with_seance(self.writers_busy(), self.seance.holds_file(), recorded) {
            self.stop_recording();
        }
    }

    /// Rend les captures ; les fichiers sont dits une fois écrits.
    pub(super) fn stop_recording(&mut self) {
        self.recording.asking = None;
        if let Some(mut recorder) = self.recording.recorder.take() {
            recorder.stop();
            self.recording.ending.push(Ending {
                recorder,
                take: self.recording.take,
                stopped: Instant::now(),
            });
        }
    }

    /// À chaque image : dit ce qui a fini de s'écrire.
    pub(super) fn end_recordings(&mut self, ctx: &egui::Context) {
        if self.recording.ending.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        let done: Vec<_> = self
            .recording
            .ending
            .extract_if(.., |e| e.recorder.done())
            .collect();
        for ending in done {
            self.announce(ending);
        }
    }

    /// Avant de quitter : attend que tous les fichiers soient entiers.
    pub(super) fn finish_recordings(&mut self) {
        self.stop_recording();
        for ending in std::mem::take(&mut self.recording.ending) {
            self.announce(ending);
        }
    }

    fn announce(&mut self, ending: Ending) {
        let (files, errors) = ending.recorder.finish();
        for e in &errors {
            eprintln!("voxbridge : {e}");
        }
        self.recording.written(ending.take, files, errors);
    }

    /// Le bouton de la barre de titre : « Enregistrer le son », puis, mis, le
    /// voyant avec la durée, qui arrête.
    pub(super) fn record_button(&mut self, ui: &mut Ui, place: Asked) {
        let Some(recorder) = &self.recording.recorder else {
            // Barre étroite (la fenêtre « Séance ») : l'icône seule, le nom
            // au survol.
            let name = tr!("gui_record.record_the_sound");
            let room = ui.available_width() - TITLE_GAP;
            let fits = kit::button_width(ui, icons::RECORD, name, Button::Small) <= room;
            let label = if fits { name } else { "" };
            let about = tr!("gui_record.keeps_the_sound_being_listened_to");
            let resp = kit::button(ui, icons::RECORD, label, Button::Small, true);
            let resp = if fits {
                resp.on_hover_text(about)
            } else {
                resp.on_hover_text(format!("{name}\n{about}"))
            };
            if resp.clicked() {
                self.recording.asking = Some(place);
            }
            return;
        };
        let text = match recorder.since() {
            Some(since) if recorder.live() > 0 => clock(since.elapsed().as_secs()),
            _ if recorder.failing() => tr!("gui_record.nothing_is_being_recorded").to_owned(),
            _ => tr!("gui_record.waiting_for_sound").to_owned(),
        };
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        let resp = kit::button(ui, icons::STOP, &text, Button::SmallStop, true)
            .on_hover_text(tr!("gui_record.click_to_stop_the_recording"));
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
            tr!("gui_record.record_the_sound_2"),
            |ui| {
                kit::modal_text(
                    ui,
                    tr!("gui_record.everything_listened_to_microphone_app_is"),
                    false,
                );
                kit::modal_text(ui, &tr!("gui_record.in_can_be_changed_in_settings"), true);
                kit::modal_warning(ui, tr!("gui_record.tell_the_people_being_recorded_in"));
            },
            |ui| {
                let yes = kit::button(
                    ui,
                    icons::RECORD,
                    tr!("gui_record.record"),
                    Button::Confirm,
                    true,
                )
                .clicked();
                let no = kit::button(ui, "", tr!("common.cancel"), Button::Quiet, true).clicked();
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

    /// Ce qui n'a pas marché à l'enregistrement du son, là où son bouton
    /// est : la principale et la fenêtre « Séance ». `closable` : une fois
    /// l'enregistrement fini, « Fermer » est dans le cadre.
    pub(super) fn record_errors(&mut self, ui: &mut Ui, closable: bool) {
        let recorder = self.recording.recorder.as_ref();
        let running = recorder.map_or(&[][..], Recorder::errors);
        let errors: Vec<&str> = self
            .recording
            .errors
            .iter()
            .chain(running)
            .map(String::as_str)
            .collect();
        if errors.is_empty() {
            return;
        }
        let text = errors_text(&errors);
        if !closable || recorder.is_some() {
            kit::callout(ui, pal().warn, &text);
            return;
        }
        let mut dismiss = false;
        kit::callout_with(ui, pal().warn, &text, |ui| {
            let label = tr!("gui_record.dismiss");
            dismiss = kit::button(ui, "", label, Button::Small, true).clicked();
        });
        if dismiss {
            self.recording.errors.clear();
        }
    }

    /// Ce qui vient d'être enregistré, et ce qui n'a pas marché ; sur toutes
    /// les pages.
    pub(super) fn record_notices(&mut self, ui: &mut Ui) {
        let p = pal();
        let recording = self.recording.recorder.is_some();
        // Un fichier écrit : sa ligne, dessous, ferme le tout.
        self.record_errors(ui, self.recording.last.is_empty());
        // Dit seulement si l'écriture se fait attendre.
        let waiting = |e: &Ending| e.stopped.elapsed() >= Duration::from_secs(1);
        if self.recording.ending.iter().any(waiting) {
            let text = tr!("gui_record.the_recording_is_still_being_written");
            kit::callout(ui, p.sub, text);
        }
        if recording || self.recording.last.is_empty() {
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
        let files = names.join(tr!("common.list_comma"));
        let text = tr!("gui_record.sound_recorded", files = files);
        let mut open = false;
        let mut dismiss = false;
        let mut analyze = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                dismiss =
                    kit::button(ui, "", tr!("gui_record.dismiss"), Button::Small, true).clicked();
                open = kit::button(ui, "", tr!("common.open_the_folder"), Button::Small, true)
                    .clicked();
                analyze = kit::button(
                    ui,
                    "",
                    tr!("common.analyze"),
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
            self.analyze_recording(self.recording.last.clone());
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
            tr!("gui_record.sound_recording"),
            tr!("gui_record.the_switch_is_in_the_title"),
            0.0,
            |_| {},
        );
        ui.add_space(12.0);
        let mut cfg = self.cfg.recording.clone();
        kit::group(ui, |ui| {
            let sub = match cfg.format {
                RecordFormat::Opus => tr!("gui_record.the_smallest_files_made_for_speech"),
                RecordFormat::Mp3 => tr!("gui_record.plays_everywhere_files_larger_than_opus"),
                RecordFormat::Flac => tr!("gui_record.lossless_the_largest_files"),
            };
            kit::row(
                ui,
                icons::RECORD,
                tr!("gui_record.format"),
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
                tr!("gui_record.folder"),
                tr!("gui_record.empty_the_documents_folder_nothing_there"),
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
    fn a_recording_ends_only_with_the_seance_it_followed() {
        assert!(ends_with_seance(false, false, true));
        // Hibiki parle encore ; mis devant le texte d'un fichier ; mis d'avance.
        assert!(!ends_with_seance(true, false, true));
        assert!(!ends_with_seance(false, true, true));
        assert!(!ends_with_seance(false, false, false));
    }

    /// « Enregistrer le son » mis d'avance, puis « Démarrer » : la conversation
    /// s'enregistre, même partie du texte d'un fichier.
    #[test]
    #[ignore = "réglages vides, hors de la session"]
    fn a_recording_armed_before_the_start_goes_on() {
        let ctx = egui::Context::default();
        let mut app = super::super::drawing::isolated_app(&ctx);
        app.cfg.subtitles.mic_enabled = false;
        let folder = std::env::temp_dir().join("sons");
        app.cfg.recording.folder = Some(folder.display().to_string());
        app.seance.mark_file();
        app.start_recording();
        app.start_conversation(&ctx);
        assert!(!app.seance.holds_file(), "séance neuve");
        assert!(app.recording_on());
    }

    /// « Analyser » n'envoie que la dernière prise, même quand celle d'avant
    /// finit de s'écrire pendant qu'elle dure.
    #[test]
    fn a_late_take_does_not_join_the_next_one() {
        let mut recording = Recording {
            take: 2,
            ..Recording::default()
        };
        recording.written(1, vec!["prise 1".into()], vec!["disque plein".into()]);
        assert!(recording.last.is_empty());
        assert_eq!(recording.errors, ["disque plein"]);
        recording.written(2, vec!["micro".into()], Vec::new());
        recording.written(2, vec!["appli".into()], Vec::new());
        assert_eq!(recording.last, [PathBuf::from("micro"), "appli".into()]);
    }

    /// Le système change de micro : la traduction et la Conversation gardent
    /// celui de leur départ, l'enregistrement aussi.
    #[test]
    fn a_recording_keeps_the_microphone_in_use() {
        let mic = Source::Mic(None).named(Some("A"));
        let app = Source::App("Zoom".into());
        let heard = [mic.clone(), app, mic, Source::Mic(None)];
        let wanted = wanted(heard.into_iter(), Some("B"));
        let keys: Vec<_> = wanted.iter().map(|w| w.key.as_str()).collect();
        // Le dernier, parti sans micro connu, suit celui du moment.
        assert_eq!(keys, ["micro:A", "app:Zoom", "micro:B"]);
    }

    #[test]
    fn durations_read_like_a_clock() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(187), "3:07");
        assert_eq!(clock(3729), "1:02:09");
    }

    #[test]
    fn failures_say_what_failed() {
        let one = errors_text(&["a.opus : accès refusé"]);
        assert_eq!(one, "Enregistrement du son : a.opus : accès refusé");
        assert_eq!(errors_text(&["a", "b"]), "Enregistrement du son :\na\nb");
    }
}
