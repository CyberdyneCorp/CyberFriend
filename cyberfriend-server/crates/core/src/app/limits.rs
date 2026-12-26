//! Per-person rate limiting.
//!
//! Any member can trigger a reasoning run, so cost is driven by user behaviour. Limits are keyed on
//! the person, not the surface, so asking in a DM does not reset a slash-command allowance.
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::Duration,
};

use tokio::time::Instant;

use crate::domain::identity::PersonRef;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitDecision {
    Allowed,
    RetryAfter(Duration),
}

impl LimitDecision {
    pub fn allowed(self) -> bool {
        self == Self::Allowed
    }
}

/// Sliding-window limiter, one window per person across every surface.
pub struct RateLimiter {
    max_questions: usize,
    window: Duration,
    events: Mutex<HashMap<PersonRef, VecDeque<Instant>>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(20, Duration::from_secs(3600))
    }
}

impl RateLimiter {
    pub fn new(max_questions: usize, window: Duration) -> Self {
        Self {
            max_questions,
            window,
            events: Mutex::default(),
        }
    }

    /// Tests and records in one step, so concurrent questions cannot both pass.
    pub fn check(&self, person: &PersonRef) -> LimitDecision {
        self.decide(person, true)
    }

    /// What `check` would say, without recording a question.
    ///
    /// For work spent before the question exists, such as transcribing a voice note. Not a
    /// reservation: `check` still decides when the question is asked.
    pub fn peek(&self, person: &PersonRef) -> LimitDecision {
        self.decide(person, false)
    }

    fn decide(&self, person: &PersonRef, record: bool) -> LimitDecision {
        let now = Instant::now();
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let asked = events.entry(person.clone()).or_default();
        while asked.front().is_some_and(|at| *at + self.window <= now) {
            asked.pop_front();
        }
        if asked.len() >= self.max_questions {
            let wait = asked
                .front()
                .map_or(self.window, |at| *at + self.window - now);
            return LimitDecision::RetryAfter(wait);
        }
        if record {
            asked.push_back(now);
        }
        LimitDecision::Allowed
    }
}
