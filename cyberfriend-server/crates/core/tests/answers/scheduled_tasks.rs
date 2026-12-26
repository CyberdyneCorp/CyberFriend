//! Scheduled tasks: what a run may do, and what it must not send.
//!
//! A run that finds nothing sends nothing, and the record must therefore make a quiet task
//! distinguishable from a broken one. And a run happens with nobody present, so it cannot approve
//! an action.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskService},
        limits::RateLimiter,
        schedules::{CreateRefusal, ScheduleService, ScheduledTaskRunner},
    },
    domain::{audience::DeliveryMode, identity::PersonRef},
    ports::{
        answers::{Answer, AnswerService, Question},
        notifications::DeliveryResult,
        schedules::{DueTask, ScheduleStore, ScheduledTask, TaskOutcome},
    },
    testing::Shared,
};

use crate::support::{
    alerts::FakeMessenger,
    front::{Recording, Room, ask, front, in_dm},
    person, utc,
};

const LEO: i64 = 7;
const BRUNO: i64 = 9;

fn now() -> DateTime<Utc> {
    utc("2026-09-18T12:00:00Z")
}

fn hours(count: i64) -> TimeDelta {
    TimeDelta::hours(count)
}

struct Tasks {
    rows: Shared<Vec<(PersonRef, ScheduledTask)>>,
    runs: Shared<Vec<(i64, TaskOutcome)>>,
    disabled: Shared<Vec<PersonRef>>,
    cap: usize,
}

impl Tasks {
    fn capped(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            rows: Shared::default(),
            runs: Shared::default(),
            disabled: Shared::default(),
            cap,
        })
    }

    fn new() -> Arc<Self> {
        Self::capped(5)
    }
}

