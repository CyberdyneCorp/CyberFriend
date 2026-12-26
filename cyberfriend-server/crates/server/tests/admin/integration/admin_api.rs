//! What the API changes and shows, over the real schema, its triggers and a corpus with rows in it.
use cyberfriend_core::{
    app::{
        feature_requests::{FeatureRequestService, SubmitResult},
        language::Language,
        tokens::{generate_token, hash_token},
    },
    domain::identity::PersonRef,
    ports::feature_requests::{SourceKind, SuggestionSource},
};
use cyberfriend_postgres::{
    admin_postgres::withdraw_console_access, feature_requests_postgres::PostgresFeatureRequestStore,
};
use serde_json::{Value, json};

use super::{Console, credential};
use crate::console::{by_key, operator};

/// Text that exists only inside a message. If it comes back, the console has become a way to read
/// private channels.
const PRIVATE: &str = "the-renewal-number-is-four-hundred-thousand";
const CONFIDENCE: &str = "/api/settings/ask_min_confidence";
const RECORD: &str = "SELECT concat_ws(' ', operator, setting, kind, before_value, after_value, \
                      reason) FROM config_audit ORDER BY id";

impl Console {
    async fn seed_message(&self) {
        let person = self
            .database
            .person(&PersonRef::new("discord", 42), "ana")
            .await;
        self.database
            .run(format!(
                "INSERT INTO channel (id, platform, name, is_indexed)
                 VALUES (100, 'discord', 'general', TRUE);
                 INSERT INTO message (id, channel_id, author_person_id, content, created_at)
                 VALUES (9001, 100, {person}, '{PRIVATE}', now())"
            ))
            .await;
    }

    async fn set_confidence(&self, value: &str) {
        let call = self.browser.put(CONFIDENCE).bearer(&self.ana);
        let answer = call.json(&json!({"value": value})).send().await;
        assert_eq!(answer.status, 200, "{}", answer.text);
    }
}

fn person_42() -> Value {
    json!({"platform": "discord", "platform_user_id": 42})
}

// --- the corpus is not reachable ---------------------------------------

#[tokio::test]
async fn no_endpoint_returns_a_word_of_a_message() {
    let console = Console::new().await;
    console.seed_message().await;
    for path in [
        "/api/status",
        "/api/settings",
        "/api/channels",
        "/api/optouts",
        "/api/tokens",
        "/api/audit",
        "/api/feature-requests",
        "/api/messages",
        "/api/messages/9001",
    ] {
        let answer = console.get(path).send().await;
        assert!(!answer.text.contains(PRIVATE), "{path}");
    }
}

#[tokio::test]
async fn the_status_screen_counts_what_it_will_not_quote() {
    let console = Console::new().await;
    console.seed_message().await;
    let body = console.read("/api/status").await;
    assert_eq!(body["database_reachable"], true);
    assert_eq!(body["ingestion"]["messages"], 1);
    assert!(body["ingestion"]["newest_message_at"].is_string());
    assert_eq!(body["embedding_backlog"], 0);
}

#[tokio::test]
async fn a_channel_with_messages_reads_as_readable() {
    let console = Console::new().await;
    console.seed_message().await;
    let rows = by_key(&console.read("/api/channels").await, "id");
    assert_eq!(rows["100"]["readable_by_bot"], true);
    assert_eq!(rows["100"]["name"], "general");
    assert_eq!(rows["100"]["messages"], 1);
    // In scope from the environment, but nothing has ever been read from it.
    assert_eq!(rows["200"]["readable_by_bot"], false);
    assert_ne!(rows["200"]["evidence"], "");
}

// --- the change record -------------------------------------------------

#[tokio::test]
async fn a_change_made_through_the_api_lands_in_the_audit_with_both_values() {
    let console = Console::new().await;
    console.set_confidence("0.7").await;
    console.set_confidence("0.9").await;
    let latest = &console.audit().await[0];
    assert_eq!(latest["operator"], "ana");
    assert_eq!(latest["setting"], "ask_min_confidence");
    assert_eq!(latest["before"], "0.7");
    assert_eq!(latest["after"], "0.9");
    assert_eq!(latest["kind"], "applied");
}

