//! Un travail qui panique dans son fil finit par une erreur dite : sans
//! résultat, il resterait « en cours » sans fin, ou passerait pour réussi.

use std::panic::{AssertUnwindSafe, catch_unwind};

use voxbridge_gemini::text::TextError;

use crate::i18n::stopped_unexpectedly;
use crate::secrets::Unreadable;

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

impl<X> Crashed for Result<X, Unreadable> {
    fn crashed() -> Self {
        Err(Unreadable {
            why: stopped_unexpectedly().to_owned(),
            locked: false,
        })
    }
}

/// `work`, ou `crashed` s'il panique.
pub(crate) fn guarded_or<T>(crashed: impl FnOnce() -> T, work: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| crashed())
}

/// Ce qu'il faut dire si `work` a paniqué.
pub(crate) fn crash_of(work: impl FnOnce()) -> Option<String> {
    let work = || -> Result<(), String> {
        work();
        Ok(())
    };
    guarded(work).err()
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
        assert_eq!(crash_of(|| ()), None);
        assert_eq!(
            crash_of(|| panic!("essai")),
            Some(stopped_unexpectedly().to_owned())
        );
    }
}
