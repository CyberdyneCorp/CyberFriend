//! Request URLs, which carry provider API keys, stay out of the logs.
//!
//! Production logs of the Python release once held `POST https://arbitrum-mainnet.infura.io/v3/<key>`
//! on every chain read.
use cyberfriend_server::logging::{self, QUIET_TARGETS, redact_urls};
use tracing::Level;

use crate::support::Logged;

const KEY: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn http_client_request_lines_are_not_logged_at_info() {
    for level in [Level::INFO, Level::DEBUG, Level::TRACE] {
        let filter = logging::filter(level);
        for target in QUIET_TARGETS {
            let connect = format!("{target}::connect");
            for target in [target, &connect] {
                assert!(!filter.would_enable(target, &Level::INFO), "{target}");
                assert!(filter.would_enable(target, &Level::WARN), "{target}");
            }
        }
        // It logs messages whole, and some hold one person's own data.
        assert!(!filter.would_enable("rmcp::service", &Level::TRACE));
        assert!(filter.would_enable("cyberfriend_adapters", &Level::INFO));
    }
    // A quieter process stays quiet.
    assert!(!logging::filter(Level::ERROR).would_enable("reqwest", &Level::WARN));
}

#[test]
fn an_infura_request_line_never_reaches_the_log() {
    let (logged, _guard) = Logged::start(Level::INFO);
    let line = format!("HTTP Request: POST https://base-mainnet.infura.io/v3/{KEY} \"200 OK\"");
    tracing::info!(target: "reqwest", "{line}");
    assert_eq!(logged.text(), "");

    // From our own code, or in an error, the line stays and the key does not.
    tracing::info!("{line}");
    tracing::warn!(target: "hyper_util", error = line, "failed");
    let text = logged.text();
    assert!(!text.contains(KEY), "{text}");
    assert_eq!(logged.lines().len(), 2);
}

/// `reqwest` writes the URL into its errors, which `httpx` did not.
#[tokio::test]
async fn an_http_error_does_not_carry_the_key_into_the_log() {
    let url = format!("http://127.0.0.1:9/v3/{KEY}?api_key=short");
    let error = reqwest::get(&url).await.unwrap_err();
    assert!(error.to_string().contains(KEY));

    let (logged, _guard) = Logged::start(Level::INFO);
    tracing::warn!(%error, "chain.rpc_failed");
    tracing::warn!(?error, "chain.rpc_failed");
    let failure: &(dyn std::error::Error + 'static) = &error;
    tracing::warn!(error = failure, "chain.rpc_failed");
    let text = logged.text();
    assert_eq!(logged.lines().len(), 3);
    assert!(!text.contains(KEY) && !text.contains("short"), "{text}");
    assert!(text.contains("http://127.0.0.1:9/v3/[redacted]"), "{text}");
}

#[test]
fn urls_lose_what_can_hold_a_secret_and_nothing_else() {
    let cases = [
        ("no url here: a/b?c=d", "no url here: a/b?c=d"),
        ("https://api.test/v1/models", "https://api.test/v1/models"),
        (
            "https://api.test/v1?key=k&x=1#f, then",
            "https://api.test/v1?[redacted] then",
        ),
        (
            "https://cdn.discordapp.com/attachments/1234567890123456789/98/a.ogg?ex=1&hm=2",
            "https://cdn.discordapp.com/attachments/1234567890123456789/98/a.ogg?[redacted]",
        ),
        (
            "postgresql+asyncpg://chat:s3cret@db.internal:5432/chat",
            "postgresql+asyncpg://[redacted]@db.internal:5432/chat",
        ),
        (
            "for url (https://eth.test/v2/abcdefghijABCDEFGHIJ_-)",
            "for url (https://eth.test/v2/[redacted])",
        ),
        (
            "https://a.test/x https://b.test/?q",
            "https://a.test/x https://b.test/?[redacted]",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(redact_urls(text), expected);
    }
}

#[test]
fn a_line_is_one_json_object_with_the_events_fields() {
    let (logged, _guard) = Logged::start(Level::INFO);
    let names = vec!["a"];
    tracing::warn!(
        status = 401,
        ratio = 0.5,
        on = true,
        who = "x\ny",
        ?names,
        "admin.refused"
    );
    tracing::debug!("not.shown");
    let lines = logged.lines();
    assert_eq!(lines.len(), 1);
    let mut line = lines[0].as_object().unwrap().clone();
    let timestamp = line.remove("timestamp").unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(timestamp.as_str().unwrap()).is_ok());
    let expected = serde_json::json!({
        "status": 401, "ratio": 0.5, "on": true, "who": "x\ny", "names": "[\"a\"]",
        "event": "admin.refused", "level": "warning",
    });
    assert_eq!(serde_json::Value::Object(line), expected);
}
