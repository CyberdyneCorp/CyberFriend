//! Connecting out, and surviving every way an external system fails.
//!
//! The session tests run against a real MCP server: the fakes prove the degradation logic, and only a
//! real handshake proves that annotations, content blocks and error flags are read as the wire has
//! them.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::mcp_client::{
    client::{Failure, Federation, connect, truncate},
    config::{AllowedTool, FederationConfig, FederationLimits},
    session::{RemoteSessions, SessionFactory, ToolSession, effect_of},
};
use cyberfriend_core::app::authorization::{Arguments, CredentialScope, ToolEffect, ToolPermit};
use rmcp::model::ToolAnnotations;
use serde_json::json;

use super::{
    servers::{Door, serve, stateless},
    support::{
        FakeSession, Fakes, arguments, config, github, linear, names, permit, read_tool, server,
        write_tool,
    },
};

const TOOL: &str = "github:search_issues";

fn two_servers() -> FederationConfig {
    config(
        vec![github(), linear()],
        vec![
            AllowedTool::new("github", "search_issues"),
            AllowedTool::new("linear", "search"),
        ],
    )
}

fn searching() -> FakeSession {
    FakeSession::offering([read_tool("search_issues", "")])
}

async fn stack_with(session: &Arc<FakeSession>) -> Federation {
    let limits = FederationLimits {
        max_result_chars: 50,
        ..FederationLimits::default()
    };
    let allowed = vec![AllowedTool::new("github", "search_issues")];
    let config = FederationConfig::new(vec![github()], allowed, limits).unwrap();
    connect(config, &Fakes::new([("github", session)]), None)
        .await
        .unwrap()
}

async fn call(
    federation: &Federation,
) -> cyberfriend_adapters::mcp_client::client::FederatedResult {
    let permit = permit(federation, TOOL);
    federation.call(&permit, &Arguments::new(), None).await
}

#[tokio::test]
async fn an_unreachable_server_does_not_hide_a_healthy_ones_tools() {
    let linear = Arc::new(FakeSession::offering([read_tool("search", "")]));
    let fakes = Fakes::new([("linear", &linear)]);
    let federation = connect(two_servers(), &fakes, None).await.unwrap();

    assert_eq!(federation.registration().names(), names(["linear:search"]));
    assert_eq!(federation.registration().unreachable_servers, ["github"]);
    assert_eq!(
        federation.degradation_notices(),
        ["github was unavailable; its data is missing from this answer."]
    );
}

