//! Essai F0a du fil de séance (`docs/plans/P-fil-de-seance.md`) : une fenêtre
//! egui secondaire (viewport différé) sous XWayland, sans décoration, avec un
//! cadre dessiné comme celui de la fenêtre principale (barre de titre à
//! glisser, bords pour redimensionner, croix).
//!
//! Sans argument : scénario automatique, horodaté sur la sortie d'erreur, avec
//! des captures PPM dans `SPIKE_OUT` (par défaut le dossier courant) :
//! ouvrir la Séance, la capturer, cacher la principale, déplacer et agrandir
//! la Séance par ordres, capturer encore,
//! fermer la Séance par sa croix (ordre `Close`), remontrer la principale,
//! la capturer, finir.
//!
//! `--immediat` : la Séance en fenêtre immédiate (dessinée pendant la passe
//! de la principale) au lieu de différée.
//!
//! `--mesure` : la Séance ouverte d'emblée, sans scénario ; chaque seconde,
//! les images de chaque fenêtre et le plus long trou entre deux images de
//! la Séance. `--continu` : la Séance se redessine sans arrêt (un
//! défilement) ; `--sans-vsync` : l'affichage n'attend pas l'écran.
//!
//! `--manuel` : les mêmes gestes à la main (glisser, redimensionner,
//! agrandir, fermer), pour un essai à la souris.
//!
//! Exemple : `mise exec -- cargo run -p voxbridge-app --example
//! spike_fenetre_seance -- --manuel`

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Id, Rect, ResizeDirection, RichText, Sense, Stroke,
    StrokeKind, ViewportBuilder, ViewportCommand, ViewportId, vec2,
};

const EDGE: f32 = 6.0;
const CORNER: f32 = 14.0;
const RADIUS: u8 = 10;
const BAR: f32 = 40.0;

/// Ce que la principale et la Séance partagent.
struct Shared {
    start: Instant,
    manual: bool,
    /// Fenêtre immédiate (dessinée dans la passe de la principale) plutôt
    /// que différée.
    immediate: bool,
    /// La Séance se redessine sans arrêt.
    nonstop: bool,
    /// Dernière image de la Séance, plus long trou depuis le relevé.
    gap: Mutex<(Instant, f32)>,
    /// La Séance est montrée.
    open: AtomicBool,
    /// La principale est cachée.
    main_hidden: AtomicBool,
    /// Images de chaque fenêtre (pour voir qui se redessine).
    main_frames: AtomicU64,
    seance_frames: AtomicU64,
    /// Étape suivante du scénario.
    step: Mutex<usize>,
    /// Capture demandée et pas encore reçue : son nom.
    shot: Mutex<Option<(ViewportId, String)>>,
}

impl Shared {
    fn t(&self) -> f32 {
        self.start.elapsed().as_secs_f32()
    }

    fn log(&self, what: &str) {
        eprintln!(
            "[{:5.2}] {what} (images : principale {}, séance {})",
            self.t(),
            self.main_frames.load(Ordering::Relaxed),
            self.seance_frames.load(Ordering::Relaxed)
        );
    }
}

/// Scénario automatique : (à partir de, étape).
const SCRIPT: &[(f32, &str)] = &[
    (1.0, "ouvrir"),
    (3.0, "capture-seance"),
    (4.0, "cacher-principale"),
    (5.0, "deplacer-seance"),
    (6.0, "capture-seance-seule"),
    (7.0, "fermer-seance"),
    (9.0, "montrer-principale"),
    (10.0, "capture-principale"),
    (12.0, "fin"),
];

fn main() -> eframe::Result {
    let flag = |name: &str| std::env::args().any(|a| a == name);
    let measure = flag("--mesure");
    let manual = flag("--manuel") || measure;
    let immediate = flag("--immediat");
    let shared = Arc::new(Shared {
        start: Instant::now(),
        manual,
        immediate,
        nonstop: flag("--continu"),
        gap: Mutex::new((Instant::now(), 0.0)),
        open: AtomicBool::new(measure),
        main_hidden: AtomicBool::new(false),
        main_frames: AtomicU64::new(0),
        seance_frames: AtomicU64::new(0),
        step: Mutex::new(0),
        shot: Mutex::new(None),
    });
    if measure {
        let s = shared.clone();
        std::thread::spawn(move || {
            let mut before = (0, 0);
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let now = (
                    s.main_frames.load(Ordering::Relaxed),
                    s.seance_frames.load(Ordering::Relaxed),
                );
                let gap = std::mem::take(&mut s.gap.lock().unwrap().1);
                eprintln!(
                    "[{:5.1}] images/s : principale {:3}, séance {:3} ; plus long trou {:4.0} ms",
                    s.t(),
                    now.0 - before.0,
                    now.1 - before.1,
                    gap * 1000.0
                );
                before = now;
            }
        });
    }
    let options = eframe::NativeOptions {
        glow_options: eframe::egui_glow::GlowConfiguration {
            vsync: !flag("--sans-vsync"),
            ..Default::default()
        },
        viewport: ViewportBuilder::default()
            .with_title("voxbridge (essai)")
            .with_inner_size([640.0, 420.0])
            .with_decorations(false)
            .with_transparent(true),
        // Comme l'appli : X11 par XWayland.
        event_loop_builder: std::env::var_os("DISPLAY").map(|_| {
            Box::new(
                |builder: &mut winit::event_loop::EventLoopBuilder<eframe::UserEvent>| {
                    winit::platform::x11::EventLoopBuilderExtX11::with_x11(builder);
                },
            ) as eframe::EventLoopBuilderHook
        }),
        ..Default::default()
    };
    eframe::run_native(
        "spike_fenetre_seance",
        options,
        Box::new(move |_| Ok(Box::new(Main { shared }))),
    )
}

