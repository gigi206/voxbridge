//! Fermer voxbridge, par la croix, l'icône de la barre du haut, un signal ou
//! la perte du serveur X : les applis redirigées retrouvent leur sortie, les
//! fichiers se finissent, les réglages s'écrivent.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use super::translation::Slots;
use super::{VoxApp, wake};
use crate::tray::{self, TrayOrder};

/// Après SIGINT/SIGTERM, délai laissé à la fenêtre pour se fermer d'elle-même.
const SIGNAL_CLOSE_GRACE: Duration = Duration::from_secs(3);

/// Fermeture commencée : temps laissé au plus pour finir les enregistrements
/// et écrire les réglages.
const CLOSE_LIMIT: Duration = Duration::from_secs(60);

/// Où en est la fermeture de [`VoxApp`], pour le fil du signal.
static CLOSING: AtomicU8 = AtomicU8::new(OPEN);
const OPEN: u8 = 0;
const ENDING: u8 = 1;
const ENDED: u8 = 2;

/// La fenêtre se ferme, ou va le faire : `quit` est la fermeture voulue.
pub(super) fn under_way(quit: &AtomicBool) -> bool {
    quit.load(Ordering::Relaxed) || CLOSING.load(Ordering::SeqCst) != OPEN
}

/// Temps laissé à l'arrêt une fois le serveur X disparu : une fermeture déjà
/// commencée n'a pas besoin de lui pour finir.
fn time_without_x() -> Duration {
    match CLOSING.load(Ordering::SeqCst) {
        OPEN => crate::end::LAST_WORDS,
        _ => CLOSE_LIMIT,
    }
}

/// Attend, avant de sortir d'un signal, qu'une fermeture commencée finisse ;
/// puis laisse à la fenêtre le temps de se détruire.
fn wait_for_the_close(state: &AtomicU8, limit: Duration, pause: Duration) {
    if state.load(Ordering::SeqCst) == OPEN {
        return;
    }
    let deadline = Instant::now() + limit;
    while state.load(Ordering::SeqCst) != ENDED && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(pause);
}

/// Ferme voxbridge sur un signal, ou quand le serveur X disparaît.
///
/// SIGINT/SIGTERM : arrêt des flux depuis le thread du signal (les applis
/// redirigées retrouvent leur sortie), puis fermeture par la boucle de la
/// fenêtre. Un `exit` depuis ce thread pendant qu'elle dessine (flux en
/// cours : 10 images/s) fait planter les destructeurs de libEGL (SIGSEGV vu
/// sous gdb) ; sortie directe seulement si la fenêtre ne se ferme pas
/// (masquée, plus redessinée).
pub(super) fn on_signals(
    slots: &Arc<Mutex<Slots>>,
    quit: &Arc<AtomicBool>,
    ctx: &egui::Context,
) -> Result<(), ctrlc::Error> {
    // Serveur X disparu : la fenêtre ne fermera rien, les applis
    // redirigées retrouvent leur sortie d'ici.
    let s = slots.clone();
    crate::end::when_x_server_dies(time_without_x, move || {
        Slots::stop_all(&s);
        wait_for_the_close(&CLOSING, CLOSE_LIMIT, Duration::ZERO);
    });
    let (s, ctx, q) = (slots.clone(), ctx.clone(), quit.clone());
    ctrlc::set_handler(move || {
        // D'abord : ce fil ne rendra pas la main, un autre signal n'y
        // ferait rien.
        crate::end::within(crate::end::QUIT_GUARD);
        // Fermeture voulue : la fenêtre ne doit pas se cacher dans la barre.
        q.store(true, Ordering::Relaxed);
        Slots::stop_all(&s);
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        wake(&ctx);
        std::thread::sleep(SIGNAL_CLOSE_GRACE);
        wait_for_the_close(&CLOSING, CLOSE_LIMIT, SIGNAL_CLOSE_GRACE);
        crate::before_exit();
        std::process::exit(0);
    })
}

