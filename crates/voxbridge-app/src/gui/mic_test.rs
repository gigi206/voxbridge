//! Essayer un micro : son niveau en direct, sans rien garder ni envoyer. Le
//! micro n'est ouvert que tant que l'essai est à l'écran.

use std::time::{Duration, Instant};

use eframe::egui::{self, Ui};

use super::VoxApp;
use crate::i18n::tr;
use crate::icons;
use crate::kit::{self, Button};
use crate::record::{Release, mic_capture};
use crate::theme::pal;

/// Cadence des échantillons de l'essai.
const RATE: u32 = 16_000;
/// Un essai oublié s'arrête de lui-même.
const TEST_MOST: Duration = Duration::from_secs(30);
/// Sans un son au-dessus de [`HEARD`] au bout de ce temps, on le dit.
const PATIENCE: Duration = Duration::from_secs(3);
const HEARD: f32 = 0.2;
/// Redescente de la barre, par seconde : la crête reste visible.
const FALL: f32 = 1.5;
/// Images demandées pendant l'essai.
const FRAME: Duration = Duration::from_millis(50);

pub(super) struct MicTest {
    mic: String,
    input: rtrb::Consumer<f32>,
    release: Option<Release>,
    started: Instant,
    polled: Instant,
    level: f32,
    heard: bool,
    /// Image où il a été montré : retiré de l'écran, il s'arrête.
    shown: u64,
}

impl MicTest {
    fn new(mic: &str, input: rtrb::Consumer<f32>, release: Release, pass: u64) -> Self {
        let now = Instant::now();
        Self {
            mic: mic.to_owned(),
            input,
            release: Some(release),
            started: now,
            polled: now,
            level: 0.0,
            heard: false,
            shown: pass,
        }
    }

    /// Relève ce qui est arrivé : la barre monte d'un coup et redescend
    /// doucement.
    fn poll(&mut self, now: Instant) {
        let mut arrived = Vec::new();
        if let Ok(chunk) = self.input.read_chunk(self.input.slots()) {
            let (a, b) = chunk.as_slices();
            arrived.extend_from_slice(a);
            arrived.extend_from_slice(b);
            chunk.commit_all();
        }
        let fallen = self.level - FALL * now.duration_since(self.polled).as_secs_f32();
        self.polled = now;
        self.level = crate::dictation::level(&arrived).max(fallen.max(0.0));
        self.heard |= self.level >= HEARD;
    }

    /// Plus à l'écran, ou oublié ; `hidden` : fenêtre réduite ou masquée
    /// (plus aucune image n'y passe, `pass` n'avance plus).
    fn over(&self, pass: u64, hidden: bool) -> bool {
        hidden || pass > self.shown + 1 || self.started.elapsed() > TEST_MOST
    }
}

impl Drop for MicTest {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl VoxApp {
    /// À chaque image : rend le micro d'un essai qui n'est plus à l'écran.
    pub(super) fn end_mic_test(&mut self, ctx: &egui::Context) {
        let pass = ctx.cumulative_pass_nr();
        let hidden = ctx.input(|i| i.viewport().visible() == Some(false));
        if self.mic_test.as_ref().is_some_and(|t| t.over(pass, hidden)) {
            self.mic_test = None;
        }
        if self.mic_test.is_some() {
            ctx.request_repaint_after(FRAME);
        }
    }

    /// Le bouton « Essayer », puis le niveau du micro `mic` ; `None` : pas de
    /// micro à essayer.
    pub(super) fn mic_test_row(&mut self, ui: &mut Ui, mic: Option<String>) {
        let mic = mic.filter(|m| self.mics().iter().any(|(name, _)| name == m));
        let running = self
            .mic_test
            .as_ref()
            .is_some_and(|t| Some(&t.mic) == mic.as_ref());
        let pass = ui.ctx().cumulative_pass_nr();
        let mut start = false;
        let mut stop = false;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if running {
                stop =
                    kit::button(ui, icons::STOP, tr!("common.stop"), Button::Quiet, true).clicked();
            } else {
                let can = mic.is_some();
                start = kit::button(
                    ui,
                    icons::MICROPHONE,
                    tr!("devices.try_the_microphone"),
                    Button::Quiet,
                    can,
                )
                .clicked();
            }
        });
        if start && let Some(mic) = &mic {
            self.mic_test_error = None;
            let (producer, input) = rtrb::RingBuffer::new(RATE as usize);
            match mic_capture(&self.pw, mic, RATE, producer) {
                Ok(release) => {
                    self.mic_test = Some(MicTest::new(mic, input, release, pass));
                    ui.ctx().request_repaint();
                }
                Err(e) => self.mic_test_error = Some((mic.clone(), e)),
            }
        }
        if stop {
            self.mic_test = None;
        }
        if let Some((_, e)) = self
            .mic_test_error
            .as_ref()
            .filter(|(of, _)| Some(of) == mic.as_ref())
        {
            kit::list_note(ui, &tr!("dictation.microphone"));
        }
        if let Some(test) = self
            .mic_test
            .as_mut()
            .filter(|t| Some(&t.mic) == mic.as_ref())
        {
            let now = Instant::now();
            test.shown = pass;
            test.poll(now);
            level_bar(ui, test.level);
            let silent = !test.heard && now.duration_since(test.started) > PATIENCE;
            kit::list_note(
                ui,
                if silent {
                    tr!("devices.nothing_heard")
                } else {
                    tr!("devices.speak_the_bar_moves")
                },
            );
        }
    }
}

/// La barre du niveau (0 à 1).
fn level_bar(ui: &mut Ui, level: f32) {
    let p = pal();
    ui.add_space(6.0);
    let width = ui.available_width() - 16.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width + 8.0, 8.0), egui::Sense::hover());
    let track = egui::Rect::from_min_size(rect.min + egui::vec2(8.0, 0.0), egui::vec2(width, 8.0));
    ui.painter().rect_filled(track, 4.0, p.hover);
    let filled =
        egui::Rect::from_min_size(track.min, egui::vec2(width * level.clamp(0.0, 1.0), 8.0));
    ui.painter().rect_filled(filled, 4.0, p.text);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn test_with(samples: &[f32]) -> (MicTest, Arc<AtomicBool>) {
        let (mut producer, input) = rtrb::RingBuffer::new(1024);
        for &s in samples {
            producer.push(s).unwrap();
        }
        let released = Arc::new(AtomicBool::new(false));
        let flag = released.clone();
        let release: Release = Box::new(move || flag.store(true, Ordering::Relaxed));
        (MicTest::new("micro", input, release, 10), released)
    }

    /// La barre monte avec le son, redescend sans lui, et le micro est rendu
    /// dès que l'essai n'est plus à l'écran.
    #[test]
    fn the_bar_follows_the_sound_and_the_mic_is_given_back() {
        let (mut test, released) = test_with(&[0.5; 512]);
        let start = test.started;
        test.poll(start + Duration::from_millis(50));
        assert!(test.level > 0.9 && test.heard, "{}", test.level);
        test.poll(start + Duration::from_millis(250));
        assert!(test.level > 0.5 && test.level < 0.9, "{}", test.level);
        assert!(!test.over(11, false));
        assert!(test.over(12, false));
        assert!(test.over(10, true), "fenêtre réduite");
        assert!(!released.load(Ordering::Relaxed));
        drop(test);
        assert!(released.load(Ordering::Relaxed));
    }

    #[test]
    fn silence_is_not_taken_for_sound() {
        let (mut test, _) = test_with(&[0.0; 512]);
        test.poll(test.started + Duration::from_millis(50));
        assert!(test.level == 0.0 && !test.heard);
    }
}
