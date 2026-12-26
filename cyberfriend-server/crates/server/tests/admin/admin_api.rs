//! The console API: what it refuses, and what it refuses to say.
//!
//! The refusals are the product here. A request that names a different operator, a revoked
//! credential, a request for message content, and any response carrying a secret are each tested
//! directly rather than inferred from a handler's shape.
use axum::{Router, http::Method};
use cyberfriend_core::{
    admin::{audit::ChangeKind, auth::OperatorTokens},
    app::{
        optout::OptOutRegistry,
        tokens::{TokenDirectory, TokenStore},
    },
    domain::identity::PersonRef,
    testing::configuration_store::stored,
};
use cyberfriend_server::admin::{
    handlers::queries::{ChannelEvidence, OptOutEntry, StatusSnapshot},
    server::NO_CORPUS,
};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{
    browser::{Answer, Browser},
    console::{Setup, TestConsole, at, by_key, operator},
};

/// Values that must never appear in a response, as the literal text a leak would contain.
const SECRETS: [(&str, &str); 3] = [
    ("discord", "zzz-discord-bot-token-zzz"),
    ("model", "sk-live-model-key-zzz"),
    (
        "database",
        "postgresql+asyncpg://user:hunter2@db/chatmemory",
    ),
];
const MODEL_KEY: &str = SECRETS[1].1;
const SECRET_SETTINGS: [&str; 3] = ["discord_token", "llm_api_key", "database_url"];

fn somebody() -> PersonRef {
    PersonRef::new("discord", 42)
}

fn opt_out() -> Value {
    json!({"platform": "discord", "platform_user_id": 42})
}

/// Whether the refusals say anything of `value`.
fn refusals_name(console: &TestConsole, value: &str) -> bool {
    let refusals = console.store.stored.refusals.lock();
    assert!(!refusals.is_empty(), "the refusal itself must be recorded");
    refusals.iter().any(|(key, operator, reason)| {
        [key, operator, reason]
            .into_iter()
            .any(|part| part.contains(value))
    })
}

// --- authentication ----------------------------------------------------

#[tokio::test]
async fn a_request_with_a_credential_acts_as_that_operator() {
    let console = TestConsole::new().await;
    console.post("/api/optouts", &opt_out()).send().await;
    let recorded = console.recorded().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].operator, "ana");
}

