//! The durable half of "deleting a message deletes the traces quoting it".
//!
//! The bot writes here when it exports; `ingest` reads here when a message is deleted. Neither
//! process can see the other, so these tables are the whole of the connection between them.
//!
//! A failure costs a trace rather than an answer or a deletion: losing the mapping leaves a trace
//! that outlives its message, but failing the export would cost the requester their reply, and the
//! tombstone path must never be the reason a message survives.
use std::collections::BTreeSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::optout::PersonTraces, domain::identity::PersonRef, ports::tracing::TraceIndex,
};
use sqlx::{PgConnection, PgPool};

use crate::sql;

/// A trace whose asker opted out while the run was answering is born pending: the opt-out has
/// already marked that person's traces and would miss this one.
///
/// Binds: trace_id, now, asker, platform.
/// No viewer: write; the id of one exported trace and who asked. Returns no row.
pub const RECORD_TRACE: &str = "
INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id, deletion_requested_at)
VALUES (
    $1, $2, CAST($3 AS bigint),
    CASE WHEN EXISTS (
        SELECT 1 FROM person_platform_id p
        JOIN person_opt_out o ON o.person_id = p.person_id
        WHERE p.platform = $4 AND p.platform_user_id = CAST($3 AS bigint)
    ) THEN CAST($2 AS timestamptz) END
)
ON CONFLICT (trace_id) DO NOTHING
";

/// Binds: trace_id, message_id.
/// No viewer: write; which message ids a trace quotes. Returns no row.
pub const RECORD_MESSAGE: &str = "
INSERT INTO trace_export_message (trace_id, platform_message_id)
VALUES ($1, $2)
ON CONFLICT DO NOTHING
";

/// Marks every trace quoting this message, and hands back what to delete. The UPDATE returns the
/// ids rather than a separate SELECT, which would let a concurrent sweep claim the same rows.
///
/// `deletion_requested_at` is only ever set, never cleared: a trace stays asked-for until the
/// destination confirms, which is what makes a failed delete a retry rather than a loss.
///
/// Binds: now, message_id.
/// No viewer: write; marks traces quoting a deleted message, and returns trace ids only.
pub const REQUEST_DELETION: &str = "
UPDATE trace_export SET deletion_requested_at = COALESCE(deletion_requested_at, $1)
WHERE deleted_at IS NULL
  AND trace_id IN (
      SELECT trace_id FROM trace_export_message WHERE platform_message_id = $2
  )
RETURNING trace_id
";

/// Traces quoting a message that is deleted and that nothing has marked: marking failed when the
/// message was deleted, or the trace was indexed after that.
///
/// Binds: now.
/// No viewer: write; marks traces quoting deleted messages, and returns trace ids only.
pub const REQUEST_DELETION_FOR_TOMBSTONES: &str = "
UPDATE trace_export SET deletion_requested_at = $1
WHERE deleted_at IS NULL
  AND deletion_requested_at IS NULL
  AND trace_id IN (
      SELECT tm.trace_id FROM trace_export_message tm
      JOIN message_tombstone t ON t.message_id = tm.platform_message_id
  )
RETURNING trace_id
";

/// Binds: now, askers.
/// No viewer: write; marks traces of these askers' questions, and returns trace ids only.
pub const REQUEST_DELETION_FOR_ASKER: &str = "
UPDATE trace_export SET deletion_requested_at = COALESCE(deletion_requested_at, $1)
WHERE deleted_at IS NULL AND asker_platform_user_id = ANY($2)
RETURNING trace_id
";

/// Every platform id of the person, found by any one of them.
///
/// Binds: platform, platform_user_id.
/// No viewer: identity lookup; one person's id and platform ids, no content.
pub const PERSON_PLATFORM_IDS: &str = "
SELECT p.person_id, p.platform_user_id FROM person_platform_id p
WHERE p.person_id = (
    SELECT person_id FROM person_platform_id
    WHERE platform = $1 AND platform_user_id = $2
)
";

/// Traces quoting a message the person wrote. Run before their messages are purged, because the
/// message row is what says who wrote it.
///
/// Binds: now, person_id.
/// No viewer: write; marks traces quoting one person's messages, and returns trace ids only.
pub const REQUEST_DELETION_FOR_AUTHOR: &str = "
UPDATE trace_export SET deletion_requested_at = COALESCE(deletion_requested_at, $1)
WHERE deleted_at IS NULL
  AND trace_id IN (
      SELECT tm.trace_id FROM trace_export_message tm
      JOIN message m ON m.id = tm.platform_message_id
      WHERE m.author_person_id = $2
  )
RETURNING trace_id
";

/// Reopens a finished search: a person who opted in and out again may have been traced in between.
///
/// Binds: platform_user_id, now.
/// No viewer: write; queues a search at the trace store by platform id.
pub const QUEUE_ASKER_SEARCH: &str = "
INSERT INTO trace_asker_search (platform_user_id, requested_at)
VALUES ($1, $2)
ON CONFLICT (platform_user_id)
DO UPDATE SET requested_at = EXCLUDED.requested_at, completed_at = NULL
";

