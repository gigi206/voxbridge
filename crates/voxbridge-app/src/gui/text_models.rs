//! Aides des listes de choix (recherche sans accents, flèches) et essai des
//! modèles de texte de l'assistant sur une conversation d'essai fixe.

use std::cmp::Ordering;
use std::iter::Peekable;
use std::str::Chars;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use voxbridge_core::config::TextEndpoint;
use voxbridge_gemini::text::TextError;

use crate::assistant::trial::{self, Trial};
use crate::i18n::tr;

/// Modèle et service (aucun : Gemini).
pub(super) type TextChoice = (String, Option<String>);

/// Minuscules sans accents, pour trier et chercher.
pub(super) fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        })
        .collect()
}

/// Ordre alphabétique, les nombres par leur valeur (« 3b » avant « 14b »).
pub(super) fn natural(a: &str, b: &str) -> Ordering {
    fn number(chars: &mut Peekable<Chars>) -> u64 {
        let mut n = 0u64;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d.into());
            chars.next();
        }
        n
    }
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                number(&mut a).cmp(&number(&mut b))
            }
            (Some(&x), Some(&y)) => {
                a.next();
                b.next();
                x.cmp(&y)
            }
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Surbrillance après `down` appuis sur ↓ et `up` sur ↑, sans boucler.
pub(super) fn step(cursor: usize, len: usize, down: usize, up: usize) -> usize {
    (cursor + down)
        .saturating_sub(up)
        .min(len.saturating_sub(1))
}

/// Lignes choisissables, numérotées dans leur ordre d'affichage.
pub(super) struct Rows {
    next: usize,
    cursor: usize,
    /// Amener la ligne en surbrillance dans la partie visible.
    scroll: bool,
    clicked: Option<usize>,
}

impl Rows {
    /// `scroll` : amener la ligne en surbrillance dans la partie visible.
    pub(super) fn new(cursor: usize, scroll: bool) -> Self {
        Self {
            next: 0,
            cursor,
            scroll,
            clicked: None,
        }
    }

    pub(super) fn clicked(&self) -> Option<usize> {
        self.clicked
    }

    pub(super) fn row(
        &mut self,
        ui: &mut egui::Ui,
        text: impl Into<egui::WidgetText>,
        hover: Option<&str>,
    ) {
        let i = self.next;
        self.next += 1;
        let mut r = ui.selectable_label(i == self.cursor, text);
        if let Some(hover) = hover {
            r = r.on_hover_text(hover);
        }
        if i == self.cursor && self.scroll {
            r.scroll_to_me(Some(egui::Align::Center));
        }
        if r.clicked() {
            self.clicked = Some(i);
        }
    }
}

/// Résultat d'un essai, vide tant qu'il tourne.
type TrialSlot = Arc<Mutex<Option<Result<Trial, String>>>>;

/// Essai du choix (fiches, puis « à dire »), pour les modèles essayés.
pub(super) struct TrialRun {
    tried: (TextChoice, TextChoice),
    slot: TrialSlot,
}

impl TrialRun {
    /// Lance l'essai dans son fil (trousseau, puis deux appels).
    pub(super) fn start(
        cards: TextEndpoint,
        ask: TextEndpoint,
        tried: (TextChoice, TextChoice),
        ctx: &egui::Context,
    ) -> Self {
        let slot: TrialSlot = Arc::default();
        let (out, ctx) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = trial::run(&cards, &ask);
            if let Ok(mut r) = out.lock() {
                *r = Some(result);
            }
            super::wake(&ctx);
        });
        Self { tried, slot }
    }

    pub(super) fn running(&self) -> bool {
        self.slot.lock().is_ok_and(|r| r.is_none())
    }

    /// Avancement ou résultat, s'il porte sur `current`.
    pub(super) fn outcome(&self, current: &(TextChoice, TextChoice)) -> Option<TrialOutcome> {
        if &self.tried != current {
            return None;
        }
        let result = self.slot.lock().ok()?;
        Some(match result.as_ref() {
            None => TrialOutcome::Running,
            Some(Err(e)) => TrialOutcome::Failed(e.clone()),
            Some(Ok(t)) => {
                let cards = match &t.cards {
                    Ok((n, d)) => {
                        let s = seconds(*d);
                        tr!(
                            format!("Fiches lues en {s} ({n})."),
                            format!("Cards read in {s} ({n})."),
                            format!("提示卡 {s} 读取完成（{n} 张）。"),
                        )
                    }
                    Err(TextError::Unsupported(why)) => tr!(
                        format!("Fiches impossibles avec ce modèle : {why}"),
                        format!("This model can't do cards: {why}"),
                        format!("此模型无法生成提示卡：{why}"),
                    ),
                    Err(e) => tr!(
                        format!("Fiches en échec : {e}"),
                        format!("Cards failed: {e}"),
                        format!("提示卡失败：{e}"),
                    ),
                };
                let ask = match &t.ask {
                    Ok(d) => {
                        let s = seconds(*d);
                        tr!(
                            format!("« À dire » : premiers mots en {s}."),
                            format!("“What to say”: first words in {s}."),
                            format!("“回答建议”：{s} 内给出开头。"),
                        )
                    }
                    Err(e) => tr!(
                        format!("« À dire » en échec : {e}"),
                        format!("“What to say” failed: {e}"),
                        format!("“回答建议”失败：{e}"),
                    ),
                };
                TrialOutcome::Done {
                    lines: vec![cards, ask],
                    ok: t.cards.is_ok() && t.ask.is_ok(),
                }
            }
        })
    }
}

/// Où en est l'essai des modèles de texte.
pub(super) enum TrialOutcome {
    Running,
    /// L'essai n'a pas pu partir (clé, adresse).
    Failed(String),
    /// Une ligne pour les fiches, une pour « à dire » ; `ok` : les deux ont
    /// marché.
    Done {
        lines: Vec<String>,
        ok: bool,
    },
}

/// 1,52 s → « 1,5 s » ; 0,334 s → « 0,33 s ».
fn seconds(d: Duration) -> String {
    let s = d.as_secs_f64();
    crate::i18n::seconds(s, if s < 1.0 { 2 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_stop_at_both_ends() {
        assert_eq!(step(0, 8, 3, 0), 3);
        assert_eq!(step(6, 8, 5, 0), 7);
        assert_eq!(step(1, 8, 0, 4), 0);
        assert_eq!(step(7, 3, 0, 0), 2);
        assert_eq!(step(0, 0, 1, 0), 0);
    }

    #[test]
    fn natural_order_and_folding() {
        assert_eq!(natural("ministral-3b", "ministral-14b"), Ordering::Less);
        assert_eq!(
            natural("gemini 3 flash", "gemini 3.1 flash"),
            Ordering::Less
        );
        assert_eq!(
            natural("gemini 2.5 flash", "gemini 2.5 flash-lite"),
            Ordering::Less
        );
        assert_eq!(natural("a10", "a10"), Ordering::Equal);
        assert_eq!(natural("b", "a99"), Ordering::Greater);
        assert_eq!(fold("Éole À Ça"), "eole a ca");
    }

    #[test]
    fn durations_are_short_and_in_french() {
        assert_eq!(seconds(Duration::from_millis(1520)), "1,5 s");
        assert_eq!(seconds(Duration::from_millis(334)), "0,33 s");
    }
}
