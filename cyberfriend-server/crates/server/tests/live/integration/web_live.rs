//! Wikipedia and Google results from the real services, with real clearance from the real guard.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use cyberfriend_adapters::{
    mcp_client::session::{ToolResult, ToolSession},
    web::{
        limits::{CallBudget, RateLimiter},
        provider::WebProvider,
        query::web_arguments,
        registration::{WebToolsConfig, build_web_tools},
        results::NO_RESULTS_NOTE,
        serpapi::SerpApi,
        wikipedia::{WIKIPEDIA_ENDPOINT, Wikipedia},
    },
};
use cyberfriend_core::{
    app::{
        audit::{AuditOutcome, AuditTrail},
        egress::{EgressGuard, EgressRequest, ProvenancedQuery, QueryOrigin, authorized},
    },
    domain::identity::PersonRef,
};

use crate::support::{Governed, TIMEOUT, http, key, online};

const QUESTION: &str = "what is the python programming language used for";
const QUERY: &str = "python programming language";

async fn is_online() -> bool {
    online(&format!("{WIKIPEDIA_ENDPOINT}?action=query&format=json")).await
}

fn budget(calls: usize) -> Arc<CallBudget> {
    Arc::new(CallBudget::new(calls).unwrap())
}

fn patient(provider: WebProvider) -> WebProvider {
    let limiter = RateLimiter::new(Duration::from_millis(500));
    provider.with_limiter(limiter).with_timeout(TIMEOUT)
}

fn wikipedia() -> WebProvider {
    patient(WebProvider::new(Wikipedia::new(http()), budget(8)))
}

/// Calls a tool with the guard's own clearance for `provider`.
async fn cleared(
    web: &WebProvider,
    provider: &str,
    tool: &str,
    question: &str,
    query: &str,
) -> ToolResult {
    let request = EgressRequest {
        asker: PersonRef::new("discord", 1),
        query: ProvenancedQuery {
            text: query.into(),
            origin: QueryOrigin::Asker,
            question: question.into(),
            asker_facts: BTreeSet::new(),
        },
        provider: provider.into(),
        private: false,
    };
    let clearance = EgressGuard::default().authorize(&request).unwrap();
    let arguments = web_arguments(question, query);
    authorized(clearance, web.call_tool(tool, &arguments))
        .await
        .unwrap()
}

#[tokio::test]
async fn wikipedia_search_returns_articles_with_working_links() {
    if !is_online().await {
        return;
    }
    let result = cleared(&wikipedia(), "wikipedia", "search", QUESTION, QUERY).await;
    assert!(!result.is_error, "{}", result.text);
    for part in ["source: Wikipedia", "url: https://en.wikipedia.org/wiki/"] {
        assert!(result.text.contains(part), "{part}: {}", result.text);
    }
    // The service puts its own markup into snippets.
    for part in [NO_RESULTS_NOTE, "<span"] {
        assert!(!result.text.contains(part), "{part}: {}", result.text);
    }
}

/// Text a claim can rest on, and not a list of titles.
#[tokio::test]
async fn wikipedia_summary_returns_a_lead_extract() {
    if !is_online().await {
        return;
    }
    let result = cleared(&wikipedia(), "wikipedia", "summary", QUESTION, QUERY).await;
    assert!(
        !result.is_error && result.text.contains("Python"),
        "{}",
        result.text
    );
    assert!(result.text.chars().count() > 300, "{}", result.text);
}

#[tokio::test]
async fn a_wikipedia_result_stays_inside_its_size_budget() {
    if !is_online().await {
        return;
    }
    let small = wikipedia().with_max_result_chars(400);
    let result = cleared(&small, "wikipedia", "summary", QUESTION, QUERY).await;
    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.chars().count() < 600, "{}", result.text);
}

#[tokio::test]
async fn a_query_the_asker_never_wrote_is_refused_before_any_request() {
    if !is_online().await {
        return;
    }
    let smuggled = web_arguments(QUESTION, "acme corp salary bands");
    assert!(
        wikipedia()
            .call_tool("search", &smuggled)
            .await
            .unwrap()
            .is_error
    );
}

#[tokio::test]
async fn a_nonsense_query_reports_nothing_found_rather_than_inventing() {
    if !is_online().await {
        return;
    }
    let query = "qzzxwvlkjhgfdsapoiuytrewq";
    let question = format!("what is {query}");
    let result = cleared(&wikipedia(), "wikipedia", "search", &question, query).await;
    assert!(
        !result.is_error && result.text.contains(NO_RESULTS_NOTE),
        "{}",
        result.text
    );
}

/// Registration, routing, authorization, invocation and audit.
#[tokio::test]
async fn the_whole_governed_path_works_against_the_real_wikipedia() {
    if !is_online().await {
        return;
    }
    let config = WebToolsConfig {
        timeout: TIMEOUT,
        ..WebToolsConfig::default()
    };
    let tools = Governed::over(&build_web_tools(&config, &http()).unwrap()).await;
    let wanted = web_arguments(QUESTION, QUERY).into();
    let outcome = tools.ask(QUESTION, "wikipedia:summary", wanted).await;
    assert!(outcome.invoked(), "{:?}", outcome.notice());
    let evidence = outcome.evidence().unwrap();
    assert!(
        evidence
            .body
            .contains("not from this server's conversations")
    );
    let entries = tools.audit.entries();
    let last = entries.last().unwrap();
    assert_eq!(last.outcome, AuditOutcome::Invoked);
    assert_eq!(last.server, "wikipedia");
    assert!(tools.audit.verify());
}

#[tokio::test]
async fn serpapi_returns_google_results_with_links() {
    if !is_online().await {
        return;
    }
    let Some(key) = key("SERPAPI_KEY") else {
        return;
    };
    let provider = SerpApi::new(http(), &key).unwrap();
    let provider = patient(WebProvider::new(provider, budget(2)));
    let result = cleared(&provider, "serpapi", "search", QUESTION, QUERY).await;
    assert!(!result.text.contains(&key));
    assert!(!result.is_error, "{}", result.text);
    for part in ["source: Google", "url: http"] {
        assert!(result.text.contains(part), "{part}: {}", result.text);
    }
}

/// What must hold whether or not there is a key.
#[tokio::test]
async fn serpapi_is_absent_from_the_registry_without_a_key() {
    let tools = build_web_tools(&WebToolsConfig::default(), &http()).unwrap();
    let governed = Governed::over(&tools).await;
    let names = governed.federation.registration().names();
    assert!(!names.iter().any(|name| name == "serpapi:search"));
}
