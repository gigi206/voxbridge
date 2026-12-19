//! Superposition d'une session : sous-titres (deux lignes au plus, au centre
//! d'un bord de l'écran) et, à côté, réponse de l'assistant (quatre lignes au
//! plus), par-dessus les fenêtres (vidéo en plein écran comprise : essai
//! D0.3). Taille et bord : réglages de l'interface ([`OverlayLook`]), lus au
//! lancement puis suivis tant qu'elle tourne.
//!
//! Processus à part (`voxbridge overlay`), en X11 par XWayland comme la
//! bulle : fenêtre `override_redirect`, transparente, clics traversants,
//! jamais active. Il lit ses ordres sur l'entrée standard (lancé par
//! [`SharedOverlay`]) et s'arrête quand elle se ferme. La plus récente
//! phrase prend jusqu'à deux lignes (sa fin est gardée) ; la précédente
//! occupe la première ligne s'il reste de la place. Sans texte nouveau
//! pendant [`HIDE_AFTER`], les sous-titres se cachent ; la réponse reste
//! jusqu'à ce que l'appli la retire.
//!
//! Essais : `VOXBRIDGE_OVERLAY_SCREENSHOT=fichier.ppm` (capture de la fenêtre
//! après `VOXBRIDGE_OVERLAY_SCREENSHOT_DELAY` s, 1,5 par défaut) ;
//! `VOXBRIDGE_OVERLAY_LOG=fichier` (ordres reçus, datés).

use std::io::{BufRead as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use eframe::egui::text::LayoutJob;
use eframe::egui::viewport::X11WindowType;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Galley, Pos2, Rect, Stroke, StrokeKind, TextFormat, Vec2,
    ViewportCommand,
};

use voxbridge_core::config::{OverlayLook, OverlayPosition};

use crate::i18n::{tr, unspaced};
use crate::theme;
use crate::x11_child::{self, X11Child};

// Mesures à la taille moyenne ([`Geometry`] les met à l'échelle).
const W: f32 = 1100.0;
const FONT: f32 = 22.0;
const PAD: Vec2 = Vec2::new(16.0, 8.0);
/// Deux lignes de texte et la marge.
const H: f32 = 76.0;
/// Texte entendu (une ligne) au-dessus de sa traduction (deux lignes), et la
/// marge : 91 px mesurés à la taille moyenne.
const H_PAIRED: f32 = 94.0;
/// Réponse de l'assistant : titre, quatre lignes et la marge.
const ANSWER_H: f32 = 150.0;
const ANSWER_ROWS: usize = 4;
const LABEL_FONT: f32 = 16.0;
/// Texte entendu au-dessus de sa traduction ([`Order::Pair`]).
const HEARD_FONT: f32 = 18.0;
/// Écart entre la réponse et les sous-titres.
const GAP: f32 = 8.0;
/// Marge au-dessus du bas de l'écran ; la bulle de dictée commence 90 px
/// au-dessus du bas (la réponse peut la chevaucher : dicter en lisant une
/// réponse).
const BOTTOM: f32 = 12.0;
/// Marge sous le haut de l'écran : la barre du haut de GNOME reste visible.
const TOP: f32 = 48.0;
const MAX_ROWS: usize = 2;
/// Sans texte nouveau pendant ce temps, la superposition se cache.
pub const HIDE_AFTER: Duration = Duration::from_secs(6);
/// Séparateurs des lignes et de leurs champs dans un ordre.
const LINE_SEP: char = '\u{1e}';
const FIELD_SEP: char = '\u{1f}';

/// Une phrase affichée : nom de la voix (s'il y en a plusieurs), couleur du
/// nom, texte.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub label: Option<String>,
    pub color: Color32,
    pub text: String,
}

/// Où en est la réponse de l'assistant à l'écran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerState {
    /// Appui en attente de la réponse calculée d'avance.
    Waiting,
    /// Toujours pas de texte pour la dernière réplique (sous-titres traduits).
    TextPending,
    /// Dernière réplique pas encore transcrite : rien de juste à montrer.
    NoText,
    /// Réponse qui s'écrit.
    Streaming,
    Done,
    /// Réponse coupée en cours de route : son début.
    Incomplete,
    /// Réponse en échec, sans texte : le message.
    Failed,
    /// Fiche du mode auto (son type dans le titre).
    Card,
}

impl AnswerState {
    const ALL: [AnswerState; 8] = [
        AnswerState::Waiting,
        AnswerState::TextPending,
        AnswerState::NoText,
        AnswerState::Streaming,
        AnswerState::Done,
        AnswerState::Incomplete,
        AnswerState::Failed,
        AnswerState::Card,
    ];

