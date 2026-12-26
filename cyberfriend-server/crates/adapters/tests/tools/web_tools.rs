//! The web providers: what they send, what they return, and how they fail.
//!
//! Only the HTTP client is stood in for: the parsing of a provider's JSON, the parameters that go on
//! the wire and the behaviour on a 500 are what a fake provider would get right by construction.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_adapters::{
    http::{HttpClient, HttpError, Request, Response},
    mcp_client::session::{ToolResult, ToolSession},
    web::{
        limits::{CallBudget, RateLimiter},
        local::LocalTools,
        provider::{USER_AGENT, WebProvider},
        query::web_arguments,
        registration::{WebToolsConfig, build_web_tools},
        results::{
            NO_RESULTS_NOTE, SERPAPI_SERVER, TRUNCATION_NOTE, WIKIPEDIA_SERVER, source_system_for,
        },
        serpapi::SerpApi,
        wikipedia::Wikipedia,
    },
};
use cyberfriend_core::{
    app::{
        authorization::{CredentialScope, ToolEffect},
        egress::authorized,
        reasoning::evidence::{SOURCE_DISCORD, SOURCE_WEB},
    },
    pytext,
};
use serde_json::{Value, json};

use crate::support::{
    Client, ManualClock, Sent, capture_logs, clearance, client, logged, unlimited, unreachable,
};

pub const QUESTION: &str = "what is the kubernetes control plane";
pub const QUERY: &str = "kubernetes control plane";

pub fn wiki_search() -> Value {
    json!({"query": {"search": [
        {
            "title": "Kubernetes",
            "snippet": "<span class=\"searchmatch\">Kubernetes</span> is an open-source container \
                        orchestration system &amp; more",
        },
        {"title": "Control plane", "snippet": "The control plane routes"},
    ]}})
}

fn wiki_summary() -> Value {
    json!({"query": {"pages": [
        {
            "index": 2,
            "title": "Control plane",
            "extract": "In networking the control plane decides routes.",
            "fullurl": "https://en.wikipedia.org/wiki/Control_plane",
        },
        {
            "index": 1,
            "title": "Kubernetes",
            "extract": "Kubernetes is an open-source container system.",
            "fullurl": "https://en.wikipedia.org/wiki/Kubernetes",
        },
    ]}})
}

fn serp() -> Value {
    json!({"organic_results": [{
        "title": "Kubernetes Components",
        "link": "https://kubernetes.io/docs/concepts/overview/components/",
        "snippet": "The control plane makes global decisions.",
    }]})
}

fn numbered(count: usize, snippet: &str) -> Value {
    let result = |i: usize| {
        let (title, link) = (format!("Result {i}"), format!("https://example.test/{i}"));
        json!({"title": title, "link": link, "snippet": snippet})
    };
    json!({"organic_results": (0..count).map(result).collect::<Vec<_>>()})
}

/// A provider endpoint, and every request it was sent.
pub struct FakeWeb {
    pub client: Client,
    pub sent: Sent,
}

impl FakeWeb {
    pub fn over(inner: Client) -> Self {
        let sent = Sent::default();
        Self {
            client: sent.recording(inner),
            sent,
        }
    }

    pub fn answering(payload: Value) -> Self {
        Self::with_status(payload, 200)
    }

    pub fn with_status(payload: Value, status: u16) -> Self {
        Self::over(client(move |_| Ok(Response::json(status, &payload))))
    }

    fn params(&self) -> Vec<String> {
        let sent = self.sent.all();
        let pairs = sent.last().unwrap().url.query_pairs();
        pairs.map(|(name, _)| name.into_owned()).collect()
    }

    fn param(&self, name: &str) -> Option<String> {
        self.sent.all().last().unwrap().param(name)
    }
}

fn budget(calls: usize) -> Arc<CallBudget> {
    Arc::new(CallBudget::new(calls).unwrap())
}