/// Binds: limit.
/// No viewer: ingest maintenance; platform ids still to be searched for, no content.
pub const OPEN_ASKER_SEARCHES: &str = "
SELECT platform_user_id FROM trace_asker_search
WHERE completed_at IS NULL
ORDER BY requested_at, platform_user_id
LIMIT $1
";

/// A trace found at the destination but never indexed here. One already confirmed deleted is left
/// alone: Langfuse deletes asynchronously and may still list it.
///
/// Binds: trace_id, now, asker.
/// No viewer: write; marks a trace the trace store listed. Returns no row.
pub const RECORD_FOUND_TRACE: &str = "
INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id, deletion_requested_at)
VALUES ($1, $2, $3, $2)
ON CONFLICT (trace_id) DO UPDATE
SET deletion_requested_at =
        COALESCE(trace_export.deletion_requested_at, EXCLUDED.deletion_requested_at),
    asker_platform_user_id =
        COALESCE(trace_export.asker_platform_user_id, EXCLUDED.asker_platform_user_id)
WHERE trace_export.deleted_at IS NULL
";

/// Only a search requested before it started is closed: an opt-out that reopened the row meanwhile
/// gets a fresh search. Closed by deleting the row: a finished search keyed on a platform id is a
/// record that the person was withdrawn, which an erasure must not leave behind.
///
/// Binds: platform_user_id, started.
/// No viewer: write; closes one search. Returns no row.
pub const COMPLETE_ASKER_SEARCH: &str = "
DELETE FROM trace_asker_search
WHERE platform_user_id = $1 AND completed_at IS NULL
  AND requested_at <= $2
";

/// Retention: every live trace exported before the cutoff. Rows already marked are left out so that
/// what is returned is what this sweep newly expired.
///
/// Binds: now, cutoff.
/// No viewer: write; retention, returns trace ids only.
pub const REQUEST_DELETION_BEFORE: &str = "
UPDATE trace_export SET deletion_requested_at = $1
WHERE deleted_at IS NULL AND deletion_requested_at IS NULL AND created_at < $2
RETURNING trace_id
";

/// A trace the destination still holds past retention. The asker is unknown, and one already
/// confirmed deleted is left alone as in [`RECORD_FOUND_TRACE`].
///
/// Binds: trace_id, now.
/// No viewer: write; marks a trace past retention. Returns no row.
pub const RECORD_EXPIRED_TRACE: &str = "
INSERT INTO trace_export (trace_id, created_at, deletion_requested_at)
VALUES ($1, $2, $2)
ON CONFLICT (trace_id) DO UPDATE
SET deletion_requested_at =
        COALESCE(trace_export.deletion_requested_at, EXCLUDED.deletion_requested_at)
WHERE trace_export.deleted_at IS NULL
";

/// A confirmed deletion keeps only the trace id and when it went, so that a listing Langfuse has
/// not caught up with does not queue it again. Who asked and which messages it quoted go: left
/// behind they are a per-person record of when someone asked questions.
///
/// Binds: now, trace_ids.
/// No viewer: write; records a deletion and drops who asked and what was quoted.
pub const CONFIRM_DELETED: &str = "
WITH confirmed AS (
    UPDATE trace_export SET deleted_at = $1, asker_platform_user_id = NULL
    WHERE trace_id = ANY($2) AND deleted_at IS NULL
    RETURNING trace_id
)
DELETE FROM trace_export_message
WHERE trace_id IN (SELECT trace_id FROM confirmed)
";

/// Binds: limit.
/// No viewer: ingest maintenance; trace ids still to be deleted, no content.
pub const PENDING_DELETIONS: &str = "
SELECT trace_id FROM trace_export
WHERE deletion_requested_at IS NOT NULL AND deleted_at IS NULL
-- Tie-broken on the id: two deletions requested in the same transaction share
-- a timestamp, and a sweep whose page boundary falls inside that tie would
-- skip rows it never returned.
ORDER BY deletion_requested_at, trace_id
LIMIT $1
";

pub struct PostgresTraceIndex {
    pool: PgPool,
}