    fn code(self) -> &'static str {
        match self {
            AnswerState::Waiting => "attente",
            AnswerState::TextPending => "texte-attendu",
            AnswerState::NoText => "sans-texte",
            AnswerState::Streaming => "en-cours",
            AnswerState::Done => "finie",
            AnswerState::Incomplete => "incomplete",
            AnswerState::Failed => "echec",
            AnswerState::Card => "fiche",
        }
    }

    /// Ce que dit le titre de la réponse après « Assistant ».
    pub fn status(self, update: bool) -> Option<&'static str> {
        match self {
            AnswerState::Waiting => Some(tr(
                "réponse en attente…",
                "waiting for the answer…",
                "等待回答…",
            )),
            AnswerState::TextPending => Some(tr(
                "texte pas encore arrivé, réponse en attente…",
                "text not here yet, waiting for the answer…",
                "文字尚未到达，等待回答…",
            )),
            AnswerState::NoText => Some(tr(
                "dernière réplique pas encore transcrite",
                "last line not transcribed yet",
                "最后一句尚未转写",
            )),
            AnswerState::Streaming | AnswerState::Done if update => {
                Some(tr("mise à jour", "updated", "已更新"))
            }
            AnswerState::Streaming | AnswerState::Done => None,
            AnswerState::Incomplete => Some(tr(
                "réponse incomplète (coupée)",
                "incomplete answer (cut off)",
                "回答不完整（被截断）",
            )),
            AnswerState::Failed => Some(tr("échec", "failed", "失败")),
            AnswerState::Card => Some(tr("fiche", "card", "卡片")),
        }
    }
}

/// Réponse de l'assistant (ou fiche) à l'écran.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub state: AnswerState,
    /// Remplace une réponse donnée sur un texte provisoire.
    pub update: bool,
    /// Titre après « Assistant » ; vide : celui de l'état.
    pub title: String,
    pub text: String,
}

impl Answer {
    /// Ce que dit le titre après « Assistant ».
    pub fn status(&self) -> Option<String> {
        if self.title.is_empty() {
            self.state.status(self.update).map(str::to_owned)
        } else {
            Some(self.title.clone())
        }
    }
}

/// Ordre envoyé à la superposition (une ligne de texte).
#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    /// Phrases à afficher, la plus récente en dernier.
    Lines(Vec<Line>),
    /// Sous-titres d'un flux traduit : le texte entendu (une ligne, plus
    /// petit et estompé) au-dessus de sa traduction (deux lignes).
    Pair {
        heard: Line,
        translation: Line,
    },
    Hide,
    /// Réponse de l'assistant (remplace la précédente).
    Answer(Answer),
    /// Plus de réponse à l'écran.
    NoAnswer,
}

/// Texte sans saut de ligne ni séparateur (un ordre par ligne).
fn clean(s: &str) -> String {
    s.replace(['\n', '\r', LINE_SEP, FIELD_SEP], " ")
}

/// Lignes d'un ordre : `RRGGBB␟nom␟texte`, séparées par `␞`.
fn items(lines: &[&Line]) -> String {
    let items: Vec<String> = lines
        .iter()
        .map(|l| {
            let [r, g, b, _] = l.color.to_array();
            format!(
                "{r:02x}{g:02x}{b:02x}{FIELD_SEP}{}{FIELD_SEP}{}",
                l.label.as_deref().map(clean).unwrap_or_default(),
                clean(&l.text)
            )
        })
        .collect();
    items.join(&LINE_SEP.to_string())
}

fn parse_items(rest: &str) -> Option<Vec<Line>> {
    rest.split(LINE_SEP)
        .map(|item| {
            let mut f = item.splitn(3, FIELD_SEP);
            let hex = f.next()?;
            let rgb = u32::from_str_radix(hex, 16)
                .ok()
                .filter(|_| hex.len() == 6)?;
            let label = f.next()?;
            let text = f.next()?;
            Some(Line {
                label: (!label.is_empty()).then(|| label.to_owned()),
                color: Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
                text: text.to_owned(),
            })
        })
        .collect()
}

impl Order {
    pub(crate) fn line(&self) -> String {
        match self {
            Order::Lines(lines) => {
                let lines: Vec<&Line> = lines.iter().collect();
                format!("lignes {}", items(&lines))
            }
            Order::Pair { heard, translation } => {
                format!("paire {}", items(&[heard, translation]))
            }
            Order::Hide => "cacher".into(),
            Order::Answer(a) => format!(
                "reponse {}{FIELD_SEP}{}{FIELD_SEP}{}{FIELD_SEP}{}",
                a.state.code(),
                u8::from(a.update),
                clean(&a.title),
                clean(&a.text)
            ),
            Order::NoAnswer => "sans-reponse".into(),
        }
    }

