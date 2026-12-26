//! Budgets, and the two properties that make them worth having.
use std::time::Duration;

use chrono::{TimeDelta, Utc};
use cyberfriend_core::app::{
    clock::fixed_clock,
    reasoning::budgets::{Budget, BudgetLedger, ExhaustedBy, ModelCharge},
};
use tokio::time::advance;

fn ledger(budget: Budget) -> BudgetLedger {
    BudgetLedger::new(budget)
}

fn prompt(prompt_tokens: u64) -> ModelCharge<'static> {
    ModelCharge {
        prompt_tokens,
        ..ModelCharge::default()
    }
}

#[test]
fn attempts_are_granted_up_to_the_bound_and_then_refused() {
    let mut ledger = ledger(Budget::with_attempts(2).unwrap());
    assert_eq!(ledger.begin_attempt(), Ok(()));
    assert_eq!(ledger.begin_attempt(), Ok(()));
    assert_eq!(ledger.begin_attempt(), Err(ExhaustedBy::Attempts));
    assert_eq!(ledger.attempts(), 2);
}

#[test]
fn a_budget_of_one_attempt_still_performs_one() {
    let mut ledger = ledger(Budget::with_attempts(1).unwrap());
    assert_eq!(ledger.begin_attempt(), Ok(()));
}

#[test]
fn a_budget_of_no_attempts_is_a_configuration_error() {
    let refused = Budget::with_attempts(0).unwrap_err();
    assert!(refused.to_string().contains("max_attempts"));
}

#[test]
fn model_call_token_and_tool_bounds_each_stop_a_run() {
    let mut calls = ledger(Budget {
        max_model_calls: 1,
        max_tool_calls: 1,
        max_prompt_tokens: 10,
        ..Budget::DEFAULT
    });
    calls.charge_model_call(prompt(4));
    assert_eq!(calls.exhausted(), Some(ExhaustedBy::ModelCalls));

    let mut tools = ledger(Budget {
        max_tool_calls: 1,
        ..Budget::DEFAULT
    });
    tools.charge_tool_calls(1);
    assert_eq!(tools.exhausted(), Some(ExhaustedBy::ToolCalls));

    let mut tokens = ledger(Budget {
        max_prompt_tokens: 10,
        ..Budget::DEFAULT
    });
    tokens.charge_model_call(prompt(11));
    assert_eq!(tokens.exhausted(), Some(ExhaustedBy::PromptTokens));
}

#[tokio::test(start_paused = true)]
async fn the_wall_clock_bound_needs_no_sleeping_to_test() {
    let mut ledger = ledger(Budget {
        max_seconds: 5.0,
        ..Budget::DEFAULT
    });
    assert_eq!(ledger.exhausted(), None);
    advance(Duration::from_millis(5100)).await;
    assert_eq!(ledger.exhausted(), Some(ExhaustedBy::WallClock));
    assert_eq!(ledger.begin_attempt(), Err(ExhaustedBy::WallClock));
}

/// A hardcoded framework limit silently caps a raised application limit, and surfaces as a
/// recursion error rather than the attempts asked for.
#[test]
fn the_recursion_limit_is_derived_from_max_attempts() {
    let small = Budget::with_attempts(3).unwrap();
    let large = Budget::with_attempts(50).unwrap();
    assert!(large.recursion_limit() > small.recursion_limit());
    assert!(large.recursion_limit() > large.max_attempts.get());
}

#[tokio::test(start_paused = true)]
async fn spend_reports_what_a_run_consumed() {
    let mut ledger = ledger(Budget::default());
    ledger.begin_attempt().unwrap();
    ledger.charge_model_call(prompt(120));
    ledger.charge_tool_calls(1);
    advance(Duration::from_millis(2500)).await;
    let spend = ledger.spend();
    let counts = (spend.attempts, spend.model_calls, spend.tool_calls);
    assert_eq!(counts, (1, 1, 1));
    assert_eq!(spend.prompt_tokens, 120);
    assert_eq!(spend.elapsed_seconds, 2.5);
}

#[test]
fn a_usage_record_is_left_by_every_call_that_was_made_and_by_no_other() {
    let now = Utc::now();
    let mut ledger = BudgetLedger::with_clock(Budget::default(), fixed_clock(now));
    let started_at = now - TimeDelta::seconds(2);
    ledger.charge_model_call(ModelCharge {
        calls: 0,
        prompt_tokens: 5,
        ..ModelCharge::default()
    });
    ledger.charge_model_call(ModelCharge {
        stage: "plan",
        model: "m",
        prompt_tokens: 7,
        completion_tokens: 3,
        started_at: Some(started_at),
        ..ModelCharge::default()
    });
    ledger.charge_model_call(prompt(1));
    ledger.record_tool("web.search", "ok", false, started_at);

    let spend = ledger.spend();
    assert_eq!((spend.model_calls, spend.prompt_tokens), (2, 13));
    assert_eq!(spend.completion_tokens, 3);
    let [plan, other] = &spend.models[..] else {
        panic!("{:?}", spend.models)
    };
    assert_eq!((plan.stage.as_str(), plan.model.as_str()), ("plan", "m"));
    assert_eq!((plan.input_tokens, plan.output_tokens), (7, 3));
    assert_eq!((plan.started_at, plan.ended_at), (started_at, now));
    assert_eq!((other.started_at, other.ended_at), (now, now));
    assert_eq!(spend.tools[0].started_at, started_at);
    // Its charge is taken separately.
    assert_eq!(spend.tool_calls, 0);
}
