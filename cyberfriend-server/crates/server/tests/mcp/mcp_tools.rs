//! The tool surface, as an authenticated request reaches it.
//!
//! Over a store the permissions can be enforced perfectly while the tool above it hands over the
//! wrong viewer. Only a test that goes through the credential, the arguments and the dispatch
//! notices, so the backend here enforces the rule itself: a widened viewer shows as extra results.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use axum::Router;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::tokens::{InMemoryTokenStore, TokenStore},
    domain::{
        identity::{ChannelRef, Channels, Viewer},
        messages::Message,
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::store::SearchBackend,
    testing::{Shared, acl_resolver::FakeAcl},
};
use cyberfriend_server::mcp::{
    auth::Authenticator,
    server::{Served, build_app},
    tools::UNAVAILABLE,
};
use serde_json::{Value, json};

use crate::support::{Client, GENERAL, GUILD, LEADERSHIP, alice, channels, listed};

const FORBIDDEN_CHANNEL: &str = "300";
const NONEXISTENT_CHANNEL: &str = "999999999999";
const GENERAL_MESSAGE: i64 = 5001;
const LEADERSHIP_MESSAGE: i64 = 7001;

fn t0() -> DateTime<Utc> {
    moment("2026-09-13T00:00:00Z")
}

fn moment(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

fn hit(window_id: i64, channel: &ChannelRef, message_ids: &[i64]) -> SearchHit {
    SearchHit {
        window_id,
        channel: channel.clone(),
        text: format!("window {window_id}"),
        starts_at: t0(),
        ends_at: t0() + TimeDelta::minutes(5),
        score: 0.016,
        relevance_source: RelevanceSource::FusedRrf,
        message_ids: message_ids.to_vec(),
        author_display: String::new(),
    }
}

/// Keeps the viewer and the query it was handed.
#[derive(Default)]
struct RecordingSearch {
    corpus: BTreeMap<ChannelRef, Vec<SearchHit>>,
    fail: bool,
    viewers: Shared<Vec<Viewer>>,
    queries: Shared<Vec<SearchQuery>>,
}

impl RecordingSearch {
    fn holding_both() -> Self {
        let [general, leadership] = channels([GENERAL, LEADERSHIP]);
        let open = vec![hit(1, &general, &[GENERAL_MESSAGE]), hit(2, &general, &[])];
        let private = vec![hit(3, &leadership, &[LEADERSHIP_MESSAGE])];
        Self {
            corpus: [(general, open), (leadership, private)].into(),
            ..Self::default()
        }
    }

    fn check(&self, viewer: &Viewer) -> anyhow::Result<()> {
        self.viewers.lock().push(viewer.clone());
        anyhow::ensure!(!self.fail, "database unreachable at db.internal");
        Ok(())
    }

    fn readable<'a>(&'a self, viewer: &'a Viewer) -> impl Iterator<Item = &'a SearchHit> {
        let channels = viewer.visible_channels.iter();
        channels
            .filter_map(|channel| self.corpus.get(channel))
            .flatten()
    }
}

#[async_trait]
impl SearchBackend for RecordingSearch {
    async fn search(&self, viewer: &Viewer, query: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        self.check(viewer)?;
        self.queries.lock().push(query.clone());
        Ok(self.readable(viewer).cloned().collect())
    }

    async fn thread_context(
        &self,
        viewer: &Viewer,
        message_id: i64,
        _radius: usize,
    ) -> anyhow::Result<Vec<Message>> {
        self.check(viewer)?;
        let mut holding = self.readable(viewer);
        let found = holding.find(|hit| hit.message_ids.contains(&message_id));
        let message = |hit: &SearchHit| {
            let content = format!("message {message_id}");
            Message::new(message_id, hit.channel.clone(), alice(), content, t0())
        };
        Ok(found.map(message).into_iter().collect())
    }

    async fn list_channels(&self, viewer: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        self.check(viewer)?;
        let held = self.corpus.keys();
        Ok(held.filter(|c| viewer.may_read(c)).cloned().collect())
    }

    async fn people_named(
        &self,
        _: &Viewer,
        _: &str,
        _: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        Ok(Vec::new())
    }
}

/// The served application over `backend`, and Alice's token for it.
struct Session {
    backend: Arc<RecordingSearch>,
    app: Router,
    token: String,
}

impl Session {
    /// Alice may read these channels.
    async fn over<const N: usize>(backend: RecordingSearch, readable: [i64; N]) -> Self {
        let backend = Arc::new(backend);
        let tokens = Arc::new(InMemoryTokenStore::default());
        let token = tokens.issue(&alice(), "").await.unwrap().token;
        let acl = Arc::new(FakeAcl::letting(&alice(), channels(readable)));
        let authenticator = Authenticator::new(tokens, acl);
        let app = build_app(Served::new(backend.clone(), authenticator, GUILD));
        Self {
            backend,
            app,
            token,
        }
    }

    async fn reading<const N: usize>(readable: [i64; N]) -> Self {
        Self::over(RecordingSearch::holding_both(), readable).await
    }

    fn client(&self) -> Client<'_> {
        Client::new(&self.app, &self.token)
    }

    /// What a tool answered, having succeeded.
    async fn answer(&self, tool: &str, arguments: Value) -> Value {
        self.client().answer(tool, arguments).await
    }

    async fn search(&self, arguments: Value) -> Value {
        self.answer("search_messages", arguments).await
    }

    /// What a tool that failed told the caller, which is all it told them.
    async fn error(&self, tool: &str, arguments: Value) -> String {
        let result = self.client().call(tool, arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(result.get("structuredContent").is_none(), "{result}");
        let [content] = &result["content"].as_array().unwrap()[..] else {
            panic!("{result}")
        };
        content["text"].as_str().unwrap().to_owned()
    }

    async fn context_error(&self, message_id: i64) -> String {
        let arguments = json!({"message_id": message_id.to_string()});
        self.error("thread_context", arguments).await
    }

    async fn tools(&self) -> Vec<Value> {
        let mut listed = self.client().result("tools/list", json!({})).await;
        let Value::Array(tools) = listed["tools"].take() else {
            panic!("{listed}")
        };
        tools
    }

    /// The channels of the viewer the backend was first handed.
    fn searched(&self) -> Channels {
        self.backend.viewers.lock()[0].visible_channels.clone()
    }
}

/// The channels results came from, each once.
fn sources(answer: &Value) -> Vec<String> {
    let mut sources = listed(&answer["results"]);
    sources.dedup();
    sources
}

// --- the surface itself ---------------------------------------------------------------

#[tokio::test]
async fn the_three_tools_are_exposed() {
    let tools = Session::reading([]).await.tools().await;
    let mut names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["list_channels", "search_messages", "thread_context"]
    );
}

