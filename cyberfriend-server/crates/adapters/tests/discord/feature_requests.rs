//! What a person reads after a suggestion, and the list of theirs.
use chrono::{TimeZone as _, Utc};
use cyberfriend_adapters::discord::suggestions::{submitted_message, suggestion_listing};
use cyberfriend_core::{
    app::{
        feature_requests::{ContactKind, SubmitResult},
        language::Language::{English, Portuguese},
    },
    ports::feature_requests::{FeatureRequest, RequestStatus},
};

fn says(result: SubmitResult) -> (String, String) {
    let reply = |language| submitted_message(&result, language, 5);
    (reply(English), reply(Portuguese))
}

#[test]
fn the_refusal_says_why() {
    let cases = [
        (
            ContactKind::Email,
            "an email address",
            "um endereço de e-mail",
        ),
        (
            ContactKind::Phone,
            "a phone number",
            "um número de telefone",
        ),
        (
            ContactKind::Wallet,
            "a wallet address",
            "um endereço de carteira",
        ),
    ];
    for (kind, in_english, in_portuguese) in cases {
        let (english, portuguese) = says(SubmitResult::ContainsContact(kind));
        assert!(
            english.contains(in_english) && english.contains("without it"),
            "{english}"
        );
        assert!(portuguese.contains(in_portuguese), "{portuguese}");
    }
}

#[test]
fn the_acknowledgement_gives_the_number_and_says_who_sees_it() {
    let (english, portuguese) = says(SubmitResult::Recorded {
        request_id: Some(12),
    });
    for part in [
        "#12",
        "The team will see your text and your Discord name",
        "status changes",
    ] {
        assert!(english.contains(part), "{english}");
    }
    for part in ["#12", "A equipe vai ver o seu texto"] {
        assert!(portuguese.contains(part), "{portuguese}");
    }
}

#[test]
fn a_resubmission_gives_the_existing_number() {
    let (english, portuguese) = says(SubmitResult::AlreadyRecorded {
        request_id: Some(12),
    });
    assert!(english.contains("#12"));
    assert!(portuguese.contains("já sugeriu"));
}

#[test]
fn the_limit_reply_names_the_limit() {
    let (english, _) = says(SubmitResult::Limited);
    assert!(english.contains("5 suggestions in the last 24 hours"));
    assert!(english.contains("Nothing was recorded"));
}

#[test]
fn the_listing_shows_numbers_and_statuses_in_the_callers_language() {
    let request = |id, text: &str, status| FeatureRequest {
        id,
        text: text.to_owned(),
        status,
        created_at: Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).unwrap(),
        notify_on_change: false,
    };
    let long = "y".repeat(300);
    let requests = [
        request(3, "dark mode", RequestStatus::Planned),
        request(1, &long, RequestStatus::New),
    ];
    let english = suggestion_listing(&requests, English);
    assert!(english.contains("**#3** - planned - dark mode"));
    assert!(!english.contains(&long), "a long suggestion is clipped");
    let portuguese = suggestion_listing(&requests, Portuguese);
    assert!(portuguese.contains("**#3** - planejada - dark mode"));
    assert!(suggestion_listing(&[], English).contains("`/suggest`"));
}