pub fn wikipedia(fake: &FakeWeb) -> WebProvider {
    wikipedia_within(fake, budget(10))
}

fn wikipedia_within(fake: &FakeWeb, budget: Arc<CallBudget>) -> WebProvider {
    let source = Wikipedia::new(fake.client.clone());
    WebProvider::new(source, budget).with_limiter(unlimited())
}

fn serpapi(fake: &FakeWeb, key: &str) -> WebProvider {
    serpapi_within(fake, key, budget(10))
}

fn serpapi_within(fake: &FakeWeb, key: &str, budget: Arc<CallBudget>) -> WebProvider {
    let source = SerpApi::new(fake.client.clone(), key).unwrap();
    WebProvider::new(source, budget).with_limiter(unlimited())
}

/// The call a legitimate run makes, cleared by the real guard.
async fn look_up(provider: &WebProvider, server: &str, tool: &str) -> ToolResult {
    asking(provider, server, tool, QUESTION, QUERY).await
}

async fn asking(
    provider: &WebProvider,
    server: &str,
    tool: &str,
    question: &str,
    query: &str,
) -> ToolResult {
    let arguments = web_arguments(question, query);
    let dispatched = provider.call_tool(tool, &arguments);
    let cleared = clearance(server, query, question);
    authorized(cleared, dispatched).await.unwrap()
}

async fn search_wikipedia(provider: &WebProvider) -> ToolResult {
    look_up(provider, WIKIPEDIA_SERVER, "search").await
}

async fn search_google(provider: &WebProvider) -> ToolResult {
    look_up(provider, SERPAPI_SERVER, "search").await
}

// --- what goes on the wire ------------------------------------------------------------

/// No channel, no message, no requester, and not the question either: the asker's words are what the
/// query is checked against, not extra payload.
#[tokio::test]
async fn wikipedia_search_sends_the_query_and_nothing_else() {
    let fake = FakeWeb::answering(wiki_search());
    search_wikipedia(&wikipedia(&fake)).await;

    assert_eq!(fake.param("srsearch").as_deref(), Some(QUERY));
    let mut names = fake.params();
    names.sort_unstable();
    let expected = [
        "action",
        "format",
        "formatversion",
        "list",
        "srlimit",
        "srprop",
        "srsearch",
    ];
    assert_eq!(names, expected);
}

#[tokio::test]
async fn serpapi_sends_the_query_the_count_and_the_key() {
    let fake = FakeWeb::answering(serp());
    search_google(&serpapi(&fake, "secret-key")).await;

    assert_eq!(fake.param("q").as_deref(), Some(QUERY));
    let mut names = fake.params();
    names.sort_unstable();
    assert_eq!(names, ["api_key", "engine", "num", "q"]);
}

/// One constant string, whoever asks. Wikimedia's policy needs the contact URL in it.
#[tokio::test]
async fn the_user_agent_identifies_the_deployment_not_a_person() {
    let fake = FakeWeb::answering(wiki_search());
    let provider = wikipedia(&fake);
    search_wikipedia(&provider).await;
    let question = "who runs kubernetes here";
    asking(
        &provider,
        WIKIPEDIA_SERVER,
        "search",
        question,
        "kubernetes",
    )
    .await;

    let sent = fake.sent.all();
    assert_eq!(sent.len(), 2);
    for request in sent {
        assert_eq!(request.headers["user-agent"], USER_AGENT);
    }
    assert!(USER_AGENT.contains("http"));
}

// --- reading a provider's answer --------------------------------------------------------

#[tokio::test]
async fn wikipedia_search_results_carry_a_source_and_an_openable_url() {
    let fake = FakeWeb::answering(wiki_search());
    let result = search_wikipedia(&wikipedia(&fake)).await;

    assert!(!result.is_error);
    let text = result.text;
    assert!(text.contains("source: Wikipedia"), "{text}");
    assert!(text.contains("url: https://en.wikipedia.org/wiki/Kubernetes"));
    // The API's own markup and entities are stripped.
    assert!(!text.contains("<span") && !text.contains("&amp;"), "{text}");
    assert!(text.contains("Kubernetes is an open-source"));
}

