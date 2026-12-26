//! What traces are exported to, indexed in and deleted from.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::bail;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;

use super::{
    Shared,
    reasoning::{evidence, question},
};
use crate::{
    app::reasoning::{
        contract::{AnswerPath, RunRecord, RunStatus, RunTrace, RunTracer, TerminalCause},
        evidence::Evidence,
    },
    domain::identity::PersonRef,
    ports::{
        answers::Answer,
        tracing::{TraceDeleter, TraceIndex},
    },
};

/// Keeps every trace it is handed.
#[derive(Default)]
pub struct CapturingTracer(pub Shared<Vec<RunTrace>>);

#[async_trait]
impl RunTracer for CapturingTracer {
    async fn trace(&self, run: &RunTrace) -> anyhow::Result<()> {
        self.0.lock().push(run.clone());
        Ok(())
    }
}

/// A destination that is down.
pub struct ExplodingTracer;

#[async_trait]
impl RunTracer for ExplodingTracer {
    async fn trace(&self, _: &RunTrace) -> anyhow::Result<()> {
        bail!("destination is down")
    }
}

/// The index of exported traces, and the queue of the ones to delete, oldest first.
#[derive(Default)]
pub struct FakeTraceIndex {
    pub by_message: Shared<BTreeMap<i64, Vec<String>>>,
    /// Whose question each trace holds.
    pub askers: Shared<IndexMap<String, Option<PersonRef>>>,
    pub requested: Shared<Vec<String>>,
    pub confirmed: Shared<Vec<String>>,
    /// Opted-out askers whose unindexed traces are still to be looked for.
    pub searches: Shared<Vec<i64>>,
    pub found: Shared<BTreeMap<i64, Vec<String>>>,
    /// What `request_deletion_before` marks, and the cutoffs it was asked for.
    pub expired: Vec<String>,
    pub cutoffs: Shared<Vec<DateTime<Utc>>>,
    /// Traces quoting a message whose deletion never reached the index.
    pub missed: Shared<Vec<String>>,
    pub recorded_expired: Shared<Vec<Vec<String>>>,
}

impl FakeTraceIndex {
    pub fn holding(message_id: i64, trace_ids: &[&str]) -> Self {
        let ids = trace_ids.iter().map(|&id| id.to_owned()).collect();
        Self {
            by_message: Shared::new(BTreeMap::from([(message_id, ids)])),
            ..Self::default()
        }
    }

    pub fn pending(&self) -> Vec<String> {
        let confirmed: BTreeSet<_> = self.confirmed.get().into_iter().collect();
        let mut pending = self.requested.get();
        pending.retain(|id| !confirmed.contains(id));
        pending
    }

    fn request(&self, ids: Vec<String>) -> Vec<String> {
        self.requested.lock().extend(ids.clone());
        ids
    }
}

#[async_trait]
impl TraceIndex for FakeTraceIndex {
    async fn record_export(&self, trace_id: &str, message_ids: &[i64], asker: Option<&PersonRef>) {
        let mut by_message = self.by_message.lock();
        for id in message_ids {
            by_message.entry(*id).or_default().push(trace_id.into());
        }
        self.askers.lock().insert(trace_id.into(), asker.cloned());
    }

    async fn request_deletion_for_message(&self, message_id: i64) -> anyhow::Result<Vec<String>> {
        let ids = self.by_message.lock().get(&message_id).cloned();
        Ok(self.request(ids.unwrap_or_default()))
    }

    async fn request_deletion_for_deleted_messages(&self) -> anyhow::Result<Vec<String>> {
        Ok(self.request(std::mem::take(&mut *self.missed.lock())))
    }

    async fn request_deletion_for_asker(
        &self,
        platform_user_ids: &[i64],
    ) -> anyhow::Result<Vec<String>> {
        let is_theirs = |asker: &Option<PersonRef>| {
            let asker = asker.as_ref();
            asker.is_some_and(|person| platform_user_ids.contains(&person.platform_user_id))
        };
        let askers = self.askers.get().into_iter();
        let theirs = askers.filter(|(_, asker)| is_theirs(asker));
        Ok(self.request(theirs.map(|(id, _)| id).collect()))
    }

    async fn open_asker_searches(&self, limit: usize) -> anyhow::Result<Vec<i64>> {
        let found = self.found.lock();
        let mut open = self.searches.get();
        open.retain(|person| !found.contains_key(person));
        open.truncate(limit);
        Ok(open)
    }

    async fn record_found_traces(
        &self,
        platform_user_id: i64,
        trace_ids: &[String],
        _started: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        self.found
            .lock()
            .insert(platform_user_id, trace_ids.to_vec());
        self.request(trace_ids.to_vec());
        Ok(())
    }

    async fn request_deletion_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<Vec<String>> {
        self.cutoffs.lock().push(cutoff);
        Ok(self.request(self.expired.clone()))
    }

    async fn record_expired_traces(&self, trace_ids: &[String]) -> anyhow::Result<()> {
        self.recorded_expired.lock().push(trace_ids.to_vec());
        self.request(trace_ids.to_vec());
        Ok(())
    }

    async fn confirm_deleted(&self, trace_ids: &[String]) -> anyhow::Result<()> {
        self.confirmed.lock().extend_from_slice(trace_ids);
        Ok(())
    }

    async fn pending_deletions(&self, limit: usize) -> anyhow::Result<Vec<String>> {
        let mut pending = self.pending();
        pending.truncate(limit);
        Ok(pending)
    }
}

/// Deletes what it is told to, unless it is unreachable.
#[derive(Default)]
pub struct FakeDeleter {
    pub unreachable: Shared<bool>,
    pub deleted: Shared<Vec<String>>,
}

#[async_trait]
impl TraceDeleter for FakeDeleter {
    async fn delete_traces(&self, trace_ids: &[String]) -> bool {
        if self.unreachable.get() {
            return false;
        }
        self.deleted.lock().extend_from_slice(trace_ids);
        true
    }
}

/// A run of `asker`'s that answered from one window made of messages 101 and 102.
pub fn run_trace(asker: PersonRef) -> RunTrace {
    let mut asked = question("what happened in infra");
    asked.asker.person = asker;
    RunTrace {
        question: asked,
        answer: Answer::new("they shipped the migration"),
        record: RunRecord::new(
            AnswerPath::Fixed,
            RunStatus::Answered,
            TerminalCause::EvidenceSufficient,
        ),
        evidence: vec![Evidence {
            text: "we shipped the migration".into(),
            message_ids: vec![101, 102],
            ..evidence(1)
        }],
        language: String::new(),
    }
}
