//! Whether the model is asked for a tool call, and whether the call reaches a server.
use std::sync::Arc;

use cyberfriend_core::{
    app::reasoning::{
        agent_loop::{FEDERATION_CALL, ReasoningLoop},
        capabilities::MissingCapabilityError,
        fixed::CorrectiveDriver,
        ports::{
            ChatModel, JsonCompletion, TextCompletion, ToolCall, ToolCapableChat, ToolCompletion,
            ToolDefinition,
        },
        service::LoopPath,
        stages::ModelToolProposer,
        verdicts::Verdict,
    },
    testing::reasoning::{
        CitingSynthesizer, FakePlanner, FakeRetrieval, RecordingModel, ScriptedCritic, question,
    },
};
use cyberfriend_server::composition::{
    Edges, build_answer_stack, build_chat_model, build_federation, build_tool_proposer,
    outbound_http,
};
use serde_json::json;

use crate::support::{
    FakeSession, arguments, capture_logs, edges_with, events, logged, read_tool, settings,
};

const ISSUES: (&str, &str) = ("FEDERATION_SERVERS", "issues=inproc://issues");
const SEARCH: (&str, &str) = ("FEDERATION_TOOL_ALLOWLIST", "issues:search:ro");
const QUESTION: &str = "what did the issue tracker say about deploys";

fn wants_search() -> Arc<RecordingModel> {
    RecordingModel::proposing(ToolCompletion {
        call: Some(ToolCall {
            name: "issues:search".into(),
            arguments: arguments(json!({"query": "deploys"})),
            call_id: "c1".into(),
        }),
        ..ToolCompletion::default()
    })
}

fn tracker() -> Arc<FakeSession> {
    Arc::new(FakeSession {
        tools: vec![read_tool("search", "search the issue tracker")],
        answer: Some("ISSUE-12: the deploy was rolled back"),
        ..FakeSession::default()
    })
}

/// Not a fake surface: the router, the registration and a real guarded invoker over a fake server,
/// driven by a real loop. The object the loop is handed in production reaches a server.
#[tokio::test]
async fn the_composition_root_builds_a_surface_that_can_actually_call() {
    let session = tracker();
    let proposer = ModelToolProposer::new(wants_search());
    let federated = settings(&[ISSUES, SEARCH]);
    let edges = edges_with("issues", &session);
    let tools = build_federation(&federated, &edges, Some(proposer), None).await;

    let writer = Arc::new(CitingSynthesizer::default());
    let retrieval = FakeRetrieval::serving([Vec::new()]);
    let critic = ScriptedCritic::saying(&[Verdict::Unanswerable]);
    let run = ReasoningLoop::new(
        CorrectiveDriver::new(retrieval, critic),
        FakePlanner::planning(&["what is in the tracker"]),
        writer.clone(),
    );
    let run = run.with_tools(tools.unwrap().unwrap().surface);
    let outcome = run.run(&question(QUESTION), true).await.unwrap();

    assert_eq!(session.call_names(), ["search"]);
    let decisions = outcome.record.decisions_named(FEDERATION_CALL);
    let decisions: Vec<_> = decisions.iter().map(|d| d.outcome()).collect();
    assert_eq!(decisions, ["tool_requested", "invoked"]);
    let seen = writer.seen.get();
    let external = seen.iter().filter(|item| !item.from_corpus());
    let sources: Vec<_> = external.map(|item| &*item.source_system).collect();
    assert_eq!(sources, ["issues"]);
    let cited: Vec<_> = outcome
        .answer
        .citations
        .iter()
        .map(|c| &*c.source_system)
        .collect();
    assert_eq!(cited, ["issues"]);
}

/// A chat whose tool-calling handle is another model, as in production.
struct Caller(Arc<RecordingModel>);

#[async_trait::async_trait]
impl ChatModel for Caller {
    async fn complete_json(
        &self,
        _system: &str,
        _user: &str,
        _schema: &serde_json::Value,
        _schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        anyhow::bail!("not asked")
    }

    async fn complete_text(&self, _system: &str, _user: &str) -> anyhow::Result<TextCompletion> {
        anyhow::bail!("not asked")
    }

    async fn complete_with_tools(
        &self,
        _system: &str,
        _user: &str,
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        anyhow::bail!("not asked")
    }
}

impl ToolCapableChat for Caller {
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError> {
        Ok(self.0.clone())
    }
}

/// A surface with no proposer offers tools and calls none, and every log line looks the same. So
/// this asks the surface the bot's stack holds for a proposal, and has it make the call.
#[tokio::test]
async fn the_bot_s_answer_stack_builds_a_proposer_and_hands_it_to_federation() {
    let session = tracker();
    let edges = Edges {
        chat: Arc::new(Caller(wants_search())),
        ..edges_with("issues", &session)
    };
    capture_logs();
    let stack = build_answer_stack(&settings(&[ISSUES, SEARCH]), false, &edges).await;
    let surface = stack.unwrap().federation.unwrap().surface;
    let log = logged();
    assert!(events(&log, "composition.federation.offer_only").is_empty());
    assert_eq!(
        events(&log, "composition.answer_stack")[0]["federated_tool_calls"],
        true
    );
    let tools: Vec<_> = surface
        .offer(QUESTION)
        .iter()
        .map(|t| t.definition())
        .collect();
    let proposed = surface.propose(QUESTION, &tools).await.unwrap();
    assert_eq!(proposed.call.unwrap().name, "issues:search");
}

/// Federation widens where answers come from; it is no prerequisite. Somebody else's capability must
/// not be a condition of answering questions about Discord.
#[test]
fn a_model_that_cannot_call_tools_disables_calling_rather_than_the_bot() {
    let chat_only = settings(&[
        ("CHAT_MODEL", "local-llama"),
        ("CHAT_MODEL_CAPABILITIES", "chat structured_output"),
        ISSUES,
    ]);
    let chat = build_chat_model(&chat_only, &outbound_http().unwrap()).unwrap();
    capture_logs();
    assert!(build_tool_proposer(&chat_only, &chat).is_none());
    let said = events(&logged(), "composition.federation.tool_calling_unavailable");
    assert_eq!(said[0]["level"], "ERROR");
}

#[test]
fn a_deployment_that_federates_nothing_asks_for_no_tool_handle() {
    let plain = settings(&[]);
    let chat = build_chat_model(&plain, &outbound_http().unwrap()).unwrap();
    assert!(build_tool_proposer(&plain, &chat).is_none());
}

#[test]
fn a_tool_calling_model_yields_a_proposer() {
    let federating = settings(&[
        (
            "CHAT_MODEL_CAPABILITIES",
            "chat structured_output tool_calling",
        ),
        ISSUES,
    ]);
    let chat = build_chat_model(&federating, &outbound_http().unwrap()).unwrap();
    assert!(build_tool_proposer(&federating, &chat).is_some());
}
