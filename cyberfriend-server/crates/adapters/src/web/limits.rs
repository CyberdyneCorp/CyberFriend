//! How often the agent may reach the internet, and how much per question.
//!
//! Two caps for two failures. **Rate**: Wikipedia and SerpApi are shared resources, and a loop that
//! retries a slightly reworded query is normal for a reasoning agent and abnormal for an API client.
//! **Per run**: a question that causes twenty outbound calls is a confused loop or a steered one.
//! That cap is shared across providers, because what it bounds is egress and not one quota.
//!
//! The budget is keyed by the asker's question, the only run identity that reaches the egress
//! boundary. Two people asking the same question within the window share one, which errs towards
//! fewer calls. The window keeps the key honest: spend older than a run belonged to a different run.
use std::{
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};

use cyberfriend_core::pytext;
use indexmap::IndexMap;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

pub const DEFAULT_MIN_INTERVAL: Duration = Duration::from_millis(200);
pub const DEFAULT_MAX_WAIT: Duration = Duration::from_secs(5);
pub const DEFAULT_CALLS_PER_RUN: usize = 4;
pub const DEFAULT_RUN_WINDOW: Duration = Duration::from_secs(300);
pub const REMEMBERED_RUNS: usize = 256;

/// Time since some fixed moment, which never goes back.
pub type Monotonic = Arc<dyn Fn() -> Duration + Send + Sync>;

/// The process's monotonic clock.
pub fn monotonic() -> Monotonic {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let start = *START;
    Arc::new(move || start.elapsed())
}

/// Minimum spacing between outbound calls to one provider.
///
/// `acquire` reserves its slot and then sleeps, so waiters are spaced apart rather than all waking
/// together.
pub struct RateLimiter {
    min_interval: Duration,
    max_wait: Duration,
    clock: Monotonic,
    next_at: Mutex<Duration>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_MIN_INTERVAL)
    }
}

impl RateLimiter {
    pub fn new(min_interval: Duration) -> Self {
        Self::with(min_interval, DEFAULT_MAX_WAIT, monotonic())
    }

    pub fn with(min_interval: Duration, max_wait: Duration, clock: Monotonic) -> Self {
        Self {
            min_interval,
            max_wait,
            clock,
            next_at: Mutex::default(),
        }
    }

    /// Waits for this call's turn. `false` when that is further away than `max_wait`: such a call
    /// is better reported as a degradation than left to expire as a timeout.
    pub async fn acquire(&self) -> bool {
        let Some(wait) = self.reserve() else {
            return false;
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        true
    }

    fn reserve(&self) -> Option<Duration> {
        let mut next_at = self.next_at.lock().unwrap_or_else(PoisonError::into_inner);
        let now = (self.clock)();
        let wait = next_at.saturating_sub(now);
        if wait > self.max_wait {
            return None;
        }
        *next_at = now.max(*next_at) + self.min_interval;
        Some(wait)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a run must be able to make at least one call")]
pub struct EmptyBudget;

/// A cap on how many outbound calls one question may cause.
///
/// There is no way to reset it, which the reasoning loop could be steered into calling. Old keys
/// fall out of a bounded map instead.
pub struct CallBudget {
    max_calls_per_run: usize,
    window: Duration,
    remember: usize,
    clock: Monotonic,
    /// Calls and when the run started, by question; the least recently charged first.
    spent: Mutex<IndexMap<String, (usize, Duration)>>,
}

impl CallBudget {
    pub fn new(max_calls_per_run: usize) -> Result<Self, EmptyBudget> {
        Self::with(
            max_calls_per_run,
            DEFAULT_RUN_WINDOW,
            REMEMBERED_RUNS,
            monotonic(),
        )
    }

    pub fn with(
        max_calls_per_run: usize,
        window: Duration,
        remember: usize,
        clock: Monotonic,
    ) -> Result<Self, EmptyBudget> {
        if max_calls_per_run < 1 {
            return Err(EmptyBudget);
        }
        Ok(Self {
            max_calls_per_run,
            window,
            remember,
            clock,
            spent: Mutex::default(),
        })
    }

    pub fn max_calls_per_run(&self) -> usize {
        self.max_calls_per_run
    }

    /// Charges one call to this question. `false` when it has none left.
    pub fn spend(&self, question: &str) -> bool {
        let key = key(question);
        let now = (self.clock)();
        let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut used, mut started) = spent.get(&key).copied().unwrap_or((0, now));
        if now.saturating_sub(started) > self.window {
            // A new run asking the same thing, not the old run continuing.
            (used, started) = (0, now);
        }
        if used >= self.max_calls_per_run {
            return false;
        }
        spent.shift_remove(&key);
        spent.insert(key, (used + 1, started));
        while spent.len() > self.remember {
            spent.shift_remove_index(0);
        }
        true
    }

    pub fn spent_for(&self, question: &str) -> usize {
        let now = (self.clock)();
        let spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
        match spent.get(&key(question)) {
            Some((used, started)) if now.saturating_sub(*started) <= self.window => *used,
            _ => 0,
        }
    }
}

fn key(question: &str) -> String {
    hex::encode(Sha256::digest(pytext::strip(question).to_lowercase()))
}
