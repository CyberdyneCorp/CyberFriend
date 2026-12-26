//! Usage in the exported batch, and the price table Langfuse is given.
use std::sync::Arc;

use chrono::{SecondsFormat, TimeDelta};
use cyberfriend_adapters::{
    http::{HttpError, Request, Response},
    tracing::{
        langfuse::LangfuseTracer,
        langfuse_models::{LangfuseModelSync, ModelPrice, Synced, load_price_table},
    },
};
use cyberfriend_core::{
    app::reasoning::{
        agent_loop::ReasoningLoop,
        budgets::{ModelUsage, Spend, ToolUsage},
        capabilities::Stage,
        contract::{RunTrace, RunTracer},
        fixed::CorrectiveDriver,
        ports::{ChatModel, ToolCall, ToolCompletion},
        service::LoopPath,
        tracing::OptOutAwareTracer,
        verdicts::Verdict,
    },
    testing::{
        Shared,
        builders::t0,
        optout_registry::FakeRegistry,
        reasoning::{
            CitingSynthesizer, FakePlanner, FakeRetrieval, ScriptedCritic, asker, evidence,
            question,
        },
        tool_surface::{ScriptedSurface, object},
        traces::{CapturingTracer, run_trace},
    },
};
use serde_json::{Value, json};

use super::support::{FakeServer, accepting, chat, project, saying};

const WALLET: &str = "0xcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

/// Regression: without the name no call could be priced.
#[tokio::test]
async fn the_chat_adapter_names_its_model_on_every_completion() {
    let server = FakeServer::answering(&saying("{}"));
    let chat = chat(&server, Stage::Evaluate);
    let schema = json!({"type": "object"});
    let read = chat.complete_json("s", "u", &schema, "n").await.unwrap();
    let written = chat.complete_text("s", "u").await.unwrap();
    let called = chat.complete_with_tools("s", "u", &[]).await.unwrap();
    for model in [read.model, written.model, called.model] {
        assert_eq!(model, "local-qwen3");
    }
}

// --- what the batch carries ------------------------------------------------

fn spend() -> Spend {
    let after = |seconds| t0() + TimeDelta::seconds(seconds);
    let model = |stage: &str, model: &str, input_tokens, output_tokens, took| ModelUsage {
        stage: stage.into(),
        model: model.into(),
        input_tokens,
        output_tokens,
        started_at: t0(),
        ended_at: after(took),
    };
    let tool = |name: &str, outcome: &str, failed, took| ToolUsage {
        name: name.into(),
        outcome: outcome.into(),
        failed,
        started_at: t0(),
        ended_at: after(took),
    };
    Spend {
        model_calls: 2,
        tool_calls: 1,
        prompt_tokens: 300,
        completion_tokens: 50,
        models: vec![
            model("plan", "gpt-4o", 100, 20, 1),
            model("synthesis", "chat-v1", 200, 30, 2),
        ],
        tools: vec![
            tool("chain:balance", "invoked", false, 3),
            tool("chain:activity", "call_failed", true, 4),
        ],
        ..Spend::default()
    }
}

fn spending(spend: Spend) -> RunTrace {
    let mut run = run_trace(asker());
    run.record.spend = spend;
    run
}

