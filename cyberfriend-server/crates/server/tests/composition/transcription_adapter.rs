//! The switch and the limits of voice questions. The adapter is tested with the others.
use std::sync::Arc;

use cyberfriend_adapters::documents::http::BoundedHttpFetcher;
use cyberfriend_core::app::clock::fixed_clock;
use cyberfriend_server::composition::build_voice_questions;

use crate::support::{load, no_database, now, sealed, settings};

const ON: (&str, &str) = ("VOICE_QUESTIONS_ENABLED", "true");
const KEY: (&str, &str) = ("MEDIA_API_KEY", "zzz-media-key-zzz");

#[test]
fn voice_questions_are_off_by_default_with_the_documented_limits() {
    let settings = settings(&[]);
    assert!(!settings.voice_questions_enabled);
    assert_eq!(settings.voice_max_seconds, 120);
    assert_eq!(settings.voice_person_monthly_minutes, 60);
    assert_eq!(settings.media_audio_monthly_minutes, 1500);
    assert_eq!(settings.media_audio_model, "gpt-4o-mini-transcribe");
    assert_eq!(settings.media_base_url, "https://api.openai.com/v1");
}

fn refusal(changes: &[(&str, &str)]) -> String {
    load(changes).unwrap_err().to_string()
}

#[test]
fn enabling_voice_without_a_key_is_a_boot_failure() {
    let refused = refusal(&[ON]).to_lowercase();
    assert!(refused.contains("media_api_key"), "{refused}");
    assert!(settings(&[ON, KEY]).media_api_key.is_some());
}

#[test]
fn a_zero_voice_limit_is_a_boot_failure() {
    for name in [
        "VOICE_MAX_SECONDS",
        "VOICE_PERSON_MONTHLY_MINUTES",
        "MEDIA_AUDIO_MONTHLY_MINUTES",
    ] {
        let refused = refusal(&[(name, "0")]).to_uppercase();
        assert!(refused.contains(name), "{refused}");
    }
}

#[test]
fn the_media_endpoint_must_be_http() {
    let refused = refusal(&[("MEDIA_BASE_URL", "ftp://x")]).to_lowercase();
    assert!(refused.contains("media_base_url"), "{refused}");
}

/// Off means that nothing could transcribe, a key notwithstanding.
#[tokio::test]
async fn voice_is_built_only_when_it_is_switched_on() {
    for (changes, expected) in [(vec![], false), (vec![KEY], false), (vec![ON, KEY], true)] {
        let fetcher = Arc::new(BoundedHttpFetcher::without_redirects().unwrap());
        let pool = no_database();
        let clock = fixed_clock(now());
        let voice = build_voice_questions(&settings(&changes), &pool, &sealed(), fetcher, clock);
        assert_eq!(voice.unwrap().is_some(), expected, "{changes:?}");
    }
}
