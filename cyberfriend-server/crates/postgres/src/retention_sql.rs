//! SQL for retention and per-person opt-out, and the store that runs it.
//!
//! Statements and store share a module because the SQL *is* the behavior: ordered deletes whose
//! order is the entire design.
//!
//! 1. **Windows before messages.** A window holds a block of text formed from its messages; search
//!    reads that text and never re-derives it. Deleting a message cascades away its membership row
//!    and leaves the window, still live and still carrying the words.
//! 2. **Windows by `starts_at`, not `ends_at`.** A window that straddles the cutoff holds content
//!    from before it, and keying on `ends_at` would keep exactly those.
//! 3. **The affected channels are marked dirty.** Deleting a window takes its surviving neighbours
//!    out of retrieval until they are re-formed.
//!
//! Everything is a delete keyed on a value that does not change, so every pass is re-runnable.
//!
//! The opt-out statements are only half of the opt-out. The other half is a trigger that drops an
//! opted-out author's row before it is stored, whatever issued the INSERT, so a backfill cannot
//! re-import what this purged.
use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        optout::{OptOutRegistry, PersonPurge},
        retention::{CorpusPurge, CorpusRetention},
    },
    domain::identity::PersonRef,
};
use sqlx::{PgConnection, PgPool};

use crate::{memory_postgres::existing_person_id, postgres::person_id, sql};

// --- identity -----------------------------------------------------------

/// Binds: platform, platform_user_id.
/// No viewer: identity lookup; a person id, no content.
pub const PERSON_BY_PLATFORM_ID: &str = "
SELECT person_id FROM person_platform_id
WHERE platform = $1 AND platform_user_id = $2
";

/// A person may opt out before they have ever been seen as an author: the row is created so the
/// exclusion has something to key on, and the trigger can reject their first message.
///
/// Binds: display_name.
/// No viewer: write; returns the new person id only.
pub const CREATE_PERSON: &str = "INSERT INTO person (display_name) VALUES ($1) RETURNING id";

/// Binds: platform, platform_user_id, person_id.
/// No viewer: write; identity mapping.
pub const LINK_PLATFORM_ID: &str = "
INSERT INTO person_platform_id (platform, platform_user_id, person_id)
VALUES ($1, $2, $3)
ON CONFLICT DO NOTHING
";

// --- retention ----------------------------------------------------------

/// Keyed on the window's earliest content: a window straddling the cutoff carries text from before
/// it.
///
/// Binds: cutoff.
/// No viewer: write; retention, returns channel ids only.
pub const PURGE_WINDOWS_BEFORE: &str = "
DELETE FROM conversation_window
WHERE starts_at < CAST($1 AS timestamptz)
RETURNING channel_id
";

/// Membership rows, mentions, asks and reactions follow by cascade.
///
/// Binds: cutoff.
/// No viewer: write; retention.
pub const PURGE_MESSAGES_BEFORE: &str =
    "DELETE FROM message WHERE created_at < CAST($1 AS timestamptz)";

/// Asks outlive their source message only if extraction ran against something already purged; this
/// catches those rather than trusting the cascade alone.
///
/// Binds: cutoff.
/// No viewer: write; retention.
pub const PURGE_ASKS_BEFORE: &str = "DELETE FROM ask WHERE asked_at < CAST($1 AS timestamptz)";

/// Before the messages, because it reads them: a decision goes when it is older than the cutoff, or
/// when any message it rests on is. Its summary may carry the words of the proposal it settled,
/// which is older than the decision.
///
/// Binds: cutoff.
/// No viewer: write; retention.
pub const PURGE_DECISIONS_BEFORE: &str = "
DELETE FROM decision d
WHERE d.decided_at < CAST($1 AS timestamptz)
   OR EXISTS (
       SELECT 1 FROM message m
       WHERE m.id = ANY(d.evidence_message_ids)
         AND m.created_at < CAST($1 AS timestamptz)
   )
";

/// The fetch log records which message linked which URL. That is a record of what people shared, so
/// it ages out with everything else.
///
/// Binds: cutoff.
/// No viewer: write; retention.
pub const PURGE_FETCH_LOG_BEFORE: &str =
    "DELETE FROM document_fetch WHERE fetched_at < CAST($1 AS timestamptz)";

/// A window whose every message was purged keeps its text and stays searchable. Safe to run
/// concurrently with ingestion: a window and its membership rows are written in one transaction, so
/// a window without members is never seen from outside it.
///
/// No viewer: write; removes windows left with no messages.
pub const DELETE_EMPTY_WINDOWS: &str = "
DELETE FROM conversation_window w
WHERE NOT EXISTS (
    SELECT 1 FROM conversation_window_message wm WHERE wm.window_id = w.id
)
";