    fn parse(line: &str) -> Option<Self> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        Some(match word {
            "lignes" if rest.is_empty() => Order::Lines(Vec::new()),
            "lignes" => Order::Lines(parse_items(rest)?),
            "paire" => {
                let mut lines = parse_items(rest)?.into_iter();
                let (Some(heard), Some(translation), None) =
                    (lines.next(), lines.next(), lines.next())
                else {
                    return None;
                };
                Order::Pair { heard, translation }
            }
            "cacher" => Order::Hide,
            "reponse" => {
                let mut f = rest.splitn(4, FIELD_SEP);
                let code = f.next()?;
                let state = AnswerState::ALL.into_iter().find(|s| s.code() == code)?;
                let update = match f.next()? {
                    "0" => false,
                    "1" => true,
                    _ => return None,
                };
                Order::Answer(Answer {
                    state,
                    update,
                    title: f.next()?.to_owned(),
                    text: f.next()?.to_owned(),
                })
            }
            "sans-reponse" => Order::NoAnswer,
            _ => return None,
        })
    }
}

/// Processus de la superposition ; arrêté quand il est lâché.
struct OverlayProcess(X11Child);

impl OverlayProcess {
    /// Lance `voxbridge overlay` ; sans XWayland (`DISPLAY`), rien.
    fn spawn() -> Result<Self, String> {
        X11Child::spawn("overlay", tr("la superposition", "the overlay", "悬浮字幕")).map(Self)
    }

    /// Envoie un ordre ; faux si la superposition s'est arrêtée.
    fn send(&mut self, order: &Order) -> bool {
        self.0.send_line(&order.line())
    }
}

/// Sous-titres d'une conversation à l'écran : un flux traduit n'affiche pas
/// les siens à la même place.
static CONVERSATION_SHOWN: AtomicBool = AtomicBool::new(false);

pub fn conversation_shown() -> bool {
    CONVERSATION_SHOWN.load(Ordering::Relaxed)
}

/// Tenu par le fil des sous-titres d'une conversation tant qu'il tourne.
pub struct ConversationShown(());

impl ConversationShown {
    pub fn hold() -> Self {
        CONVERSATION_SHOWN.store(true, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for ConversationShown {
    fn drop(&mut self) {
        CONVERSATION_SHOWN.store(false, Ordering::Relaxed);
    }
}

/// Superposition d'une session, partagée par le fil des sous-titres et
/// l'assistant : lancée au premier ordre, fermée à la fin de la session
/// ([`SharedOverlay::close`]). Un lancement raté ou une fenêtre arrêtée ne
/// sont pas relancés d'eux-mêmes (le fil des sous-titres envoie toutes les
/// 150 ms) ; [`SharedOverlay::retry`] le permet de nouveau.
#[derive(Clone, Default)]
pub struct SharedOverlay(Arc<Mutex<OverlayWindow>>);

#[derive(Default)]
struct OverlayWindow {
    process: Option<OverlayProcess>,
    failed: Option<String>,
    closed: bool,
}

/// Envoi impossible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayError {
    /// Session terminée, superposition fermée : rien à signaler.
    Closed,
    /// Pas de superposition (pas de XWayland), ou elle s'est arrêtée.
    Failed(String),
}

impl SharedOverlay {
    /// Envoie un ordre, en lançant la superposition au besoin.
    pub fn send(&self, order: &Order) -> Result<(), OverlayError> {
        let mut w = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if w.closed {
            return Err(OverlayError::Closed);
        }
        if let Some(e) = &w.failed {
            return Err(OverlayError::Failed(e.clone()));
        }
        let process = match &mut w.process {
            Some(p) => p,
            None => match OverlayProcess::spawn() {
                Ok(p) => w.process.insert(p),
                Err(e) => {
                    w.failed = Some(e.clone());
                    return Err(OverlayError::Failed(e));
                }
            },
        };
        if !process.send(order) {
            w.process = None;
            let e = tr(
                "la superposition s'est arrêtée",
                "the overlay stopped",
                "悬浮字幕已停止",
            )
            .to_owned();
            w.failed = Some(e.clone());
            return Err(OverlayError::Failed(e));
        }
        Ok(())
    }

    /// Nouvel essai permis après un échec (case de la superposition
    /// recochée, assistant redémarré) : une fenêtre arrêtée est relancée.
    pub fn retry(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).failed = None;
    }

    /// Fin de la session : superposition fermée, plus aucun ordre.
    pub fn close(&self) {
        let process = {
            let mut w = self.0.lock().unwrap_or_else(|e| e.into_inner());
            w.closed = true;
            w.process.take()
        };
        // Arrêt (jusqu'à 0,5 s) hors du verrou.
        drop(process);
    }
}

/// Position cachée : hors de l'écran, en plus de ne rien dessiner.
const AWAY: Pos2 = Pos2::new(-4000.0, -4000.0);

/// Mesures pour une taille et un bord de l'écran : en bas, la réponse est
/// au-dessus des sous-titres ; en haut, en dessous (les sous-titres restent
/// contre le bord).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    k: f32,
    top: bool,
}

