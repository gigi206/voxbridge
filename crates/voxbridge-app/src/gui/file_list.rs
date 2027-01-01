//! Liste des fichiers à traiter, et qui y parle : pages « Fichiers » et
//! « Workflows ». Le sélecteur de fichiers du bureau, ou le chemin tapé quand
//! il ne répond pas ; les fichiers déposés dans la fenêtre y arrivent aussi.

use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ashpd::desktop::ResponseError;
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use eframe::egui::{self, RichText, Ui};
use voxbridge_core::transcript::Voice;

use super::wake;
use crate::analyze::several_takes;
use crate::files::name_of;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::record::voice_of;
use crate::theme::{self, pal, regular};

enum Picked {
    /// `elsewhere` : d'autres ont été choisis hors de cet ordinateur.
    Files {
        files: Vec<PathBuf>,
        elsewhere: bool,
    },
    /// Fenêtre fermée sans rien choisir.
    Nothing,
    /// Pas de sélecteur de fichiers sur ce bureau.
    Unavailable(String),
}

/// Choisi, mais pas un fichier de cet ordinateur.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Odd {
    Folder,
    /// Sur un téléphone ou un partage : une adresse, et aucun chemin.
    Elsewhere,
}

#[derive(Default)]
pub(super) struct FileList {
    files: Vec<(PathBuf, Voice)>,
    picker: Option<Receiver<Picked>>,
    no_picker: Option<String>,
    path_field: String,
    path_error: Option<String>,
    /// Des fichiers sont arrivés pendant un traitement, donc pas pris.
    refused: bool,
    /// Ce qui ne peut pas être pris, et si c'était pendant un traitement. Dit
    /// jusqu'à ce que la liste change, ou qu'un traitement commence ou
    /// finisse.
    odd: Option<(Odd, bool)>,
}

impl FileList {
    /// Les fichiers choisis, chacun avec qui y parle.
    pub(super) fn files(&self) -> &[(PathBuf, Voice)] {
        &self.files
    }

    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub(super) fn holds(&self, path: &Path) -> bool {
        self.files.iter().any(|(p, _)| p == path)
    }

    pub(super) fn clear(&mut self) {
        self.files.clear();
        self.odd = None;
    }

    /// Ajoute un fichier (une fois) ; le micro d'un enregistrement, c'est
    /// vous. Vrai s'il est nouveau.
    pub(super) fn add(&mut self, path: PathBuf) -> bool {
        if self.holds(&path) {
            return false;
        }
        let voice = voice_of(&path);
        self.files.push((path, voice));
        self.odd = None;
        true
    }

    /// Prend ces fichiers ; ni un dossier, ni pendant un traitement (`busy`),
    /// parti avec la liste d'avant : la page le dit. Vrai si des fichiers se
    /// sont ajoutés.
    pub(super) fn take(&mut self, mut files: Vec<PathBuf>, busy: bool) -> bool {
        let given = files.len();
        files.retain(|f| !f.is_dir());
        let odd = (files.len() < given).then_some((Odd::Folder, busy));
        let before = self.files.len();
        if busy {
            self.refused |= !files.is_empty();
        } else {
            for file in files {
                self.add(file);
            }
        }
        self.odd = odd;
        self.files.len() > before
    }

    /// À chaque image : la réponse du sélecteur, prise comme [`Self::take`].
    pub(super) fn poll(&mut self, busy: bool) -> bool {
        self.refused &= busy;
        self.odd.take_if(|(_, then)| *then != busy);
        let Some(rx) = &self.picker else {
            return false;
        };
        let mut added = false;
        match rx.try_recv() {
            Ok(Picked::Files { files, elsewhere }) => {
                self.picker = None;
                added = self.take(files, busy);
                if elsewhere {
                    self.odd = Some((Odd::Elsewhere, busy));
                }
            }
            Ok(Picked::Nothing) | Err(TryRecvError::Disconnected) => self.picker = None,
            Ok(Picked::Unavailable(why)) => {
                self.no_picker = Some(why);
                self.picker = None;
            }
            Err(TryRecvError::Empty) => {}
        }
        added
    }