// --- opt-out ------------------------------------------------------------

/// Binds: person_id, reason.
/// No viewer: write; records an exclusion.
pub const RECORD_OPT_OUT: &str = "
INSERT INTO person_opt_out (person_id, reason)
VALUES ($1, $2)
ON CONFLICT (person_id) DO UPDATE SET reason = EXCLUDED.reason
";

/// Binds: person_id.
/// No viewer: write; removes an exclusion.
pub const CLEAR_OPT_OUT: &str = "DELETE FROM person_opt_out WHERE person_id = $1";

/// Binds: person_id.
/// No viewer: existence check on the exclusion list, no content.
pub const IS_OPTED_OUT: &str = "SELECT 1 FROM person_opt_out WHERE person_id = $1";

/// No viewer: operator report; who has opted out and when, no message or document text.
pub const OPTED_OUT_PEOPLE: &str = "
SELECT o.person_id, o.opted_out_at, o.reason,
       p.platform, p.platform_user_id
FROM person_opt_out o
LEFT JOIN person_platform_id p ON p.person_id = o.person_id
ORDER BY o.opted_out_at, o.person_id
";

/// The whole window, not the person's share of it: a window is one block of text, and the only way
/// to remove their words is to remove it and let the rebuild re-form the surviving conversation.
/// `starts_at` comes back so the channel can be marked dirty from the earliest point affected.
///
/// Binds: person_id.
/// No viewer: write; opt-out, returns channel ids and start times only.
pub const PURGE_PERSON_WINDOWS: &str = "
DELETE FROM conversation_window w
WHERE EXISTS (
    SELECT 1 FROM conversation_window_message wm
    JOIN message m ON m.id = wm.message_id
    WHERE wm.window_id = w.id AND m.author_person_id = $1
)
RETURNING w.channel_id, w.starts_at
";

/// Binds: person_id.
/// No viewer: write; opt-out.
pub const PURGE_PERSON_MESSAGES: &str = "DELETE FROM message WHERE author_person_id = $1";

/// Asks they made go with their messages by cascade; asks *addressed to* them do not, and those
/// name them in a list of outstanding obligations that other people can read.
///
/// Binds: person_id.
/// No viewer: write; opt-out.
pub const PURGE_PERSON_ASKS: &str = "
DELETE FROM ask
WHERE requester_person_id = $1 OR addressee_person_id = $1
";

/// Before their messages, because it reads them. Decisions they stated would go by cascade;
/// decisions somebody else stated in reply to their proposal would not, and those may restate it.
///
/// Binds: person_id.
/// No viewer: write; opt-out.
pub const PURGE_PERSON_DECISIONS: &str = "
DELETE FROM decision d
WHERE d.author_person_id = $1
   OR EXISTS (
       SELECT 1 FROM message m
       WHERE m.id = ANY(d.evidence_message_ids) AND m.author_person_id = $1
   )
";

/// Before their messages, because it reads them. The fetch log is keyed on a message id with no
/// foreign key, so nothing cascades it away.
///
/// Binds: person_id.
/// No viewer: write; opt-out, the fetch log of their messages.
pub const PURGE_PERSON_FETCHES: &str = "
DELETE FROM document_fetch f
WHERE EXISTS (
    SELECT 1 FROM message m
    WHERE m.id = f.message_id AND m.author_person_id = $1
)
";

/// Binds: person_id.
/// No viewer: write; opt-out.
pub const PURGE_PERSON_REACTIONS: &str = "DELETE FROM ask_reaction WHERE person_id = $1";

/// The mention index is how "who asked me" finds them without reading text. The mentioning message
/// belongs to somebody else and stays; this removes the person-keyed path into it. See
/// docs/operations.md for that boundary.
///
/// Binds: person_id.
/// No viewer: write; opt-out.
pub const PURGE_PERSON_MENTIONS: &str = "DELETE FROM message_mention WHERE person_id = $1";

/// Retention and opt-out.
///
/// Each operation is one transaction. A purge that half-applied would leave messages whose windows
/// are gone (invisible but re-formable) or windows whose messages are gone (visible and not
/// re-formable); only the second is a disclosure, and the transaction is what rules it out.
pub struct PostgresRetentionStore {
    pool: PgPool,
}