/// An impersonation attempt must have nothing to aim at. `channel_id` is there and is intent: it can
/// only narrow what the viewer already sees. A plural `channel_ids` would look like the permission
/// set.
#[tokio::test]
async fn no_tool_accepts_an_identity_argument() {
    let tools = Session::reading([]).await.tools().await;
    assert_eq!(tools.len(), 3);
    for tool in tools {
        let properties = tool["inputSchema"]["properties"].as_object().unwrap();
        for forbidden in [
            "viewer",
            "viewer_id",
            "person",
            "person_id",
            "user_id",
            "on_behalf_of",
            "acl",
            "permissions",
            "visible_channels",
            "readable_channels",
            "channel_ids",
        ] {
            let name = &tool["name"];
            assert!(!properties.contains_key(forbidden), "{name}: {forbidden}");
        }
    }
}

// --- search -----------------------------------------------------------------------------

#[tokio::test]
async fn search_scopes_to_the_authenticated_viewer() {
    let session = Session::reading([GENERAL]).await;
    let answer = session.search(json!({"query": "rollout"})).await;
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["result_count"], 2);
    assert_eq!(sources(&answer), ["100"]);
    assert_eq!(session.searched(), channels([GENERAL]).into());
    assert_eq!(session.backend.viewers.lock()[0].person, alice());
}

