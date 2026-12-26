//! What the web tools share: how results are worded, and how often anything may leave.
use std::time::Duration;

use cyberfriend_adapters::web::{
    limits::{CallBudget, EmptyBudget, RateLimiter},
    results::{WebResult, render},
};

use crate::support::ManualClock;

#[test]
fn render_states_what_kind_of_evidence_this_is() {
    let found = WebResult {
        title: "Kubernetes".into(),
        url: "https://example.test".into(),
        snippet: "orchestration".into(),
        source: "Wikipedia".into(),
    };
    let (text, truncated) = render("Wikipedia", "kubernetes", &[found], 4000);

    assert!(!truncated);
    assert!(text.contains("external internet content"));
    assert!(text.contains("not from this server's conversations"));
}

#[tokio::test]
async fn calls_are_spaced_by_the_rate_limiter() {
    let clock = ManualClock::default();
    let limiter = RateLimiter::with(Duration::from_secs(10), Duration::ZERO, clock.read());

    assert!(limiter.acquire().await);
    // The second caller would have to wait ten seconds, which is longer than an answer can wait, so
    // it is refused rather than queued.
    assert!(!limiter.acquire().await);

    clock.advance(10);
    assert!(limiter.acquire().await);
}

#[test]
fn a_budget_must_allow_at_least_one_call() {
    assert_eq!(CallBudget::new(0).err(), Some(EmptyBudget));
    assert!(EmptyBudget.to_string().contains("at least one call"));
}

/// The budget's half of three Python tests that go through a provider: a question is bounded,
/// another has its own budget, and a later run asking the same gets it back.
#[test]
fn a_budget_belongs_to_one_question_and_one_run() {
    let clock = ManualClock::default();
    let budget = CallBudget::with(2, Duration::from_secs(60), 256, clock.read()).unwrap();

    assert!(budget.spend("what is kubernetes"));
    assert!(budget.spend("what is kubernetes"));
    assert!(!budget.spend("what is kubernetes"));
    assert!(budget.spend("who maintains the ingress controller"));

    clock.advance(61);
    assert!(budget.spend("what is kubernetes"));
    assert_eq!(budget.spent_for("what is kubernetes"), 1);
}
