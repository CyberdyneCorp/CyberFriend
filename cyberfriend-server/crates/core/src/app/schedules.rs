//! Scheduled tasks: what a person may set up, and what running one means.
//!
//! [`ScheduleService`] is policy a person meets at a command: the interval bounds, the per-person
//! cap, and the rule that you only ever see or delete your own. Everything it refuses, it refuses
//! the same way whether the task belongs to somebody else or does not exist: a reply that could
//! tell those apart is a way to learn that another person's task exists.
//!
//! [`ScheduledTaskRunner`] asks the person's own question, as them, with no confirmation surface.
//! Two properties follow from that and neither is code here:
//!
//! - **Access is resolved now.** A task created when they could read a channel stops drawing on it
//!   the moment they cannot.
//! - **Nothing can act.** There is nobody to show a prompt to, so every state-changing tool is
//!   refused for want of a confirmation.
//!
//! A run that abstains sends nothing: an hourly "I found nothing" is what makes somebody mute the
//! assistant, and muting it also silences the notifications they do need. The cost is that a quiet
//! task and a broken one look identical, which is why every run records its outcome and the listing
//! shows it.
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use crate::{
    app::ask::{AskOptions, AskRequest, AskService},
    domain::identity::PersonRef,
    ports::{
        notifications::DeliveryResult,
        schedules::{
            DueTask, MAX_INTERVAL_HOURS, MIN_INTERVAL_HOURS, ScheduleStore, ScheduledTask,
            TaskOutcome,
        },
    },
    pytext,
};

pub const DEFAULT_TASKS_PER_PERSON: usize = 5;
pub const DEFAULT_BATCH: usize = 20;

/// Why a task was not created. Each maps to a sentence the person is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CreateRefusal {
    IntervalOutOfRange,
    EmptyQuestion,
    AtCap,
    UnknownPerson,
}

impl CreateRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IntervalOutOfRange => "interval_out_of_range",
            Self::EmptyQuestion => "empty_question",
            Self::AtCap => "at_cap",
            Self::UnknownPerson => "unknown_person",
        }
    }
}

/// Sends one finished text to the person it is for.
#[async_trait]
pub trait TaskMessenger: Send + Sync {
    /// `Sent` when it arrived, `Closed` when the person refuses direct messages (or is gone),
    /// `Failed` for anything transient. Only `Closed` stops work.
    async fn deliver(
        &self,
        person: &PersonRef,
        task_id: i64,
        text: &str,
    ) -> anyhow::Result<DeliveryResult>;
}

/// Creating, listing and deleting a person's own scheduled tasks. The per-person cap is the
/// store's.
pub struct ScheduleService {
    store: Arc<dyn ScheduleStore>,
}

impl ScheduleService {
    pub fn new(store: Arc<dyn ScheduleStore>) -> Self {
        Self { store }
    }

    /// The outer error is a store that could not be asked.
    pub async fn create(
        &self,
        person: &PersonRef,
        question: &str,
        interval_hours: i32,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Result<ScheduledTask, CreateRefusal>> {
        let question = pytext::strip(question);
        if question.is_empty() {
            return Ok(Err(CreateRefusal::EmptyQuestion));
        }
        if !(MIN_INTERVAL_HOURS..=MAX_INTERVAL_HOURS).contains(&interval_hours) {
            return Ok(Err(CreateRefusal::IntervalOutOfRange));
        }
        // The first run is one interval away, not immediate. Somebody setting up a daily digest at
        // 2pm expects it tomorrow, and running on create would also let a person trigger runs by
        // creating and deleting.
        let first = now + TimeDelta::hours(interval_hours.into());
        let created = self.store.create(person, question, interval_hours, first);
        if let Some(task) = created.await? {
            return Ok(Ok(task));
        }
        // The store refuses both at the cap and for a person it has never seen. Told apart here
        // because the reply differs: somebody refused with no tasks at all cannot be at the cap.
        let existing = self.store.for_person(person).await?;
        Ok(Err(if existing.is_empty() {
            CreateRefusal::UnknownPerson
        } else {
            CreateRefusal::AtCap
        }))
    }

    pub async fn list_for(&self, person: &PersonRef) -> anyhow::Result<Vec<ScheduledTask>> {
        self.store.for_person(person).await
    }

    pub async fn delete(&self, person: &PersonRef, task_id: i64) -> anyhow::Result<bool> {
        self.store.delete(person, task_id).await
    }
}

/// Runs due tasks and delivers what they produced.
pub struct ScheduledTaskRunner {
    store: Arc<dyn ScheduleStore>,
    asks: Arc<AskService>,
    messenger: Arc<dyn TaskMessenger>,
    batch: usize,
}

impl ScheduledTaskRunner {
    pub fn new(
        store: Arc<dyn ScheduleStore>,
        asks: Arc<AskService>,
        messenger: Arc<dyn TaskMessenger>,
    ) -> Self {
        Self {
            store,
            asks,
            messenger,
            batch: DEFAULT_BATCH,
        }
    }

    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = batch;
        self
    }

    /// Runs every task due now. Returns how many produced a message.
    pub async fn run_due(&self, now: DateTime<Utc>) -> anyhow::Result<usize> {
        let mut sent = 0;
        for task in self.store.claim_due(now, self.batch).await? {
            let outcome = self.run_one(&task, now).await?;
            self.store.record_run(task.id, outcome, now).await?;
            sent += usize::from(outcome == TaskOutcome::Reported);
        }
        Ok(sent)
    }

    /// Runs one task. A question that cannot be answered must not stop the sweep, so only the store
    /// and the messenger can fail here.
    async fn run_one(&self, task: &DueTask, now: DateTime<Utc>) -> anyhow::Result<TaskOutcome> {
        let request = AskRequest {
            asker: task.person.clone(),
            text: task.question.clone(),
            // A direct message: the answer is composed for an audience of one, which is where it
            // is going.
            destination: None,
            location_id: task.person.platform_user_id,
        };
        // Nobody is present, so nothing may be approved, and this is not the person's own
        // interactive traffic.
        let answered = match self.asks.ask(&request, AskOptions::unattended()).await {
            Ok(outcome) => outcome.scoped.map(|scoped| scoped.answer),
            Err(error) => {
                tracing::warn!(task_id = task.id, %error, "schedules.run_failed");
                return Ok(TaskOutcome::Failed);
            }
        };
        let said =
            answered.filter(|answer| !answer.abstained && !pytext::strip(&answer.text).is_empty());
        let Some(answer) = said else {
            // Silence by design. Recorded so the owner can tell a task that ran and found nothing
            // from one that has not run.
            return Ok(TaskOutcome::Nothing);
        };
        let delivery = self.messenger.deliver(&task.person, task.id, &answer.text);
        match delivery.await? {
            DeliveryResult::Sent => Ok(TaskOutcome::Reported),
            // A Discord blip, not a refusal: this run is lost, the task stays.
            DeliveryResult::Failed => Ok(TaskOutcome::Failed),
            DeliveryResult::Closed => {
                self.stop_all(&task.person, now).await?;
                Ok(TaskOutcome::Closed)
            }
        }
    }

    /// Their direct messages are closed. Every task of theirs stops rather than this one: the
    /// obstacle is the person's settings, not this question.
    async fn stop_all(&self, person: &PersonRef, now: DateTime<Utc>) -> anyhow::Result<()> {
        let reason = "direct messages are closed";
        let tasks = self.store.disable(person, reason, now).await?;
        tracing::info!(%person, tasks, "schedules.disabled");
        Ok(())
    }
}
