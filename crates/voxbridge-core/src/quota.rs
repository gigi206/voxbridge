//! Appels du jour de quota de Google (minuit, heure du Pacifique), par modèle
//! ([`DailyCalls`]) : l'assistant, les résumés et « Tester » les partagent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

const DAY: i64 = 86_400;

/// Jour de quota de Google : date à l'heure du Pacifique (jours depuis le
/// 1ᵉʳ janvier 1970), les quotas par jour repartant à minuit, heure du
/// Pacifique (9 h à Paris, 8 h quand un seul des deux pays est à l'heure d'été).
pub fn quota_day(unix: i64) -> i64 {
    (unix + pacific_offset(unix)).div_euclid(DAY)
}

/// Décalage de l'heure du Pacifique sur UTC (s). Heure d'été (règle des
/// États-Unis depuis 2007) : du 2ᵉ dimanche de mars, 2 h PST (10 h UTC), au
/// 1ᵉʳ dimanche de novembre, 2 h PDT (9 h UTC).
fn pacific_offset(unix: i64) -> i64 {
    let (year, _, _) = civil_from_days(unix.div_euclid(DAY));
    let start = nth_sunday(year, 3, 2) * DAY + 10 * 3600;
    let end = nth_sunday(year, 11, 1) * DAY + 9 * 3600;
    if (start..end).contains(&unix) {
        -7 * 3600
    } else {
        -8 * 3600
    }
}

/// `n`ᵉ dimanche du mois (jours depuis 1970).
fn nth_sunday(year: i64, month: u32, n: i64) -> i64 {
    let first = days_from_civil(year, month, 1);
    // Le 1ᵉʳ janvier 1970 était un jeudi (dimanche = 0).
    let weekday = (first + 4).rem_euclid(7);
    first + (7 - weekday) % 7 + 7 * (n - 1)
}

/// Jours depuis 1970 d'une date du calendrier grégorien (H. Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let (m, d) = (i64::from(month), i64::from(day));
    let y = if m <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Appels du jour de quota, par modèle (le quota gratuit est compté par
/// modèle). Les appels en échec comptent aussi : on ignore si Google les
/// décompte. À partager avec la correction de la dictée si elle utilise le
/// même modèle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyCalls {
    day: i64,
    counts: BTreeMap<String, u32>,
}

impl DailyCalls {
    /// Un appel à `model` à `unix` (secondes UTC).
    pub fn record(&mut self, model: &str, unix: i64) {
        let day = quota_day(unix);
        if day != self.day {
            self.day = day;
            self.counts.clear();
        }
        *self.counts.entry(model.to_owned()).or_default() += 1;
    }

    /// Reprend les comptes de `other` (un autre voxbridge peut en avoir
    /// écrit) : le jour le plus récent, et pour chaque modèle le plus grand.
    pub fn merge(&mut self, other: &DailyCalls) {
        if other.day > self.day {
            *self = other.clone();
        } else if other.day == self.day {
            for (model, n) in &other.counts {
                let count = self.counts.entry(model.clone()).or_default();
                *count = (*count).max(*n);
            }
        }
    }

    /// Appels à `model` le jour de quota de `unix`.
    pub fn count(&self, model: &str, unix: i64) -> u32 {
        if quota_day(unix) != self.day {
            return 0;
        }
        self.counts.get(model).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Date (année, mois, jour) à l'heure du Pacifique.
    fn pacific_date(unix: i64) -> (i64, u32, u32) {
        civil_from_days(quota_day(unix))
    }

    /// Vecteurs : `TZ=America/Los_Angeles date -d @…` (tzdata du système).
    #[test]
    fn quota_days_follow_pacific_time() {
        let cases = [
            (1_772_956_799, (2026, 3, 7)),   // 7 mars 23:59:59 PST
            (1_772_956_800, (2026, 3, 8)),   // 8 mars 00:00 PST
            (1_772_963_999, (2026, 3, 8)),   // 01:59:59 PST
            (1_772_964_000, (2026, 3, 8)),   // 03:00 PDT (passage à l'heure d'été)
            (1_773_039_599, (2026, 3, 8)),   // 23:59:59 PDT
            (1_773_039_600, (2026, 3, 9)),   // 9 mars 00:00 PDT = 8 h à Paris
            (1_792_565_999, (2026, 10, 20)), // 21 oct. 8:59:59 à Paris
            (1_792_566_000, (2026, 10, 21)), // 21 oct. 9 h à Paris
            (1_792_997_999, (2026, 10, 25)),
            (1_792_998_000, (2026, 10, 26)), // 26 oct. 8 h à Paris
            (1_793_516_399, (2026, 10, 31)),
            (1_793_516_400, (2026, 11, 1)), // 1ᵉʳ nov. 00:00 PDT
            (1_793_523_599, (2026, 11, 1)), // 01:59:59 PDT
            (1_793_523_600, (2026, 11, 1)), // 01:00 PST (retour à l'heure d'hiver)
            (1_793_606_399, (2026, 11, 1)), // 23:59:59 PST
            (1_793_606_400, (2026, 11, 2)), // 2 nov. 00:00 PST = 9 h à Paris
            (1_798_790_399, (2026, 12, 31)),
            (1_798_790_400, (2027, 1, 1)),
            (1_835_424_000, (2028, 2, 29)),
        ];
        for (unix, date) in cases {
            assert_eq!(pacific_date(unix), date, "{unix}");
        }
        assert_eq!(quota_day(1_792_566_000) - quota_day(1_792_565_999), 1);
    }

    #[test]
    fn daily_calls_are_counted_per_model_and_reset_at_pacific_midnight() {
        let mut calls = DailyCalls::default();
        let before = 1_792_565_999; // 21 oct. 8:59:59 à Paris
        calls.record("gemini-3.5-flash-lite", before - 3600);
        calls.record("gemini-3.5-flash-lite", before);
        calls.record("gemini-3.1-flash-lite", before);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before), 2);
        assert_eq!(calls.count("gemini-3.1-flash-lite", before), 1);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before + 1), 0);
        let json = serde_json::to_string(&calls).unwrap();
        assert_eq!(serde_json::from_str::<DailyCalls>(&json).unwrap(), calls);
        calls.record("gemini-3.5-flash-lite", before + 1);
        assert_eq!(calls.count("gemini-3.5-flash-lite", before + 1), 1);
        assert_eq!(calls.count("gemini-3.1-flash-lite", before + 1), 0);
    }

    #[test]
    fn merging_daily_calls_never_loses_any() {
        let now = 1_790_000_000;
        let mut a = DailyCalls::default();
        a.record("m", now);
        let mut b = a.clone();
        b.record("m", now);
        b.record("n", now);
        a.merge(&b);
        assert_eq!((a.count("m", now), a.count("n", now)), (2, 1));
        a.merge(&DailyCalls::default());
        assert_eq!(a.count("m", now), 2);
        let mut tomorrow = DailyCalls::default();
        tomorrow.record("m", now + 86_400);
        a.merge(&tomorrow);
        assert_eq!(a.count("m", now + 86_400), 1);
    }
}
