//! The models a deployment gets without choosing any.
use cyberfriend_adapters::llm::chat::{FULL, capabilities_for};

use crate::support::settings;

#[test]
fn the_default_models_are_known_to_do_everything_the_bot_needs() {
    let settings = settings(&[]);
    for model in [&settings.chat_model, &settings.extraction_model] {
        assert_eq!(capabilities_for(model), FULL.into(), "{model}");
    }
}
