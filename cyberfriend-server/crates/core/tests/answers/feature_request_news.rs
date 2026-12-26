//! The suggestion status sweep: one message per change, never an unsent claim kept.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        feature_request_news::{StatusNewsRunner, status_message},
        schedules::TaskMessenger,
    },
    domain::identity::PersonRef,
    ports::{
        feature_requests::{RequestStatus, StatusNews, StatusNewsStore},
        notifications::DeliveryResult,
    },
    testing::Shared,
};

use crate::support::{person, utc};

fn news(request_id: i64) -> StatusNews {
    StatusNews {
        request_id,
        person: person(42),
        status: RequestStatus::Planned,
        previous: "new".into(),
        language: Some("en".into()),
        text: "dark mode".into(),
    }
}

/// Hands out each queued item once, as the claim does.
#[derive(Default)]
struct Queue {
    queued: Shared<Vec<StatusNews>>,
    released: Shared<Vec<i64>>,
    undeliverable: Shared<Vec<PersonRef>>,
    release_fails: bool,
}

impl Queue {
    fn of(ids: &[i64]) -> Self {
        Self {
            queued: Shared::new(ids.iter().copied().map(news).collect()),
            ..Self::default()
        }
    }
}

#[async_trait]
impl StatusNewsStore for Queue {
    async fn claim_status_news(&self, limit: usize) -> anyhow::Result<Vec<StatusNews>> {
        let mut queued = self.queued.lock();
        let claimed = limit.min(queued.len());
        Ok(queued.drain(..claimed).collect())
    }

    async fn release(&self, news: &StatusNews) -> anyhow::Result<()> {
        self.released.lock().push(news.request_id);
        anyhow::ensure!(!self.release_fails, "database went away");
        self.queued.lock().push(news.clone());
        Ok(())
    }

    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        _: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.undeliverable.lock().push(person.clone());
        Ok(())
    }
}

/// Answers each delivery in turn, then always sends. `None` raises, as a dropped socket would.
#[derive(Default)]
struct Messenger {
    script: Shared<Vec<Option<DeliveryResult>>>,
    sent: Shared<Vec<(PersonRef, i64)>>,
}

#[async_trait]
impl TaskMessenger for Messenger {
    async fn deliver(
        &self,
        person: &PersonRef,
        task_id: i64,
        _: &str,
    ) -> anyhow::Result<DeliveryResult> {
        let scripted = {
            let mut script = self.script.lock();
            (!script.is_empty()).then(|| script.remove(0))
        };
        let result = scripted.unwrap_or(Some(DeliveryResult::Sent));
        let result = result.ok_or_else(|| anyhow::anyhow!("connection reset"))?;
        if result == DeliveryResult::Sent {
            self.sent.lock().push((person.clone(), task_id));
        }
        Ok(result)
    }
}

struct Sweep {
    store: Arc<Queue>,
    messenger: Arc<Messenger>,
    runner: StatusNewsRunner,
}

impl Sweep {
    fn over(store: Queue, script: &[Option<DeliveryResult>]) -> Self {
        let store = Arc::new(store);
        let messenger = Arc::new(Messenger {
            script: Shared::new(script.to_vec()),
            ..Messenger::default()
        });
        let clock = fixed_clock(utc("2026-09-26T12:00:00Z"));
        Self {
            runner: StatusNewsRunner::new(store.clone(), messenger.clone()).with_clock(clock),
            store,
            messenger,
        }
    }

    async fn run(&self) -> usize {
        self.runner.run_due().await.unwrap()
    }

    fn sent(&self) -> Vec<i64> {
        self.messenger
            .sent
            .get()
            .iter()
            .map(|(_, id)| *id)
            .collect()
    }
}

#[tokio::test]
async fn a_change_is_sent_once() {
    let sweep = Sweep::over(Queue::of(&[12]), &[]);
    assert_eq!(sweep.run().await, 1);
    assert_eq!(sweep.run().await, 0);
    assert_eq!(sweep.messenger.sent.get(), [(person(42), 12)]);
    assert!(sweep.store.released.get().is_empty());
}

#[tokio::test]
async fn a_closed_direct_message_is_put_back_and_recorded() {
    let sweep = Sweep::over(Queue::of(&[12]), &[Some(DeliveryResult::Closed)]);
    assert_eq!(sweep.run().await, 0);
    assert_eq!(sweep.store.queued.get(), [news(12)]);
    assert_eq!(sweep.store.undeliverable.get(), [person(42)]);
}

#[tokio::test]
async fn a_transient_failure_is_put_back_for_the_next_sweep() {
    let sweep = Sweep::over(Queue::of(&[12]), &[Some(DeliveryResult::Failed)]);
    sweep.run().await;
    assert_eq!(sweep.store.queued.get(), [news(12)]);
    assert!(sweep.store.undeliverable.get().is_empty());
    assert_eq!(sweep.run().await, 1);
}

/// Regression: a raised delivery left the loop, and every claim after it stayed advanced, so those
/// messages were never sent.
#[tokio::test]
async fn a_raised_delivery_is_put_back_and_the_batch_goes_on() {
    let sweep = Sweep::over(Queue::of(&[1, 2]), &[None]);
    assert_eq!(sweep.run().await, 1);
    assert_eq!(sweep.sent(), [2]);
    assert_eq!(sweep.store.released.get(), [1]);
    assert_eq!(sweep.run().await, 1);
    assert_eq!(sweep.sent(), [2, 1]);
}

#[tokio::test]
async fn a_failed_put_back_does_not_abandon_the_rest() {
    let store = Queue {
        release_fails: true,
        ..Queue::of(&[1, 2])
    };
    let failed = Some(DeliveryResult::Failed);
    let sweep = Sweep::over(store, &[failed, failed]);
    assert_eq!(sweep.run().await, 0);
    assert_eq!(sweep.store.released.get(), [1, 2]);
}

#[test]
fn the_message_is_in_the_suggestions_language() {
    let in_language = |language: Option<&str>| StatusNews {
        language: language.map(Into::into),
        ..news(12)
    };
    assert_eq!(
        status_message(&in_language(Some("pt"))),
        "Sua sugestão **#12** agora está: **planejada**.\n> dark mode\n\
         `/suggestions` mostra todas as suas."
    );
    let unknown = status_message(&in_language(None));
    assert!(unknown.starts_with("Your suggestion **#12** is now **planned**."));
}

#[test]
fn a_long_suggestion_is_clipped_to_one_line() {
    let message = status_message(&StatusNews {
        text: format!("line one\nline two {}", "x".repeat(300)),
        ..news(12)
    });
    let quoted = message.lines().nth(1).unwrap();
    assert!(quoted.starts_with("> line one line two") && quoted.ends_with('…'));
    assert_eq!(quoted.chars().count(), 2 + 200);
}
