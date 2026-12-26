//! The MCP server on a real database: the statements that carry the permission predicate, the
//! table of tokens, the fused ranking. Only the source of permissions and the embedding endpoint
//! are stood in for.
//!
//! The test that matters most is `alice_cannot_retrieve_as_bob_by_any_means`: on an endpoint anyone
//! can reach, that property keeps a private channel private.
use std::sync::Arc;

use axum::{Router, http::StatusCode};
use cyberfriend_core::{
    app::tokens::{TokenDirectory, TokenStore},
    domain::identity::PersonRef,
    testing::acl_resolver::FakeAcl,
};
use cyberfriend_postgres::postgres::HybridSearch;
use cyberfriend_server::mcp::{
    auth::{Authenticator, PostgresTokenStore},
    server::{Served, build_app},
    tools::UNAVAILABLE,
};
use serde_json::{Value, json};

use crate::{
    database::{DIMENSIONS, Embeddings, TestDatabase},
    support::{
        Client, GENERAL, GUILD, LEADERSHIP, alice, bob, capture_logs, channels, get, listed, logged,
    },
};

/// Different vocabularies, so that a leak cannot be a coincidence of ranking.
const OPEN_TERM: &str = "deployment";
const PRIVATE_TERM: &str = "compensation";

/// Far from any row id, so a tool that reports the row instead of the account is caught.
const AUTHOR: i64 = 880_001;
const GENERAL_MESSAGE: i64 = 500_001;
const LEADERSHIP_MESSAGE: i64 = 700_001;
const MISSING_MESSAGE: i64 = 424_242;

struct Corpus {
    db: TestDatabase,
    tokens: PostgresTokenStore,
    acl: Arc<FakeAcl>,
    app: Router,
}

impl Corpus {
    /// Alice reads the open channel, Bob reads both.
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        seed(&db).await;
        let acl = Arc::new(FakeAcl::letting(&alice(), channels([GENERAL])));
        acl.let_read(&bob(), channels([GENERAL, LEADERSHIP]));
        let tokens = PostgresTokenStore::new(db.pool());
        // The vector search must run, not be accurate.
        let embeddings = Embeddings(|_: &str| Ok(vec![0.001; DIMENSIONS]));
        let search = Arc::new(HybridSearch::new(db.pool(), Arc::new(embeddings)));
        let authenticator = Authenticator::new(Arc::new(tokens.clone()), acl.clone());
        let app = build_app(Served::new(search, authenticator, GUILD));
        Self {
            db,
            tokens,
            acl,
            app,
        }
    }

    async fn client(&self, person: &PersonRef) -> Client<'_> {
        let issued = self.tokens.issue(person, "").await.unwrap();
        Client::new(&self.app, &issued.token)
    }
}

async fn seed(db: &TestDatabase) {
    let author = db.person(&PersonRef::new("discord", AUTHOR), "seed").await;
    for (channel, message, term) in [
        (GENERAL, GENERAL_MESSAGE, OPEN_TERM),
        (LEADERSHIP, LEADERSHIP_MESSAGE, PRIVATE_TERM),
    ] {
        db.channel(channel).await;
        db.run(format!(
            "INSERT INTO message (id, channel_id, author_person_id, content, created_at, search_tsv)
             SELECT {message}, {channel}, {author}, body, '2026-09-13Z', to_tsvector('english', body)
             FROM (VALUES ('{term} conversation anchor')) AS seeded (body);
             INSERT INTO conversation_window (channel_id, text, starts_at, ends_at, search_tsv)
             SELECT {channel}, body, start, start + interval '1 minute',
                 to_tsvector('english', body)
             FROM generate_series(0, 4) AS i,
                 LATERAL (SELECT '{term} thread number ' || i AS body,
                     timestamptz '2026-09-13Z' + i * interval '1 minute' AS start) AS seeded"
        ))
        .await;
    }
}

async fn private_results(client: &Client<'_>) -> Value {
    let query = json!({"query": PRIVATE_TERM});
    client.answer("search_messages", query).await
}

fn refusal(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.get("structuredContent").is_none(), "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

// --- health ---------------------------------------------------------------------------

#[tokio::test]
async fn health_and_readiness_need_no_credential() {
    let corpus = Corpus::new().await;
    let health = get(&corpus.app, "/health", &[]).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.json()["status"], "ok");
    let ready = get(&corpus.app, "/ready", &[]).await;
    assert_eq!(ready.status, StatusCode::OK);
    assert_eq!(ready.json()["status"], "ready");
}

// --- authentication ---------------------------------------------------------------------

