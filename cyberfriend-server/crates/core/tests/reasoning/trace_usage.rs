//! What a run spent, call by call: the ledger, the stages and the loop.
//!
//! The batch these become, and the price table, are tested with the Langfuse adapter.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        clock::{Clock, system_clock},
        reasoning::{
            agent_loop::{FEDERATION_CALL, PLAN_STAGE, ReasoningLoop},
            budgets::{Budget, BudgetLedger, ModelCharge, ModelUsage, ToolUsage},
            contract::RunOutcome,
            evidence::EvidenceLedger,
            fixed::{CorrectiveDriver, SUFFICIENCY, SYNTHESIS_STAGE, write_answer},
            ports::{
                ChatModel, Critic, JsonCompletion, Plan, Planner, PromptContext, Synthesizer,
                TextCompletion, ToolCall, ToolCompletion, ToolDefinition, ToolOutcome,
            },
            service::LoopPath,
            stages::{ModelCritic, ModelPlanner, ModelSynthesizer},
            verdicts::Verdict,
        },
    },
    domain::search::SearchQuery,
    testing::{
        Shared,
        builders::t0,
        reasoning::{CitingSynthesizer, FakeRetrieval, ScriptedCritic, evidence, question},
        tool_surface::{ScriptedSurface, object},
    },
};
use serde_json::{Value, json};

const WALLET: &str = "0xcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

/// A wall clock that moves a second each time it is read.
fn ticking() -> Clock {
    let reads = Shared::new(0);
    Arc::new(move || {
        let mut reads = reads.lock();
        *reads += 1;
        t0() + TimeDelta::seconds(*reads)
    })
}

fn second(n: i64) -> DateTime<Utc> {
    t0() + TimeDelta::seconds(n)
}

/// Structured answers that name a model and spend tokens.
struct JsonChat(Value);

fn answering(data: Value) -> Arc<JsonChat> {
    Arc::new(JsonChat(data))
}

#[async_trait]
impl ChatModel for JsonChat {
    async fn complete_json(
        &self,
        _: &str,
        _: &str,
        _: &Value,
        _: &str,
    ) -> anyhow::Result<JsonCompletion> {
        Ok(JsonCompletion {
            data: object(self.0.clone()),
            prompt_tokens: 120,
            completion_tokens: 34,
            model: "gpt-4o".into(),
        })
    }

    async fn complete_text(&self, _: &str, _: &str) -> anyhow::Result<TextCompletion> {
        panic!("not used")
    }

    async fn complete_with_tools(
        &self,
        _: &str,
        _: &str,
        _: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        panic!("not used")
    }
}

/// A planner whose plan names its model and spends output tokens.
struct CostedPlanner;

#[async_trait]
impl Planner for CostedPlanner {
    async fn plan(&self, _: &str, _: usize, _: &PromptContext) -> anyhow::Result<Plan> {
        Ok(Plan {
            sub_questions: vec!["what is in the tracker".into()],
            model_calls: 1,
            prompt_tokens: 50,
            completion_tokens: 7,
            model: "planner-v1".into(),
        })
    }
}

// --- the ledger and the stages -----------------------------------------

#[test]
fn the_ledger_records_one_usage_per_model_call() {
    let mut ledger = BudgetLedger::with_clock(Budget::DEFAULT, ticking());
    let started_at = Some(ledger.now());
    ledger.charge_model_call(ModelCharge {
        stage: "plan",
        model: "gpt-4o",
        prompt_tokens: 100,
        completion_tokens: 20,
        started_at,
        ..ModelCharge::default()
    });
    let spend = ledger.spend();
    let totals = (
        spend.prompt_tokens,
        spend.completion_tokens,
        spend.model_calls,
    );
    assert_eq!(totals, (100, 20, 1));
    let usage = ModelUsage {
        stage: "plan".into(),
        model: "gpt-4o".into(),
        input_tokens: 100,
        output_tokens: 20,
        started_at: second(1),
        ended_at: second(2),
    };
    assert_eq!(spend.models, [usage]);
}

#[test]
fn a_stage_answered_without_a_model_leaves_no_usage() {
    let mut ledger = BudgetLedger::with_clock(Budget::DEFAULT, system_clock());
    ledger.charge_model_call(ModelCharge {
        stage: SUFFICIENCY,
        calls: 0,
        ..ModelCharge::default()
    });
    assert!(ledger.spend().models.is_empty());
    assert_eq!(ledger.spend().model_calls, 0);
}

#[test]
fn a_tool_call_is_recorded_by_name_and_outcome_only() {
    let mut ledger = BudgetLedger::with_clock(Budget::DEFAULT, ticking());
    let started_at = ledger.now();
    ledger.record_tool("issues:search", "call_failed", true, started_at);
    let usage = ToolUsage {
        name: "issues:search".into(),
        outcome: "call_failed".into(),
        failed: true,
        started_at: second(1),
        ended_at: second(2),
    };
    assert_eq!(ledger.spend().tools, [usage]);
}