impl PostgresRetentionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl OptOutRegistry for PostgresRetentionStore {
    async fn record_opt_out(&self, person: &PersonRef, reason: &str) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        sqlx::query(RECORD_OPT_OUT)
            .bind(person_id)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    async fn clear_opt_out(&self, person: &PersonRef) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        sqlx::query(CLEAR_OPT_OUT)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    /// Somebody never seen is not excluded, and is not created: a read must not write.
    async fn is_opted_out(&self, person: &PersonRef) -> anyhow::Result<bool> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = existing_person_id(&mut connection, person).await? else {
            return Ok(false);
        };
        let found = sqlx::query(IS_OPTED_OUT)
            .bind(person_id)
            .fetch_optional(&mut *connection)
            .await?;
        Ok(found.is_some())
    }

    async fn purge_person(&self, person: &PersonRef) -> anyhow::Result<PersonPurge> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        // Before anything is deleted: what is being written now must be seen by the statements below.
        sqlx::query(sql::LOCK_WINDOWS).execute(&mut *tx).await?;
        sqlx::query(sql::LOCK_PERSON)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        let removed: Vec<(i64, DateTime<Utc>)> = sqlx::query_as(PURGE_PERSON_WINDOWS)
            .bind(person_id)
            .fetch_all(&mut *tx)
            .await?;
        // The earliest affected point per channel: re-forming from there is what brings the
        // surviving neighbours back into retrieval.
        let mut dirty = BTreeMap::new();
        for &(channel_id, starts_at) in &removed {
            let earliest = dirty.entry(channel_id).or_insert(starts_at);
            *earliest = starts_at.min(*earliest);
        }

        let mut purged = [0; 6];
        let statements = [
            sqlx::query(PURGE_PERSON_DECISIONS),
            sqlx::query(PURGE_PERSON_FETCHES),
            sqlx::query(PURGE_PERSON_MESSAGES),
            sqlx::query(PURGE_PERSON_ASKS),
            sqlx::query(PURGE_PERSON_REACTIONS),
            sqlx::query(PURGE_PERSON_MENTIONS),
        ];
        for (count, statement) in purged.iter_mut().zip(statements) {
            let done = statement.bind(person_id).execute(&mut *tx).await?;
            *count = done.rows_affected();
        }
        let [
            decisions,
            fetch_records,
            messages,
            asks,
            reactions,
            mentions,
        ] = purged;
        let orphaned = sqlx::query(DELETE_EMPTY_WINDOWS).execute(&mut *tx).await?;
        mark_dirty(&mut tx, &dirty).await?;
        tx.commit().await?;
        Ok(PersonPurge {
            windows: removed.len() as u64 + orphaned.rows_affected(),
            messages,
            asks,
            reactions,
            mentions,
            decisions,
            fetch_records,
        })
    }
}

#[async_trait]
impl CorpusRetention for PostgresRetentionStore {
    async fn purge_corpus_before(&self, cutoff: DateTime<Utc>) -> anyhow::Result<CorpusPurge> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::LOCK_WINDOWS).execute(&mut *tx).await?;
        let channels: Vec<i64> = sqlx::query_scalar(PURGE_WINDOWS_BEFORE)
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await?;

        let mut purged = [0; 4];
        let statements = [
            sqlx::query(PURGE_DECISIONS_BEFORE),
            sqlx::query(PURGE_MESSAGES_BEFORE),
            sqlx::query(PURGE_ASKS_BEFORE),
            sqlx::query(PURGE_FETCH_LOG_BEFORE),
        ];
        for (count, statement) in purged.iter_mut().zip(statements) {
            let done = statement.bind(cutoff).execute(&mut *tx).await?;
            *count = done.rows_affected();
        }
        let [decisions, messages, asks, fetch_records] = purged;
        let orphaned = sqlx::query(DELETE_EMPTY_WINDOWS).execute(&mut *tx).await?;
        // From the cutoff, the earliest point at which a surviving message may now be in no window.
        let dirty = channels.iter().map(|&id| (id, cutoff)).collect();
        mark_dirty(&mut tx, &dirty).await?;
        tx.commit().await?;
        Ok(CorpusPurge {
            windows: channels.len() as u64 + orphaned.rows_affected(),
            messages,
            asks,
            fetch_records,
            decisions,
        })
    }
}

async fn mark_dirty(
    connection: &mut PgConnection,
    channels: &BTreeMap<i64, DateTime<Utc>>,
) -> sqlx::Result<()> {
    for (channel_id, at) in channels {
        sqlx::query(sql::MARK_WINDOWS_DIRTY)
            .bind(channel_id)
            .bind(at)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}
