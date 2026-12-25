//! Quotas de Gemini : ce qu'en disent les refus HTTP 429, et le rythme des
//! demandes une fois la limite connue.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::http::body_error;

/// Période d'un quota de requêtes. Niveau gratuit de
/// `gemini-3.8-flash-lite-tts` (relevé le 2026-10-16) : 3 par minute et
/// 10 par jour ; le quota quotidien revient à minuit, heure du Pacifique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaPeriod {
    Minute,
    Day,
}

/// Limite de requêtes et sa période.
pub type Quota = (usize, QuotaPeriod);

/// Limite atteinte, d'après le corps d'un refus. La voix l'écrit dans le
/// message (« limit: 3 requests per minute ») ; les modèles de texte, dans
/// `error.details` (`quotaId` et `quotaValue`). Quand plusieurs limites sont
/// atteintes, celle du jour compte : attendre une minute ne servirait à rien.
pub(crate) fn quota_of(body: &str) -> Option<Quota> {
    detailed(body).or_else(|| quota_limit(&body_error(body)))
}

fn detailed(body: &str) -> Option<Quota> {
    let body: Value = serde_json::from_str(body).ok()?;
    let details = body["error"]["details"].as_array()?;
    let mut minute = None;
    for violation in details
        .iter()
        .filter_map(|d| d["violations"].as_array())
        .flatten()
    {
        let id = violation["quotaId"].as_str().unwrap_or_default();
        // Absent quand la limite est 0 : modèle hors de l'offre du compte.
        let limit = violation["quotaValue"]
            .as_str()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if id.contains("PerDay") {
            return Some((limit, QuotaPeriod::Day));
        }
        // Une limite en jetons ne dit pas combien de demandes passent.
        if id.contains("Requests") && id.contains("PerMinute") && limit > 0 {
            minute = Some((limit, QuotaPeriod::Minute));
        }
    }
    minute
}