impl VoxApp {
    /// Icône de la barre du haut : réafficher ou quitter ; croix de la fenêtre
    /// (et Alt+F4) : cacher, tant que l'icône est affichée pour la réafficher
    /// (sinon fermer, en proposant d'abord de garder la séance : jamais de
    /// fenêtre cachée sans moyen de la retrouver).
    pub(super) fn tray_orders(&mut self, ctx: &egui::Context) {
        while let Ok(order) = self.tray_rx.try_recv() {
            match order {
                TrayOrder::Show => self.show_main(ctx),
                TrayOrder::Quit => self.ask_to_quit(ctx),
            }
        }
        if self.quit.load(Ordering::Relaxed) || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.tray.as_ref().is_some_and(tray::Tray::shown) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hiding = true;
        } else if self.quitting_loses() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.ask_to_quit(ctx);
        }
    }

    /// La fenêtre principale, devant.
    pub(super) fn show_main(&mut self, ctx: &egui::Context) {
        (self.hidden, self.hiding) = (false, false);
        raise_main(ctx);
    }

    /// Ferme voxbridge, sans plus rien demander.
    pub(super) fn quit_now(&mut self, ctx: &egui::Context) {
        // Les fichiers finis proprement avant de partir.
        self.stop_recording();
        self.quit.store(true, Ordering::Relaxed);
        // La principale : fermer la fenêtre en cours laisserait voxbridge
        // ouvert.
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    /// Réglages et workflows en attente, écrits ; un échec est dit sur la
    /// sortie d'erreur.
    fn save_pending(&mut self) {
        if (self.unsaved() || self.save_error.is_some())
            && let Err(e) = self.save()
        {
            eprintln!("voxbridge : {e}");
            self.save_error = Some(e);
        }
        self.workflows.save(true);
        if let Some(e) = self.workflows.save_error() {
            eprintln!("voxbridge : {e}");
        }
    }
}

impl Drop for VoxApp {
    fn drop(&mut self) {
        CLOSING.store(ENDING, Ordering::SeqCst);
        crate::end::within(crate::end::QUIT_GUARD);
        // D'abord : la suite peut attendre (des fichiers à finir), et les applis
        // redirigées retrouvent leur sortie. Arrêts déjà lancés compris.
        self.save_pending();
        Slots::stop_all(&self.slots);
        self.local_models.cancel_all();
        self.analysis.cancel();
        self.reading.shutdown();
        drop(self.shortcuts.take());
        // Avant PipeWire : la dictée a peut-être un micro ouvert, les
        // sous-titres une capture.
        self.dictation.shutdown();
        // L'assistant lit les sous-titres : arrêté avant eux.
        self.assistant.shutdown();
        self.finish_recordings();
        self.subtitles.shutdown();
        self.workflows.shutdown();
        // Ce qu'une étape de l'arrêt aurait encore changé.
        self.save_pending();
        CLOSING.store(ENDED, Ordering::SeqCst);
    }
}

/// Montre la fenêtre principale, quelle que soit la fenêtre qui le demande.
fn raise_main(ctx: &egui::Context) {
    use egui::ViewportCommand::{Focus, Minimized, Visible};
    for command in [Visible(true), Minimized(false), Focus] {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un signal arrivé pendant la fermeture attend qu'elle finisse ; avant
    /// qu'elle commence, il n'attend rien.
    #[test]
    fn a_signal_waits_for_a_close_under_way() {
        let state = Arc::new(AtomicU8::new(OPEN));
        let t = Instant::now();
        wait_for_the_close(&state, Duration::from_secs(5), Duration::ZERO);
        assert!(t.elapsed() < Duration::from_secs(1));
        state.store(ENDING, Ordering::SeqCst);
        let s = state.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            s.store(ENDED, Ordering::SeqCst);
        });
        let t = Instant::now();
        wait_for_the_close(&state, Duration::from_secs(5), Duration::ZERO);
        assert!(t.elapsed() >= Duration::from_millis(250));
        assert_eq!(state.load(Ordering::SeqCst), ENDED);
    }

    /// Demandé depuis la fenêtre « Séance » : les commandes visent la
    /// principale, où la question est posée.
    #[test]
    fn the_main_window_is_raised_from_another_one() {
        let ctx = egui::Context::default();
        let other = egui::ViewportId::from_hash_of("seance");
        let mut input = egui::RawInput {
            viewport_id: other,
            ..Default::default()
        };
        input.viewports.insert(other, Default::default());
        let mut output = ctx.run_ui(input, |ui| raise_main(ui.ctx()));
        output.textures_delta.clear();
        let main = &output.viewport_output[&egui::ViewportId::ROOT];
        assert_eq!(main.commands.len(), 3);
    }
}