/// The events of the one request an export makes: generations and spans ride in the trace's own.
async fn batch(run: &RunTrace) -> Vec<Value> {
    let server = accepting();
    let project = project(server.clone()).with_environment("staging");
    LangfuseTracer::new(project).trace(run).await.unwrap();
    assert_eq!(server.calls(), 1);
    let mut bodies = server.bodies();
    let Value::Array(events) = bodies[0]["batch"].take() else {
        panic!("no batch")
    };
    events
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn the_batch_holds_the_trace_a_generation_per_call_and_a_span_per_tool() {
    let events = batch(&spending(spend())).await;
    let expected = [
        "trace-create",
        "generation-create",
        "generation-create",
        "span-create",
        "span-create",
    ];
    assert_eq!(kinds(&events), expected);
    let bodies: Vec<_> = events.iter().map(|event| &event["body"]).collect();
    assert!(bodies[1..].iter().all(|b| b["traceId"] == bodies[0]["id"]));
    assert_eq!(bodies[0]["metadata"]["completion_tokens"], 50);

    let at = |seconds| {
        let moment = t0() + TimeDelta::seconds(seconds);
        moment.to_rfc3339_opts(SecondsFormat::Secs, false)
    };
    let (plan, synthesis) = (bodies[1], bodies[2]);
    assert_eq!(
        (&plan["name"], &plan["model"]),
        (&json!("plan"), &json!("gpt-4o"))
    );
    assert_eq!(plan["usageDetails"], json!({"input": 100, "output": 20}));
    assert_eq!(plan["startTime"], at(0));
    assert_eq!(synthesis["model"], "chat-v1");
    assert_eq!(
        synthesis["usageDetails"],
        json!({"input": 200, "output": 30})
    );

    let (ok, failed) = (bodies[3], bodies[4]);
    assert_eq!(ok["name"], "chain:balance");
    assert_eq!(ok["level"], "DEFAULT");
    assert_eq!(ok["statusMessage"], "invoked");
    assert_eq!(ok["endTime"], at(3));
    assert_eq!(failed["level"], "ERROR");
    assert_eq!(failed["statusMessage"], "call_failed");
}

/// Regression: Langfuse stores an observation without an environment as "default", so the usage
/// view, which filters by ours, found nothing in production.
#[tokio::test]
async fn every_observation_carries_the_traces_environment() {
    let events = batch(&spending(spend())).await;
    assert_eq!(events.len(), 5);
    assert!(events.iter().all(|e| e["body"]["environment"] == "staging"));
}

#[tokio::test]
async fn a_generation_with_no_known_model_omits_the_field() {
    let mut unnamed = spend().models.remove(0);
    unnamed.model = String::new();
    let spend = Spend {
        models: vec![unnamed],
        ..Spend::default()
    };
    let events = batch(&spending(spend)).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["body"].get("model"), None);
}

#[tokio::test]
async fn a_run_with_no_calls_is_the_trace_alone() {
    let events = batch(&spending(Spend::default())).await;
    assert_eq!(kinds(&events), ["trace-create"]);
}

/// End to end: a loop run whose tool call carries a wallet, through the tracer.
#[tokio::test]
async fn tool_arguments_are_never_exported() {
    let wants = ToolCompletion {
        call: Some(ToolCall {
            name: "issues:search".into(),
            arguments: object(json!({"query": "deploys", "wallet": WALLET})),
            call_id: String::new(),
        }),
        model: "chat-v1".into(),
        ..ToolCompletion::default()
    };
    let surface = ScriptedSurface {
        completion: Ok(wants),
        ..ScriptedSurface::default()
    };
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let driver = CorrectiveDriver::new(retrieval, ScriptedCritic::saying(&[Verdict::Sufficient]));
    let planner = FakePlanner::planning(&["what is in the tracker"]);
    let loop_ = ReasoningLoop::new(driver, planner, Arc::new(CitingSynthesizer::default()));
    let loop_ = loop_.with_tools(Arc::new(surface));
    let asked = question("what did the tracker say");
    let outcome = loop_.run(&asked, true).await.unwrap();

    let run = RunTrace {
        question: asked,
        answer: outcome.answer,
        record: outcome.record,
        evidence: Vec::new(),
        language: String::new(),
    };
    let events = batch(&run).await;
    let spans = events.iter().filter(|e| e["type"] == "span-create");
    let spans: Vec<_> = spans.map(|e| &e["body"]).collect();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0]["name"], "issues:search");
    assert_eq!(
        (spans[0].get("input"), spans[0].get("arguments")),
        (None, None)
    );
    let wire = json!(events).to_string();
    assert!(!wire.contains(WALLET) && !wire.contains("deploys"));
}

#[tokio::test]
async fn an_opted_out_asker_is_still_not_exported_with_usage() {
    let inner = Arc::new(CapturingTracer::default());
    let registry = Arc::new(FakeRegistry::default());
    let tracer = OptOutAwareTracer::new(inner.clone(), registry.clone());
    registry.excluded.lock().insert(asker());
    tracer.trace(&spending(spend())).await.unwrap();
    assert!(inner.0.lock().is_empty());
    registry.excluded.lock().clear();
    tracer.trace(&spending(spend())).await.unwrap();
    assert_eq!(inner.0.lock().len(), 1);
}

// --- model prices ----------------------------------------------------------

/// Langfuse's `/api/public/models`, in memory.
#[derive(Default)]
pub struct FakeModels {
    pub rows: Shared<Vec<Value>>,
    pub created: Shared<Vec<Value>>,
    pub deleted: Shared<Vec<String>>,
}