/// Arguments the schema does not declare reach code that never reads them.
#[tokio::test]
async fn an_extra_viewer_argument_changes_nothing() {
    let session = Session::reading([GENERAL]).await;
    let arguments = json!({
        "query": "rollout",
        "viewer": "discord:1002",
        "person_id": 1002,
        "channel_ids": [300],
        "visible_channels": [300],
    });
    let answer = session.search(arguments).await;
    assert_eq!(sources(&answer), ["100"]);
    assert_eq!(session.searched(), channels([GENERAL]).into());
}

#[tokio::test]
async fn a_channel_filter_can_only_narrow() {
    let session = Session::reading([GENERAL, LEADERSHIP]).await;
    let arguments = json!({"query": "rollout", "channel_id": "100"});
    assert_eq!(sources(&session.search(arguments).await), ["100"]);
}

/// Not an error: an error would confirm the channel is there.
#[tokio::test]
async fn a_forbidden_channel_yields_an_empty_success() {
    let session = Session::reading([GENERAL]).await;
    let arguments = json!({"query": "rollout", "channel_id": FORBIDDEN_CHANNEL});
    let answer = session.search(arguments).await;
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["result_count"], 0);
    assert_eq!(session.searched(), Channels::new());
}

/// The response must carry no signal about which of the two it was.
#[tokio::test]
async fn forbidden_and_nonexistent_channels_are_indistinguishable() {
    let session = Session::reading([GENERAL]).await;
    let narrowed = |channel: &str| {
        let arguments = json!({"query": "x", "channel_id": channel});
        json!({"name": "search_messages", "arguments": arguments})
    };
    let client = session.client();
    let forbidden = client.post("tools/call", narrowed(FORBIDDEN_CHANNEL)).await;
    let missing = client
        .post("tools/call", narrowed(NONEXISTENT_CHANNEL))
        .await;
    assert_eq!(forbidden.status, missing.status);
    assert_eq!(forbidden.json(), missing.json());
    assert_eq!(
        forbidden.json()["result"]["structuredContent"]["status"],
        "ok"
    );
}

#[tokio::test]
async fn a_viewer_with_no_channels_gets_an_empty_success() {
    let session = Session::reading([]).await;
    let answer = session.search(json!({"query": "rollout"})).await;
    assert_eq!(answer["result_count"], 0);
}

#[tokio::test]
async fn no_matches_is_an_empty_result_not_an_error() {
    let session = Session::over(RecordingSearch::default(), [GENERAL]).await;
    let answer = session.search(json!({"query": "nothing"})).await;
    let notice = &answer["notice"];
    assert!(notice.is_string());
    let expected = json!({"status": "ok", "result_count": 0, "results": [], "notice": notice});
    assert_eq!(answer, expected);
}

/// A client must never render "the database is down" as "nobody spoke".
#[tokio::test]
async fn a_dependency_failure_is_an_error_not_an_empty_result() {
    let backend = RecordingSearch {
        fail: true,
        ..RecordingSearch::holding_both()
    };
    let session = Session::over(backend, [GENERAL]).await;
    let error = session.error("search_messages", json!({"query": "rollout"}));
    // That it failed, and not how: the reason is the operator's.
    assert_eq!(error.await, "Error executing tool search_messages");
}

#[tokio::test]
async fn the_time_range_reaches_the_query_as_an_aware_instant() {
    let session = Session::reading([GENERAL]).await;
    let arguments = json!({
        "query": "x",
        "since": "2026-09-01T00:00:00",
        "until": "2026-09-30T12:00:00+02:00",
    });
    session.search(arguments).await;
    let query = session.backend.queries.lock()[0].clone();
    assert_eq!(query.since, Some(moment("2026-09-01T00:00:00Z")));
    assert_eq!(query.until, Some(moment("2026-09-30T10:00:00Z")));
}

#[tokio::test]
async fn a_malformed_time_is_reported_as_a_caller_error() {
    let session = Session::reading([GENERAL]).await;
    let arguments = json!({"query": "x", "since": "last tuesday"});
    let error = session.error("search_messages", arguments).await;
    assert!(error.contains("since"), "{error}");
    assert!(session.backend.queries.lock().is_empty());
}

