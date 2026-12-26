//! Implements [`AskStore`].
//!
//! The viewer's channel set and own person id are bound here, from the [`Viewer`], and never from
//! anything a caller passed in.
use std::collections::BTreeSet;

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::{
        model::{
            Addressee, AddresseeKind, Ask, AskKind, AskStatus, Correction, CorrectionOutcome,
            ObligationRequest, ReportedAsk, StateRefresh,
        },
        ports::AskStore,
    },
    domain::identity::{ChannelRef, PersonRef, Viewer},
    pytext,
};
use sqlx::{FromRow, PgPool, Postgres, postgres::PgArguments, query::QueryAs};

use crate::{
    asks_sql,
    memory_postgres::existing_person_id,
    postgres::{PLATFORM, person_id},
    sql,
};

/// Enough of the source message to check the extraction against. The answer layer trims further;
/// this bounds what crosses the process boundary.
pub const EXCERPT_CHARS: usize = 500;

/// Whose obligations a read is about, and from which channels.
struct Scope {
    channel_ids: Vec<i64>,
    person_id: i64,
}

type Read<'q, Row> = QueryAs<'q, Postgres, Row, PgArguments>;

/// Binds what [`asks_sql::OBLIGATIONS`] and [`asks_sql::COUNT_OBLIGATIONS`] have in common, `$1` to
/// `$9`.
fn bind_scope<'q, Row>(
    statement: Read<'q, Row>,
    scope: &'q Scope,
    request: &'q ObligationRequest,
) -> Read<'q, Row> {
    let statuses: Vec<_> = request.statuses.iter().map(|s| s.as_str()).collect();
    let kinds: Vec<_> = request.kinds.iter().map(|k| k.as_str()).collect();
    statement
        .bind(PLATFORM)
        .bind(&scope.channel_ids)
        .bind(statuses)
        .bind(kinds)
        .bind(request.min_confidence)
        .bind(scope.person_id)
        .bind(request.include_commitments)
        .bind(request.since)
        .bind(request.until)
}

#[derive(FromRow)]
struct ObligationRow {
    id: i64,
    ask_key: String,
    source_message_id: i64,
    channel_id: i64,
    thread_id: Option<i64>,
    kind: String,
    text: String,
    confidence: f64,
    status: String,
    asked_at: DateTime<Utc>,
    addressee_kind: String,
    addressee_group: Option<String>,
    requester_display: String,
    requester_platform_id: Option<i64>,
    addressee_platform_id: Option<i64>,
    source_content: String,
}

impl ObligationRow {
    /// `None` for an ask whose requester has no account on this platform: it cannot be cited, and
    /// an obligation nobody can check is not reported.
    fn into_reported(self) -> anyhow::Result<Option<ReportedAsk>> {
        let Some(requester) = self.requester_platform_id else {
            tracing::warn!(ask_key = self.ask_key, "asks.unresolvable_requester");
            return Ok(None);
        };
        let addressee = self.addressee()?;
        let words: Vec<_> = pytext::split(&self.source_content).collect();
        let source_excerpt = pytext::head(&words.join(" "), EXCERPT_CHARS).to_owned();
        let ask = Ask {
            source_message_id: self.source_message_id,
            channel: ChannelRef::new(PLATFORM, self.channel_id),
            requester: PersonRef::new(PLATFORM, requester),
            addressee,
            kind: AskKind::parse(&self.kind)
                .with_context(|| format!("unknown ask kind {:?}", self.kind))?,
            confidence: self.confidence,
            asked_at: self.asked_at,
            status: AskStatus::parse(&self.status)
                .with_context(|| format!("unknown ask status {:?}", self.status))?,
            thread_id: self.thread_id,
            closed_at: None,
            closed_by: None,
            ask_id: Some(self.id),
            key: self.ask_key,
            text: self.text,
        };
        Ok(Some(ReportedAsk {
            ask,
            requester_display: self.requester_display,
            source_excerpt,
        }))
    }

    fn addressee(&self) -> anyhow::Result<Addressee> {
        let kind = AddresseeKind::parse(&self.addressee_kind)
            .with_context(|| format!("unknown addressee kind {:?}", self.addressee_kind))?;
        Ok(match kind {
            AddresseeKind::Person => match self.addressee_platform_id {
                Some(id) => Addressee::Person(PersonRef::new(PLATFORM, id)),
                None => {
                    // The person exists but has no account on this platform. They cannot be named,
                    // and naming the wrong person is the failure to avoid.
                    tracing::warn!(ask_key = self.ask_key, "asks.unresolvable_addressee");
                    Addressee::Unattributed
                }
            },
            AddresseeKind::Group => {
                Addressee::group(self.addressee_group.as_deref().unwrap_or_default())
            }
            AddresseeKind::Unattributed => Addressee::Unattributed,
        })
    }
}

fn sorted(emojis: &BTreeSet<String>) -> Vec<&str> {
    emojis.iter().map(String::as_str).collect()
}

pub struct PostgresAskStore {
    pool: PgPool,
}

impl PostgresAskStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// `None` when there is nothing to read: a viewer with no channels, for whom an unconstrained
    /// query would return every obligation in the server, or one nothing has seen yet. Resolving a
    /// viewer never writes.
    async fn scope(&self, viewer: &Viewer) -> sqlx::Result<Option<Scope>> {
        let channel_ids = sql::channel_ids(viewer);
        if channel_ids.is_empty() {
            return Ok(None);
        }
        let mut connection = self.pool.acquire().await?;
        let person_id = existing_person_id(&mut connection, &viewer.person).await?;
        Ok(person_id.map(|person_id| Scope {
            channel_ids,
            person_id,
        }))
    }
}