    /// Les fichiers, chacun avec qui y parle, puis de quoi en ajouter ;
    /// `together` se dit à partir de deux. Pendant un traitement (`busy`), la
    /// liste ne change pas. Vrai si elle a changé.
    pub(super) fn show(&mut self, ui: &mut Ui, together: &str, busy: bool) -> bool {
        if self.refused {
            kit::callout(ui, pal().warn, tr!("file_list.not_taken_while_running"));
            ui.add_space(10.0);
        }
        if let Some((odd, _)) = self.odd {
            let why = match odd {
                Odd::Folder => tr!("file_list.a_folder_is_not_added"),
                Odd::Elsewhere => tr!("file_list.not_on_this_computer"),
            };
            kit::callout(ui, pal().warn, why);
            ui.add_space(10.0);
        }
        ui.add_enabled_ui(!busy, |ui| self.rows(ui, together)).inner
    }

    fn rows(&mut self, ui: &mut Ui, together: &str) -> bool {
        let p = pal();
        let mut removed = None;
        let mut changed = false;
        kit::group(ui, |ui| {
            for (i, (path, voice)) in self.files.iter_mut().enumerate() {
                if i > 0 {
                    kit::divider(ui);
                }
                let folder = path
                    .parent()
                    .map_or_else(String::new, |d| d.display().to_string());
                kit::row(
                    ui,
                    icons::FILE_AUDIO,
                    &name_of(path),
                    &folder,
                    260.0,
                    |ui| {
                        if kit::button(ui, icons::X, "", Button::Small, true)
                            .on_hover_text(tr!("file_list.remove_from_the_list"))
                            .clicked()
                        {
                            removed = Some(i);
                        }
                        changed |= kit::segmented(
                            ui,
                            voice,
                            &[
                                (Voice::Them, tr!("file_list.others")),
                                (Voice::Me, tr!("common.me")),
                            ],
                        );
                    },
                );
            }
            if !self.files.is_empty() {
                kit::divider(ui);
            }
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(18, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let picking = self.picker.is_some();
                        if kit::button(
                            ui,
                            icons::PLUS,
                            tr!("file_list.add_a_file"),
                            Button::Quiet,
                            !picking,
                        )
                        .clicked()
                        {
                            self.picker = Some(pick_files(ui.ctx().clone()));
                        }
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr!("file_list.or_drop_it_on_the_window"))
                                .font(regular(12.8))
                                .color(p.sub),
                        );
                    });
                    if let Some(why) = self.no_picker.clone() {
                        changed |= self.path_entry(ui, &why);
                    }
                    if self.files.len() > 1 && !together.is_empty() {
                        ui.add_space(6.0);
                        let files = self.files.iter().map(|(path, _)| path.as_path());
                        let together = if several_takes(files) {
                            tr!("file_list.recordings_follow_each_other")
                        } else {
                            together
                        };
                        ui.label(RichText::new(together).font(regular(12.8)).color(p.faint));
                    }
                });
        });
        if let Some(i) = removed {
            self.files.remove(i);
            changed = true;
        }
        changed
    }

    /// Sans sélecteur de fichiers : le chemin, tapé ou collé ; pourquoi il
    /// manque, au survol.
    fn path_entry(&mut self, ui: &mut Ui, why: &str) -> bool {
        let mut added = false;
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                RichText::new(tr!("file_list.the_file_chooser_of_this_desktop"))
                    .font(regular(12.8))
                    .color(pal().faint),
            )
            .wrap(),
        )
        .on_hover_text(why);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 110.0).max(160.0);
            let entered = ui
                .add(
                    theme::field(&mut self.path_field)
                        .desired_width(width)
                        .hint_text("/home/…/reunion.mp4"),
                )
                .lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let clicked = kit::button(
                ui,
                "",
                tr!("common.add"),
                Button::Quiet,
                !self.path_field.trim().is_empty(),
            )
            .clicked();
            if entered || clicked {
                let path = voxbridge_paths::typed_path(self.path_field.trim());
                if path.is_file() {
                    added = self.add(path);
                    self.path_field.clear();
                    self.path_error = None;
                } else {
                    self.path_error = Some(tr!("file_list.no_file_at_this_path").to_owned());
                }
            }
        });
        if let Some(e) = &self.path_error {
            kit::callout(ui, pal().warn, e);
        }
        added
    }
}

/// Chemin d'une adresse `file://`.
pub(super) fn file_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(path).collect();
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Le sélecteur de fichiers du bureau.
async fn ask_files() -> Result<Picked, ashpd::Error> {
    let filter = FileFilter::new(tr!("file_list.audio_and_video"))
        .mimetype("audio/*")
        .mimetype("video/*");
    let request = SelectedFiles::open_file()
        .title(tr!("file_list.choose_files"))
        .modal(true)
        .multiple(true)
        .filter(filter)
        .send()
        .await?;
    let files = request.response()?;
    Ok(picked(files.uris().iter().map(|u| u.as_str())))
}

