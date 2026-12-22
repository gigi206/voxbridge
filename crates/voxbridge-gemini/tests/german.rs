//! Interface en allemand : la langue est commune au processus, d'où un
//! programme d'essai à part.

use voxbridge_core::i18n::{self, Ui};
use voxbridge_gemini::assist;

#[test]
fn the_assistant_is_asked_to_answer_in_german() {
    i18n::set(Ui::De);
    for body in [
        assist::cards_body("x", false),
        assist::chat_cards_body("m", "x"),
        assist::anthropic_cards_body("m", "x"),
        assist::ask_body("x", false),
        assist::chat_ask_body("m", "x"),
    ] {
        assert!(body.contains("en allemand"), "{body}");
        assert!(!body.contains("en français"), "{body}");
    }
}