/// The API returns generator pages in arbitrary order; rank is separate.
#[tokio::test]
async fn wikipedia_summary_leads_with_the_best_matching_article() {
    let fake = FakeWeb::answering(wiki_summary());
    let result = look_up(&wikipedia(&fake), WIKIPEDIA_SERVER, "summary").await;

    let best = result.text.find("Kubernetes is an open-source").unwrap();
    let other = result.text.find("In networking the control plane").unwrap();
    assert!(best < other);
    assert!(fake.params().contains(&"exintro".to_owned()));
}

#[tokio::test]
async fn serpapi_results_carry_the_link_google_returned() {
    let fake = FakeWeb::answering(serp());
    let result = search_google(&serpapi(&fake, "k")).await;

    assert!(!result.is_error);
    let link = "https://kubernetes.io/docs/concepts/overview/components/";
    assert!(result.text.contains(link));
    assert!(result.text.contains("source: Google"));
}

#[tokio::test]
async fn an_empty_result_set_says_so_rather_than_returning_nothing() {
    let fake = FakeWeb::answering(json!({"organic_results": []}));
    let result = search_google(&serpapi(&fake, "k")).await;

    assert!(!result.is_error);
    assert!(result.text.contains(NO_RESULTS_NOTE));
}

// --- a provider that misbehaves -----------------------------------------------------------

#[tokio::test]
async fn an_error_status_degrades_the_call_without_ending_the_session() {
    let status = Arc::new(AtomicU16::new(500));
    let answers = status.clone();
    let fake = FakeWeb::over(client(move |_| {
        Ok(Response::json(answers.load(Ordering::Relaxed), &serp()))
    }));
    let provider = serpapi(&fake, "k");

    assert!(search_google(&provider).await.is_error);
    status.store(200, Ordering::Relaxed);
    assert!(!search_google(&provider).await.is_error);
}

#[tokio::test]
async fn nonsense_instead_of_json_degrades_rather_than_raising() {
    let moved = client(|_| Ok(Response::new(200, "<html>we have moved</html>")));
    let result = search_wikipedia(&wikipedia(&FakeWeb::over(moved))).await;
    assert!(result.is_error);
}

#[tokio::test]
async fn a_payload_shaped_differently_yields_no_results_not_a_crash() {
    let fake = FakeWeb::answering(json!({"query": {"search": "not a list"}}));
    let result = search_wikipedia(&wikipedia(&fake)).await;

    assert!(!result.is_error);
    assert!(result.text.contains(NO_RESULTS_NOTE));
}

/// Answers the first request after half a second, and the rest at once.
#[derive(Default)]
struct SlowAtFirst(AtomicU16);