/// A refusal that distinguishes them is an oracle for who holds a token.
#[tokio::test]
async fn every_bad_credential_is_refused_identically() {
    let console = TestConsole::new().await;
    let ben = operator("ben");
    let revoked = console.tokens.issue(&ben, "old").await.unwrap();
    console.tokens.revoke(&ben).await.unwrap();
    let revoked = format!("Bearer {}", revoked.token);
    let cases = [
        ("missing", None),
        ("malformed", Some("Bearer")),
        ("wrong scheme", Some("Basic abc")),
        ("unknown", Some("Bearer cfa_not-a-real-credential")),
        ("revoked", Some(revoked.as_str())),
    ];
    for (case, header) in cases {
        let mut call = console.client.get("/api/settings");
        if let Some(header) = header {
            call = call.header(("Authorization", header));
        }
        let answer = call.send().await;
        assert_eq!(answer.status, 401, "{case}");
        assert_eq!(answer.text, r#"{"error":"unauthorized"}"#, "{case}");
    }
}

/// The console below `/console`, as a deployment may mount it.
fn behind_a_prefix(console: &TestConsole) -> Browser {
    let app = console.client.app.clone();
    Browser::new(Router::new().nest_service("/console", app))
}

/// Mounting the console under a prefix must not open the whole API: the guard has to see the path
/// the routes see.
#[tokio::test]
async fn every_api_route_is_refused_when_the_console_sits_behind_a_prefix() {
    let console = TestConsole::new().await;
    let behind = behind_a_prefix(&console);
    for path in [
        "settings",
        "audit",
        "tokens",
        "status",
        "federation/servers",
    ] {
        let answer = behind.get(&format!("/console/api/{path}")).send().await;
        assert_eq!(answer.status, 401, "{path}");
        assert_eq!(answer.text, r#"{"error":"unauthorized"}"#, "{path}");
    }
    assert!(console.probe.calls.lock().is_empty());
}

#[tokio::test]
async fn a_credential_is_still_honoured_behind_a_prefix() {
    let console = TestConsole::new().await;
    let behind = behind_a_prefix(&console);
    let call = behind.get("/console/api/settings");
    let answer = call.bearer(&console.credential).send().await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn a_revoked_operator_stops_working_and_others_do_not() {
    let console = TestConsole::new().await;
    let ben = operator("ben");
    let issued = console.tokens.issue(&ben, "laptop").await.unwrap();
    console.tokens.revoke(&ben).await.unwrap();
    let as_ben = console.client.get("/api/settings").bearer(&issued.token);
    assert_eq!(as_ben.send().await.status, 401);
    assert_eq!(console.get("/api/settings").send().await.status, 200);
}

/// Only the credential decides. An asserted identity is not a fact.
#[tokio::test]
async fn a_request_cannot_name_the_operator_it_acts_as() {
    let mut in_body = opt_out();
    in_body["operator"] = json!("ben");
    let cases = [
        ("body", "/api/optouts", in_body),
        ("query", "/api/optouts?operator=ben", opt_out()),
    ];
    for (case, path, body) in cases {
        let console = TestConsole::new().await;
        assert_eq!(console.post(path, &body).send().await.status, 200, "{case}");
        let operators: Vec<_> = console.recorded().await;
        let operators: Vec<_> = operators.iter().map(|e| e.operator.as_str()).collect();
        assert_eq!(operators, ["ana"], "{case}");
    }
}

#[tokio::test]
async fn a_second_authorization_header_is_refused_rather_than_resolved() {
    let console = TestConsole::new().await;
    let ben = console
        .tokens
        .issue(&operator("ben"), "laptop")
        .await
        .unwrap();
    let both = console.get("/api/settings").bearer(&ben.token);
    assert_eq!(both.send().await.status, 401);
}

/// A probe holds no credential, and the interface is code, not configuration.
#[tokio::test]
async fn health_and_the_console_bundle_stay_open() {
    let console = TestConsole::new().await;
    for path in ["/health", "/ready", "/"] {
        assert_eq!(console.client.get(path).send().await.status, 200, "{path}");
    }
}

// --- the corpus is not reachable ---------------------------------------

#[tokio::test]
async fn no_endpoint_returns_corpus_content() {
    let console = TestConsole::new().await;
    let paths = [
        "/api/messages",
        "/api/messages/1",
        "/api/windows",
        "/api/documents",
        "/api/asks",
        "/api/search?q=secret",
    ];
    for path in paths {
        let answer = console.get(path).send().await;
        assert_eq!(answer.both(), (404, json!({"error": NO_CORPUS})), "{path}");
    }
}

/// What answers first is the credential, not the path: otherwise an anonymous caller could list
/// which console paths exist.
#[tokio::test]
async fn an_unauthenticated_content_request_is_refused_as_unauthenticated() {
    let console = TestConsole::new().await;
    assert_eq!(console.client.get("/api/messages").send().await.status, 401);
}

#[tokio::test]
async fn the_status_screen_reports_counts_and_no_content() {
    let console = TestConsole::new().await;
    let body = console.get("/api/status").send().await.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["embedding_backlog"], 7);
    // Every key there is: nothing of a message is among them.
    let counts = json!({
        "messages": 1200,
        "windows": 140,
        "newest_message_at": "2026-01-01T00:00:00+00:00",
        "channels_with_cursor": 2,
        "channels_backfilled": 1,
        "channels_pending_rebuild": 0,
    });
    assert_eq!(body["ingestion"], counts);
}

/// Zero and "I could not ask" are different answers to "is it ingesting".
#[tokio::test]
async fn a_database_that_cannot_be_read_is_reported_rather_than_zeroed() {
    let setup = Setup {
        status: StatusSnapshot::default(),
        ..Setup::default()
    };
    let console = setup.build().await;
    let body = console.get("/api/status").send().await.json();
    assert_eq!(body["status"], "unavailable");
    assert_eq!(body["ingestion"], Value::Null);
    assert_eq!(body["embedding_backlog"], Value::Null);
    assert_eq!(console.client.get("/ready").send().await.status, 503);
}

// --- secrets -----------------------------------------------------------

#[tokio::test]
async fn setting_a_secret_is_refused() {
    for key in SECRET_SETTINGS {
        let console = TestConsole::new().await;
        let body = json!({"value": SECRETS[0].1});
        let answer = console
            .put(&format!("/api/settings/{key}"), &body)
            .send()
            .await;
        assert_eq!(answer.status, 400, "{key}");
        assert!(answer.error().contains("credential"), "{key}");
        assert_eq!(console.stored(key), None);
    }
}

/// The refusal is recorded; the value it refused is not. A record that kept the rejected text would
/// turn pasting a credential into the wrong box into a stored secret.
#[tokio::test]
async fn a_refused_secret_never_reaches_the_record() {
    for key in SECRET_SETTINGS {
        let console = TestConsole::new().await;
        let body = json!({"value": MODEL_KEY});
        console
            .put(&format!("/api/settings/{key}"), &body)
            .send()
            .await;
        assert!(!refusals_name(&console, MODEL_KEY), "{key}");
    }
}

#[tokio::test]
async fn no_response_anywhere_carries_a_secret() {
    let setup = Setup {
        // A row somebody inserted around the console. It must not be resolved or displayed.
        rows: vec![stored("discord_token", SECRETS[0].1)],
        ..Setup::default()
    };
    let console = setup.build().await;
    let paths = [
        "/api/status",
        "/api/settings",
        "/api/federation/servers",
        "/api/federation/allowlist",
        "/api/channels",
        "/api/optouts",
        "/api/tokens",
        "/api/audit",
    ];
    for path in paths {
        let body = console.get(path).send().await.text;
        for (name, secret) in SECRETS {
            // Masked is still exposed: a prefix says which credential a leaked one is, and confirms
            // a guess.
            assert!(
                !body.contains(&secret[..8]),
                "{path} leaked the {name} credential"
            );
        }
    }
}

// --- settings ----------------------------------------------------------

async fn with_a_stored_confidence() -> TestConsole {
    let setup = Setup {
        rows: vec![stored("ask_min_confidence", "0.8")],
        ..Setup::default()
    };
    setup.build().await
}

/// db, env, default: the three words the interface was written against.
#[tokio::test]
async fn provenance_uses_the_vocabulary_the_contract_names() {
    let console = with_a_stored_confidence().await;
    for (key, view) in console.settings().await {
        let source = view["source"].as_str().unwrap();
        assert!(
            ["db", "env", "default"].contains(&source),
            "{key}: {source}"
        );
    }
}

#[tokio::test]
async fn settings_report_where_each_value_came_from() {
    let console = with_a_stored_confidence().await;
    let views = console.settings().await;
    assert_eq!(views["ask_min_confidence"]["source"], "db");
    assert_eq!(views["ask_min_confidence"]["updated_by"], "ana");
    // Set in the environment of this deployment, so not a default.
    assert_eq!(views["indexed_channel_ids"]["source"], "env");
    // Nobody said anything about this one.
    assert_eq!(views["window_max_messages"]["source"], "default");
}

async fn put_setting(console: &TestConsole, key: &str, value: &str) -> Answer {
    let body = json!({"value": value});
    console
        .put(&format!("/api/settings/{key}"), &body)
        .send()
        .await
}

#[tokio::test]
async fn a_setting_changed_through_the_api_takes_effect_immediately() {
    let console = TestConsole::new().await;
    let answer = put_setting(&console, "ask_min_confidence", "0.9").await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.json()["value"], 0.9);
    assert_eq!(answer.json()["source"], "db");
    let puts = console.store.stored.puts.get();
    assert_eq!(
        puts,
        [("ask_min_confidence".into(), "0.9".into(), "ana".into())]
    );
}

#[tokio::test]
async fn a_malformed_value_is_refused_while_the_operator_is_watching() {
    let console = TestConsole::new().await;
    let answer = put_setting(&console, "ask_min_confidence", "2.0").await;
    assert_eq!(answer.status, 400);
    assert!(
        answer.error().contains("between 0 and 1"),
        "{}",
        answer.text
    );
    assert!(!console.store.stored.refusals.lock().is_empty());
}

/// The box is an ordinary setting, so the secret path never sees this. The parser refuses it, and a
/// parser that quoted its input would put the credential in the answer and in a record that is
/// append-only.
#[tokio::test]
async fn a_credential_pasted_into_a_settings_box_is_not_echoed() {
    let keys = [
        "ask_min_confidence",
        "web_timeout_seconds",
        "window_max_messages",
        "ask_extraction_enabled",
        "federation_max_tools_per_run",
    ];
    for key in keys {
        let console = TestConsole::new().await;
        let answer = put_setting(&console, key, MODEL_KEY).await;
        assert_eq!(answer.status, 400, "{key}");
        assert!(!answer.text.contains(MODEL_KEY), "{key}");
        assert!(!refusals_name(&console, MODEL_KEY), "{key}");
        assert_eq!(console.stored(key), None, "{key}");
    }
}

#[tokio::test]
async fn an_unknown_setting_is_refused() {
    let console = TestConsole::new().await;
    let answer = put_setting(&console, "enable_everything", "yes").await;
    assert_eq!(answer.status, 400);
    assert!(answer.error().contains("not a setting"), "{}", answer.text);
}

/// A raw PUT would otherwise enable a mutating tool with no probe, no confirmation and no escalation
/// recorded.
#[tokio::test]
async fn a_validated_setting_cannot_be_written_around_its_endpoint() {
    let keys = [
        "federation_tool_allowlist",
        "federation_servers",
        "indexed_channel_ids",
    ];
    for key in keys {
        let console = TestConsole::new().await;
        let answer = put_setting(&console, key, "issues:delete_everything:enable-mutation").await;
        assert_eq!(answer.status, 400, "{key}");
        assert!(answer.error().contains("/api/"), "{key}");
        assert_eq!(console.stored(key), None, "{key}");
        assert_eq!(console.kinds(ChangeKind::Refused).await, [key]);
    }
}

#[tokio::test]
async fn a_validated_setting_is_marked_not_editable_in_the_listing() {
    let console = TestConsole::new().await;
    let views = console.settings().await;
    let allowlist = &views["federation_tool_allowlist"];
    assert_eq!(allowlist["editable"], false);
    assert_eq!(allowlist["managed_by"], "/api/federation/allowlist");
    assert_eq!(views["ask_min_confidence"]["editable"], true);
}

// --- channels ----------------------------------------------------------

#[tokio::test]
async fn a_channel_the_corpus_shows_no_sign_of_is_reported_not_hidden() {
    let console = TestConsole::new().await;
    let answer = console
        .post("/api/channels", &json!({"id": 900}))
        .send()
        .await;
    assert_eq!(answer.status, 200);
    let channel = &answer.json()["channel"];
    assert_eq!(channel["readable_by_bot"], false);
    let evidence = channel["evidence"].as_str().unwrap();
    assert!(
        !evidence.is_empty(),
        "an operator must be told what is not known"
    );
    assert_eq!(scope(&console), ["100", "200", "900"]);
}

#[tokio::test]
async fn a_channel_with_stored_messages_reads_as_readable() {
    let setup = Setup {
        channels: vec![ChannelEvidence {
            channel_id: 100,
            name: "general".into(),
            is_indexed: true,
            messages: 42,
            last_message_at: Some(at()),
        }],
        ..Setup::default()
    };
    let console = setup.build().await;
    let rows = by_key(&console.get("/api/channels").send().await.json(), "id");
    assert_eq!(rows["100"]["readable_by_bot"], true);
    assert_eq!(rows["100"]["messages"], 42);
    assert_eq!(rows["100"]["indexed"], true);
    // In scope without a trace in the corpus: the case an operator forgot about.
    assert_eq!(rows["200"]["indexed"], true);
}

#[tokio::test]
async fn removing_a_channel_says_what_it_does_not_do() {
    let console = TestConsole::new().await;
    let answer = console.delete("/api/channels/100").send().await;
    assert_eq!(answer.status, 200);
    let detail = answer.json()["detail"].as_str().unwrap().to_owned();
    assert!(detail.contains("stay archived"), "{detail}");
    assert_eq!(scope(&console), ["200"]);
}

#[tokio::test]
async fn removing_a_channel_that_is_not_in_scope_is_a_404() {
    let console = TestConsole::new().await;
    assert_eq!(console.delete("/api/channels/999").send().await.status, 404);
}

/// The stored scope, sorted by its text.
fn scope(console: &TestConsole) -> Vec<String> {
    let stored = console.stored("indexed_channel_ids").unwrap();
    let mut ids: Vec<_> = stored.split_whitespace().map(str::to_owned).collect();
    ids.sort();
    ids
}

/// The console's copy is refreshed on a period. A `/unindex` in Discord lands in the store between
/// two refreshes, and an unrelated edit made from the stale copy would put the channel back in scope
/// without anybody who manages it agreeing.
#[tokio::test]
async fn adding_a_channel_does_not_restore_one_unindexed_from_discord_since() {
    let console = TestConsole::new().await;
    console.store.stored.hold_scope(&[100]);
    let answer = console
        .post("/api/channels", &json!({"id": 900}))
        .send()
        .await;
    assert_eq!(answer.status, 200);
    assert_eq!(scope(&console), ["100", "900"]);
}

#[tokio::test]
async fn removing_a_channel_does_not_drop_one_indexed_from_discord_since() {
    let console = TestConsole::new().await;
    console.store.stored.hold_scope(&[100, 200, 300]);
    let answer = console.delete("/api/channels/100").send().await;
    assert_eq!(answer.status, 200);
    assert_eq!(scope(&console), ["200", "300"]);
}

#[tokio::test]
async fn a_scope_edit_is_refused_when_stored_scope_cannot_be_read() {
    let console = TestConsole::new().await;
    console.store.stored.hold_scope(&[100]);
    console.store.stored.fail("database unavailable");
    let added = console
        .post("/api/channels", &json!({"id": 900}))
        .send()
        .await;
    let removed = console.delete("/api/channels/100").send().await;
    assert_eq!((added.status.as_u16(), removed.status.as_u16()), (503, 503));
    // Nothing written from a copy that could not be confirmed current.
    assert_eq!(scope(&console), ["100"]);
}

// --- opt-outs ----------------------------------------------------------

#[tokio::test]
async fn an_opt_out_purges_and_reports_counts_only() {
    let console = TestConsole::new().await;
    let body = console.post("/api/optouts", &opt_out()).send().await.json();
    let removed = json!({
        "windows": 2,
        "messages": 7,
        "asks": 1,
        "reactions": 3,
        "mentions": 4,
        "decisions": 0,
        "documents": 5,
        "total": 22,
        "traces_scheduled": 3,
    });
    assert_eq!(body["removed"], removed);
    assert_eq!(console.optouts.purged.get(), [somebody()]);
}

#[tokio::test]
async fn opting_back_in_says_that_nothing_comes_back() {
    let console = TestConsole::new().await;
    console
        .optouts
        .record_opt_out(&somebody(), "")
        .await
        .unwrap();
    let answer = console.delete("/api/optouts/discord/42").send().await;
    assert_eq!(answer.status, 200);
    let detail = answer.json()["detail"].as_str().unwrap().to_owned();
    assert!(detail.contains("Nothing purged comes back"), "{detail}");
    assert!(console.optouts.excluded.lock().is_empty());
}

#[tokio::test]
async fn the_opt_out_list_carries_who_and_when_and_nothing_else() {
    let setup = Setup {
        optouts: vec![OptOutEntry {
            person: Some(somebody()),
            person_id: 3,
            since: at(),
        }],
        ..Setup::default()
    };
    let rows = setup.build().await.get("/api/optouts").send().await.json();
    let expected = json!([{"person": "discord:42", "since": "2026-01-01T00:00:00+00:00"}]);
    assert_eq!(rows, expected);
}

// --- MCP tokens --------------------------------------------------------

/// An MCP credential reads everything one Discord account can see. A console that could mint one
/// would hand an operator with nothing but a `cfa_` token a route to private channels.
#[tokio::test]
async fn the_console_cannot_mint_a_corpus_credential() {
    let console = TestConsole::new().await;
    let mut body = opt_out();
    body["label"] = json!("laptop");
    let answer = console.post("/api/tokens", &body).send().await;
    assert_eq!(answer.both(), (404, json!({"error": NO_CORPUS})));
    assert!(!answer.text.contains("cfm_"));
    assert!(console.mcp_tokens.active_tokens().await.unwrap().is_empty());
    assert!(console.kinds(ChangeKind::Escalation).await.is_empty());
}

/// The service is given the reviewing half of the store. The type is the check: a handler that
/// reaches for `issue` does not compile, as long as that half has no such method.
#[tokio::test]
async fn the_console_is_handed_no_way_to_mint_one() {
    let console = TestConsole::new().await;
    let _: &Arc<dyn TokenDirectory> = &console.services.mcp_tokens;
    let source = include_str!("../../../core/src/app/tokens.rs");
    let (_, directory) = source.split_once("pub trait TokenDirectory").unwrap();
    let (directory, _) = directory.split_once("\n}").unwrap();
    let methods = directory.lines().filter_map(|line| {
        let (_, name) = line.split_once("fn ")?;
        name.split('(').next()
    });
    assert_eq!(methods.collect::<Vec<_>>(), ["revoke", "active_tokens"]);
}

/// Issued from the shell; the console reviews it and nothing more.
#[tokio::test]
async fn a_credential_issued_elsewhere_is_listed_without_its_secret() {
    let console = TestConsole::new().await;
    let issued = console
        .mcp_tokens
        .issue(&somebody(), "laptop")
        .await
        .unwrap();
    let listing = console.get("/api/tokens").send().await;
    assert!(!listing.text.contains(&issued.token));
    let rows = listing.json();
    let expected = json!([{
        "id": "discord:42",
        "person": "discord:42",
        "label": "laptop",
        "issued_at": rows[0]["issued_at"],
        "revoked_at": null,
    }]);
    assert_eq!(rows, expected);
}

#[tokio::test]
async fn a_listing_never_carries_a_stored_hash() {
    let console = TestConsole::new().await;
    let issued = console
        .mcp_tokens
        .issue(&somebody(), "laptop")
        .await
        .unwrap();
    let listing = console.get("/api/tokens").send().await.text;
    assert!(!listing.contains(&issued.token_hash[..12]));
}

#[tokio::test]
async fn revoking_a_credential_is_an_ordinary_change() {
    let console = TestConsole::new().await;
    console
        .mcp_tokens
        .issue(&somebody(), "laptop")
        .await
        .unwrap();
    let answer = console.delete("/api/tokens/discord:42").send().await;
    assert_eq!(answer.status, 200);
    let applied = console.kinds(ChangeKind::Applied).await;
    assert_eq!(applied, ["mcp_token:discord:42"]);
    assert!(console.mcp_tokens.active_tokens().await.unwrap().is_empty());
}

#[tokio::test]
async fn revoking_a_credential_nobody_holds_is_a_404() {
    let console = TestConsole::new().await;
    let answer = console.delete("/api/tokens/discord:42").send().await;
    assert_eq!(answer.status, 404);
}

// --- the change record -------------------------------------------------

#[tokio::test]
async fn the_audit_returns_refusals_beside_applied_changes() {
    let console = TestConsole::new().await;
    put_setting(&console, "federation_servers", "x=y").await;
    console.post("/api/optouts", &opt_out()).send().await;
    let entries = console.audit().await;
    let kinds: Vec<_> = entries.iter().map(|entry| &entry["kind"]).collect();
    assert_eq!(kinds, ["applied", "refused"]);
    for entry in entries {
        assert_eq!(entry["operator"], "ana");
        assert!(!entry["at"].as_str().unwrap().is_empty());
    }
}

/// Append-only as a shape, not as a rule somebody remembers.
#[tokio::test]
async fn the_audit_has_no_route_that_alters_it() {
    let console = TestConsole::new().await;
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        let call = console.client.call(method.clone(), "/api/audit");
        let answer = call.bearer(&console.credential).send().await;
        assert_eq!(answer.status, 404, "{method}");
    }
}

#[tokio::test]
async fn the_audit_limit_is_bounded() {
    let console = TestConsole::new().await;
    for id in 0..5 {
        let body = json!({"platform": "discord", "platform_user_id": id});
        console.post("/api/optouts", &body).send().await;
    }
    let entries = console.get("/api/audit?limit=2").send().await.json();
    assert_eq!(entries.as_array().unwrap().len(), 2);
}
