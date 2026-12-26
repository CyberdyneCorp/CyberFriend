//! A person's CyberWealth connected-app key: never shown back, never archived, sealed at rest.
use chrono::{TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    personal_keys::{channel_warning, connect_reply},
    source::{is_ingestable, to_message},
};
use cyberfriend_core::{
    app::{
        language::Language::{self, English, Portuguese},
        personal_keys::{CYBERWEALTH, ConnectOutcome, ConnectResult},
    },
    ports::privacy::HeldKey,
};
use cyberfriend_postgres::personal_keys_postgres::secrets_cipher;

use crate::support::said;

const KEY: &str = "cwk_live_ABCDEFGHJK_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
/// The key's secret but for its last four characters.
const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4";

fn connected() -> ConnectOutcome {
    let held = HeldKey {
        service: CYBERWEALTH.to_owned(),
        last4: "_Zq9".to_owned(),
        connected_at: Utc.with_ymd_and_hms(2026, 9, 26, 12, 0, 0).unwrap(),
    };
    ConnectOutcome {
        result: ConnectResult::Connected,
        held: Some(held),
    }
}

fn not_stored(result: ConnectResult) -> ConnectOutcome {
    ConnectOutcome { result, held: None }
}

// --- the replies -----------------------------------------------------------------

#[test]
fn no_reply_repeats_the_key() {
    let outcomes = [
        Some(connected()),
        Some(not_stored(ConnectResult::NotDirect)),
        Some(not_stored(ConnectResult::Malformed)),
        Some(not_stored(ConnectResult::Refused)),
        None,
    ];
    for language in [English, Portuguese, Language::Unknown] {
        for outcome in &outcomes {
            let reply = connect_reply(outcome.as_ref(), language);
            assert!(!reply.is_empty());
            assert!(!reply.contains(SECRET), "{outcome:?} in {language:?}");
        }
    }
}

#[test]
fn the_connected_reply_names_the_last_four_characters() {
    assert!(connect_reply(Some(&connected()), Portuguese).contains("`_Zq9`"));
}

#[test]
fn the_channel_warning_says_to_revoke() {
    assert!(channel_warning("#general", English).contains("revoke"));
    assert!(channel_warning("#general", Portuguese).contains("revogue"));
}

// --- the secrets key --------------------------------------------------------------

fn secrets_key() -> String {
    format!("{}=", "A".repeat(43))
}

#[test]
fn the_secrets_key_is_32_bytes_of_base64() {
    let cipher = secrets_cipher(&secrets_key()).unwrap();
    let context = "person_secret:1:cyberwealth";
    let sealed = cipher.seal(KEY, context);
    assert!(!sealed.windows(KEY.len()).any(|part| part == KEY.as_bytes()));
    assert_eq!(cipher.open(&sealed, context).unwrap(), KEY);
}

/// The kind is bound as associated data, like the person id.
#[test]
fn a_key_sealed_under_one_kind_does_not_open_under_another() {
    let cipher = secrets_cipher(&secrets_key()).unwrap();
    let sealed = cipher.seal(KEY, "person_secret:7:cyberwealth");
    assert_eq!(
        cipher.open(&sealed, "person_secret:7:cyberwealth").unwrap(),
        KEY
    );
    for context in [
        "person_secret:7:another-service",
        "person_secret:8:cyberwealth",
    ] {
        assert!(cipher.open(&sealed, context).is_err(), "{context}");
    }
}

#[test]
fn an_unusable_secrets_key_is_refused() {
    for raw in ["", "not base64!!", "QUJD"] {
        assert!(secrets_cipher(raw).is_err(), "{raw:?}");
    }
}

// --- the archive ---------------------------------------------------------------

#[test]
fn a_channel_message_carrying_a_key_is_never_archived() {
    for content in [
        format!("here is my key {KEY}"),
        "try cwk_live_ABC".to_owned(),
    ] {
        let raw = said(1, &content);
        assert!(!is_ingestable(&raw), "{content}");
        assert!(to_message(&raw).is_none(), "{content}");
    }
}

#[test]
fn an_ordinary_channel_message_is_archived() {
    let raw = said(1, "the release is on friday");
    assert!(is_ingestable(&raw));
    assert!(to_message(&raw).is_some());
}