#[async_trait]
impl AskStore for PostgresAskStore {
    async fn record_asks(&self, source_message_id: i64, asks: &[Ask]) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let mut written = 0;
        for ask in asks {
            let requester = person_id(&mut tx, &ask.requester, "").await?;
            let addressee = match ask.addressee.person() {
                Some(person) => Some(person_id(&mut tx, person, "").await?),
                None => None,
            };
            let stored = sqlx::query(asks_sql::UPSERT_ASK)
                .bind(&ask.key)
                .bind(ask.source_message_id)
                .bind(ask.channel.platform_channel_id)
                .bind(ask.thread_id)
                .bind(requester)
                .bind(ask.addressee.kind().as_str())
                .bind(addressee)
                .bind(ask.addressee.group_label())
                .bind(ask.kind.as_str())
                .bind(&ask.text)
                .bind(ask.confidence)
                .bind(ask.asked_at)
                .execute(&mut *tx)
                .await?;
            written += stored.rows_affected();
        }
        let keep: Vec<_> = asks.iter().map(|ask| ask.key.as_str()).collect();
        sqlx::query(asks_sql::PRUNE_ASKS)
            .bind(source_message_id)
            .bind(keep)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(written)
    }

    async fn obligations(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<Vec<ReportedAsk>> {
        let Some(scope) = self.scope(viewer).await? else {
            return Ok(Vec::new());
        };
        let statement = sqlx::query_as(asks_sql::OBLIGATIONS);
        let rows: Vec<ObligationRow> = bind_scope(statement, &scope, request)
            .bind(sql::limit(request.limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .filter_map(|row| row.into_reported().transpose())
            .collect()
    }

    async fn count_outstanding(
        &self,
        viewer: &Viewer,
        request: &ObligationRequest,
    ) -> anyhow::Result<i64> {
        let Some(scope) = self.scope(viewer).await? else {
            return Ok(0);
        };
        let statement = sqlx::query_as(asks_sql::COUNT_OBLIGATIONS);
        let (total,): (i64,) = bind_scope(statement, &scope, request)
            .fetch_one(&self.pool)
            .await?;
        Ok(total)
    }

    async fn apply_correction(
        &self,
        viewer: &Viewer,
        correction: &Correction,
    ) -> anyhow::Result<CorrectionOutcome> {
        let channel_ids = sql::channel_ids(viewer);
        if channel_ids.is_empty() {
            return Ok(CorrectionOutcome::UnknownAsk);
        }
        if correction.by != viewer.person {
            // Defence in depth: the service builds the correction from the viewer, so a mismatch
            // means somebody assembled one by hand.
            tracing::warn!(
                ask_key = correction.ask_key,
                "asks.correction_identity_mismatch"
            );
            return Ok(CorrectionOutcome::NotAddressee);
        }
        let mut tx = self.pool.begin().await?;
        let found = sqlx::query(asks_sql::ASK_EXISTS)
            .bind(&correction.ask_key)
            .bind(&channel_ids)
            .fetch_optional(&mut *tx)
            .await?;
        if found.is_none() {
            // Either there is no such ask, or it is in a channel this person may not read. Reported
            // identically: the difference is itself a disclosure.
            tx.commit().await?;
            return Ok(CorrectionOutcome::UnknownAsk);
        }
        let Some(person_id) = existing_person_id(&mut tx, &viewer.person).await? else {
            tx.commit().await?;
            return Ok(CorrectionOutcome::NotAddressee);
        };
        let applied = sqlx::query(asks_sql::APPLY_CORRECTION)
            .bind(person_id)
            .bind(correction.resolution.as_str())
            .bind(&correction.ask_key)
            .bind(&channel_ids)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(match applied {
            Some(_) => CorrectionOutcome::Applied,
            None => CorrectionOutcome::NotAddressee,
        })
    }

    /// Closes here as well as in the periodic pass, in the same transaction: the pass runs every
    /// few minutes, and watching a tick do nothing for that long reads as the feature being broken.
    async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        sqlx::query(asks_sql::RECORD_REACTION)
            .bind(source_message_id)
            .bind(person_id)
            .bind(emoji)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        let mut closed = 0;
        if !acknowledging.is_empty() {
            closed = sqlx::query(asks_sql::CLOSE_ANSWERED_BY_REACTION_FOR_MESSAGE)
                .bind(sorted(acknowledging))
                .bind(source_message_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        tx.commit().await?;
        Ok(closed)
    }

    async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<u64> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        sqlx::query(asks_sql::REMOVE_REACTION)
            .bind(source_message_id)
            .bind(person_id)
            .bind(emoji)
            .execute(&mut *tx)
            .await?;
        let mut reopened = 0;
        if !acknowledging.is_empty() {
            reopened = sqlx::query(asks_sql::REOPEN_WITHOUT_REACTION)
                .bind(source_message_id)
                .bind(sorted(acknowledging))
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        tx.commit().await?;
        Ok(reopened)
    }

    async fn refresh_state(
        &self,
        now: DateTime<Utc>,
        stale_after: TimeDelta,
        acknowledging: &BTreeSet<String>,
    ) -> anyhow::Result<StateRefresh> {
        let mut tx = self.pool.begin().await?;
        let by_reply = sqlx::query(asks_sql::CLOSE_ANSWERED_BY_REPLY)
            .execute(&mut *tx)
            .await?;
        let by_reaction = sqlx::query(asks_sql::CLOSE_ANSWERED_BY_REACTION)
            .bind(sorted(acknowledging))
            .execute(&mut *tx)
            .await?;
        let stale = sqlx::query(asks_sql::MARK_STALE)
            .bind(now - stale_after)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(StateRefresh {
            answered_by_reply: by_reply.rows_affected(),
            answered_by_reaction: by_reaction.rows_affected(),
            marked_stale: stale.rows_affected(),
        })
    }
}