struct Main {
    shared: Arc<Shared>,
}

impl eframe::App for Main {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let s = self.shared.clone();
        s.main_frames.fetch_add(1, Ordering::Relaxed);
        let ctx = ui.ctx().clone();
        if !s.manual {
            script(&ctx, &s);
        }
        take_shot(&ctx, &s, ViewportId::ROOT);
        framed(ui, "voxbridge", |ui| {
            ui.label(format!(
                "Principale : {} images. Séance : {}.",
                s.main_frames.load(Ordering::Relaxed),
                if s.open.load(Ordering::Relaxed) {
                    "ouverte"
                } else {
                    "fermée"
                }
            ));
            if ui.button("Ouvrir la séance").clicked() {
                s.open.store(true, Ordering::Relaxed);
            }
            if ui.button("Cacher la principale").clicked() {
                hide_main(&ctx, &s, true);
            }
        });
        if s.open.load(Ordering::Relaxed) {
            let id = ViewportId::from_hash_of("seance");
            let builder = ViewportBuilder::default()
                .with_title("Séance")
                .with_inner_size([420.0, 520.0])
                .with_min_inner_size([320.0, 280.0])
                .with_decorations(false)
                .with_transparent(true);
            if s.immediate {
                ctx.show_viewport_immediate(id, builder, |ui, _class| seance(ui, &s));
            } else {
                let child = s.clone();
                ctx.show_viewport_deferred(id, builder, move |ui, _class| seance(ui, &child));
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// La fenêtre « Séance ».
fn seance(ui: &mut egui::Ui, s: &Arc<Shared>) {
    s.seance_frames.fetch_add(1, Ordering::Relaxed);
    {
        let mut gap = s.gap.lock().unwrap();
        gap.1 = gap.1.max(gap.0.elapsed().as_secs_f32());
        gap.0 = Instant::now();
    }
    let ctx = ui.ctx().clone();
    if ctx.input(|i| i.viewport().close_requested()) {
        s.open.store(false, Ordering::Relaxed);
        s.log("séance : fermeture demandée");
        // La principale cesse de la montrer à sa prochaine image.
        ctx.request_repaint_of(ViewportId::ROOT);
    }
    if !s.manual {
        // La principale cachée peut ne plus se redessiner : la Séance
        // fait aussi avancer le scénario.
        script(&ctx, s);
    }
    take_shot(&ctx, s, ctx.viewport_id());
    framed(ui, "Séance", |ui| {
        ui.label(format!(
            "Fil de séance (essai). Images : {}.",
            s.seance_frames.load(Ordering::Relaxed)
        ));
        let hidden = s.main_hidden.load(Ordering::Relaxed);
        let label = if hidden {
            "Montrer la principale"
        } else {
            "Cacher la principale"
        };
        if ui.button(label).clicked() {
            hide_main(&ctx, s, !hidden);
        }
    });
    if s.nonstop {
        ctx.request_repaint();
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

fn hide_main(ctx: &egui::Context, s: &Shared, hide: bool) {
    s.main_hidden.store(hide, Ordering::Relaxed);
    ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(!hide));
    ctx.request_repaint_of(ViewportId::ROOT);
    s.log(if hide {
        "principale cachée"
    } else {
        "principale montrée"
    });
}

/// Fait l'étape du scénario venue, depuis la fenêtre qui se redessine.
fn script(ctx: &egui::Context, s: &Arc<Shared>) {
    let mut step = s.step.lock().unwrap();
    let Some(&(at, what)) = SCRIPT.get(*step) else {
        return;
    };
    if s.t() < at {
        return;
    }
    // Une capture attend la fenêtre qu'elle vise.
    let seance = ViewportId::from_hash_of("seance");
    let here = ctx.viewport_id();
    let wants = match what {
        "capture-seance" | "capture-seance-seule" | "fermer-seance" | "deplacer-seance" => seance,
        _ => ViewportId::ROOT,
    };
    let any = matches!(
        what,
        "ouvrir" | "cacher-principale" | "montrer-principale" | "fin"
    );
    if !any && here != wants {
        return;
    }
    *step += 1;
    drop(step);
    s.log(&format!("étape « {what} »"));
    match what {
        "ouvrir" => {
            s.open.store(true, Ordering::Relaxed);
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        "capture-seance" | "capture-seance-seule" | "capture-principale" => {
            *s.shot.lock().unwrap() = Some((here, what.to_owned()));
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        "cacher-principale" => hide_main(ctx, s, true),
        "montrer-principale" => hide_main(ctx, s, false),
        "fermer-seance" => ctx.send_viewport_cmd(ViewportCommand::Close),
        "deplacer-seance" => {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(120.0, 140.0)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(500.0, 600.0)));
        }
        "fin" => {
            s.log(&format!(
                "fin : séance {}",
                if s.open.load(Ordering::Relaxed) {
                    "encore ouverte"
                } else {
                    "fermée"
                }
            ));
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
        }
        _ => {}
    }
}

/// Écrit la capture reçue par la fenêtre `viewport`, s'il en attend une.
fn take_shot(ctx: &egui::Context, s: &Shared, viewport: ViewportId) {
    let mut shot = s.shot.lock().unwrap();
    let Some((wanted, name)) = shot.as_ref() else {
        return;
    };
    if *wanted != viewport {
        return;
    }
    let image = ctx.input(|i| {
        i.raw.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        })
    });
    let Some(image) = image else {
        return;
    };
    let dir = std::env::var("SPIKE_OUT").unwrap_or_else(|_| ".".into());
    let path = format!("{dir}/{name}.ppm");
    let mut out = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
    for p in &image.pixels {
        out.extend_from_slice(&[p.r(), p.g(), p.b()]);
    }
    let _ = std::fs::write(&path, out);
    let name = name.clone();
    *shot = None;
    drop(shot);
    s.log(&format!(
        "capture « {name} » : {}×{}",
        image.size[0], image.size[1]
    ));
}

/// Cadre dessiné : fond arrondi, barre de titre à glisser, croix, bords pour
/// redimensionner (comme `theme.rs`, réduit à l'essai).
fn framed(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    let radius = if maximized { 0 } else { RADIUS };
    let rect = ctx.viewport_rect();
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(radius),
        Color32::from_rgb(28, 30, 36),
    );
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), BAR));
    let drag = ui.interact(bar, Id::new("barre"), Sense::click_and_drag());
    if drag.double_clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if drag.drag_started_by(egui::PointerButton::Primary) && direction(&ctx).is_none() {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
    ui.painter().text(
        bar.left_center() + vec2(14.0, 0.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(15.0),
        Color32::from_gray(220),
    );
    let close = Rect::from_center_size(bar.right_center() - vec2(24.0, 0.0), vec2(32.0, 28.0));
    let close_resp = ui.interact(close, Id::new("croix"), Sense::click());
    if close_resp.hovered() {
        ui.painter()
            .rect_filled(close, CornerRadius::same(7), Color32::from_rgb(200, 60, 60));
    }
    ui.painter().text(
        close.center(),
        egui::Align2::CENTER_CENTER,
        "×",
        egui::FontId::proportional(18.0),
        Color32::from_gray(230),
    );
    if close_resp.clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
    let inner = Rect::from_min_max(
        rect.min + vec2(16.0, BAR + 8.0),
        rect.max - vec2(16.0, 16.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        ui.label(RichText::new(title).size(20.0).color(Color32::WHITE));
        content(ui);
    });
    if let Some(d) = direction(&ctx) {
        use ResizeDirection::*;
        ctx.set_cursor_icon(match d {
            North => CursorIcon::ResizeNorth,
            South => CursorIcon::ResizeSouth,
            East => CursorIcon::ResizeEast,
            West => CursorIcon::ResizeWest,
            NorthEast => CursorIcon::ResizeNorthEast,
            SouthEast => CursorIcon::ResizeSouthEast,
            NorthWest => CursorIcon::ResizeNorthWest,
            SouthWest => CursorIcon::ResizeSouthWest,
        });
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(d));
        }
    }
    if !maximized {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(RADIUS),
            Stroke::new(1.0, Color32::from_gray(80)),
            StrokeKind::Inside,
        );
    }
}

/// Bord ou coin sous le pointeur.
fn direction(ctx: &egui::Context) -> Option<ResizeDirection> {
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return None;
    }
    let rect = ctx.viewport_rect();
    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    let (l, r, t, b) = (
        pos.x - rect.left(),
        rect.right() - pos.x,
        pos.y - rect.top(),
        rect.bottom() - pos.y,
    );
    let edge = |d: f32| d <= EDGE;
    let corner = |d: f32| d <= CORNER;
    use ResizeDirection::*;
    Some(if (edge(t) && corner(l)) || (edge(l) && corner(t)) {
        NorthWest
    } else if (edge(t) && corner(r)) || (edge(r) && corner(t)) {
        NorthEast
    } else if (edge(b) && corner(l)) || (edge(l) && corner(b)) {
        SouthWest
    } else if (edge(b) && corner(r)) || (edge(r) && corner(b)) {
        SouthEast
    } else if edge(l) {
        West
    } else if edge(r) {
        East
    } else if edge(t) {
        North
    } else if edge(b) {
        South
    } else {
        return None;
    })
}