#[tokio::test]
async fn the_planner_keeps_completion_tokens_and_model() {
    let planner = ModelPlanner::new(answering(json!({"sub_questions": ["a"]})), system_clock());
    let plan = planner
        .plan("q", 3, &PromptContext::default())
        .await
        .unwrap();
    assert_eq!((plan.prompt_tokens, plan.completion_tokens), (120, 34));
    assert_eq!(plan.model, "gpt-4o");
}

fn writer() -> ModelSynthesizer {
    let answer = answering(json!({"text": "t", "cited_window_ids": [1]}));
    ModelSynthesizer::new(answer, system_clock())
}

#[tokio::test]
async fn the_synthesizer_keeps_completion_tokens_and_model() {
    let context = PromptContext::default();
    let grounded = writer().synthesize("q", &[evidence(1)], &context).await;
    let grounded = grounded.unwrap();
    assert_eq!(
        (grounded.completion_tokens, &*grounded.model),
        (34, "gpt-4o")
    );
}

#[tokio::test]
async fn the_critic_keeps_completion_tokens_and_model() {
    let verdict = json!({"verdict": "sufficient", "score": 0.9, "suggested_query": ""});
    let critic = ModelCritic::new(answering(verdict));
    let query = SearchQuery::new("q");
    let assessment = critic.assess("q", &query, &[evidence(1)]).await.unwrap();
    assert_eq!(
        (assessment.completion_tokens, &*assessment.model),
        (34, "gpt-4o")
    );
}

/// Regression: the synthesis dropped completion tokens, so no cost could be computed.
#[tokio::test]
async fn write_answer_records_the_synthesis_call_with_its_completion_tokens() {
    let mut held = EvidenceLedger::default();
    held.add([evidence(1)], None);
    let mut ledger = BudgetLedger::new(Budget::DEFAULT);
    let mut decisions = Vec::new();
    let asked = question("what happened");
    let writer = writer();
    let written = write_answer(&writer, &asked, &held, &mut ledger, &mut decisions, false);
    written.await.unwrap();
    let spend = ledger.spend();
    assert_eq!(spend.models.len(), 1);
    let usage = &spend.models[0];
    assert_eq!((&*usage.stage, &*usage.model), (SYNTHESIS_STAGE, "gpt-4o"));
    assert_eq!((usage.input_tokens, usage.output_tokens), (120, 34));
}

async fn looped(surface: ScriptedSurface) -> RunOutcome {
    let retrieval = FakeRetrieval::serving([vec![evidence(1)]]);
    let critic = ScriptedCritic::saying(&[Verdict::Sufficient]);
    let writer = Arc::new(CitingSynthesizer::default());
    let driver = CorrectiveDriver::new(retrieval, critic);
    let loop_ = ReasoningLoop::new(driver, Arc::new(CostedPlanner), writer);
    let loop_ = loop_.with_tools(Arc::new(surface));
    let asked = question("what happened with the deploy");
    loop_.run(&asked, true).await.unwrap()
}

#[tokio::test]
async fn a_loop_run_records_every_model_call_and_the_tool_span() {
    let wants = ToolCompletion {
        call: Some(ToolCall {
            name: "issues:search".into(),
            arguments: object(json!({"query": WALLET})),
            call_id: String::new(),
        }),
        prompt_tokens: 40,
        completion_tokens: 9,
        model: "chat-v1".into(),
        ..ToolCompletion::default()
    };
    let spend = looped(ScriptedSurface {
        completion: Ok(wants),
        ..ScriptedSurface::default()
    });
    let spend = spend.await.record.spend;

    let stages: Vec<_> = spend.models.iter().map(|u| u.stage.as_str()).collect();
    assert_eq!(stages[..2], [FEDERATION_CALL, PLAN_STAGE]);
    assert_eq!(*stages.last().unwrap(), SYNTHESIS_STAGE);
    let (call, plan) = (&spend.models[0], &spend.models[1]);
    assert_eq!((&*call.model, call.output_tokens), ("chat-v1", 9));
    assert_eq!(plan.model, "planner-v1");
    assert_eq!((plan.input_tokens, plan.output_tokens), (50, 7));
    assert_eq!(spend.tools.len(), 1);
    let tool = &spend.tools[0];
    let recorded = (&*tool.name, &*tool.outcome, tool.failed);
    assert_eq!(recorded, ("issues:search", "invoked", false));
}

#[tokio::test]
async fn a_refused_tool_call_is_a_failed_span() {
    let refused = ToolOutcome {
        source_system: "issues".into(),
        detail: "refused".into(),
        ..ToolOutcome::default()
    };
    let outcome = looped(ScriptedSurface {
        outcome: Ok(refused),
        ..ScriptedSurface::default()
    });
    let tools = outcome.await.record.spend.tools;
    let tools: Vec<_> = tools.iter().map(|t| (&*t.outcome, t.failed)).collect();
    assert_eq!(tools, [("not_invoked", true)]);
}