impl FakeModels {
    pub fn holding(rows: impl IntoIterator<Item = Value>) -> Arc<Self> {
        Arc::new(Self {
            rows: Shared::new(rows.into_iter().collect()),
            ..Self::default()
        })
    }

    pub fn sync(self: &Arc<Self>) -> LangfuseModelSync {
        let models = self.clone();
        let handle = move |request: &Request| -> Result<Response, HttpError> {
            Ok(Response::json(200, &models.answer(request)))
        };
        LangfuseModelSync::new(project(Arc::new(handle)))
    }

    fn answer(&self, request: &Request) -> Value {
        match request.method.as_str() {
            "GET" => json!({"data": self.rows.get(), "meta": {"totalPages": 1}}),
            "DELETE" => {
                let id = request.url.path().rsplit('/').next().unwrap();
                self.deleted.lock().push(id.into());
                self.rows.lock().retain(|row| row["id"] != id);
                json!({})
            }
            _ => {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                self.created.lock().push(body.clone());
                let mut row = body.clone();
                row["id"] = json!(format!("new-{}", self.created.lock().len()));
                row["isLangfuseManaged"] = json!(false);
                self.rows.lock().push(row);
                body
            }
        }
    }
}

const PATTERN: &str = "(?i)^(chat-v1)$";

fn price() -> ModelPrice {
    ModelPrice {
        model_name: "chat-v1".into(),
        match_pattern: PATTERN.into(),
        input_price: 1e-06,
        output_price: 2e-06,
    }
}

async fn synced(fake: &Arc<FakeModels>, dry_run: bool) -> Vec<(String, Synced)> {
    let synced = fake.sync().sync(&[price()], dry_run).await;
    synced.unwrap().into_iter().collect()
}

fn came_to(result: Synced) -> [(String, Synced); 1] {
    [("chat-v1".into(), result)]
}

#[tokio::test]
async fn a_missing_model_is_created_and_a_second_run_changes_nothing() {
    let fake = FakeModels::holding([]);
    assert_eq!(synced(&fake, false).await, came_to(Synced::Created));
    let created = json!({
        "modelName": "chat-v1",
        "matchPattern": PATTERN,
        "unit": "TOKENS",
        "inputPrice": 1e-06,
        "outputPrice": 2e-06,
    });
    assert_eq!(fake.created.get(), [created]);
    assert_eq!(synced(&fake, false).await, came_to(Synced::Unchanged));
    assert_eq!(fake.created.lock().len(), 1);
}

#[tokio::test]
async fn a_changed_price_replaces_ours_and_leaves_langfuses_own() {
    let fake = FakeModels::holding([
        json!({
            "id": "ours", "modelName": "chat-v1", "matchPattern": PATTERN,
            "inputPrice": "0.000005", "outputPrice": "0.000002", "isLangfuseManaged": false,
        }),
        json!({
            "id": "managed", "modelName": "chat-v1", "matchPattern": "x",
            "inputPrice": 1, "outputPrice": 1, "isLangfuseManaged": true,
        }),
    ]);
    assert_eq!(synced(&fake, false).await, came_to(Synced::Updated));
    assert_eq!(fake.deleted.get(), ["ours"]);
    assert_eq!(fake.created.lock().len(), 1);
}

#[tokio::test]
async fn a_dry_run_changes_nothing() {
    let fake = FakeModels::holding([]);
    assert_eq!(synced(&fake, true).await, came_to(Synced::Created));
    assert!(fake.created.lock().is_empty());
}

/// The table that `scripts/langfuse_models.py` reads too.
pub fn checked_in_table() -> Vec<ModelPrice> {
    let table = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/langfuse_model_prices.json"
    );
    load_price_table(table.as_ref()).unwrap()
}

#[test]
fn the_checked_in_table_loads_as_per_token_prices() {
    let prices = checked_in_table();
    let named = |name: &str| prices.iter().find(|price| price.model_name == name);
    assert!(named("chat-v1").is_some());
    let transcribe = named("gpt-4o-mini-transcribe").unwrap();
    assert_eq!(transcribe.input_price.to_bits(), (3.0f64 / 1e6).to_bits());
    // Langfuse prices these itself; a row here would shadow its table.
    for managed in ["gpt-4o", "text-embedding-3-small"] {
        assert!(named(managed).is_none(), "{managed}");
    }
}
