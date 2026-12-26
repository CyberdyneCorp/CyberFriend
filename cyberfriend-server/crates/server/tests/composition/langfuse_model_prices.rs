//! The models priced in Langfuse are the ones this deployment is set to use.
use cyberfriend_adapters::tracing::langfuse_models::MODEL_SETTINGS;
use cyberfriend_server::config::Settings;

use crate::support::settings;

/// The model a deployment uses for what the setting `name` decides.
fn model<'a>(settings: &'a Settings, name: &str) -> &'a str {
    match name {
        "CHAT_MODEL" => &settings.chat_model,
        "EXTRACTION_MODEL" => &settings.extraction_model,
        "EMBEDDING_MODEL" => &settings.embedding_model,
        "MEDIA_AUDIO_MODEL" => &settings.media_audio_model,
        other => panic!("no such setting: {other}"),
    }
}

/// A name nobody reads would have the price of a model checked that is not the one in use.
#[test]
fn every_model_setting_exists_with_a_default() {
    for name in MODEL_SETTINGS {
        assert!(!model(&settings(&[]), name).is_empty(), "{name}");
        let changed = settings(&[(name, "another-model")]);
        assert_eq!(model(&changed, name), "another-model", "{name}");
    }
}