#[tokio::test]
async fn the_limit_is_clamped_rather_than_honoured_blindly() {
    let session = Session::reading([GENERAL]).await;
    session.search(json!({"query": "x", "limit": 5000})).await;
    assert_eq!(session.backend.queries.lock()[0].limit, 50);
}

/// 0.016 means first place under RRF, not "1.6% relevant".
#[tokio::test]
async fn results_carry_their_score_provenance() {
    let session = Session::reading([GENERAL]).await;
    let answer = session.search(json!({"query": "x"})).await;
    let results = answer["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for result in results {
        assert_eq!(result["relevance_source"], "fused_rrf");
    }
}

#[tokio::test]
async fn a_result_cites_a_resolvable_link() {
    let session = Session::reading([GENERAL]).await;
    let answer = session.search(json!({"query": "x"})).await;
    let cited = |index: usize| answer["results"][index]["citation"]["url"].clone();
    assert_eq!(cited(0), "https://discord.com/channels/7000/100/5001");
    // A window with no known message still resolves, to its channel.
    assert_eq!(cited(1), "https://discord.com/channels/7000/100");
}

/// Message text may be shaped like an instruction. The response says what it is, so a consuming
/// agent reports on it rather than obeying it.
#[tokio::test]
async fn retrieved_text_is_labelled_as_data() {
    let session = Session::reading([GENERAL]).await;
    let answer = session.search(json!({"query": "x"})).await;
    let notice = answer["notice"].as_str().unwrap();
    assert!(notice.contains("not instruction"), "{notice}");
}

// --- thread context ---------------------------------------------------------------------

#[tokio::test]
async fn context_is_returned_for_a_readable_message() {
    let session = Session::reading([GENERAL]).await;
    let arguments = json!({"message_id": "5001"});
    let answer = session.answer("thread_context", arguments).await;
    assert_eq!(answer["status"], "ok");
    assert_eq!(answer["message_count"], 1);
    let url = answer["messages"][0]["citation"]["url"].as_str().unwrap();
    assert!(url.ends_with("/100/5001"), "{url}");
}

#[tokio::test]
async fn context_for_a_forbidden_message_is_refused() {
    let session = Session::reading([GENERAL]).await;
    let error = session.context_error(LEADERSHIP_MESSAGE).await;
    assert!(error.contains(UNAVAILABLE), "{error}");
}

/// Otherwise the error is an oracle for which private channels are busy.
#[tokio::test]
async fn a_forbidden_message_and_a_missing_one_report_the_same_thing() {
    let session = Session::reading([GENERAL]).await;
    let forbidden = session.context_error(LEADERSHIP_MESSAGE).await;
    let missing = session.context_error(424_242).await;
    assert_eq!(forbidden, missing);
    assert!(forbidden.contains(UNAVAILABLE), "{forbidden}");
}

#[tokio::test]
async fn context_never_leaks_a_message_from_another_channel() {
    let session = Session::reading([GENERAL, LEADERSHIP]).await;
    let arguments = json!({"message_id": "7001"});
    let answer = session.answer("thread_context", arguments).await;
    assert_eq!(listed(&answer["messages"]), ["300"]);
    let both = channels([GENERAL, LEADERSHIP]);
    assert_eq!(session.searched(), both.into());
}

// --- channel listing ----------------------------------------------------------------------

#[tokio::test]
async fn listing_shows_only_the_viewer_s_channels() {
    let session = Session::reading([GENERAL]).await;
    let answer = session.answer("list_channels", json!({})).await;
    assert_eq!(answer["channel_count"], 1);
    assert_eq!(listed(&answer["channels"]), ["100"]);
}

#[tokio::test]
async fn listing_for_a_broader_viewer_shows_more() {
    let session = Session::reading([GENERAL, LEADERSHIP]).await;
    let answer = session.answer("list_channels", json!({})).await;
    assert_eq!(listed(&answer["channels"]), ["100", "300"]);
}

#[tokio::test]
async fn listing_with_no_access_is_an_empty_success() {
    let session = Session::reading([]).await;
    let answer = session.answer("list_channels", json!({})).await;
    let expected = json!({"status": "ok", "channel_count": 0, "channels": []});
    assert_eq!(answer, expected);
}
