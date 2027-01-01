//! Chaque écran dessiné, sans fenêtre, dans toutes les langues : vide comme
//! au premier lancement, puis rempli.

use eframe::egui::{Pos2, Rect, Shape, Vec2, vec2};
use voxbridge_core::catalog::Activity;
use voxbridge_core::config::{InterfaceLanguage, ServiceConfig, ServiceModel, ThemeChoice};
use voxbridge_core::i18n::Ui;
use voxbridge_core::stt::SttEvent;
use voxbridge_core::transcript::{Track, Voice};
use voxbridge_core::workflow::Template;

use super::*;

/// Le plus petit titre d'un écran, celui de la Séance ; la barre latérale
/// écrit le même nom plus petit.
const TITLE: f32 = 15.5;

#[derive(Debug, Clone, Copy)]
enum Screen {
    Page(Page),
    Seance,
}

/// Un texte dessiné.
struct Drawn {
    text: String,
    size: f32,
    /// Fini par « … » faute de place.
    elided: bool,
    place: Rect,
    /// Ce qui s'en voit.
    clip: Rect,
}

fn drawn(shape: &Shape, clip: Rect, out: &mut Vec<Drawn>) {
    match shape {
        Shape::Vec(shapes) => shapes.iter().for_each(|s| drawn(s, clip, out)),
        Shape::Text(t) => out.push(Drawn {
            text: t.galley.text().to_owned(),
            size: t
                .galley
                .job
                .sections
                .first()
                .map_or(0.0, |s| s.format.font_id.size),
            elided: t.galley.elided,
            place: t.visual_bounding_rect(),
            clip,
        }),
        _ => {}
    }
}

/// Une image de `screen` dans une fenêtre de cette taille.
fn frame(app: &mut VoxApp, ctx: &egui::Context, screen: Screen, size: Vec2) -> Vec<Drawn> {
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        app.logic(ui.ctx());
        match screen {
            Screen::Page(page) => {
                app.page = page;
                app.ui(ui);
            }
            Screen::Seance => app.seance_view(ui),
        }
    });
    output.textures_delta.clear();
    let mut out = Vec::new();
    for s in &output.shapes {
        drawn(&s.shape, s.clip_rect, &mut out);
    }
    out
}

/// De quoi remplir les pages : un service, un workflow de chaque modèle, un
/// deuxième profil par activité et une conversation traduite.
fn fill(app: &mut VoxApp) {
    app.cfg.services.push(ServiceConfig {
        id: "essai".into(),
        name: "Service d'essai au nom plutôt long".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        models: vec![ServiceModel {
            id: "un-modele-d-essai-au-nom-plutot-long".into(),
            ..Default::default()
        }],
        keyless: true,
        ..Default::default()
    });
    // Le dernier créé est celui qui se dessine : pas « Vide ».
    for template in Template::ALL.into_iter().rev() {
        app.new_workflow(template);
    }
    for activity in Activity::ALL {
        app.profiles
            .create(activity, "Réunion", &app.cfg, &app.chains, &mut app.stored)
            .unwrap();
    }
    let transcript = app.seance.access().transcript();
    let mut t = crate::seance::lock_transcript(&transcript);
    for (track, translating) in [(Voice::Them, true), (Voice::Me, false)] {
        let track = Track::Conversation(track);
        t.open(track, translating);
        for id in 0..4 {
            let at = id as f64 * 5.0;
            let text = "Une phrase assez longue pour passer à la ligne ".repeat(4);
            let said = SttEvent::Final {
                id,
                text,
                start: Some(at),
                end: Some(at + 3.0),
                provisional: false,
            };
            t.apply(track, &said, at + 3.0);
            if translating {
                let text = "A sentence long enough to wrap.".into();
                t.apply(track, &SttEvent::Original { id, text }, at + 3.0);
            }
        }
        let text = "La suite arrive".into();
        t.apply(track, &SttEvent::Partial { id: 4, text }, 21.0);
    }
}