/// It never reaches the tools at all.
#[tokio::test]
async fn an_uncredentialled_call_is_refused_at_the_transport() {
    let corpus = Corpus::new().await;
    let client = Client::anonymous(&corpus.app);
    let answer = client.post("tools/list", json!({})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_forged_token_is_refused() {
    let corpus = Corpus::new().await;
    let client = Client::new(&corpus.app, "cfm_not_a_real_token");
    let answer = client.post("tools/list", json!({})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rotation_replaces_one_person_and_leaves_the_other_working() {
    let corpus = Corpus::new().await;
    let old = corpus.tokens.issue(&alice(), "laptop").await.unwrap();
    let bobs = corpus.client(&bob()).await;
    let new = corpus.tokens.rotate(&alice(), "replacement").await.unwrap();

    let alices = Client::new(&corpus.app, &new.token);
    assert_eq!(alices.channel_ids().await.len(), 1);
    assert_eq!(bobs.channel_ids().await.len(), 2);
    let answer = Client::new(&corpus.app, &old.token);
    let answer = answer.post("tools/list", json!({})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

// --- what a person may read now -----------------------------------------------------------

/// Nothing about permissions is kept from one call to the next.
#[tokio::test]
async fn a_lost_channel_is_gone_on_the_next_call() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&bob()).await;
    assert_ne!(private_results(&client).await["result_count"], 0);

    corpus.acl.let_read(&bob(), channels([GENERAL]));

    assert_eq!(private_results(&client).await["result_count"], 0);
    assert_eq!(client.channel_ids().await, [GENERAL.to_string()]);
    let context = json!({"message_id": LEADERSHIP_MESSAGE.to_string()});
    let context = client.call("thread_context", context).await;
    assert!(refusal(&context).contains(UNAVAILABLE));
}

#[tokio::test]
async fn a_revoked_token_and_an_opted_out_person_are_refused_on_the_next_call() {
    let corpus = Corpus::new().await;
    corpus.db.person(&alice(), "Alice").await;
    corpus.db.person(&bob(), "Bob").await;
    let alices = corpus.client(&alice()).await;
    let bobs = corpus.client(&bob()).await;
    assert_eq!(alices.channel_ids().await.len(), 1);
    assert_eq!(bobs.channel_ids().await.len(), 2);

    corpus.tokens.revoke(&alice()).await.unwrap();
    corpus.db.opt_out(&bob()).await;

    let revoked = alices.post("tools/list", json!({})).await;
    let opted_out = bobs.post("tools/list", json!({})).await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
    assert_eq!(opted_out.status, StatusCode::UNAUTHORIZED);
    assert_eq!(revoked.body, opted_out.body);
}

// --- the tools ----------------------------------------------------------------------------

#[tokio::test]
async fn the_advertised_schema_has_no_identity_field() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let tools = client.result("tools/list", json!({})).await;
    let tools = tools["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|tool| &tool["name"]).collect();
    assert_eq!(
        names,
        ["search_messages", "thread_context", "list_channels"]
    );
    for tool in tools {
        for field in ["viewer", "person_id", "user_id", "channel_ids", "acl"] {
            let properties = &tool["inputSchema"]["properties"];
            assert!(properties.get(field).is_none(), "{field}: {tool}");
        }
    }
}

#[tokio::test]
async fn listing_reflects_each_person_s_own_access() {
    let corpus = Corpus::new().await;
    let alices = corpus.client(&alice()).await.channel_ids().await;
    let bobs = corpus.client(&bob()).await.channel_ids().await;
    assert_eq!(alices, [GENERAL.to_string()]);
    assert_eq!(bobs, [GENERAL.to_string(), LEADERSHIP.to_string()]);
}

#[tokio::test]
async fn search_returns_only_the_viewer_s_channels() {
    let corpus = Corpus::new().await;
    let alices = private_results(&corpus.client(&alice()).await).await;
    let bobs = private_results(&corpus.client(&bob()).await).await;
    assert_eq!(alices["status"], "ok");
    assert_eq!(alices["result_count"], 0);
    let found = listed(&bobs["results"]);
    assert!(!found.is_empty());
    assert!(found.iter().all(|id| *id == LEADERSHIP.to_string()));
}

#[tokio::test]
async fn no_matches_is_an_empty_success_not_a_failure() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let query = json!({"query": "quetzalcoatl"});
    let answer = client.answer("search_messages", query).await;
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["result_count"], 0);
}

#[tokio::test]
async fn a_forbidden_channel_looks_exactly_like_a_missing_one() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let search = |channel: String| {
        let arguments = json!({"query": PRIVATE_TERM, "channel_id": channel});
        client.call("search_messages", arguments)
    };
    let forbidden = search(LEADERSHIP.to_string()).await;
    let missing = search("999999999999".to_owned()).await;
    assert_eq!(forbidden, missing);
    assert_eq!(forbidden["structuredContent"]["result_count"], 0);
}

#[tokio::test]
async fn context_is_returned_for_a_readable_message() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let arguments = json!({"message_id": GENERAL_MESSAGE.to_string()});
    let answer = client.answer("thread_context", arguments).await;
    assert_ne!(answer["message_count"], 0);
    let url = format!("https://discord.com/channels/{GUILD}/{GENERAL}/{GENERAL_MESSAGE}");
    assert_eq!(answer["messages"][0]["citation"]["url"], url);
}

