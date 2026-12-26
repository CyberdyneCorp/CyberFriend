use std::collections::BTreeMap;

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};

use super::Shared;
use crate::{
    domain::identity::{PersonRef, Viewer},
    ports::notifications::{
        DeliveryResult, NotificationDraft, NotificationPreference, NotificationQueue,
        NotificationSender, PendingNotification, QueueDepth, Recipient,
    },
};

/// The moment, the threshold and the age bound of a sweep.
type Sweep = (DateTime<Utc>, f64, DateTime<Utc>);

/// Records what was asked of it, and under which viewer. It settles nothing: what is pending stays.
#[derive(Debug, Default)]
pub struct FakeQueue {
    pub pending: BTreeMap<PersonRef, Vec<PendingNotification>>,
    pub due: Vec<Recipient>,
    /// How many asks the next sweep finds already settled.
    pub withdrawn: u64,
    pub viewers_read: Shared<Vec<Viewer>>,
    pub settled_unreadable: Shared<Vec<Viewer>>,
    pub sent: Shared<Vec<(PersonRef, Vec<String>)>>,
    pub attempts: Shared<Vec<(PersonRef, DateTime<Utc>)>>,
    pub undeliverable: Shared<Vec<PersonRef>>,
    pub preferences: Shared<BTreeMap<PersonRef, NotificationPreference>>,
    pub queued_with: Shared<Vec<Sweep>>,
}

impl FakeQueue {
    fn of(&self, viewer: &Viewer, readable: bool) -> Vec<PendingNotification> {
        let theirs = self.pending.get(&viewer.person).into_iter().flatten();
        let wanted = theirs.filter(|item| viewer.may_read(&item.channel) == readable);
        wanted.cloned().collect()
    }
}

#[async_trait]
impl NotificationQueue for FakeQueue {
    async fn queue_obligations(
        &self,
        now: DateTime<Utc>,
        min_confidence: f64,
        not_before: DateTime<Utc>,
        _limit: usize,
    ) -> anyhow::Result<u64> {
        let mut queued_with = self.queued_with.lock();
        queued_with.push((now, min_confidence, not_before));
        Ok(3)
    }

    async fn withdraw_settled_asks(&self, _now: DateTime<Utc>) -> anyhow::Result<u64> {
        Ok(self.withdrawn)
    }

    async fn expire_pending(
        &self,
        _cutoff: DateTime<Utc>,
        _now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        Ok(1)
    }

    async fn recipients_due(
        &self,
        _now: DateTime<Utc>,
        _batch_window: TimeDelta,
        _min_interval: TimeDelta,
        _limit: usize,
    ) -> anyhow::Result<Vec<Recipient>> {
        Ok(self.due.clone())
    }

    async fn pending_for(
        &self,
        viewer: &Viewer,
        limit: usize,
    ) -> anyhow::Result<Vec<PendingNotification>> {
        self.viewers_read.lock().push(viewer.clone());
        let mut readable = self.of(viewer, true);
        readable.truncate(limit);
        Ok(readable)
    }

    async fn settle_unreadable(&self, viewer: &Viewer, _now: DateTime<Utc>) -> anyhow::Result<u64> {
        self.settled_unreadable.lock().push(viewer.clone());
        Ok(self.of(viewer, false).len() as u64)
    }

    async fn mark_sent(
        &self,
        person: &PersonRef,
        ask_keys: &[String],
        _now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        self.sent.lock().push((person.clone(), ask_keys.to_vec()));
        Ok(ask_keys.len() as u64)
    }

    async fn record_attempt(&self, person: &PersonRef, now: DateTime<Utc>) -> anyhow::Result<()> {
        self.attempts.lock().push((person.clone(), now));
        Ok(())
    }

    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        _now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        self.undeliverable.lock().push(person.clone());
        Ok(1)
    }

    async fn set_enabled(
        &self,
        person: &PersonRef,
        enabled: bool,
    ) -> anyhow::Result<NotificationPreference> {
        let stored = NotificationPreference {
            enabled,
            ..NotificationPreference::default()
        };
        self.preferences.lock().insert(person.clone(), stored);
        Ok(stored)
    }

    async fn preference(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference> {
        let preferences = self.preferences.lock();
        Ok(preferences.get(person).copied().unwrap_or_default())
    }

    async fn depth(&self, _cap: usize) -> anyhow::Result<QueueDepth> {
        Ok(QueueDepth {
            pending: 1,
            capped: false,
        })
    }
}

/// Keeps every draft, and says of each what it was told to.
#[derive(Debug)]
pub struct FakeSender {
    /// `None` fails outright, as a gateway that throws.
    pub result: Option<DeliveryResult>,
    pub drafts: Shared<Vec<NotificationDraft>>,
}

impl FakeSender {
    pub fn answering(result: DeliveryResult) -> Self {
        Self {
            result: Some(result),
            drafts: Shared::default(),
        }
    }

    pub fn throwing() -> Self {
        Self {
            result: None,
            drafts: Shared::default(),
        }
    }
}

#[async_trait]
impl NotificationSender for FakeSender {
    async fn send(&self, draft: &NotificationDraft) -> anyhow::Result<DeliveryResult> {
        let result = self.result.context("gateway is having a moment")?;
        self.drafts.lock().push(draft.clone());
        Ok(result)
    }
}