fn picked<'a>(addresses: impl Iterator<Item = &'a str>) -> Picked {
    let paths: Vec<_> = addresses.map(file_path).collect();
    Picked::Files {
        elsewhere: paths.iter().any(Option::is_none),
        files: paths.into_iter().flatten().collect(),
    }
}

fn pick_files(ctx: egui::Context) -> Receiver<Picked> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let asked = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|e| e.to_string())
            .map(|runtime| runtime.block_on(ask_files()));
        let picked = match asked {
            Ok(Ok(picked)) => picked,
            Ok(Err(ashpd::Error::Response(ResponseError::Cancelled))) => Picked::Nothing,
            Ok(Err(e)) => Picked::Unavailable(e.to_string()),
            Err(e) => Picked::Unavailable(e),
        };
        let _ = tx.send(picked);
        wake(&ctx);
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_address_becomes_its_path() {
        assert_eq!(
            file_path("file:///home/a/r%C3%A9union%201.mp4"),
            Some(PathBuf::from("/home/a/réunion 1.mp4"))
        );
        assert_eq!(
            file_path("file://localhost/tmp/a.wav"),
            Some(PathBuf::from("/tmp/a.wav"))
        );
        assert_eq!(file_path("https://exemple.org/a.wav"), None);
    }

    #[test]
    fn a_recording_microphone_is_me_and_a_file_is_added_once() {
        let mut list = FileList::default();
        assert!(list.add("/x/séance-2026-12-22-09h34-micro.opus".into()));
        assert!(list.add("/x/séance-2026-12-22-09h34-pw-play.opus".into()));
        assert!(!list.add("/x/séance-2026-12-22-09h34-micro.opus".into()));
        let voices: Vec<Voice> = list.files().iter().map(|(_, v)| *v).collect();
        assert_eq!(voices, [Voice::Me, Voice::Them]);
    }

    /// Le sélecteur resté ouvert répond pendant l'analyse : le fichier
    /// paraîtrait analysé.
    #[test]
    fn a_file_chosen_while_running_is_refused_and_told() {
        let mut list = FileList::default();
        assert!(list.take(vec!["/x/a.mp3".into()], false));
        let choose = |list: &mut FileList, busy| {
            let (tx, rx) = mpsc::channel();
            tx.send(picked(["file:///x/b.mp3"].into_iter())).unwrap();
            list.picker = Some(rx);
            list.poll(busy)
        };
        assert!(!choose(&mut list, true));
        assert!(list.refused && list.picker.is_none());
        assert_eq!(list.files().len(), 1);
        // Le traitement fini, l'avis s'efface et le fichier se prend.
        assert!(choose(&mut list, false));
        assert!(!list.refused);
        assert_eq!(list.files().len(), 2);
    }

    #[test]
    fn a_file_on_a_phone_is_told_not_taken() {
        let mut list = FileList::default();
        let (tx, rx) = mpsc::channel();
        let chosen = ["mtp://telephone/a.m4a", "file:///x/b.mp3"];
        tx.send(picked(chosen.into_iter())).unwrap();
        list.picker = Some(rx);
        assert!(list.poll(false));
        assert_eq!(list.files().len(), 1);
        assert_eq!(list.odd, Some((Odd::Elsewhere, false)));
    }

    /// Un dossier n'est pas pris, et c'est dit ; les fichiers glissés avec lui
    /// le sont.
    #[test]
    fn a_dropped_folder_is_told_not_taken() {
        let mut list = FileList::default();
        let folder = std::env::temp_dir();
        assert!(!list.take(vec![folder.clone()], false));
        assert!(list.is_empty() && list.odd.is_some());
        assert!(list.take(vec![folder.clone(), "/x/a.mp3".into()], false));
        assert!(list.files().len() == 1 && list.odd.is_some());
        // Seul pendant un traitement, le dossier n'est pas un fichier refusé.
        assert!(!list.take(vec![folder], true));
        assert!(list.odd.is_some() && !list.refused);
        // L'avis part avec le traitement, ou avec le fichier suivant.
        list.poll(true);
        assert!(list.odd.is_some());
        list.poll(false);
        assert!(list.odd.is_none());
        for change in [
            |l: &mut FileList| _ = l.add("/x/b.mp3".into()),
            FileList::clear,
        ] {
            list.take(vec![std::env::temp_dir()], false);
            change(&mut list);
            assert!(list.odd.is_none());
        }
    }
}