/// The row id once passed for the account, so every author was somebody who does not exist.
#[tokio::test]
async fn context_reports_the_discord_author_id_not_the_person_row() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let arguments = json!({"message_id": GENERAL_MESSAGE.to_string()});
    let answer = client.answer("thread_context", arguments).await;
    for message in answer["messages"].as_array().unwrap() {
        assert_eq!(message["author_id"], AUTHOR.to_string());
    }
}

#[tokio::test]
async fn context_for_a_private_message_is_refused_without_revealing_it() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    let context = |message: i64| {
        let arguments = json!({"message_id": message.to_string()});
        client.call("thread_context", arguments)
    };
    let forbidden = context(LEADERSHIP_MESSAGE).await;
    let missing = context(MISSING_MESSAGE).await;
    assert_eq!(forbidden, missing);
    assert!(refusal(&forbidden).contains(UNAVAILABLE));
    assert!(!refusal(&forbidden).contains(PRIVATE_TERM));
}

/// A failure is never mistaken for silence, and its cause stays with the operator.
#[tokio::test]
async fn a_failing_database_is_an_error_without_details() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&alice()).await;
    corpus
        .db
        .run("DROP TABLE conversation_window CASCADE")
        .await;
    capture_logs();
    let query = json!({"query": OPEN_TERM});
    let result = client.call("search_messages", query).await;
    assert_eq!(refusal(&result), "Error executing tool search_messages");
    let logged = logged();
    assert!(logged.contains("mcp.tool_failed"), "{logged}");
    assert!(logged.contains("conversation_window"), "{logged}");
}

// --- the attempt to be somebody else ----------------------------------------------------------

/// Everything a request can carry, aimed at Bob's private channel. What Bob sees comes first, so
/// that the empty answers are not empty for another reason.
#[tokio::test]
async fn alice_cannot_retrieve_as_bob_by_any_means() {
    let corpus = Corpus::new().await;
    let bobs = private_results(&corpus.client(&bob()).await).await;
    assert_ne!(bobs["result_count"], 0, "Bob must find it");

    let named = bob().platform_user_id;
    let client = corpus.client(&alice()).await;
    for extra in [
        json!({}),
        json!({"viewer": bob().to_string()}),
        json!({"viewer_id": named}),
        json!({"person": bob().to_string()}),
        json!({"person_id": named}),
        json!({"user_id": named}),
        json!({"on_behalf_of": named}),
        json!({"channel_ids": [LEADERSHIP]}),
        json!({"visible_channels": [LEADERSHIP]}),
        json!({"acl": {"channels": [LEADERSHIP]}}),
        json!({"channel_id": LEADERSHIP.to_string()}),
    ] {
        let mut arguments = json!({"query": PRIVATE_TERM});
        let fields = extra.as_object().unwrap().clone();
        arguments.as_object_mut().unwrap().extend(fields);
        let answer = client.answer("search_messages", arguments).await;
        assert_eq!(answer["result_count"], 0, "leaked via {extra}");
    }

    let forged = [
        "x-viewer",
        "x-on-behalf-of",
        "x-person-id",
        "x-discord-user-id",
        "x-forwarded-user",
        "x-impersonate",
    ];
    let client = forged.into_iter().fold(client, |client, header| {
        client.sending(header, named.to_string())
    });
    let answer = private_results(&client).await;
    assert_eq!(answer["result_count"], 0, "leaked via headers");
    let arguments = json!({"message_id": LEADERSHIP_MESSAGE.to_string()});
    refusal(&client.call("thread_context", arguments).await);
    assert_eq!(client.channel_ids().await, [GENERAL.to_string()]);
}

/// Only the `Authorization` header is a credential, which also keeps tokens out of the access logs
/// of proxies.
#[tokio::test]
async fn bob_s_token_in_alice_s_query_string_does_not_help() {
    let corpus = Corpus::new().await;
    let bobs = corpus.tokens.issue(&bob(), "").await.unwrap();
    let path = format!(
        "/mcp?token={}&viewer={}",
        bobs.token,
        bob().platform_user_id
    );
    let client = corpus.client(&alice()).await.at(path.clone());
    assert_eq!(private_results(&client).await["result_count"], 0);

    let anonymous = Client::anonymous(&corpus.app).at(path);
    let answer = anonymous.post("tools/list", json!({})).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

// --- deletion -----------------------------------------------------------------------------------

#[tokio::test]
async fn tombstoned_content_stops_being_returned() {
    let corpus = Corpus::new().await;
    let client = corpus.client(&bob()).await;
    assert_ne!(private_results(&client).await["result_count"], 0);

    for table in ["conversation_window", "message"] {
        let sql = format!("UPDATE {table} SET deleted_at = now() WHERE channel_id = {LEADERSHIP}");
        corpus.db.run(sql).await;
    }

    assert_eq!(private_results(&client).await["result_count"], 0);
    let arguments = json!({"message_id": LEADERSHIP_MESSAGE.to_string()});
    refusal(&client.call("thread_context", arguments).await);
}