#[tokio::test]
async fn a_stored_setting_reports_the_operator_who_wrote_it() {
    let console = Console::new().await;
    console.set_confidence("0.9").await;
    console.process.services.configuration.refresh().await;
    let views = by_key(&console.read("/api/settings").await, "key");
    let view = &views["ask_min_confidence"];
    assert_eq!(view["source"], "db");
    assert_eq!(view["updated_by"], "ana");
    assert_eq!(view["value"], 0.9);
}

/// The likeliest bad value is a credential pasted into the wrong box.
#[tokio::test]
async fn a_refused_change_is_recorded_without_what_was_refused() {
    let console = Console::new().await;
    let call = console.browser.put("/api/settings/llm_api_key");
    let call = call
        .bearer(&console.ana)
        .json(&json!({"value": "sk-live-zzz"}));
    assert_eq!(call.send().await.status, 400);
    let entries = console.audit().await;
    assert!(entries.iter().any(|entry| entry["kind"] == "refused"));
    let record = console.database.values::<String>(RECORD).await.join("\n");
    assert!(!record.contains("sk-live-zzz"), "{record}");
}

/// Asked of the table and not only of the API: its trigger refuses DELETE, so a row that lands is a
/// row that stays.
#[tokio::test]
async fn a_credential_pasted_into_the_federation_screen_never_reaches_the_table() {
    let console = Console::new().await;
    let pasted = "ghp_REALTOKEN_abcdef123456";
    // A server that is not configured, so nothing is probed and no network is touched.
    let body = json!({"server": pasted, "tool": pasted, "read_only": true});
    let refusal = console
        .post("/api/federation/allowlist")
        .json(&body)
        .send()
        .await;
    let entries = console.audit().await;
    let record = console.database.values::<String>(RECORD).await.join("\n");
    assert!(!record.contains(pasted), "it is in the table forever");
    assert_eq!(refusal.status, 400);
    assert!(!refusal.text.contains(pasted));
    assert!(entries.iter().any(|entry| entry["kind"] == "refused"));
}

#[tokio::test]
async fn the_database_itself_refuses_to_rewrite_the_record() {
    let console = Console::new().await;
    console.set_confidence("0.7").await;
    for rewrite in [
        "UPDATE config_audit SET operator = 'nobody'",
        "DELETE FROM config_audit",
    ] {
        let outcome = sqlx::raw_sql(rewrite).execute(&*console.database).await;
        let error = outcome.unwrap_err().to_string();
        assert!(error.contains("append-only"), "{error}");
    }
}

// --- credentials -------------------------------------------------------

#[tokio::test]
async fn a_revoked_operator_stops_working_and_others_do_not() {
    let console = Console::new().await;
    let ben = credential(&console.database, "ben").await;
    let ana = operator("ana");
    withdraw_console_access(&console.database.pool(), &ana)
        .await
        .unwrap();
    assert_eq!(console.get("/api/settings").send().await.status, 401);
    let served = console
        .browser
        .get("/api/settings")
        .bearer(&ben)
        .send()
        .await;
    assert_eq!(served.status, 200);
}

/// A minted credential would read every channel the account it names can see: a route from the
/// configuration surface into private channels.
#[tokio::test]
async fn the_console_cannot_mint_a_corpus_credential() {
    let console = Console::new().await;
    let mut body = person_42();
    body["label"] = "laptop".into();
    let refused = console.post("/api/tokens").json(&body).send().await;
    assert_eq!(refused.status, 404);
    assert!(!refused.text.contains("cfm_"));
    assert_eq!(console.read("/api/tokens").await, json!([]));
    assert_eq!(console.database.count("mcp_token").await, 0);
    let record = console
        .database
        .count("config_audit WHERE setting LIKE 'mcp_token:%'");
    assert_eq!(record.await, 0);
}

