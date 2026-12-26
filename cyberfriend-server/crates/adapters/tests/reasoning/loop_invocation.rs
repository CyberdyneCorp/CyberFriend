//! The reasoning loop against a real router, registration and guarded invoker over a fake server.
//!
//! What the loop does with a scripted surface is tested in the core file of this name. The surface
//! here is the one composition builds, reduced to its two calls.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::mcp_client::routing::RoutedTools;
use cyberfriend_core::{
    app::{
        audit::{AuditOutcome, AuditTrail},
        authorization::{ActionOrigin, InvocationRequest, ToolEffect},
        reasoning::{
            agent_loop::{FEDERATION_CALL, ReasoningLoop},
            contract::{RunOutcome, RunStatus},
            fixed::CorrectiveDriver,
            ports::{
                ExternalTool, FederatedSurface, ToolCall, ToolCompletion, ToolDefinition,
                ToolOutcome, ToolSurface,
            },
            service::LoopPath,
            stages::ModelToolProposer,
            verdicts::Verdict,
        },
    },
    testing::{
        reasoning::{
            CitingSynthesizer, FakePlanner, FakeRetrieval, RecordingModel, ScriptedCritic,
            evidence, question,
        },
        tool_surface::object,
    },
};
use serde_json::json;

use super::federation::{FakeSession, Stack, build_stack, declared, read_tool, server};

/// Offers what the router finds relevant, and takes every call to the invoker.
struct Routed {
    stack: Stack,
    proposer: ModelToolProposer,
}

impl Routed {
    fn tools(&self, question: &str) -> RoutedTools {
        self.stack.route(question)
    }
}

impl ToolSurface for Routed {
    fn offer(&self, question: &str) -> Vec<ExternalTool> {
        let offered =
            |tool: cyberfriend_adapters::mcp_client::registry::RegisteredTool| ExternalTool {
                input_schema: tool.input_schema.clone(),
                ..ExternalTool::new(tool.permit.qualified_name.clone(), tool.permit.server)
            };
        self.tools(question)
            .tools
            .into_iter()
            .map(offered)
            .collect()
    }

    fn federated(&self) -> Option<&dyn FederatedSurface> {
        Some(self)
    }
}

#[async_trait]
impl FederatedSurface for Routed {
    async fn propose(
        &self,
        question: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.proposer.propose(question, tools).await
    }

    async fn invoke(&self, request: InvocationRequest) -> anyhow::Result<ToolOutcome> {
        let routed = self.tools(&request.question);
        let outcome = self.stack.invoker.invoke(&request, &routed).await?;
        let Some(evidence) = outcome.evidence() else {
            return Ok(ToolOutcome::default());
        };
        Ok(ToolOutcome {
            invoked: true,
            source_system: "issues".into(),
            text: evidence.body,
            ..ToolOutcome::default()
        })
    }
}

struct Run {
    outcome: RunOutcome,
    surface: Arc<Routed>,
    session: Arc<FakeSession>,
    writer: Arc<CitingSynthesizer>,
}

impl Run {
    /// One question about the tracker, answered by a model that asks to search it for `query`.
    async fn searching(query: &str, corpus: &[i64], verdict: Verdict) -> Self {
        let mut session = FakeSession::offering([read_tool("search", "search the issue tracker")]);
        let found = "ISSUE-12: the deploy was rolled back".to_owned();
        session.responses.insert("search", found);
        let session = Arc::new(session);
        let allowed = vec![declared("issues", "search", ToolEffect::ReadOnly)];
        let server = server("issues", "https://issues.example/mcp", 1.0);
        let stack = build_stack(server, allowed, &session).await.unwrap();
        let model = RecordingModel::proposing(ToolCompletion {
            call: Some(ToolCall {
                name: "issues:search".into(),
                arguments: object(json!({"query": query})),
                call_id: "c1".into(),
            }),
            ..ToolCompletion::default()
        });
        let proposer = ModelToolProposer::new(model);
        let surface = Arc::new(Routed { stack, proposer });

        let writer = Arc::new(CitingSynthesizer::default());
        let windows = corpus.iter().copied().map(evidence).collect();
        let retrieval = FakeRetrieval::serving([windows]);
        let driver = CorrectiveDriver::new(retrieval, ScriptedCritic::saying(&[verdict]));
        let planner = FakePlanner::planning(&["what is in the tracker"]);
        let loop_ = ReasoningLoop::new(driver, planner, writer.clone());
        let loop_ = loop_.with_tools(surface.clone());
        let asked = question("what did the issue tracker say about deploys");
        Self {
            outcome: loop_.run(&asked, true).await.unwrap(),
            surface,
            session,
            writer,
        }
    }

    fn decisions(&self) -> Vec<&str> {
        let decisions = self.outcome.record.decisions_named(FEDERATION_CALL);
        decisions.iter().map(|d| d.outcome()).collect()
    }
}

#[tokio::test]
async fn a_requested_call_reaches_the_server_and_is_cited() {
    let run = Run::searching("deploys", &[], Verdict::Unanswerable).await;
    assert_eq!(run.session.call_names(), ["search"]);
    assert_eq!(run.decisions(), ["tool_requested", "invoked"]);
    let seen = run.writer.seen.get();
    let external = seen.iter().filter(|item| !item.from_corpus());
    let sources: Vec<_> = external.map(|item| &*item.source_system).collect();
    assert_eq!(sources, ["issues"]);
    let citations = &run.outcome.answer.citations;
    let cited: Vec<_> = citations.iter().map(|c| &*c.source_system).collect();
    assert_eq!(cited, ["issues"]);
}

/// Both are properties of going through the invoker rather than of the loop remembering to, which
/// is why the loop has no other route.
#[tokio::test]
async fn the_call_that_reached_the_server_is_in_the_audit_trail() {
    let run = Run::searching("deploys", &[1], Verdict::Sufficient).await;
    let entries = run.surface.stack.audit.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].qualified_name, "issues:search");
    assert_eq!(entries[0].outcome, AuditOutcome::Invoked);
    let origin = ActionOrigin::RequesterRequest.as_str();
    assert_eq!(entries[0].origin, origin);
}

/// Clearance is minted inside the invoker, from the asker's words. The loop is not told: it gets a
/// call that produced nothing, like any other.
#[tokio::test]
async fn a_query_the_asker_never_wrote_is_refused_and_the_run_survives() {
    let run = Run::searching("q3 renewal numbers", &[1], Verdict::Sufficient).await;
    assert!(run.session.call_names().is_empty());
    assert_eq!(run.decisions(), ["tool_requested", "not_invoked"]);
    assert_eq!(run.outcome.record.status, RunStatus::Answered);
}