impl Geometry {
    fn of(look: OverlayLook) -> Self {
        Self {
            k: look.size.scale(),
            top: look.position == OverlayPosition::Top,
        }
    }

    fn font(self) -> f32 {
        FONT * self.k
    }

    fn label_font(self) -> f32 {
        LABEL_FONT * self.k
    }

    fn pad(self) -> Vec2 {
        PAD * self.k
    }

    fn width(self) -> f32 {
        W * self.k
    }

    /// Hauteur de la fenêtre : sous-titres (les plus hauts), écart, réponse.
    fn win_h(self) -> f32 {
        (H_PAIRED + GAP + ANSWER_H) * self.k
    }

    /// Haut du cadre des sous-titres, haut `size_y`.
    fn lines_top(self, size_y: f32) -> f32 {
        if self.top { 0.0 } else { self.win_h() - size_y }
    }

    /// Haut du cadre de la réponse, haut `size_y` : du côté opposé au bord,
    /// après la place des sous-titres (`paired` : entendu et traduction).
    fn answer_top(self, size_y: f32, paired: bool) -> f32 {
        let lines = (if paired { H_PAIRED } else { H } + GAP) * self.k;
        if self.top {
            lines
        } else {
            self.win_h() - lines - size_y
        }
    }

    /// Largeur de la fenêtre sur un écran de `monitor` (rétrécie s'il est
    /// étroit) et sa place : centrée contre le bord choisi.
    fn place(self, monitor: Vec2) -> (f32, Pos2) {
        let width = self.width().min(monitor.x - 40.0).max(200.0);
        let y = if self.top {
            TOP
        } else {
            monitor.y - self.win_h() - BOTTOM
        };
        (width, Pos2::new((monitor.x - width) / 2.0, y))
    }
}

/// Ce que reçoit la fenêtre : un ordre, de nouveaux réglages, ou la fin.
enum Msg {
    Order(Order),
    Look(OverlayLook),
    End,
}

struct Overlay {
    rx: mpsc::Receiver<Msg>,
    geo: Geometry,
    lines: Vec<Line>,
    /// Lignes venues d'un ordre `Pair` : entendu, puis traduction.
    paired: bool,
    /// Un ordre `Pair` est déjà venu (flux traduit) : la réponse se tient
    /// à la place des sous-titres traduits, sans bouger quand ils se cachent.
    pairs: bool,
    /// Dernier changement des sous-titres.
    changed: Instant,
    answer: Option<Answer>,
    /// Position à l'écran (au centre du bord choisi), connue à la première
    /// image et après un changement de réglages.
    home: Option<Pos2>,
    shown: bool,
    width: f32,
    screenshot: Option<(String, Instant, bool)>,
}

/// Mise en page d'une phrase : nom en couleur, texte en blanc, coupé à
/// `width`.
fn job(line: &Line, text: &str, width: f32, look: Look) -> LayoutJob {
    let mut job = LayoutJob::default();
    if let Some(label) = &line.label {
        job.append(
            &format!("{label}{}", crate::i18n::colon()),
            0.0,
            TextFormat::simple(theme::semibold(look.label), line.color),
        );
    }
    job.append(
        text,
        0.0,
        TextFormat::simple(FontId::proportional(look.size), look.color),
    );
    job.wrap.max_width = width;
    // Chaque ligne centrée (autour de x = 0), comme des sous-titres.
    job.halign = egui::Align::Center;
    job
}

/// Taille et couleur du texte d'une ligne.
#[derive(Clone, Copy)]
struct Look {
    size: f32,
    /// Nom de la voix.
    label: f32,
    color: Color32,
}

impl Look {
    fn main(geo: Geometry) -> Self {
        Self {
            size: geo.font(),
            label: geo.font(),
            color: theme::col::text(),
        }
    }

