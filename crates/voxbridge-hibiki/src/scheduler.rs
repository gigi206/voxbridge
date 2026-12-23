//! Décide quand réinitialiser Hibiki : son contexte est limité (~40 s utiles,
//! `max_steps` pas préalloués) et un long silence le fait dérailler. On repart
//! de zéro à chaque vraie pause une fois la traduction terminée, à une pause
//! courte si la séance est longue, et de force avant d'épuiser les pas.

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
    /// Durée minimale avant de profiter d'une pause courte : chaque
    /// réinitialisation efface le contexte, inutile de le faire à chacune.
    pub min_session_ms: u32,
    /// Au-delà de ce silence d'entrée, réinitialisation dans tous les cas,
    /// parole ou non, répétée tant que le silence dure : sinon Hibiki se tait
    /// ou invente. Mesuré : après 8 s de pause la phrase suivante est perdue,
    /// après 25 s de silence au départ elle est dégradée. 6 s et pas moins :
    /// les pauses plus courtes gardent ainsi le contexte, et repartir dès 3 s
    /// ne réussissait pas mieux.
    pub long_silence_ms: u32,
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
            long_silence_ms: 6_000,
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

        let lasted = |steps: u32, ms: u32| steps * STEP_MS >= ms;
        let long_silence = lasted(self.input_silent_steps, self.policy.long_silence_ms);
        let session_over = self.speech_since_reset
            && lasted(self.steps_since_reset, self.policy.min_session_ms)
            && lasted(self.input_silent_steps, self.policy.input_silence_ms);
        let translated = lasted(self.output_silent_steps, self.policy.output_silence_ms);
        let reason = if steps_left <= self.policy.forced_margin_steps {
            Some(ResetReason::Forced)
        } else if translated && (long_silence || session_over) {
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
    fn a_long_silence_resets_once_the_translation_is_over() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        assert!(run(&mut s, steps(20_000), &VOICE, &VOICE).is_empty());
        // La traduction déborde sur le silence : on l'attend.
        assert!(run(&mut s, steps(6_000), &SILENCE, &VOICE).is_empty());
        let needed = ResetPolicy::default().output_silence_ms.div_ceil(STEP_MS);
        assert_eq!(
            run(&mut s, steps(2_000), &SILENCE, &SILENCE),
            vec![(needed - 1, ResetReason::Pause)]
        );
    }

    /// Une pause de 8 s laissait Hibiki muet, 30 s de silence au départ lui
    /// faisaient dire n'importe quoi : l'état se vide tant qu'on se tait.
    #[test]
    fn it_keeps_resetting_while_nobody_speaks() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        let every = ResetPolicy::default().long_silence_ms.div_ceil(STEP_MS);
        let resets = run(&mut s, 3 * every, &SILENCE, &SILENCE);
        let expected: Vec<_> = (1..=3)
            .map(|n| (n * every - 1, ResetReason::Pause))
            .collect();
        assert_eq!(resets, expected);
    }

    #[test]
    fn a_short_pause_waits_for_a_long_session() {
        let mut s = ResetScheduler::new(ResetPolicy::default());
        for _ in 0..3 {
            assert!(run(&mut s, steps(10_000), &VOICE, &VOICE).is_empty());
            assert!(run(&mut s, steps(2_000), &SILENCE, &SILENCE).is_empty());
        }
        // 60 s passées : la pause courte suivante suffit.
        assert!(run(&mut s, steps(30_000), &VOICE, &VOICE).is_empty());
        assert_eq!(run(&mut s, steps(2_000), &SILENCE, &SILENCE).len(), 1);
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
        // Juste après : une pause courte ne suffit plus, il faut à nouveau
        // 60 s de séance.
        assert!(run(&mut s, steps(10_000), &VOICE, &VOICE).is_empty());
        assert!(run(&mut s, steps(2_000), &SILENCE, &SILENCE).is_empty());
    }
}
