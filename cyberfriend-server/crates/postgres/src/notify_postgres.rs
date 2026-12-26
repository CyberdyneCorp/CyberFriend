//! Implements [`NotificationQueue`].
//!
//! The two bindings that matter are the ones a caller never supplies: the recipient's person id,
//! resolved from their platform account, and their readable channels, taken from the [`Viewer`] the
//! delivery service resolved from live guild state a moment earlier.
//!
//! A person who has never been seen resolves to nothing on every read path: deciding whether to
//! message somebody must not create them.
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    domain::identity::{ChannelRef, PersonRef, Viewer},
    ports::notifications::{
        NotificationPreference, NotificationQueue, PendingNotification, QueueDepth, Recipient,
    },
    pytext,
};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    notify_sql,
    retention_sql::{CREATE_PERSON, LINK_PLATFORM_ID},
    sql::{channel_ids, limit as bound},
};

pub const PLATFORM: &str = "discord";

/// How much of the source message leaves the database. The message itself is trimmed much shorter
/// before it is sent.
pub const EXCERPT_CHARS: usize = 500;

#[derive(FromRow)]
struct RecipientRow {
    platform_user_id: i64,
    first_time: bool,
}

#[derive(FromRow)]
struct PendingRow {
    ask_key: String,
    channel_id: i64,
    channel_name: String,
    source_message_id: i64,
    kind: String,
    requester_display: String,
    text: String,
    source_content: String,
    asked_at: DateTime<Utc>,
}

impl PendingRow {
    fn into_pending(self, platform: &str) -> PendingNotification {
        let excerpt = pytext::collapse(&self.source_content);
        PendingNotification {
            ask_key: self.ask_key,
            channel: ChannelRef::new(platform, self.channel_id),
            channel_name: self.channel_name,
            source_message_id: self.source_message_id,
            kind: self.kind,
            requester_display: self.requester_display,
            text: self.text,
            excerpt: pytext::head(&excerpt, EXCERPT_CHARS).to_owned(),
            asked_at: self.asked_at,
        }
    }
}

#[derive(FromRow)]
struct PreferenceRow {
    enabled: bool,
    undeliverable_at: Option<DateTime<Utc>>,
}

impl From<PreferenceRow> for NotificationPreference {
    fn from(row: PreferenceRow) -> Self {
        Self {
            enabled: row.enabled,
            undeliverable: row.undeliverable_at.is_some(),
        }
    }
}

/// The canonical person id for a platform account, without creating one.
async fn known_person(
    connection: &mut PgConnection,
    person: &PersonRef,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(notify_sql::RESOLVE_PERSON_ID)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .fetch_optional(connection)
        .await
}

/// The person's id, created on miss.
///
/// Only for somebody who has just told us to stop or go on: a preference has to be storable for a
/// person the corpus has never seen, and it is the only write here that a person asked for.
async fn created_person(connection: &mut PgConnection, person: &PersonRef) -> sqlx::Result<i64> {
    if let Some(id) = known_person(connection, person).await? {
        return Ok(id);
    }
    let created: i64 = sqlx::query_scalar(CREATE_PERSON)
        .bind(person.platform_user_id.to_string())
        .fetch_one(&mut *connection)
        .await?;
    sqlx::query(LINK_PLATFORM_ID)
        .bind(&person.platform)
        .bind(person.platform_user_id)
        .bind(created)
        .execute(connection)
        .await?;
    Ok(created)
}

pub struct PostgresNotificationQueue {
    pool: PgPool,
    platform: String,
}

impl PostgresNotificationQueue {
    pub fn new(pool: PgPool) -> Self {
        Self::for_platform(pool, PLATFORM)
    }

    pub fn for_platform(pool: PgPool, platform: impl Into<String>) -> Self {
        Self {
            pool,
            platform: platform.into(),
        }
    }
}

#[async_trait]
impl NotificationQueue for PostgresNotificationQueue {
    async fn queue_obligations(
        &self,
        now: DateTime<Utc>,
        min_confidence: f64,
        not_before: DateTime<Utc>,
        limit: usize,
    ) -> anyhow::Result<u64> {
        let queued = sqlx::query(notify_sql::QUEUE_OBLIGATIONS)
            .bind(now)
            .bind(min_confidence)
            .bind(not_before)
            .bind(bound(limit))
            .execute(&self.pool)
            .await?;
        Ok(queued.rows_affected())
    }

    async fn withdraw_settled_asks(&self, now: DateTime<Utc>) -> anyhow::Result<u64> {
        let withdrawn = sqlx::query(notify_sql::WITHDRAW_SETTLED)
            .bind(now)
            .execute(&self.pool)
            .await?;
        Ok(withdrawn.rows_affected())
    }

    async fn expire_pending(
        &self,
        cutoff: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let expired = sqlx::query(notify_sql::EXPIRE_PENDING)
            .bind(now)
            .bind(cutoff)
            .execute(&self.pool)
            .await?;
        Ok(expired.rows_affected())
    }