#[tokio::test(start_paused = true)]
async fn a_hanging_handshake_does_not_delay_healthy_servers() {
    let hanging = Arc::new(FakeSession {
        hang_listing: Duration::from_secs(5),
        ..FakeSession::default()
    });
    let linear = Arc::new(FakeSession::offering([read_tool("search", "")]));
    let fakes = Fakes::new([("github", &hanging), ("linear", &linear)]);
    let started = tokio::time::Instant::now();
    let federation = connect(two_servers(), &fakes, None).await.unwrap();

    assert_eq!(federation.registration().names(), names(["linear:search"]));
    assert_eq!(federation.registration().unreachable_servers, ["github"]);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_startup_error_closes_the_transports_it_opened() {
    let session = Arc::new(FakeSession::offering([read_tool("list_repos", "")]));
    let allowed = vec![AllowedTool::new("github", "search_issues")];
    let fakes = Fakes::new([("github", &session)]);
    let refused = connect(config(vec![github()], allowed), &fakes, None).await;
    assert!(refused.is_err());
    assert_eq!(*session.closed.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_successful_call_is_attributed_to_its_server() {
    let session = Arc::new(FakeSession {
        responses: [("search_issues", "#42 open".to_owned())].into(),
        ..searching()
    });
    let result = call(&stack_with(&session).await).await;

    assert!(result.ok());
    assert_eq!(result.text, "#42 open");
    assert_eq!(result.attribution(), "github (search_issues)");
    assert_eq!(result.notice(), None);
}

/// "Did not respond" and "found nothing" must never read the same.
#[tokio::test(start_paused = true)]
async fn a_call_that_exceeds_its_timeout_is_abandoned_and_disclosed() {
    let session = Arc::new(FakeSession {
        hang: Duration::from_secs(5).into(),
        ..searching()
    });
    let result = call(&stack_with(&session).await).await;

    assert_eq!(result.failure, Some(Failure::Timeout));
    assert_eq!(
        result.notice().unwrap(),
        "github did not respond in time; its data is missing from this answer."
    );
}

#[tokio::test(start_paused = true)]
async fn a_timeout_does_not_take_the_server_out_of_the_run() {
    let session = Arc::new(FakeSession {
        hang: Duration::from_secs(5).into(),
        ..searching()
    });
    let federation = stack_with(&session).await;

    assert_eq!(call(&federation).await.failure, Some(Failure::Timeout));
    *session.hang.lock().unwrap() = Duration::ZERO;
    assert!(call(&federation).await.ok());
}

#[tokio::test]
async fn a_server_dying_mid_run_degrades_rather_than_reporting_no_information() {
    let session = Arc::new(FakeSession {
        die_after: Some(1),
        ..searching()
    });
    let federation = stack_with(&session).await;

    assert!(call(&federation).await.ok());
    let second = call(&federation).await;
    assert_eq!(second.failure, Some(Failure::Unavailable));
    assert_eq!(second.text, "");
    assert_eq!(
        federation.degradation_notices(),
        ["github stopped responding during this run; its data may be incomplete."]
    );

    // Further calls do not reach a dead server again.
    let third = call(&federation).await;
    assert_eq!(third.failure, Some(Failure::Unavailable));
    assert_eq!(session.call_names(), ["search_issues", "search_issues"]);
}

#[tokio::test]
async fn a_tool_error_is_a_failure_not_an_empty_result() {
    let session = Arc::new(FakeSession {
        errors: vec!["search_issues"],
        ..searching()
    });
    let result = call(&stack_with(&session).await).await;
    assert_eq!(result.failure, Some(Failure::ToolError));
    assert_eq!(
        result.notice().unwrap(),
        "github reported an error for search_issues."
    );
}

#[tokio::test]
async fn an_oversized_result_is_truncated_and_the_answer_says_so() {
    let session = Arc::new(FakeSession {
        responses: [("search_issues", "x".repeat(500))].into(),
        ..searching()
    });
    let result = call(&stack_with(&session).await).await;

    assert!(result.truncated);
    assert_eq!(result.text, format!("{}\n[... truncated]", "x".repeat(50)));
    assert_eq!(
        result.notice().unwrap(),
        "The result from github was truncated to fit."
    );
    // The model cannot read a clipped list as a complete one.
    assert!(result.as_evidence().render().contains("truncated"));
}

#[test]
fn truncate_reports_whether_anything_was_dropped() {
    assert_eq!(truncate("short".into(), 10), ("short".into(), false));
    let clipped = ("0123\n[... truncated]".into(), true);
    assert_eq!(truncate("0123456789".into(), 4), clipped);
}

#[tokio::test]
async fn a_call_to_a_server_that_never_connected_fails_closed() {
    let federation = connect(two_servers(), &Fakes::default(), None)
        .await
        .unwrap();
    let permit = ToolPermit {
        qualified_name: TOOL.into(),
        server: "github".into(),
        tool: "search_issues".into(),
        effect: ToolEffect::ReadOnly,
        credential: CredentialScope::NarrowReadOnly,
        mutation_enabled: false,
        personal: false,
    };
    let result = federation.call(&permit, &Arguments::new(), None).await;
    assert_eq!(result.failure, Some(Failure::Unavailable));
}

#[tokio::test]
async fn closing_the_federation_closes_every_session() {
    let (first, second) = (
        Arc::new(searching()),
        Arc::new(FakeSession::offering([read_tool("search", "")])),
    );
    let fakes = Fakes::new([("github", &first), ("linear", &second)]);
    let federation = connect(two_servers(), &fakes, None).await.unwrap();
    federation.aclose().await;
    assert_eq!(*first.closed.lock().unwrap(), 1);
    assert_eq!(*second.closed.lock().unwrap(), 1);
}

#[tokio::test]
async fn session_adapter_against_a_real_mcp_server() {
    let probe = serve(stateless(), Door::open()).await;
    let session = RemoteSessions
        .open(&server("probe", &probe.mcp(), 5.0))
        .await
        .unwrap();
    let discovered = session.list_tools().await.unwrap();
    let effect = |name: &str| {
        let tool = discovered.iter().find(|tool| tool.name == name);
        tool.unwrap().effect
    };
    assert_eq!(effect("search_issues"), ToolEffect::ReadOnly);
    // The server annotated nothing, so it is undetermined, and behaves as mutating.
    assert_eq!(effect("close_issue"), ToolEffect::Undetermined);
    assert!(effect("close_issue").mutates());

    let result = session
        .call_tool("search_issues", &arguments(json!({"q": "auth"})))
        .await
        .unwrap();
    // The image between the two text blocks is not read.
    assert_eq!(result.text, "issue matching auth\nsecond line");
    assert!(!result.is_error);
    let broken = session.call_tool("broken", &Arguments::new()).await;
    assert!(broken.unwrap().is_error);
    session.close().await;
}

#[tokio::test]
async fn federation_end_to_end_against_a_real_mcp_server() {
    let probe = serve(stateless(), Door::open()).await;
    let config = config(
        vec![server("probe", &probe.mcp(), 5.0)],
        vec![AllowedTool::new("probe", "search_issues")],
    );
    let federation = connect(config, &RemoteSessions, None).await.unwrap();
    // `close_issue` exists on the server and is deliberately absent here.
    let registered = federation.registration().names();
    assert_eq!(registered, names(["probe:search_issues"]));
    let permit = permit(&federation, "probe:search_issues");
    let result = federation
        .call(&permit, &arguments(json!({"q": "login"})), None)
        .await;
    assert!(result.ok());
    assert!(result.text.contains("issue matching login"));
    federation.aclose().await;
}

#[test]
fn effect_of_reads_a_missing_hint_as_undetermined() {
    let hint = |value| ToolAnnotations::new().read_only(value);
    assert_eq!(effect_of(None), ToolEffect::Undetermined);
    assert_eq!(
        effect_of(Some(&ToolAnnotations::new())),
        ToolEffect::Undetermined
    );
    assert_eq!(effect_of(Some(&hint(true))), ToolEffect::ReadOnly);
    assert_eq!(effect_of(Some(&hint(false))), ToolEffect::Mutating);
}

#[test]
fn mcp_tool_session_is_a_tool_session() {
    fn is_session<T: ToolSession>() {}
    is_session::<cyberfriend_adapters::mcp_client::session::McpToolSession>();
}

#[test]
fn write_tool_helper_is_mutating() {
    assert!(write_tool("x", "").effect.mutates());
}