#[async_trait]
impl ScheduleStore for Tasks {
    async fn create(
        &self,
        person: &PersonRef,
        question: &str,
        interval_hours: i32,
        first_run_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<ScheduledTask>> {
        if self.for_person(person).await?.len() >= self.cap {
            return Ok(None);
        }
        let mut rows = self.rows.lock();
        let id = rows.len() as i64 + 1;
        let task = ScheduledTask::new(id, question, interval_hours, first_run_at, now());
        rows.push((person.clone(), task.clone()));
        Ok(Some(task))
    }

    async fn for_person(&self, person: &PersonRef) -> anyhow::Result<Vec<ScheduledTask>> {
        let rows = self.rows.get().into_iter();
        let theirs = rows.filter(|(owner, _)| owner == person);
        Ok(theirs.map(|(_, task)| task).collect())
    }

    async fn delete(&self, person: &PersonRef, task_id: i64) -> anyhow::Result<bool> {
        let mut rows = self.rows.lock();
        let before = rows.len();
        rows.retain(|(owner, task)| owner != person || task.id != task_id);
        Ok(rows.len() < before)
    }

    async fn claim_due(&self, now: DateTime<Utc>, limit: usize) -> anyhow::Result<Vec<DueTask>> {
        let rows = self.rows.get().into_iter();
        let due = rows.filter(|(_, task)| task.next_run_at <= now && task.active());
        let claimed = due.map(|(person, task)| DueTask {
            id: task.id,
            person,
            question: task.question,
        });
        Ok(claimed.take(limit).collect())
    }

    async fn record_run(
        &self,
        task_id: i64,
        outcome: TaskOutcome,
        _: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.runs.lock().push((task_id, outcome));
        Ok(())
    }

    async fn disable(&self, person: &PersonRef, _: &str, _: DateTime<Utc>) -> anyhow::Result<u64> {
        self.disabled.lock().push(person.clone());
        Ok(1)
    }
}

/// Always this answer, or a model that is down.
struct Scripted(Option<Answer>);

#[async_trait]
impl AnswerService for Scripted {
    async fn answer(&self, _: &Question) -> anyhow::Result<Answer> {
        let answer = self.0.clone();
        answer.ok_or_else(|| anyhow::anyhow!("the model is down"))
    }
}

fn saying(answer: Answer) -> Arc<Scripted> {
    Arc::new(Scripted(Some(answer)))
}

fn down() -> Arc<Scripted> {
    Arc::new(Scripted(None))
}

fn room() -> Arc<Room> {
    Room::of(&[(LEO, &[100]), (BRUNO, &[100])])
}

async fn create(
    store: &Arc<Tasks>,
    who: i64,
    question: &str,
    every: i32,
    at: DateTime<Utc>,
) -> Result<ScheduledTask, CreateRefusal> {
    let service = ScheduleService::new(store.clone());
    let created = service.create(&person(who), question, every, at).await;
    created.unwrap()
}

async fn owned(store: &Arc<Tasks>, who: i64) -> Vec<String> {
    let service = ScheduleService::new(store.clone());
    let tasks = service.list_for(&person(who)).await.unwrap();
    tasks.into_iter().map(|task| task.question).collect()
}

/// Leo's one task, an hour overdue.
async fn overdue() -> Arc<Tasks> {
    let store = Tasks::new();
    create(&store, LEO, "q", 1, now() - hours(2)).await.unwrap();
    store
}

async fn sweep(store: &Arc<Tasks>, asks: AskService, messenger: &Arc<FakeMessenger>) -> usize {
    let runner = ScheduledTaskRunner::new(store.clone(), Arc::new(asks), messenger.clone());
    runner.run_due(now()).await.unwrap()
}

/// Runs what is due. How many messages were sent, and what they said.
async fn run(
    store: &Arc<Tasks>,
    answers: Arc<dyn AnswerService>,
    delivery: DeliveryResult,
) -> (usize, Vec<(PersonRef, String)>) {
    let messenger = FakeMessenger::answering(delivery);
    let sent = sweep(store, front(&room(), answers), &messenger).await;
    let texts = messenger.sent().into_iter();
    (sent, texts.map(|(who, _, text)| (who, text)).collect())
}

// --- creating -----------------------------------------------------------

/// Not immediately: running on create would make create-and-delete a trigger.
#[tokio::test]
async fn a_task_is_created_and_first_runs_one_interval_later() {
    let task = create(&Tasks::new(), LEO, "what did I miss", 24, now()).await;
    assert_eq!(task.unwrap().next_run_at, now() + hours(24));
}

#[tokio::test]
async fn an_out_of_range_interval_is_refused() {
    for every in [0, -1, 25, 100] {
        let refused = create(&Tasks::new(), LEO, "x", every, now()).await;
        assert_eq!(refused, Err(CreateRefusal::IntervalOutOfRange), "{every}");
    }
}

#[tokio::test]
async fn the_bounds_themselves_are_allowed() {
    for every in [1, 12, 24] {
        let created = create(&Tasks::new(), LEO, "x", every, now()).await;
        assert!(created.is_ok(), "{every}");
    }
}

#[tokio::test]
async fn an_empty_question_is_refused() {
    let refused = create(&Tasks::new(), LEO, "   ", 6, now()).await;
    assert_eq!(refused, Err(CreateRefusal::EmptyQuestion));
}

#[tokio::test]
async fn a_person_cannot_exceed_their_cap() {
    let store = Tasks::capped(2);
    for _ in 0..2 {
        create(&store, LEO, "x", 6, now()).await.unwrap();
    }
    let refused = create(&store, LEO, "x", 6, now()).await;
    assert_eq!(refused, Err(CreateRefusal::AtCap));
}

#[tokio::test]
async fn one_persons_cap_is_not_anothers() {
    let store = Tasks::capped(1);
    for who in [LEO, BRUNO] {
        create(&store, who, "x", 6, now()).await.unwrap();
    }
}

/// Somebody refused with no tasks at all cannot be at the cap.
#[tokio::test]
async fn somebody_the_store_has_never_seen_is_not_told_about_a_cap() {
    let refused = create(&Tasks::capped(0), LEO, "x", 6, now()).await;
    assert_eq!(refused, Err(CreateRefusal::UnknownPerson));
}

// --- listing and deleting are per person --------------------------------

#[tokio::test]
async fn a_person_sees_only_their_own_tasks() {
    let store = Tasks::new();
    create(&store, LEO, "mine", 6, now()).await.unwrap();
    create(&store, BRUNO, "theirs", 6, now()).await.unwrap();
    assert_eq!(owned(&store, LEO).await, ["mine"]);
}

/// And the caller cannot tell it from a task that does not exist.
#[tokio::test]
async fn deleting_someone_elses_task_does_nothing() {
    let store = Tasks::new();
    let theirs = create(&store, BRUNO, "theirs", 6, now()).await.unwrap();
    let service = ScheduleService::new(store.clone());
    for id in [theirs.id, 9999] {
        assert!(!service.delete(&person(LEO), id).await.unwrap());
    }
    assert_eq!(owned(&store, BRUNO).await, ["theirs"]);
}

#[tokio::test]
async fn deleting_your_own_task_removes_it() {
    let store = Tasks::new();
    let mine = create(&store, LEO, "mine", 6, now()).await.unwrap();
    let service = ScheduleService::new(store.clone());
    assert!(service.delete(&person(LEO), mine.id).await.unwrap());
    assert!(owned(&store, LEO).await.is_empty());
}

// --- what a run is ------------------------------------------------------

#[tokio::test]
async fn a_run_asks_the_owners_question_as_the_owner() {
    let store = Tasks::new();
    let earlier = now() - hours(7);
    create(&store, LEO, "what did I miss", 6, earlier)
        .await
        .unwrap();
    // Their interactive allowance is one question, already spent.
    let answers = Recording::saying("three things happened");
    let limiter = Arc::new(RateLimiter::new(1, Duration::from_secs(60)));
    let asks = AskService::new(room(), room(), answers.clone(), limiter);
    assert!(ask(&asks, in_dm(LEO, "hi")).await.answered());

    assert_eq!(sweep(&store, asks, &FakeMessenger::working()).await, 1);

    let asked = answers.seen().pop().unwrap();
    assert_eq!(asked.asker.person, person(LEO));
    assert_eq!(asked.text, "what did I miss");
    // The answer is composed for an audience of one, which is where it is going.
    assert_eq!(asked.audience.mode, DeliveryMode::DirectMessage);
    // Nobody is present, so nothing may be approved.
    assert!(AskOptions::unattended().confirm.is_none());
}

#[tokio::test]
async fn a_run_delivers_the_answer_to_its_owner() {
    let store = overdue().await;
    let answers = saying(Answer::new("here it is"));
    let (_, sent) = run(&store, answers, DeliveryResult::Sent).await;
    assert_eq!(sent, [(person(LEO), "here it is".into())]);
    assert_eq!(store.runs.get(), [(1, TaskOutcome::Reported)]);
}

#[tokio::test]
async fn a_task_that_is_not_due_does_not_run() {
    let store = Tasks::new();
    create(&store, LEO, "q", 6, now()).await.unwrap();
    let answers = Recording::new();
    let (sent, _) = run(&store, answers.clone(), DeliveryResult::Sent).await;
    assert_eq!(sent, 0);
    assert!(answers.seen().is_empty());
}

// --- silence ------------------------------------------------------------

/// An hourly "I found nothing" is what makes somebody mute the bot, and muting it also silences the
/// notifications they do need. Python's third case, no answer at all, is an allowance spent, which
/// an unmetered run cannot reach.
#[tokio::test]
async fn a_run_with_nothing_to_say_sends_nothing() {
    let abstained = Answer {
        abstained: true,
        ..Answer::new("I found nothing")
    };
    for answer in [abstained, Answer::new("   ")] {
        let store = overdue().await;
        let (count, sent) = run(&store, saying(answer), DeliveryResult::Sent).await;
        assert_eq!((count, sent), (0, vec![]));
        // Recorded, so the owner can tell this from a task that never ran.
        assert_eq!(store.runs.get(), [(1, TaskOutcome::Nothing)]);
    }
}

#[tokio::test]
async fn a_failing_run_sends_nothing_and_is_recorded() {
    let store = overdue().await;
    let (count, sent) = run(&store, down(), DeliveryResult::Sent).await;
    assert_eq!((count, sent), (0, vec![]));
    assert_eq!(store.runs.get(), [(1, TaskOutcome::Failed)]);
}

#[tokio::test]
async fn one_failing_task_does_not_stop_the_sweep() {
    let store = overdue().await;
    let earlier = now() - hours(2);
    create(&store, BRUNO, "second", 1, earlier).await.unwrap();
    run(&store, down(), DeliveryResult::Sent).await;
    assert_eq!(store.runs.get().len(), 2, "both tasks were attempted");
}

// --- closed direct messages ---------------------------------------------

/// The obstacle is their settings, not this question.
#[tokio::test]
async fn closed_direct_messages_stop_every_task_of_that_person() {
    let store = overdue().await;
    let answers = saying(Answer::new("something"));
    let (count, _) = run(&store, answers, DeliveryResult::Closed).await;
    assert_eq!(count, 0);
    assert_eq!(store.disabled.get(), [person(LEO)]);
    assert_eq!(store.runs.get(), [(1, TaskOutcome::Closed)]);
}

#[tokio::test]
async fn a_transient_send_failure_is_a_failed_run_and_stops_nothing() {
    let store = overdue().await;
    let answers = saying(Answer::new("something"));
    let (count, _) = run(&store, answers, DeliveryResult::Failed).await;
    assert_eq!(count, 0);
    assert!(store.disabled.get().is_empty());
    assert_eq!(store.runs.get(), [(1, TaskOutcome::Failed)]);
}