/// Limite annoncée dans un message de quota (« limit: 3 requests per minute »,
/// « limit: 10 requests per day »).
pub(crate) fn quota_limit(message: &str) -> Option<Quota> {
    let rest = &message[message.find("limit: ")? + "limit: ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let limit = digits.parse().ok().filter(|&n| n > 0)?;
    let period = &rest[digits.len()..];
    if period.starts_with(" requests per minute") {
        Some((limit, QuotaPeriod::Minute))
    } else if period.starts_with(" requests per day") {
        Some((limit, QuotaPeriod::Day))
    } else {
        None
    }
}

/// Rythme des requêtes d'un modèle : au plus `limit` par minute glissante,
/// refusées comprises. Le délai annoncé par le serveur n'est pas fiable (au
/// spike : nouveau refus après l'attente de « retry in 28s ») ; la fenêtre
/// glissante de 60 s explique les refus observés. La limite, inconnue au
/// départ (elle dépend du niveau du compte), est lue dans le premier refus.
#[derive(Debug, Default)]
pub struct Pacer {
    limit: Option<usize>,
    sent: VecDeque<Instant>,
}

/// Une minute glissante, et une seconde de marge.
const WINDOW: Duration = Duration::from_secs(61);
/// Requêtes retenues au plus.
const KEPT: usize = 64;

impl Pacer {
    /// Attente avant la prochaine requête (nulle tant que la limite est inconnue).
    pub fn delay(&self, now: Instant) -> Duration {
        let Some(limit) = self.limit else {
            return Duration::ZERO;
        };
        let recent: Vec<Instant> = self
            .sent
            .iter()
            .copied()
            .filter(|&t| now.saturating_duration_since(t) < WINDOW)
            .collect();
        if recent.len() < limit {
            return Duration::ZERO;
        }
        // La plus ancienne des `limit` dernières doit sortir de la fenêtre.
        let oldest = recent[recent.len() - limit];
        (oldest + WINDOW).saturating_duration_since(now)
    }

    /// Prend la place d'une requête : zéro, elle part et compte ; sinon
    /// l'attente avant de redemander. Deux requêtes qui attendent la même
    /// place ne partent donc pas ensemble.
    #[must_use]
    pub fn take(&mut self, now: Instant) -> Duration {
        let wait = self.delay(now);
        if wait.is_zero() {
            self.sent.push_back(now);
            while self.sent.len() > KEPT {
                self.sent.pop_front();
            }
        }
        wait
    }

    /// Retient la limite par minute d'un refus.
    pub fn learn(&mut self, quota: Option<Quota>) {
        if let Some((limit, QuotaPeriod::Minute)) = quota {
            self.limit = Some(limit.max(1));
        }
    }
}

/// Délai le plus long que l'on croie : un quota porte au plus sur un jour. Lu
/// dans un message du serveur, un délai démesuré écarterait le modèle pour
/// toujours.
const LONGEST_DELAY: Duration = Duration::from_secs(2 * 24 * 3600);

/// Délai d'attente annoncé dans un message de quota (« retry in 28s »,
/// « retry in 1.5s », « retry in 10h39m49s »).
pub(crate) fn retry_after(message: &str) -> Option<Duration> {
    let mut rest = &message[message.find("retry in ")? + "retry in ".len()..];
    let mut seconds = 0.0;
    let mut parts = 0;
    loop {
        let number: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let Ok(value) = number.parse::<f64>() else {
            break;
        };
        let unit = &rest[number.len()..];
        let (factor, len) = if unit.starts_with("ms") {
            (0.001, 2)
        } else if unit.starts_with('h') {
            (3600.0, 1)
        } else if unit.starts_with('m') {
            (60.0, 1)
        } else if unit.starts_with('s') {
            (1.0, 1)
        } else {
            break;
        };
        seconds += value * factor;
        parts += 1;
        rest = &unit[len..];
    }
    (parts > 0)
        .then(|| Duration::try_from_secs_f64(seconds).ok())
        .flatten()
        .filter(|&delay| delay <= LONGEST_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: &str = "Rate limit exceeded for model gemini-3.8-flash-lite-tts (limit: 3 requests per minute on Free Tier). Please retry in 28s";
    /// Message réel (2026-10-16).
    const DAY: &str = "Rate limit exceeded for model gemini-3.8-flash-lite-tts (limit: 10 requests per day on Free Tier). Please retry in 10h39m49s or upgrade your tier at https://ai.dev/rate-limit.";

    /// Délai démesuré : le modèle ne serait plus jamais appelé.
    #[test]
    fn an_absurd_delay_is_not_believed() {
        assert_eq!(retry_after(DAY), Some(Duration::from_secs(38_389)));
        for delay in ["9999999999999999999s", "99999999h", "1e400s"] {
            assert_eq!(retry_after(&format!("Please retry in {delay}")), None);
        }
    }

    #[test]
    fn quota_limit_is_read_from_the_refusal() {
        assert_eq!(quota_limit(MINUTE), Some((3, QuotaPeriod::Minute)));
        assert_eq!(quota_limit(DAY), Some((10, QuotaPeriod::Day)));
        assert_eq!(quota_limit("limit: 10 requests per hour"), None);
        assert_eq!(quota_limit("rien"), None);
    }

    /// Refus réel d'un modèle de texte (forum de Google, 2025-08-06) : le
    /// message ne dit ni la limite ni la période, et le délai annoncé (1 s)
    /// ne vaut rien.
    #[test]
    fn a_text_model_says_its_quota_in_the_details() {
        let body = |violations: &str| {
            format!(
                r#"{{"error":{{"code":429,"message":"You exceeded your current quota, please check your plan and billing details.","status":"RESOURCE_EXHAUSTED","details":[
                {{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{violations}]}},
                {{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1s"}}]}}}}"#
            )
        };
        let day = r#"{"quotaMetric":"generativelanguage.googleapis.com/generate_content_free_tier_requests","quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier","quotaDimensions":{"model":"gemini-2.5-flash","location":"global"},"quotaValue":"250"}"#;
        assert_eq!(quota_of(&body(day)), Some((250, QuotaPeriod::Day)));
        let minute = r#"{"quotaId":"GenerateRequestsPerMinutePerProjectPerModel-FreeTier","quotaValue":"10"}"#;
        assert_eq!(quota_of(&body(minute)), Some((10, QuotaPeriod::Minute)));
        // Les deux à la fois : attendre une minute ne sert à rien.
        let both = format!("{minute},{day}");
        assert_eq!(quota_of(&body(&both)), Some((250, QuotaPeriod::Day)));
        // Jetons par minute : pas un nombre de demandes.
        let tokens = r#"{"quotaId":"GenerateContentInputTokensPerModelPerMinute-FreeTier","quotaValue":"250000"}"#;
        assert_eq!(quota_of(&body(tokens)), None);
        // Limite nulle : la valeur manque.
        let none = r#"{"quotaId":"GenerateRequestsPerMinutePerProjectPerModel-FreeTier"}"#;
        assert_eq!(quota_of(&body(none)), None);
    }

    #[test]
    fn the_announced_delay_is_read_and_bounded() {
        let s = Duration::from_secs;
        assert_eq!(retry_after(MINUTE), Some(s(28)));
        assert_eq!(retry_after(DAY), Some(s(10 * 3600 + 39 * 60 + 49)));
        assert_eq!(
            retry_after("Please retry in 1.5s"),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            retry_after("retry in 250ms"),
            Some(Duration::from_millis(250))
        );
        assert_eq!(retry_after("retry in 1m5s"), Some(s(65)));
        assert_eq!(retry_after("no delay"), None);
        // Trop grand pour une durée : ignoré, sans panique.
        assert_eq!(retry_after(&format!("retry in {}s", "9".repeat(40))), None);
    }

    #[test]
    fn requests_are_spaced_once_the_limit_is_known() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut pacer = Pacer::default();
        // Limite inconnue, puis quota du jour (il ne règle pas la minute) :
        // aucune attente.
        for i in 0..4 {
            assert_eq!(pacer.take(t0 + s(i)), Duration::ZERO);
        }
        pacer.learn(Some((10, QuotaPeriod::Day)));
        assert_eq!(pacer.delay(t0 + s(4)), Duration::ZERO);
        pacer.learn(Some((3, QuotaPeriod::Minute)));
        // Requêtes à 0, 1, 2, 3 s : la 2e des 3 dernières (1 s) sort à 62 s.
        assert_eq!(pacer.delay(t0 + s(4)), s(58));
        // Vue pour la première fois dans la seconde de marge : elle compte.
        assert_eq!(pacer.delay(t0 + s(61)), s(1));
        assert_eq!(pacer.delay(t0 + s(62)), Duration::ZERO);
    }

    #[test]
    fn two_requests_do_not_take_the_same_place() {
        let now = Instant::now();
        let mut pacer = Pacer::default();
        pacer.learn(Some((1, QuotaPeriod::Minute)));
        assert_eq!(pacer.take(now), Duration::ZERO);
        assert_eq!(pacer.take(now), WINDOW);
        // Celle qui attend n'a rien pris.
        assert_eq!(pacer.take(now + WINDOW), Duration::ZERO);
    }
}