#[async_trait]
impl HttpClient for SlowAtFirst {
    async fn send(&self, _: Request) -> Result<Response, HttpError> {
        if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(Response::json(200, &wiki_search()))
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_provider_times_out_and_the_next_call_still_works() {
    let fake = FakeWeb::over(Arc::new(SlowAtFirst::default()));
    let provider = wikipedia(&fake).with_timeout(Duration::from_millis(50));

    let timed_out = search_wikipedia(&provider).await;
    assert!(timed_out.is_error);
    assert!(timed_out.text.contains("(timeout)"));

    assert!(!search_wikipedia(&provider).await.is_error);
}

#[tokio::test]
async fn an_unknown_tool_name_is_refused() {
    let fake = FakeWeb::answering(wiki_search());
    let result = look_up(&wikipedia(&fake), WIKIPEDIA_SERVER, "delete_page").await;

    assert!(result.is_error);
    assert_eq!(fake.sent.len(), 0);
}

// --- the key never leaves -------------------------------------------------------------------

/// The key is in the request's URL, and so in what a connection error quotes.
#[tokio::test]
async fn a_failing_serpapi_call_never_reports_the_api_key() {
    const LIVE: &str = "sk-live-do-not-leak";
    let refused = client(|_| Ok(Response::json(401, &serp())));
    for inner in [refused, client(unreachable)] {
        capture_logs();
        let result = search_google(&serpapi(&FakeWeb::over(inner), LIVE)).await;

        assert!(result.is_error);
        assert!(!result.text.contains(LIVE));
        let logs = logged();
        assert!(logs.contains("web.failed"), "{logs}");
        assert!(!logs.contains(LIVE), "{logs}");
    }
}

#[test]
fn redaction_covers_any_message_the_provider_logs() {
    let provider = serpapi(&FakeWeb::answering(serp()), "sk-live-do-not-leak");
    let message = "GET https://serpapi.com/search.json?api_key=sk-live-do-not-leak";

    let scrubbed = provider.redact(message);
    assert!(!scrubbed.contains("sk-live"));
    assert!(scrubbed.contains("***"));
}

// --- bounded results --------------------------------------------------------------------------

#[tokio::test]
async fn a_large_result_set_is_cut_at_the_limit_and_says_so() {
    let fake = FakeWeb::answering(numbered(20, &"x".repeat(400)));
    let provider = serpapi(&fake, "k")
        .with_max_result_chars(600)
        .with_max_results(20);
    let result = search_google(&provider).await;

    assert!(result.text.contains(TRUNCATION_NOTE));
    let limit = 600 + pytext::len(TRUNCATION_NOTE) + 1;
    assert!(pytext::len(&result.text) <= limit);
}

#[tokio::test]
async fn more_results_than_asked_for_are_dropped() {
    let fake = FakeWeb::answering(numbered(10, "short"));
    let provider = serpapi(&fake, "k").with_max_results(2);
    let result = search_google(&provider).await;

    assert!(result.text.contains("Result 1"));
    assert!(!result.text.contains("Result 2"));
}

// --- rate limiting and the per-run cap ----------------------------------------------------------

#[tokio::test]
async fn a_rate_limited_provider_degrades_the_call() {
    let fake = FakeWeb::answering(wiki_search());
    let clock = ManualClock::default();
    let limiter = RateLimiter::with(Duration::from_secs(30), Duration::ZERO, clock.read());
    let provider = wikipedia(&fake).with_limiter(limiter);

    assert!(!search_wikipedia(&provider).await.is_error);
    assert!(search_wikipedia(&provider).await.is_error);
    assert_eq!(fake.sent.len(), 1);
}

#[tokio::test]
async fn one_question_cannot_cause_unbounded_outbound_calls() {
    let fake = FakeWeb::answering(wiki_search());
    let provider = wikipedia_within(&fake, budget(2));

    for _ in 0..2 {
        assert!(!search_wikipedia(&provider).await.is_error);
    }
    assert!(search_wikipedia(&provider).await.is_error);
    assert_eq!(fake.sent.len(), 2);
}

#[tokio::test]
async fn the_budget_is_shared_across_providers_because_egress_is() {
    let budget = budget(1);
    let wiki = wikipedia_within(&FakeWeb::answering(wiki_search()), budget.clone());
    let google = serpapi_within(&FakeWeb::answering(serp()), "k", budget);

    assert!(!search_wikipedia(&wiki).await.is_error);
    assert!(search_google(&google).await.is_error);
}

#[tokio::test]
async fn a_different_question_gets_its_own_budget() {
    let fake = FakeWeb::answering(wiki_search());
    let provider = wikipedia_within(&fake, budget(1));

    search_wikipedia(&provider).await;
    let other = "who maintains the ingress controller";
    let query = "ingress controller";
    let result = asking(&provider, WIKIPEDIA_SERVER, "search", other, query).await;
    assert!(!result.is_error);
}

/// Spend belongs to a run, and a run is seconds long. Otherwise the second time anyone asks a popular
/// question the agent would silently stop being able to search.
#[tokio::test]
async fn a_later_run_asking_the_same_thing_gets_its_own_budget() {
    let clock = ManualClock::default();
    let window = Duration::from_secs(60);
    let budget = Arc::new(CallBudget::with(1, window, 256, clock.read()).unwrap());
    let provider = wikipedia_within(&FakeWeb::answering(wiki_search()), budget.clone());

    assert!(!search_wikipedia(&provider).await.is_error);
    assert!(search_wikipedia(&provider).await.is_error);

    clock.advance(61);
    assert!(!search_wikipedia(&provider).await.is_error);
    assert_eq!(budget.spent_for(QUESTION), 1);
}

// --- registration ---------------------------------------------------------------------------------

pub fn built(key: Option<&str>) -> LocalTools {
    built_over(&FakeWeb::answering(wiki_search()), key)
}

pub fn built_over(fake: &FakeWeb, key: Option<&str>) -> LocalTools {
    let config = WebToolsConfig {
        serpapi_key: key.map(Into::into),
        ..WebToolsConfig::default()
    };
    build_web_tools(&config, &fake.client).unwrap()
}

#[test]
fn without_a_key_serpapi_is_absent_rather_than_present_and_failing() {
    let tools = built(None);
    assert_eq!(tools.server_names(), [WIKIPEDIA_SERVER]);
    assert!(!tools.providers.contains_key(SERPAPI_SERVER));
    assert!(tools.allowlist.iter().all(|e| e.server != SERPAPI_SERVER));
}

/// A platform that renders every variable writes a blank for the unset ones.
#[test]
fn a_blank_key_counts_as_no_key() {
    assert_eq!(built(Some("   ")).server_names(), [WIKIPEDIA_SERVER]);
}

#[test]
fn with_a_key_serpapi_joins_the_same_allowlist() {
    let tools = built(Some("k"));
    assert_eq!(tools.server_names(), [WIKIPEDIA_SERVER, SERPAPI_SERVER]);
    let names: Vec<_> = tools.allowlist.iter().map(|e| e.qualified_name()).collect();
    assert_eq!(
        names,
        ["wikipedia:search", "wikipedia:summary", "serpapi:search"]
    );
}

#[test]
fn a_keyless_serpapi_provider_cannot_be_constructed() {
    let refused = SerpApi::new(FakeWeb::answering(serp()).client, "")
        .err()
        .unwrap();
    assert!(refused.to_string().contains("requires an API key"));
}

#[test]
fn every_web_tool_is_declared_read_only_by_the_operator() {
    for entry in built(Some("k")).allowlist {
        assert_eq!(entry.effect, Some(ToolEffect::ReadOnly));
        assert!(!entry.mutation_enabled);
        assert_eq!(entry.credential, CredentialScope::NarrowReadOnly);
    }
}

/// So a slow answer degrades as ours, with the connection intact.
#[test]
fn the_provider_gets_the_shorter_of_the_two_timeouts() {
    let timeout = Duration::from_secs(4);
    let config = WebToolsConfig {
        timeout,
        ..WebToolsConfig::default()
    };
    let fake = FakeWeb::answering(wiki_search());
    let tools = build_web_tools(&config, &fake.client).unwrap();
    assert!(tools.servers[0].timeout > timeout);
}

// --- how an answer tells the two kinds apart --------------------------------------------------------

#[test]
fn a_web_tool_result_is_labelled_as_web_evidence() {
    assert_eq!(source_system_for("wikipedia:summary"), Some(SOURCE_WEB));
    assert_eq!(source_system_for("serpapi:search"), Some(SOURCE_WEB));
}

#[test]
fn anything_that_is_not_a_web_tool_keeps_its_own_label() {
    assert_eq!(source_system_for("github:search_issues"), None);
    assert_ne!(SOURCE_WEB, SOURCE_DISCORD);
}