/// La fenêtre entière, sans affichage : ni les réglages ni le trousseau de la
/// session ne doivent être visibles.
pub(super) fn isolated_app(ctx: &egui::Context) -> VoxApp {
    let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS");
    assert_eq!(
        bus.as_deref(),
        Ok("unix:path=/nonexistent"),
        "trousseau visible"
    );
    for file in [settings::settings_path(), settings::config_path()] {
        assert!(!file.unwrap().exists(), "réglages de la session");
    }
    VoxApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None).unwrap()
}

#[test]
#[ignore = "réglages vides, hors de la session"]
fn every_screen_is_drawn_in_every_language() {
    let ctx = egui::Context::default();
    let mut app = isolated_app(&ctx);
    let screens: Vec<_> = shell::SIDEBAR
        .into_iter()
        .chain([Page::Welcome])
        .map(Screen::Page)
        .chain([Screen::Seance])
        .collect();
    let mut defects = Vec::new();
    for filled in [false, true] {
        if filled {
            fill(&mut app);
        }
        for language in Ui::ALL {
            app.cfg.interface.language = InterfaceLanguage::Forced(language);
            crate::i18n::apply(app.cfg.interface.language);
            app.cfg.interface.theme = if filled {
                ThemeChoice::Dark
            } else {
                ThemeChoice::Light
            };
            // La plus petite fenêtre, puis une assez haute pour tout montrer.
            for size in [vec2(900.0, 600.0), vec2(1180.0, 8000.0)] {
                for &screen in &screens {
                    // egui place à la première image, montre à la suivante.
                    frame(&mut app, &ctx, screen, size);
                    let seen = frame(&mut app, &ctx, screen, size);
                    let mut defect = |what: &str, text: &str| {
                        defects.push(format!("{language:?} {screen:?} {size} : {what} {text:?}"));
                    };
                    let title = match screen {
                        Screen::Page(Page::Welcome) => tr!("welcome_page.welcome_to_voxbridge"),
                        Screen::Page(page) => page.label(),
                        Screen::Seance => tr!("common.session"),
                    };
                    if !seen.iter().any(|t| t.text == title && t.size >= TITLE) {
                        defect("titre absent", title);
                    }
                    if matches!(screen, Screen::Page(Page::Settings))
                        && size.y > 1000.0
                        && !seen.iter().any(|t| t.text.contains(crate::VERSION))
                    {
                        defect("version absente", crate::VERSION);
                    }
                    for t in &seen {
                        if t.place.left() < t.clip.left() - 1.0
                            || t.place.right() > t.clip.right() + 1.0
                        {
                            defect("coupé", &t.text);
                        }
                        // Un chemin peut l'être.
                        if t.elided && !t.text.starts_with('/') {
                            defect("abrégé", &t.text);
                        }
                        // Ce qu'egui écrit sur deux éléments de même identifiant.
                        if t.text.contains(" use of ") && t.text.contains(" ID ") {
                            defect("identifiant en double", &t.text);
                        }
                    }
                }
            }
        }
    }
    defects.sort();
    defects.dedup();
    assert!(defects.is_empty(), "{}", defects.join("\n"));
}

/// Le serveur de son s'arrête : chaque fenêtre le dit, la Séance détachée
/// comprise (la principale peut être fermée).
#[test]
#[ignore = "réglages vides, hors de la session"]
fn a_lost_sound_server_is_told_in_both_windows() {
    let ctx = egui::Context::default();
    let mut app = isolated_app(&ctx);
    let lost = AudioError::Lost.to_string();
    for (told, screen) in [
        (false, Screen::Seance),
        (true, Screen::Seance),
        (true, Screen::Page(Page::Conversation)),
    ] {
        app.pw_lost.store(told, Ordering::Relaxed);
        frame(&mut app, &ctx, screen, vec2(1180.0, 2000.0));
        let seen = frame(&mut app, &ctx, screen, vec2(1180.0, 2000.0));
        let said = seen.iter().any(|t| t.text == lost);
        assert_eq!(said, told, "{screen:?}");
    }
}