    /// Texte entendu, au-dessus de sa traduction.
    fn heard(geo: Geometry) -> Self {
        Self {
            size: HEARD_FONT * geo.k,
            label: geo.font(),
            color: theme::col::text_sub(),
        }
    }
}

/// Endroits où un texte peut être coupé : début de mot, et autour de chaque
/// caractère d'une écriture sans espaces (chinois, japonais).
fn breaks(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut prev: Option<char> = None;
    for (i, c) in text.char_indices() {
        if let Some(p) = prev
            && !c.is_whitespace()
            && (p.is_whitespace() || unspaced(c) || unspaced(p))
        {
            out.push(i);
        }
        prev = Some(c);
    }
    out
}

/// Réponse tenue en `rows` lignes au plus : la fin est retirée (« … » à la
/// fin) ; une réponse se lit depuis le début.
fn fit_start(
    painter: &egui::Painter,
    text: &str,
    width: f32,
    rows: usize,
    size: f32,
) -> Arc<Galley> {
    let text = text.trim();
    let lay = |t: &str| {
        let mut job = LayoutJob::default();
        job.append(
            t,
            0.0,
            TextFormat::simple(FontId::proportional(size), theme::col::text()),
        );
        job.wrap.max_width = width;
        painter.layout_job(job)
    };
    let whole = lay(text);
    if whole.rows.len() <= rows {
        return whole;
    }
    let cuts = breaks(text);
    let cut = |i: usize| lay(&format!("{}…", text[..cuts[i]].trim_end()));
    // Le plus long début qui tient.
    let (mut lo, mut hi) = (0, cuts.len());
    let mut best = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let g = cut(mid);
        if g.rows.len() <= rows {
            best = Some(g);
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    best.unwrap_or_else(|| if cuts.is_empty() { whole } else { cut(0) })
}

/// Phrase tenue en `rows` lignes au plus : le début est retiré (« … » au
/// début) jusqu'à ce qu'elle tienne ; la fin reste lisible.
fn fit(painter: &egui::Painter, line: &Line, width: f32, rows: usize, look: Look) -> Arc<Galley> {
    let text = line.text.trim();
    let lay = |t: &str| painter.layout_job(job(line, t, width, look));
    let whole = lay(text);
    if whole.rows.len() <= rows {
        return whole;
    }
    let cuts = breaks(text);
    let cut = |i: usize| lay(&format!("…{}", &text[cuts[i]..]));
    // La plus longue fin qui tient.
    let (mut lo, mut hi) = (0, cuts.len());
    let mut best = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        let g = cut(mid);
        if g.rows.len() <= rows {
            best = Some(g);
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    best.unwrap_or_else(|| match cuts.len() {
        0 => whole,
        n => cut(n - 1),
    })
}

impl Overlay {
    fn apply(&mut self, order: Order) {
        let (lines, paired) = match order {
            Order::Lines(lines) => (lines, false),
            Order::Pair { heard, translation } => {
                self.pairs = true;
                if heard.text.trim().is_empty() && translation.text.trim().is_empty() {
                    (Vec::new(), false)
                } else {
                    (vec![heard, translation], true)
                }
            }
            Order::Hide => (Vec::new(), false),
            Order::Answer(answer) => {
                self.answer = Some(answer);
                return;
            }
            Order::NoAnswer => {
                self.answer = None;
                return;
            }
        };
        if lines != self.lines || paired != self.paired {
            self.lines = lines;
            self.paired = paired;
            self.changed = Instant::now();
        }
    }

    fn lines_visible(&self) -> bool {
        !self.lines.is_empty() && self.changed.elapsed() < HIDE_AFTER
    }

    fn visible(&self) -> bool {
        self.lines_visible() || self.answer.is_some()
    }

    fn draw(&self, ui: &egui::Ui) {
        if self.lines_visible() {
            self.draw_lines(ui);
        }
        if let Some(answer) = &self.answer {
            self.draw_answer(ui, answer);
        }
    }

    /// Réponse de l'assistant, au-dessus de la place des sous-titres : titre
    /// « Assistant » et son état, puis le texte.
    fn draw_answer(&self, ui: &egui::Ui, answer: &Answer) {
        let painter = ui.painter();
        let geo = self.geo;
        let pad = geo.pad();
        let width = self.width - 2.0 * pad.x;
        let mut title = LayoutJob::default();
        title.append(
            tr("Assistant", "Assistant", "助手"),
            0.0,
            TextFormat::simple(theme::semibold(geo.label_font()), theme::col::accent()),
        );
        if let Some(status) = answer.status() {
            title.append(
                &format!(" · {status}"),
                0.0,
                TextFormat::simple(
                    FontId::proportional(geo.label_font()),
                    theme::col::text_sub(),
                ),
            );
        }
        title.wrap.max_width = width;
        let title = painter.layout_job(title);
        let body = (!answer.text.trim().is_empty())
            .then(|| fit_start(painter, &answer.text, width, ANSWER_ROWS, geo.font()));
        let between = 4.0 * geo.k;
        let text = Vec2::new(
            body.as_ref()
                .map_or(0.0, |b| b.size().x)
                .max(title.size().x),
            title.size().y + body.as_ref().map_or(0.0, |b| between + b.size().y),
        );
        let size = text + 2.0 * pad;
        let frame = Rect::from_min_size(
            Pos2::new(
                (self.width - size.x) / 2.0,
                geo.answer_top(size.y, self.pairs),
            ),
            size,
        );
        painter.rect(
            frame,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(12, 12, 14, 230),
            Stroke::new(1.5, theme::col::accent()),
            StrokeKind::Inside,
        );
        let x = frame.left() + pad.x;
        let y = frame.top() + pad.y;
        let title_h = title.size().y;
        painter.galley(Pos2::new(x, y), title, theme::col::text());
        if let Some(body) = body {
            painter.galley(
                Pos2::new(x, y + title_h + between),
                body,
                theme::col::text(),
            );
        }
    }

    fn draw_lines(&self, ui: &egui::Ui) {
        let painter = ui.painter();
        let geo = self.geo;
        let pad = geo.pad();
        let width = self.width - 2.0 * pad.x;
        let Some((newest, older)) = self.lines.split_last() else {
            return;
        };
        let mut galleys = Vec::new();
        if self.paired {
            // Entendu sur une ligne au-dessus de sa traduction ; l'un ou
            // l'autre peut manquer encore.
            let [heard, translation] = &self.lines[..] else {
                return;
            };
            if !heard.text.trim().is_empty() {
                galleys.push(fit(painter, heard, width, 1, Look::heard(geo)));
            }
            if !translation.text.trim().is_empty() {
                galleys.push(fit(painter, translation, width, MAX_ROWS, Look::main(geo)));
            }
        } else {
            let mut last = fit(painter, newest, width, MAX_ROWS, Look::main(geo));
            if last.rows.len() < MAX_ROWS
                && let Some(previous) = older.last()
            {
                galleys.push(fit(
                    painter,
                    previous,
                    width,
                    MAX_ROWS - last.rows.len(),
                    Look::main(geo),
                ));
                // Même voix sur les deux lignes : son nom une seule fois.
                if previous.label.is_some() && previous.label == newest.label {
                    let unnamed = Line {
                        label: None,
                        ..newest.clone()
                    };
                    last = fit(painter, &unnamed, width, 1, Look::main(geo));
                }
            }
            galleys.push(last);
        }
        if galleys.is_empty() {
            return;
        }
        // Un peu d'air entre l'entendu et sa traduction.
        let between = if galleys.len() == 2 && self.paired {
            4.0 * geo.k
        } else {
            0.0
        };
        let text = Vec2::new(
            galleys.iter().map(|g| g.size().x).fold(0.0, f32::max),
            galleys.iter().map(|g| g.size().y).sum::<f32>() + between,
        );
        // Cadre contre le bord de l'écran, centré, à la taille du texte.
        let size = text + 2.0 * pad;
        let frame = Rect::from_min_size(
            Pos2::new((self.width - size.x) / 2.0, geo.lines_top(size.y)),
            size,
        );
        painter.rect_filled(
            frame,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(12, 12, 14, 215),
        );
        let mut y = frame.top() + pad.y;
        for g in galleys {
            let h = g.size().y;
            painter.galley(Pos2::new(self.width / 2.0, y), g, theme::col::text());
            y += h + between;
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, since, requested)) = &mut self.screenshot else {
            return;
        };
        let delay = std::env::var("VOXBRIDGE_OVERLAY_SCREENSHOT_DELAY")
            .ok()
            .and_then(|d| d.parse::<f32>().ok())
            .unwrap_or(1.5);
        if !*requested && since.elapsed().as_secs_f32() > delay {
            *requested = true;
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let _ = std::fs::write(&*path, theme::ppm(&image));
            self.screenshot = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl eframe::App for Overlay {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        loop {
            match self.rx.try_recv() {
                Ok(Msg::Order(order)) => self.apply(order),
                Ok(Msg::Look(look)) => {
                    let geo = Geometry::of(look);
                    if geo != self.geo {
                        // Replacée à l'image suivante, à sa nouvelle taille.
                        self.geo = geo;
                        self.home = None;
                        self.shown = false;
                    }
                }
                // Entrée fermée : la session s'est arrêtée.
                Ok(Msg::End) | Err(mpsc::TryRecvError::Disconnected) => {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if self.home.is_none()
            && let Some(m) = ctx.input(|i| i.viewport().monitor_size)
        {
            let (width, home) = self.geo.place(m);
            self.width = width;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(
                width,
                self.geo.win_h(),
            )));
            self.home = Some(home);
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(AWAY));
        }
        let visible = self.visible();
        if visible != self.shown
            && let Some(home) = self.home
        {
            let pos = if visible { home } else { AWAY };
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            self.shown = visible;
        }
        if visible {
            self.draw(ui);
        }
        if self.lines_visible() {
            // Sous-titres effacés à temps sans nouvel ordre (réponse affichée
            // ou non).
            ctx.request_repaint_after(HIDE_AFTER.saturating_sub(self.changed.elapsed()));
        }
        self.handle_screenshot(&ctx);
    }
}

/// Réglages relus quand leur fichier change (vu chaque seconde) : la taille
/// et le bord choisis dans l'interface s'appliquent sans relancer la session.
fn watch_settings(tx: mpsc::Sender<Msg>, ctx: egui::Context) {
    let Some(path) = crate::settings::settings_path() else {
        return;
    };
    let stamp = move || std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    std::thread::spawn(move || {
        let mut last = stamp();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let now = stamp();
            if now == last {
                continue;
            }
            last = now;
            let look = crate::settings::peek().cfg.interface.overlay;
            if tx.send(Msg::Look(look)).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
}

/// `voxbridge overlay` : la superposition elle-même.
pub fn run() -> Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        bail!("la superposition se lance sans WAYLAND_DISPLAY (X11 par XWayland)");
    }
    let geo = Geometry::of(crate::settings::peek().cfg.interface.overlay);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("voxbridge-sous-titres")
            .with_inner_size([geo.width(), geo.win_h()])
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_override_redirect(true)
            .with_window_type(X11WindowType::Notification)
            .with_mouse_passthrough(true)
            .with_active(false)
            .with_always_on_top()
            .with_taskbar(false),
        ..Default::default()
    };
    eframe::run_native(
        "voxbridge-sous-titres",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            let (tx, rx) = mpsc::channel();
            watch_settings(tx.clone(), cc.egui_ctx.clone());
            let ctx = cc.egui_ctx.clone();
            let mut log = std::env::var_os("VOXBRIDGE_OVERLAY_LOG").and_then(|p| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .ok()
            });
            let mut note = move |line: &str| {
                if let Some(f) = &mut log {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs_f64();
                    let _ = writeln!(f, "{now:.3}\t{line}");
                }
            };
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    note(&line);
                    theme::note_text(&ctx, &line);
                    if let Some(order) = Order::parse(line.trim_end())
                        && tx.send(Msg::Order(order)).is_err()
                    {
                        return;
                    }
                    ctx.request_repaint();
                }
                note("fin de l'entrée");
                let _ = tx.send(Msg::End);
                ctx.request_repaint();
                x11_child::exit_soon();
            });
            let screenshot = std::env::var("VOXBRIDGE_OVERLAY_SCREENSHOT")
                .ok()
                .map(|p| (p, Instant::now(), false));
            Ok(Box::new(Overlay {
                rx,
                geo,
                lines: Vec::new(),
                paired: false,
                pairs: false,
                changed: Instant::now(),
                answer: None,
                home: None,
                shown: false,
                width: geo.width(),
                screenshot,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!("superposition : {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlay_sits_against_the_chosen_edge() {
        use voxbridge_core::config::OverlaySize;
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        let monitor = Vec2::new(1920.0, 1080.0);
        for size in OverlaySize::ALL {
            let bottom = Geometry::of(OverlayLook {
                size,
                position: OverlayPosition::Bottom,
            });
            let (width, home) = bottom.place(monitor);
            assert!(close(home.y + bottom.win_h() + BOTTOM, monitor.y));
            assert!(close(2.0 * home.x + width, monitor.x));
            // Sous-titres contre le bas de la fenêtre, réponse au-dessus.
            assert!(close(bottom.lines_top(50.0) + 50.0, bottom.win_h()));
            let answer = ANSWER_H * bottom.k;
            assert!(close(bottom.answer_top(answer, true), 0.0));
            assert!(bottom.answer_top(answer, false) > 0.0);
            let top = Geometry::of(OverlayLook {
                size,
                position: OverlayPosition::Top,
            });
            assert!(close(top.place(monitor).1.y, TOP));
            // Sous-titres contre le haut, réponse en dessous.
            assert!(close(top.lines_top(50.0), 0.0));
            assert!(close(top.answer_top(answer, true) + answer, top.win_h()));
            assert!(top.answer_top(answer, false) < top.answer_top(answer, true));
        }
        let sizes = OverlaySize::ALL.map(|size| {
            Geometry::of(OverlayLook {
                size,
                position: OverlayPosition::Bottom,
            })
            .font()
        });
        assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2], "{sizes:?}");
        // Grande sur un écran étroit : rétrécie à l'écran.
        let large = Geometry::of(OverlayLook {
            size: OverlaySize::Large,
            position: OverlayPosition::Bottom,
        });
        assert!(close(large.place(Vec2::new(1280.0, 800.0)).0, 1240.0));
    }

    #[test]
    fn text_breaks_between_words_and_around_chinese_characters() {
        let cut = |text: &str| -> Vec<String> {
            breaks(text)
                .into_iter()
                .map(|i| text[i..].to_owned())
                .collect()
        };
        assert_eq!(cut("un  deux trois"), ["deux trois", "trois"]);
        assert_eq!(cut("大家好"), ["家好", "好"]);
        assert_eq!(cut("用 GPU 跑"), ["GPU 跑", "跑"]);
        assert!(breaks("mot").is_empty());
    }

    #[test]
    fn orders_survive_the_pipe() {
        let lines = vec![
            Line {
                label: Some("Interlocuteur 2".into()),
                color: Color32::from_rgb(0xb1, 0x8c, 0xff),
                text: "Bonjour à tous.".into(),
            },
            Line {
                label: None,
                color: theme::col::accent(),
                text: "Oui, d'accord".into(),
            },
        ];
        let mut orders = vec![
            Order::Pair {
                heard: lines[0].clone(),
                translation: lines[1].clone(),
            },
            Order::Lines(lines),
            Order::Lines(Vec::new()),
            Order::Hide,
            Order::NoAnswer,
        ];
        for state in AnswerState::ALL {
            for update in [false, true] {
                orders.push(Order::Answer(Answer {
                    state,
                    update,
                    title: String::new(),
                    text: "Le RGPD s'applique depuis mai 2018 · « oui ».".into(),
                }));
            }
        }
        orders.push(Order::Answer(Answer {
            state: AnswerState::Waiting,
            update: false,
            title: String::new(),
            text: String::new(),
        }));
        orders.push(Order::Answer(Answer {
            state: AnswerState::Card,
            update: false,
            title: "vérification (Interlocuteur)".into(),
            text: "Elle mesure 330 m.".into(),
        }));
        // Comme à la lecture de l'entrée : fin de ligne retirée (une réponse
        // vide finit par un séparateur, qui n'est pas une espace).
        for order in orders {
            assert_eq!(Order::parse(order.line().trim_end()), Some(order));
        }
        // Réponse sur plusieurs lignes : une seule ligne d'ordre.
        let answer = Order::Answer(Answer {
            state: AnswerState::Done,
            update: false,
            title: "a\nb".into(),
            text: "un\ndeux\u{1f}trois".into(),
        });
        assert!(!answer.line().contains('\n'));
        assert_eq!(Order::parse("reponse inconnu\u{1f}0\u{1f}x"), None);
        assert_eq!(Order::parse("reponse finie\u{1f}2\u{1f}x"), None);
        // Sauts de ligne et séparateurs retirés : un ordre reste une ligne.
        let dirty = Order::Lines(vec![Line {
            label: Some("a\u{1f}b".into()),
            color: theme::col::accent(),
            text: "x\ny\u{1e}z".into(),
        }]);
        let line = dirty.line();
        assert!(!line.contains('\n'));
        assert_eq!(
            Order::parse(&line),
            Some(Order::Lines(vec![Line {
                label: Some("a b".into()),
                color: theme::col::accent(),
                text: "x y z".into(),
            }]))
        );
        assert_eq!(Order::parse("inconnu"), None);
        // Une paire, c'est deux lignes.
        let one = "e9ecf2\u{1f}\u{1f}texte";
        assert_eq!(Order::parse(&format!("paire {one}")), None);
        assert_eq!(
            Order::parse(&format!("paire {one}\u{1e}{one}\u{1e}{one}")),
            None
        );
        assert!(Order::parse(&format!("paire {one}\u{1e}{one}")).is_some());
        assert_eq!(Order::parse("lignes zz\u{1f}\u{1f}t"), None);
    }
}
