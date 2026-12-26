//! Run limits, enforced by the driver and by nothing else.
//!
//! - The budget is held by the component that drives the run, not by the corrective policy, which
//!   is never handed a ledger: a misconfigured policy must not be able to widen its own bound.
//! - Any recursion limit underneath is *derived* from `max_attempts`. A hardcoded one silently caps
//!   a raised application limit.
use std::num::NonZeroU32;

use chrono::{DateTime, Utc};
use tokio::time::Instant;

use super::errors::ConfigurationError;
use crate::app::clock::{Clock, system_clock};

/// Each attempt costs at most one retrieval, one evaluation and one synthesis step, plus a margin
/// for the frame the driver itself occupies.
pub const FRAMES_PER_ATTEMPT: u32 = 3;
pub const RECURSION_MARGIN: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExhaustedBy {
    Attempts,
    ModelCalls,
    ToolCalls,
    PromptTokens,
    WallClock,
}

impl ExhaustedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Attempts => "attempts",
            Self::ModelCalls => "model_calls",
            Self::ToolCalls => "tool_calls",
            Self::PromptTokens => "prompt_tokens",
            Self::WallClock => "wall_clock",
        }
    }
}

/// Server-side limits. Never sourced from a model or from a question.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    pub max_attempts: NonZeroU32,
    pub max_model_calls: u32,
    pub max_tool_calls: u32,
    pub max_prompt_tokens: u64,
    pub max_seconds: f64,
}

impl Budget {
    pub const DEFAULT: Self = Self {
        max_attempts: NonZeroU32::new(3).expect("not zero"),
        max_model_calls: 8,
        max_tool_calls: 12,
        max_prompt_tokens: 60_000,
        max_seconds: 45.0,
    };

    /// The default limits with another number of attempts, of which there must be at least one.
    pub fn with_attempts(max_attempts: u32) -> Result<Self, ConfigurationError> {
        let max_attempts = NonZeroU32::new(max_attempts)
            .ok_or_else(|| ConfigurationError("max_attempts must be at least 1".into()))?;
        Ok(Self {
            max_attempts,
            ..Self::DEFAULT
        })
    }

    /// Derived, so raising `max_attempts` raises this too.
    pub fn recursion_limit(&self) -> u32 {
        self.max_attempts.get() * FRAMES_PER_ATTEMPT + RECURSION_MARGIN
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// One model call: which stage asked, which model answered, what it cost.
///
/// Carried so the trace store can price the run. Counts and names only, never a prompt or a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelUsage {
    pub stage: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
}

/// One federated tool call: its name, how it ended and how long it took.
///
/// Deliberately without arguments: they can hold a wallet address or a query, and nothing
/// downstream of the run needs them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolUsage {
    pub name: String,
    pub outcome: String,
    pub failed: bool,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
}

/// What a run consumed. Reported on every outcome, including failures.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spend {
    pub attempts: u32,
    pub model_calls: u32,
    pub tool_calls: u32,
    pub prompt_tokens: u64,
    pub elapsed_seconds: f64,
    pub completion_tokens: u64,
    pub models: Vec<ModelUsage>,
    pub tools: Vec<ToolUsage>,
}

/// What one stage asks the ledger to count.
#[derive(Clone, Debug)]
pub struct ModelCharge<'a> {
    pub stage: &'a str,
    pub model: &'a str,
    /// Zero for a stage that answered without a model (a heuristic).
    pub calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// When the call was made; the moment it is charged when `None`.
    pub started_at: Option<DateTime<Utc>>,
}

impl Default for ModelCharge<'_> {
    fn default() -> Self {
        Self {
            stage: "",
            model: "",
            calls: 1,
            prompt_tokens: 0,
            completion_tokens: 0,
            started_at: None,
        }
    }
}

/// Mutable spend against a fixed budget, owned by the driver.
///
/// The wall clock only stamps usage records; limits run on tokio's monotonic clock, which a test
/// can pause.
pub struct BudgetLedger {
    budget: Budget,
    wall: Clock,
    started: Instant,
    /// Everything but `elapsed_seconds`, which is read from the clock.
    spent: Spend,
}

impl BudgetLedger {
    pub fn new(budget: Budget) -> Self {
        Self::with_clock(budget, system_clock())
    }

    pub fn with_clock(budget: Budget, wall: Clock) -> Self {
        Self {
            budget,
            wall,
            started: Instant::now(),
            spent: Spend::default(),
        }
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn attempts(&self) -> u32 {
        self.spent.attempts
    }

    pub fn elapsed_seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// The first bound that has been reached.
    pub fn exhausted(&self) -> Option<ExhaustedBy> {
        let (spent, budget) = (&self.spent, &self.budget);
        let bounds = [
            (
                spent.attempts >= budget.max_attempts.get(),
                ExhaustedBy::Attempts,
            ),
            (
                spent.model_calls >= budget.max_model_calls,
                ExhaustedBy::ModelCalls,
            ),
            (
                spent.tool_calls >= budget.max_tool_calls,
                ExhaustedBy::ToolCalls,
            ),
            (
                spent.prompt_tokens >= budget.max_prompt_tokens,
                ExhaustedBy::PromptTokens,
            ),
            (
                self.elapsed_seconds() >= budget.max_seconds,
                ExhaustedBy::WallClock,
            ),
        ];
        let reached = bounds.into_iter().find(|(reached, _)| *reached);
        reached.map(|(_, bound)| bound)
    }

    /// Claims one attempt, or reports which bound refused it.
    ///
    /// The check happens *before* the attempt is counted, so a run with one attempt performs
    /// exactly one.
    pub fn begin_attempt(&mut self) -> Result<(), ExhaustedBy> {
        if let Some(bound) = self.exhausted() {
            return Err(bound);
        }
        self.spent.attempts += 1;
        Ok(())
    }

    /// Wall-clock time, for stamping the start of a call before it is made.
    pub fn now(&self) -> DateTime<Utc> {
        (self.wall)()
    }

    /// Counts a model call and, when one was made, records its usage.
    pub fn charge_model_call(&mut self, charge: ModelCharge<'_>) {
        self.spent.model_calls += charge.calls;
        self.spent.prompt_tokens += charge.prompt_tokens;
        self.spent.completion_tokens += charge.completion_tokens;
        if charge.calls == 0 {
            return;
        }
        let ended_at = self.now();
        self.spent.models.push(ModelUsage {
            stage: charge.stage.into(),
            model: charge.model.into(),
            input_tokens: charge.prompt_tokens,
            output_tokens: charge.completion_tokens,
            started_at: charge.started_at.unwrap_or(ended_at),
            ended_at,
        });
    }

    pub fn charge_tool_calls(&mut self, calls: u32) {
        self.spent.tool_calls += calls;
    }

    /// Records how a federated tool call ended. Its charge is taken separately.
    pub fn record_tool(
        &mut self,
        name: &str,
        outcome: &str,
        failed: bool,
        started_at: DateTime<Utc>,
    ) {
        let ended_at = self.now();
        self.spent.tools.push(ToolUsage {
            name: name.into(),
            outcome: outcome.into(),
            failed,
            started_at,
            ended_at,
        });
    }

    pub fn spend(&self) -> Spend {
        Spend {
            elapsed_seconds: self.elapsed_seconds(),
            ..self.spent.clone()
        }
    }
}
