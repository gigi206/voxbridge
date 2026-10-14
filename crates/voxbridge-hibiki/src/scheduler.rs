//! Décide quand réinitialiser Hibiki : son contexte est limité (~40 s utiles,
//! `max_steps` pas préalloués). On profite d'une pause une fois la traduction
//! terminée, et on force avant d'épuiser les pas.

use voxbridge_core::vad::rms_dbfs;

use crate::model::FRAME;

/// Durée d'un pas en millisecondes.
const STEP_MS: u32 = 80;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResetPolicy {
    /// Silence d'entrée requis avant une réinitialisation opportuniste.
    pub input_silence_ms: u32,
    /// Silence de sortie requis (la traduction en cours est terminée).
    pub output_silence_ms: u32,
    /// Durée minimale entre deux réinitialisations opportunistes : chaque
    /// réinitialisation efface le contexte, inutile de le faire à chaque pause.
    pub min_session_ms: u32,
    /// Réinitialisation forcée quand il reste ce nombre de pas.
    pub forced_margin_steps: usize,
    /// Seuil de présence de voix d'un bloc (dBFS).
    pub voice_dbfs: f32,
}

impl Default for ResetPolicy {
    fn default() -> Self {
        Self {
            input_silence_ms: 1_500,
            // La traduction d'une phrase contient des pauses : avec 500 ms, une
            // réinitialisation pouvait en couper la fin (endurance J1).
            output_silence_ms: 1_500,
            min_session_ms: 60_000,
            forced_margin_steps: 50,
            voice_dbfs: -45.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetReason {
    /// Pause après une traduction terminée.
    Pause,
    /// Plus assez de pas préalloués.
    Forced,
}

pub struct ResetScheduler {
    policy: ResetPolicy,
    steps_since_reset: u32,
    input_silent_steps: u32,
    output_silent_steps: u32,
    speech_since_reset: bool,
}

impl ResetScheduler {
    pub fn new(policy: ResetPolicy) -> Self {
        Self {
            policy,
            steps_since_reset: 0,
            input_silent_steps: 0,
            output_silent_steps: 0,
            speech_since_reset: false,
        }
    }

    /// À appeler après chaque pas avec l'entrée (80 ms) et la sortie produite.
    /// Renvoie la raison si Hibiki doit être réinitialisé maintenant.
    pub fn after_step(
        &mut self,
        input: &[f32],
        output: &[f32],
        steps_left: usize,
    ) -> Option<ResetReason> {
        debug_assert_eq!(input.len(), FRAME);
        self.steps_since_reset += 1;
        let voice = |pcm: &[f32]| !pcm.is_empty() && rms_dbfs(pcm) > self.policy.voice_dbfs;
        if voice(input) {
            self.input_silent_steps = 0;
            self.speech_since_reset = true;
        } else {
            self.input_silent_steps += 1;
        }
        if voice(output) {
            self.output_silent_steps = 0;
        } else {
            self.output_silent_steps += 1;
        }

        let reason = if steps_left <= self.policy.forced_margin_steps {
            Some(ResetReason::Forced)
        } else if self.speech_since_reset
            && self.steps_since_reset * STEP_MS >= self.policy.min_session_ms
            && self.input_silent_steps * STEP_MS >= self.policy.input_silence_ms
            && self.output_silent_steps * STEP_MS >= self.policy.output_silence_ms
        {
            Some(ResetReason::Pause)
        } else {
            None
        };
        if reason.is_some() {
            *self = Self::new(self.policy);
        }
        reason
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOICE: [f32; FRAME] = [0.1; FRAME];
    const SILENCE: [f32; FRAME] = [0.0; FRAME];

    fn steps(ms: u32) -> u32 {
        ms / STEP_MS
    }

    /// Fait avancer `n` pas et renvoie les raisons de réinitialisation obtenues.
    fn run(
        s: &mut ResetScheduler,
        n: u32,
        input: &[f32],
        output: &[f32],
    ) -> Vec<(u32, ResetReason)> {
        (0..n)
            .filter_map(|i| s.after_step(input, output, 10_000).map(|r| (i, r)))
            .collect()
    }

    #[test]
    fn pause_after_long_enough_session() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        // 70 s de parole traduite : pas de réinitialisation pendant la parole.
        assert!(run(&mut s, steps(70_000), &VOICE, &VOICE).is_empty());
        // Pause : la traduction déborde de 3 s, puis silence complet.
        assert!(run(&mut s, steps(3_000), &SILENCE, &VOICE).is_empty());
        let resets = run(&mut s, steps(3_000), &SILENCE, &SILENCE);
        // Entrée silencieuse depuis 3 s : il faut encore `output_silence_ms` de
        // sortie silencieuse, arrondis au pas de 80 ms supérieur.
        let needed = ResetPolicy::default().output_silence_ms.div_ceil(STEP_MS);
        assert_eq!(resets, vec![(needed - 1, ResetReason::Pause)]);
    }

    #[test]
    fn no_pause_reset_before_min_session() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        run(&mut s, steps(30_000), &VOICE, &VOICE);
        assert!(run(&mut s, steps(20_000), &SILENCE, &SILENCE).is_empty());
        // Après 60 s au total, la pause en cours suffit.
        assert_eq!(run(&mut s, steps(10_080), &SILENCE, &SILENCE).len(), 1);
    }

    #[test]
    fn no_reset_on_silence_without_speech() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        assert!(run(&mut s, steps(300_000), &SILENCE, &SILENCE).is_empty());
    }

    #[test]
    fn forced_when_steps_run_out_even_during_speech() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        assert_eq!(s.after_step(&VOICE, &VOICE, 51), None);
        assert_eq!(s.after_step(&VOICE, &VOICE, 50), Some(ResetReason::Forced));
    }

    #[test]
    fn counters_restart_after_reset() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        run(&mut s, steps(70_000), &VOICE, &VOICE);
        assert_eq!(run(&mut s, steps(2_000), &SILENCE, &SILENCE).len(), 1);
        // Juste après : il faut à nouveau de la parole et 60 s.
        assert!(run(&mut s, steps(70_000), &SILENCE, &SILENCE).is_empty());
    }
}
