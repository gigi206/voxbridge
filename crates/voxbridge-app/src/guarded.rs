//! Un travail qui panique dans son fil finit par une erreur dite : sans
//! résultat, il resterait « en cours » sans fin, ou passerait pour réussi.

use std::panic::{AssertUnwindSafe, catch_unwind};

use voxbridge_gemini::text::TextError;

use crate::i18n::stopped_unexpectedly;

/// Résultat d'un travail dont le fil a paniqué.
pub(crate) trait Crashed {
    fn crashed() -> Self;
}

impl<X> Crashed for Result<X, String> {
    fn crashed() -> Self {
        Err(stopped_unexpectedly().to_owned())
    }
}

impl<X> Crashed for Result<X, TextError> {
    fn crashed() -> Self {
        Err(TextError::Network(stopped_unexpectedly().to_owned()))
    }
}

/// `work`, ou `crashed` s'il panique.
pub(crate) fn guarded_or<T>(crashed: impl FnOnce() -> T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| crashed())
}

/// `work`, ou une erreur s'il panique.
pub(crate) fn guarded<T: Crashed>(work: impl FnOnce() -> T) -> T {
    guarded_or(T::crashed, work)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_becomes_an_error() {
        let work = |panics: bool| {
            guarded(|| -> Result<u8, String> {
                assert!(!panics, "essai");
                Ok(1)
            })
        };
        assert_eq!(work(false), Ok(1));
        assert_eq!(work(true), Err(stopped_unexpectedly().to_owned()));
    }
}
