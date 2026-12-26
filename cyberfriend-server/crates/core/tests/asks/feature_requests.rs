//! Feature requests: what is refused before the store is asked, and how a resubmission is
//! recognised. The store's bounds are decided in SQL.
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        feature_requests::{
            ContactKind, FeatureRequestService, SubmitResult, contact_in, language_code,
            normalized_hash,
        },
        language::Language,
    },
    domain::identity::PersonRef,
    ports::feature_requests::{MAX_TEXT_CHARS, SourceKind, StoreVerdict, SuggestionSource},
    testing::feature_request_store::FakeFeatureRequestStore,
};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap()
}

/// Submitted by Leo with `/suggest`, in a direct message.
async fn submit(
    store: &Arc<FakeFeatureRequestStore>,
    text: &str,
    language: Language,
) -> SubmitResult {
    let source = SuggestionSource {
        kind: SourceKind::Command,
        platform: "discord".into(),
        guild_id: None,
        channel_id: None,
    };
    let leo = PersonRef::new("discord", 7);
    let service = FeatureRequestService::new(store.clone()).with_clock(fixed_clock(now()));
    let result = service.submit(&leo, text, source, "Leo", language).await;
    result.unwrap()
}

// --- contact details --------------------------------------------------------

#[test]
fn contact_details_are_found() {
    use ContactKind::{Contact, Email, Phone, Wallet};
    for (text, kind) in [
        ("email me at leo@example.com when it ships", Email),
        ("me avisa no leo.silva+bot@empresa.com.br", Email),
        ("call me on +55 11 91234-5678 about it", Phone),
        ("my number (11) 91234-5678 for updates", Phone),
        ("555-123-4567 is my cell", Phone),
        (
            "track 0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5 for me",
            Wallet,
        ),
        (
            "watch bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq please",
            Wallet,
        ),
        ("watch 1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa please", Wallet),
        // Nine digits: a phone only because it is called one.
        ("my phone is 91234 5678", Phone),
        ("zap 98765-4321 when it ships", Phone),
        ("tel: 987654321", Phone),
        // Regressions: forms that were not caught.
        ("email leo at gmail dot com", Email),
        ("leo arroba gmail ponto com", Email),
        ("write to leo[at]gmail.com", Email),
        ("leo (at) gmail (dot) com", Email),
        ("fullwidth leo＠gmail.com", Email),
        ("call +５５ １１ ９８７６５-４３２１", Phone),
        ("contact me on telegram @leomoreira", Contact),
        ("add me on discord leo#1234", Contact),
    ] {
        assert_eq!(contact_in(text), Some(kind), "{text}");
    }
}

#[test]
fn ordinary_suggestions_carry_no_contact() {
    for text in [
        "notify me when BTC goes above 100000",
        "show the date like 2026-09-25 in answers",
        "support v4 positions on Base",
        "avisar quando alguém me marcar",
        "a /remind command, like @everyone uses",
        // Regressions: a date and time is not a phone number.
        "remind me at 2026-09-25 10:00",
        "remind me at 2026-09-25T10:00:00 to call",
        "look at coinbase.com prices",
        "a counter like 98765-4321 in the footer",
        "fix issue #1234",
    ] {
        assert_eq!(contact_in(text), None, "{text}");
    }
}

#[tokio::test]
async fn a_suggestion_with_an_email_is_refused_before_the_store() {
    let store = Arc::default();
    let result = submit(&store, "email me at leo@example.com", Language::Unknown).await;
    assert_eq!(result, SubmitResult::ContainsContact(ContactKind::Email));
    assert!(store.submitted.get().is_empty());
}

// --- the other refusals -----------------------------------------------------

#[tokio::test]
async fn empty_and_too_long_never_reach_the_store() {
    let store = Arc::default();
    let blank = submit(&store, "   ", Language::Unknown).await;
    assert_eq!(blank, SubmitResult::Empty);
    let too_long = "x".repeat(MAX_TEXT_CHARS + 1);
    let refused = submit(&store, &too_long, Language::Unknown).await;
    assert_eq!(refused, SubmitResult::TooLong);
    assert!(store.submitted.get().is_empty());

    let longest = "x".repeat(MAX_TEXT_CHARS);
    assert!(
        submit(&store, &longest, Language::Unknown)
            .await
            .is_stored()
    );
    assert_eq!(store.submitted.get().len(), 1);
}

#[tokio::test]
async fn the_store_verdict_is_the_outcome() {
    let request_id = Some(12);
    for (verdict, expected) in [
        (StoreVerdict::Stored, SubmitResult::Recorded { request_id }),
        (
            StoreVerdict::Duplicate,
            SubmitResult::AlreadyRecorded { request_id },
        ),
        (StoreVerdict::Limited, SubmitResult::Limited),
        (StoreVerdict::OptedOut, SubmitResult::OptedOut),
    ] {
        let store = Arc::new(FakeFeatureRequestStore::answering(verdict));
        let result = submit(&store, "dark mode", Language::Unknown).await;
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn the_store_is_handed_the_clock_the_limit_and_clean_text() {
    let store = Arc::default();
    submit(&store, "  dark\n mode  ", Language::Portuguese).await;

    let (suggestion, at, limit) = store.submitted.get().remove(0);
    assert_eq!(
        (suggestion.text.as_str(), at, limit),
        ("dark mode", now(), 5)
    );
    assert_eq!(suggestion.display_name, "Leo");
    assert_eq!(suggestion.normalized_hash, normalized_hash("Dark mode!"));
}

// --- recognising a resubmission ---------------------------------------------

#[test]
fn resubmissions_hash_alike() {
    let hash = normalized_hash("Dark mode, please!");
    assert_eq!(hash, normalized_hash("dark   mode please"));
    assert_ne!(normalized_hash("dark mode"), normalized_hash("light mode"));
}

#[test]
fn the_language_is_the_texts_own_else_the_callers() {
    let portuguese = "seria ótimo ter um modo escuro nas respostas";
    assert_eq!(language_code(portuguese, Language::English), Some("pt"));
    assert_eq!(language_code("dark mode", Language::Portuguese), Some("pt"));
    assert_eq!(language_code("dark mode", Language::Unknown), None);
}
