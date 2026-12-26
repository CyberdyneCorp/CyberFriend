//! The record of what was exported, so that deleting it can follow.
//!
//! Separate from the tracer itself because the two ends run in different processes: the bot exports
//! a trace and writes the mapping, `ingest` reads it when a message is deleted.
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::identity::PersonRef;

#[async_trait]
pub trait TraceIndex: Send + Sync {
    /// Notes that `trace_id` quotes these messages and was asked by `asker`.
    ///
    /// A trace whose asker has already opted out is recorded as pending deletion: the opt-out may
    /// have landed while the run was answering.
    ///
    /// Infallible on purpose: losing the mapping costs a trace that outlives its message, and
    /// failing here would cost the requester their answer. Implementations log the failure.
    async fn record_export(&self, trace_id: &str, message_ids: &[i64], asker: Option<&PersonRef>);

    /// Marks every trace quoting `message_id` for deletion; returns their ids.
    async fn request_deletion_for_message(&self, message_id: i64) -> anyhow::Result<Vec<String>>;

    /// Marks every trace quoting any message that has been deleted; returns the newly marked ids.
    async fn request_deletion_for_deleted_messages(&self) -> anyhow::Result<Vec<String>>;

    /// Marks every trace asked by one of these platform ids; returns their ids.
    async fn request_deletion_for_asker(
        &self,
        platform_user_ids: &[i64],
    ) -> anyhow::Result<Vec<String>>;

    /// Platform ids whose traces still have to be looked up at the destination.
    async fn open_asker_searches(&self, limit: usize) -> anyhow::Result<Vec<i64>>;

    /// Marks traces the destination holds for this asker, and closes the search.
    ///
    /// A search re-requested after `started` stays open for another pass.
    async fn record_found_traces(
        &self,
        platform_user_id: i64,
        trace_ids: &[String],
        started: DateTime<Utc>,
    ) -> anyhow::Result<()>;

    /// Marks every trace exported before `cutoff` for deletion; returns their ids.
    ///
    /// Only traces not already marked are returned, so a daily sweep reports what it newly expired
    /// rather than the backlog still being deleted.
    async fn request_deletion_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<Vec<String>>;

    /// Marks traces the destination holds past retention, indexed or not.
    async fn record_expired_traces(&self, trace_ids: &[String]) -> anyhow::Result<()>;

    /// Records that the destination accepted the deletion of these traces.
    async fn confirm_deleted(&self, trace_ids: &[String]) -> anyhow::Result<()>;

    /// Traces asked to be deleted that the destination has not confirmed.
    async fn pending_deletions(&self, limit: usize) -> anyhow::Result<Vec<String>>;
}

#[async_trait]
pub trait TraceDeleter: Send + Sync {
    /// Deletes these traces at the destination. `false` if it could not be done.
    ///
    /// Infallible because the caller is a deletion path: a person removing a message must not have
    /// that blocked by a trace store being down.
    async fn delete_traces(&self, trace_ids: &[String]) -> bool;
}

#[async_trait]
pub trait TraceFinder: Send + Sync {
    /// Every trace of this application the destination holds for this asker.
    ///
    /// `None` if the destination could not be read, so the search stays open and is retried. Never
    /// another application's or environment's traces.
    async fn find_traces_by_user(&self, platform_user_id: i64) -> Option<Vec<String>>;
}

#[async_trait]
pub trait ExpiredTraceFinder: Send + Sync {
    /// Every trace of this application the destination holds from before `cutoff`.
    ///
    /// `None` if the destination could not be read, so the next sweep retries. Never another
    /// application's or environment's traces.
    async fn find_traces_before(&self, cutoff: DateTime<Utc>) -> Option<Vec<String>>;
}

#[async_trait]
pub trait TracingNoticeStore: Send + Sync {
    /// Records that `person` is being shown notice `version`, once.
    ///
    /// `true` only for the call that recorded it: a person who already has this version (or a later
    /// one), or who has opted out, gets `false`, and of two concurrent calls only one gets `true`.
    /// Creates the person when nothing has seen them yet, as a first question from a DM can be.
    async fn claim_notice(
        &self,
        person: &PersonRef,
        version: i32,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool>;
}