    async fn recipients_due(
        &self,
        now: DateTime<Utc>,
        batch_window: TimeDelta,
        min_interval: TimeDelta,
        limit: usize,
    ) -> anyhow::Result<Vec<Recipient>> {
        let rows: Vec<RecipientRow> = sqlx::query_as(notify_sql::RECIPIENTS_DUE)
            .bind(&self.platform)
            .bind(now - batch_window)
            .bind(now - min_interval)
            .bind(bound(limit))
            .fetch_all(&self.pool)
            .await?;
        let recipients = rows.into_iter().map(|row| Recipient {
            person: PersonRef::new(&self.platform, row.platform_user_id),
            first_time: row.first_time,
        });
        Ok(recipients.collect())
    }

    async fn pending_for(
        &self,
        viewer: &Viewer,
        limit: usize,
    ) -> anyhow::Result<Vec<PendingNotification>> {
        let channels = channel_ids(viewer);
        if channels.is_empty() {
            // Nothing is readable, so nothing is sendable.
            return Ok(Vec::new());
        }
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = known_person(&mut connection, &viewer.person).await? else {
            return Ok(Vec::new());
        };
        let rows: Vec<PendingRow> = sqlx::query_as(notify_sql::PENDING_FOR_VIEWER)
            .bind(person_id)
            .bind(channels)
            .bind(bound(limit))
            .fetch_all(&mut *connection)
            .await?;
        let pending = rows.into_iter().map(|row| row.into_pending(&self.platform));
        Ok(pending.collect())
    }

    async fn settle_unreadable(&self, viewer: &Viewer, now: DateTime<Utc>) -> anyhow::Result<u64> {
        let channels = channel_ids(viewer);
        if channels.is_empty() {
            // Either somebody who left the server or a guild cache that is still cold, and the two
            // cannot be told apart from here. Settling on that would discard everybody's queue
            // during a reconnect, so the rows wait for the next pass.
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = known_person(&mut tx, &viewer.person).await? else {
            return Ok(0);
        };
        let settled = sqlx::query(notify_sql::SETTLE_UNREADABLE)
            .bind(now)
            .bind(person_id)
            .bind(channels)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(settled.rows_affected())
    }

    async fn mark_sent(
        &self,
        person: &PersonRef,
        ask_keys: &[String],
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = known_person(&mut tx, person).await? else {
            return Ok(0);
        };
        let marked = sqlx::query(notify_sql::MARK_SENT)
            .bind(now)
            .bind(person_id)
            .bind(ask_keys)
            .execute(&mut *tx)
            .await?;
        // In the same transaction as the settle: a delivery recorded without its rate-limit stamp
        // would let the next pass send the same person another message immediately.
        sqlx::query(notify_sql::RECORD_SENT)
            .bind(person_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(marked.rows_affected())
    }

    async fn record_attempt(&self, person: &PersonRef, now: DateTime<Utc>) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        // An account the corpus has never seen cannot have been queued anything.
        let Some(person_id) = known_person(&mut tx, person).await? else {
            return Ok(());
        };
        sqlx::query(notify_sql::RECORD_ATTEMPT)
            .bind(person_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        now: DateTime<Utc>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = known_person(&mut tx, person).await? else {
            return Ok(0);
        };
        let settled = close_direct_messages(&mut tx, person_id, now).await?;
        tx.commit().await?;
        Ok(settled)
    }

    async fn set_enabled(
        &self,
        person: &PersonRef,
        enabled: bool,
    ) -> anyhow::Result<NotificationPreference> {
        let mut tx = self.pool.begin().await?;
        let person_id = created_person(&mut tx, person).await?;
        let stored: PreferenceRow = sqlx::query_as(notify_sql::SET_ENABLED)
            .bind(person_id)
            .bind(enabled)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stored.into())
    }

    async fn preference(&self, person: &PersonRef) -> anyhow::Result<NotificationPreference> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = known_person(&mut connection, person).await? else {
            return Ok(NotificationPreference::default());
        };
        let row: Option<PreferenceRow> = sqlx::query_as(notify_sql::READ_PREFERENCE)
            .bind(person_id)
            .fetch_optional(&mut *connection)
            .await?;
        Ok(row.map(NotificationPreference::from).unwrap_or_default())
    }

    async fn depth(&self, cap: usize) -> anyhow::Result<QueueDepth> {
        let cap = bound(cap);
        let pending: i64 = sqlx::query_scalar(notify_sql::QUEUE_DEPTH)
            .bind(cap)
            .fetch_one(&self.pool)
            .await?;
        Ok(QueueDepth {
            pending,
            capped: pending >= cap,
        })
    }
}

/// Records that the person's direct messages are closed and settles what was queued for them.
/// Returns the rows settled.
pub(crate) async fn close_direct_messages(
    connection: &mut PgConnection,
    person_id: i64,
    now: DateTime<Utc>,
) -> sqlx::Result<u64> {
    sqlx::query(notify_sql::RECORD_UNDELIVERABLE)
        .bind(person_id)
        .bind(now)
        .execute(&mut *connection)
        .await?;
    let settled = sqlx::query(notify_sql::SETTLE_UNDELIVERABLE)
        .bind(now)
        .bind(person_id)
        .execute(connection)
        .await?;
    Ok(settled.rows_affected())
}
