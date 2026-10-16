//! Entrée tarie (micro débranché, appli partie) : du silence au rythme réel
//! remplace l'audio manquant. Les moteurs ne terminent la traduction en cours
//! que s'ils continuent de recevoir de l'audio (Gemini : spike S-a ; Hibiki
//! avance pas à pas au rythme de l'entrée).

use std::time::{Duration, Instant};

pub struct InputGapFiller {
    rate: u32,
    grace: Duration,
    last_input: Instant,
    /// Instant jusqu'auquel du silence a déjà été produit.
    filled_until: Option<Instant>,
}

impl InputGapFiller {
    /// Rien n'est produit tant que l'entrée s'est tue depuis moins de `grace`
    /// (les blocs normaux arrivent toutes les ~20 à 100 ms).
    pub fn new(rate: u32, grace: Duration, now: Instant) -> Self {
        Self {
            rate,
            grace,
            last_input: now,
            filled_until: None,
        }
    }

    /// De l'audio réel vient d'arriver.
    pub fn on_input(&mut self, now: Instant) {
        self.last_input = now;
        self.filled_until = None;
    }

    /// Vrai si l'entrée est tarie et remplacée par du silence.
    pub fn is_filling(&self) -> bool {
        self.filled_until.is_some()
    }

    /// Nombre d'échantillons de silence à produire maintenant.
    pub fn due(&mut self, now: Instant) -> usize {
        let start = self.last_input + self.grace;
        if now <= start {
            return 0;
        }
        let from = self.filled_until.unwrap_or(start);
        let n =
            (now.duration_since(from).as_nanos() * u128::from(self.rate) / 1_000_000_000) as usize;
        // Processus gelé (débogueur, SIGSTOP ; la veille n'avance pas
        // l'horloge) : au-delà d'une seconde, le retard est abandonné plutôt
        // que rattrapé d'un coup (allocation et rafale de blocs à la mesure du gel).
        let max = self.rate as usize;
        if n > max {
            self.filled_until = Some(now);
            return max;
        }
        // On n'avance que des échantillons produits : pas de dérive par arrondi.
        let produced =
            Duration::from_nanos((n as u128 * 1_000_000_000 / u128::from(self.rate)) as u64);
        self.filled_until = Some(from + produced);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn nothing_while_input_flows_or_within_grace() {
        let t0 = Instant::now();
        let mut f = InputGapFiller::new(16_000, ms(300), t0);
        assert_eq!(f.due(t0 + ms(300)), 0);
        f.on_input(t0 + ms(250));
        assert_eq!(f.due(t0 + ms(500)), 0);
        assert!(!f.is_filling());
    }

    #[test]
    fn fills_at_real_time_rate_after_grace() {
        let t0 = Instant::now();
        let mut f = InputGapFiller::new(16_000, ms(300), t0);
        // 100 ms après la fin du délai de grâce : 1 600 échantillons.
        assert_eq!(f.due(t0 + ms(400)), 1_600);
        assert!(f.is_filling());
        let mut total = 1_600;
        // Appels irréguliers : le total suit le temps écoulé, sans dérive.
        for t in [433, 501, 502, 777, 1_300] {
            total += f.due(t0 + ms(t));
        }
        assert_eq!(total, 16_000);
        // L'entrée revient : plus de silence.
        f.on_input(t0 + ms(1_310));
        assert!(!f.is_filling());
        assert_eq!(f.due(t0 + ms(1_400)), 0);
    }

    #[test]
    fn a_long_freeze_is_not_caught_up() {
        let t0 = Instant::now();
        let mut f = InputGapFiller::new(16_000, ms(300), t0);
        let hour = t0 + Duration::from_secs(3_600);
        assert_eq!(f.due(hour), 16_000);
        // Retard abandonné : le rythme réel reprend.
        assert_eq!(f.due(hour + ms(100)), 1_600);
    }
}