/// What the console keeps: reviewing, and taking access away.
#[tokio::test]
async fn a_credential_issued_from_the_shell_is_listed_and_can_be_revoked() {
    let console = Console::new().await;
    let token = generate_token();
    let hash = hash_token(&token);
    let issued = format!(
        "INSERT INTO mcp_token (token_hash, platform, platform_user_id, label)
         VALUES ('{hash}', 'discord', 42, 'laptop')"
    );
    console.database.run(issued).await;
    let listing = console.get("/api/tokens").send().await;
    assert!(!listing.text.contains(&token));
    assert!(!listing.text.contains(&hash));
    assert_eq!(listing.json()[0]["person"], "discord:42");
    let revoked = console.delete("/api/tokens/discord:42").send().await;
    assert_eq!(revoked.status, 200);
    assert_eq!(console.read("/api/tokens").await, json!([]));
    let mut entries = console.audit().await;
    entries.retain(|entry| entry["setting"] == "mcp_token:discord:42");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["kind"], "applied");
    // Revoked, not deleted: that it existed is what an audit needs.
    let kept = console
        .database
        .count("mcp_token WHERE revoked_at IS NOT NULL");
    assert_eq!(kept.await, 1);
}

// --- opt-out -----------------------------------------------------------

#[tokio::test]
async fn an_opt_out_through_the_api_purges_and_then_lists_the_person() {
    let console = Console::new().await;
    console.seed_message().await;
    let recorded = console.post("/api/optouts").json(&person_42()).send().await;
    assert_eq!(recorded.status, 200, "{}", recorded.text);
    assert_eq!(recorded.json()["removed"]["messages"], 1);
    let listed = console.read("/api/optouts").await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["person"], "discord:42");
    assert!(listed[0]["since"].is_string());
    // The message is gone, and nothing quoted it on the way out.
    let status = console.read("/api/status").await;
    assert_eq!(status["ingestion"]["messages"], 0);
    assert!(!recorded.text.contains(PRIVATE));
}

#[tokio::test]
async fn opting_back_in_clears_the_exclusion() {
    let console = Console::new().await;
    console.post("/api/optouts").json(&person_42()).send().await;
    let cleared = console.delete("/api/optouts/discord/42").send().await;
    assert_eq!(cleared.status, 200);
    assert_eq!(console.read("/api/optouts").await, json!([]));
}

// --- indexing scope ----------------------------------------------------

/// Asked of the table: the question is whether it was stored for the other processes, not whether
/// this one remembers it.
#[tokio::test]
async fn a_channel_added_through_the_api_is_in_force_for_the_agent() {
    let console = Console::new().await;
    let added = console
        .post("/api/channels")
        .json(&json!({"id": 900}))
        .send()
        .await;
    assert_eq!(added.status, 200, "{}", added.text);
    let stored = "SELECT value FROM app_setting WHERE key = 'indexed_channel_ids'";
    let stored: String = console.database.value(stored).await;
    let mut ids: Vec<_> = stored.split_whitespace().collect();
    ids.sort_unstable();
    assert_eq!(ids, ["100", "200", "900"]);
}

#[tokio::test]
async fn a_triage_through_the_api_lands_in_the_audit_without_the_note() {
    let console = Console::new().await;
    let store = PostgresFeatureRequestStore::new(console.database.pool());
    let source = SuggestionSource {
        kind: SourceKind::Command,
        platform: "discord".into(),
        guild_id: None,
        channel_id: None,
    };
    let sam = PersonRef::new("discord", 42);
    let service = FeatureRequestService::new(std::sync::Arc::new(store));
    let text = "dark mode for the console";
    let submitted = service
        .submit(&sam, text, source, "Sam", Language::English)
        .await;
    let SubmitResult::Recorded {
        request_id: Some(id),
    } = submitted.unwrap()
    else {
        panic!("the suggestion was not stored");
    };
    let listed = console.read("/api/feature-requests?status=new").await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["person"], "Sam");
    assert_eq!(listed["items"][0]["text"], text);

    let path = format!("/api/feature-requests/{id}");
    let body = json!({"status": "planned", "admin_note": "Q4, after the Svelte work"});
    let call = console
        .browser
        .patch(&path)
        .bearer(&console.ana)
        .json(&body);
    assert_eq!(call.send().await.status, 200);

    let audited = "SELECT concat_ws(' ', operator, setting, before_value, after_value) \
                   FROM config_audit WHERE setting LIKE 'feature_request.%' ORDER BY setting";
    let audited: Vec<String> = console.database.values(audited).await;
    let expected = [
        format!("ana feature_request.{id}.admin_note empty set"),
        format!("ana feature_request.{id}.status new planned"),
    ];
    assert_eq!(audited, expected);
    let by: String = console
        .database
        .value("SELECT updated_by FROM feature_request")
        .await;
    assert_eq!(by, "ana");
}