impl PostgresTraceIndex {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn write_export(
        &self,
        trace_id: &str,
        message_ids: &[i64],
        asker: Option<&PersonRef>,
    ) -> sqlx::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(RECORD_TRACE)
            .bind(trace_id)
            .bind(Utc::now())
            .bind(asker.map(|person| person.platform_user_id))
            .bind(asker.map(|person| person.platform.as_str()))
            .execute(&mut *tx)
            .await?;
        let quoted: BTreeSet<_> = message_ids.iter().collect();
        for message_id in quoted {
            sqlx::query(RECORD_MESSAGE)
                .bind(trace_id)
                .bind(message_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }
}

async fn mark_asked(
    connection: &mut PgConnection,
    askers: &[i64],
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<String>> {
    if askers.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(REQUEST_DELETION_FOR_ASKER)
        .bind(now)
        .bind(askers)
        .fetch_all(connection)
        .await
}

#[async_trait]
impl PersonTraces for PostgresTraceIndex {
    /// Unlike the tombstone path it reports a failure: the caller is an opt-out, and one that
    /// reports success with the traces left behind is what this exists to prevent.
    async fn request_deletion_for_person(&self, person: &PersonRef) -> anyhow::Result<i64> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let accounts: Vec<(i64, i64)> = sqlx::query_as(PERSON_PLATFORM_IDS)
            .bind(&person.platform)
            .bind(person.platform_user_id)
            .fetch_all(&mut *tx)
            .await?;
        let mut askers: BTreeSet<i64> = accounts.iter().map(|(_, account)| *account).collect();
        askers.insert(person.platform_user_id);
        let askers: Vec<i64> = askers.into_iter().collect();
        let mut marked: BTreeSet<String> = BTreeSet::new();
        marked.extend(mark_asked(&mut tx, &askers, now).await?);
        if let Some((person_id, _)) = accounts.first() {
            let quoting: Vec<String> = sqlx::query_scalar(REQUEST_DELETION_FOR_AUTHOR)
                .bind(now)
                .bind(person_id)
                .fetch_all(&mut *tx)
                .await?;
            marked.extend(quoting);
        }
        for asker in askers {
            sqlx::query(QUEUE_ASKER_SEARCH)
                .bind(asker)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(marked.len() as i64)
    }
}

#[async_trait]
impl TraceIndex for PostgresTraceIndex {
    async fn record_export(&self, trace_id: &str, message_ids: &[i64], asker: Option<&PersonRef>) {
        if let Err(error) = self.write_export(trace_id, message_ids, asker).await {
            tracing::warn!(trace_id, %error, "tracing.index_write_failed");
        }
    }

    /// A failure is logged and reported as no trace: it must never block a tombstone.
    async fn request_deletion_for_message(&self, message_id: i64) -> anyhow::Result<Vec<String>> {
        let marked = sqlx::query_scalar(REQUEST_DELETION)
            .bind(Utc::now())
            .bind(message_id)
            .fetch_all(&self.pool)
            .await;
        Ok(marked.unwrap_or_else(|error| {
            tracing::warn!(message_id, %error, "tracing.deletion_request_failed");
            Vec::new()
        }))
    }

    async fn request_deletion_for_deleted_messages(&self) -> anyhow::Result<Vec<String>> {
        let marked = sqlx::query_scalar(REQUEST_DELETION_FOR_TOMBSTONES)
            .bind(Utc::now())
            .fetch_all(&self.pool)
            .await?;
        Ok(marked)
    }

    async fn request_deletion_for_asker(
        &self,
        platform_user_ids: &[i64],
    ) -> anyhow::Result<Vec<String>> {
        let mut connection = self.pool.acquire().await?;
        Ok(mark_asked(&mut connection, platform_user_ids, Utc::now()).await?)
    }

    async fn open_asker_searches(&self, limit: usize) -> anyhow::Result<Vec<i64>> {
        let askers = sqlx::query_scalar(OPEN_ASKER_SEARCHES)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(askers)
    }

    async fn record_found_traces(
        &self,
        platform_user_id: i64,
        trace_ids: &[String],
        started: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let found: BTreeSet<_> = trace_ids.iter().collect();
        for trace_id in found {
            sqlx::query(RECORD_FOUND_TRACE)
                .bind(trace_id)
                .bind(now)
                .bind(platform_user_id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(COMPLETE_ASKER_SEARCH)
            .bind(platform_user_id)
            .bind(started)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn request_deletion_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<Vec<String>> {
        let marked = sqlx::query_scalar(REQUEST_DELETION_BEFORE)
            .bind(Utc::now())
            .bind(cutoff)
            .fetch_all(&self.pool)
            .await?;
        Ok(marked)
    }

    async fn record_expired_traces(&self, trace_ids: &[String]) -> anyhow::Result<()> {
        if trace_ids.is_empty() {
            return Ok(());
        }
        let now = Utc::now();
        let mut tx = self.pool.begin().await?;
        let expired: BTreeSet<_> = trace_ids.iter().collect();
        for trace_id in expired {
            sqlx::query(RECORD_EXPIRED_TRACE)
                .bind(trace_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn confirm_deleted(&self, trace_ids: &[String]) -> anyhow::Result<()> {
        if trace_ids.is_empty() {
            return Ok(());
        }
        sqlx::query(CONFIRM_DELETED)
            .bind(Utc::now())
            .bind(trace_ids)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn pending_deletions(&self, limit: usize) -> anyhow::Result<Vec<String>> {
        let pending = sqlx::query_scalar(PENDING_DELETIONS)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(pending)
    }
}
