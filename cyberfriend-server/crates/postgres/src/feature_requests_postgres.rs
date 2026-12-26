//! Implements [`FeatureRequestStore`], [`FeatureRequestTriage`] and [`StatusNewsStore`].
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    domain::identity::PersonRef,
    ports::feature_requests::{
        FeatureRequest, FeatureRequestStore, FeatureRequestTriage, NewSuggestion, RequestStatus,
        SourceKind, StatusNews, StatusNewsStore, StoreResult, StoreVerdict, TriageChange,
        TriageEntry, TriagePage, TriageRefusal, Triaged,
    },
};
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    decode::known,
    feature_requests_sql as sql,
    memory_postgres::{existing_person_id, person_id},
    notify_postgres::close_direct_messages,
    sql::limit as bound,
};

#[derive(FromRow)]
struct RequestRow {
    id: i64,
    text: String,
    status: String,
    created_at: DateTime<Utc>,
    notify_on_change: bool,
}

impl RequestRow {
    fn into_request(self) -> anyhow::Result<FeatureRequest> {
        Ok(FeatureRequest {
            id: self.id,
            text: self.text,
            status: known(&self.status, RequestStatus::parse)?,
            created_at: self.created_at,
            notify_on_change: self.notify_on_change,
        })
    }
}

async fn is_opted_out(connection: &mut PgConnection, person_id: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(sql::IS_OPTED_OUT)
        .bind(person_id)
        .fetch_one(connection)
        .await
}

/// The person's row with the same normalised text.
async fn existing(
    connection: &mut PgConnection,
    person_id: i64,
    suggestion: &NewSuggestion,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(sql::EXISTING_BY_HASH)
        .bind(person_id)
        .bind(&suggestion.normalized_hash)
        .fetch_optional(connection)
        .await
}

async fn name_person(
    connection: &mut PgConnection,
    person_id: i64,
    suggestion: &NewSuggestion,
) -> sqlx::Result<()> {
    if suggestion.display_name.is_empty() {
        return Ok(());
    }
    sqlx::query(sql::NAME_PLACEHOLDER_PERSON)
        .bind(&suggestion.display_name)
        .bind(person_id)
        .bind(suggestion.person.platform_user_id.to_string())
        .execute(connection)
        .await?;
    Ok(())
}

/// Stores the suggestion, or says why not. The caller commits either way: a name learnt is kept
/// also when the text was already there.
async fn submit(
    connection: &mut PgConnection,
    suggestion: &NewSuggestion,
    now: DateTime<Utc>,
    daily_limit: i64,
) -> sqlx::Result<StoreResult> {
    let answer = |verdict, request_id| StoreResult {
        verdict,
        request_id,
    };
    // Created on miss, as memory and facts do: somebody may suggest something before ingest has
    // ever seen them post.
    let person_id = person_id(connection, &suggestion.person).await?;
    // One submission per person at a time, so the limit's count holds.
    sqlx::query(sql::LOCK_PERSON)
        .bind(person_id)
        .execute(&mut *connection)
        .await?;
    // Before the name: nothing of an opted-out person is written.
    if is_opted_out(connection, person_id).await? {
        return Ok(answer(StoreVerdict::OptedOut, None));
    }
    name_person(connection, person_id, suggestion).await?;
    if let Some(id) = existing(connection, person_id, suggestion).await? {
        return Ok(answer(StoreVerdict::Duplicate, Some(id)));
    }
    let source = &suggestion.source;
    let stored: Option<i64> = sqlx::query_scalar(sql::INSERT_WITHIN_LIMIT)
        .bind(person_id)
        .bind(&suggestion.text)
        .bind(&suggestion.normalized_hash)
        .bind(&suggestion.language)
        .bind(source.kind.as_str())
        .bind(&source.platform)
        .bind(source.guild_id)
        .bind(source.channel_id)
        .bind(now)
        .bind(daily_limit)
        .fetch_optional(&mut *connection)
        .await?;
    if stored.is_some() {
        return Ok(answer(StoreVerdict::Stored, stored));
    }
    // The insert returned nothing: a concurrent twin won the unique key, the opt-out trigger
    // dropped the row, or the limit was reached.
    if let Some(id) = existing(connection, person_id, suggestion).await? {
        return Ok(answer(StoreVerdict::Duplicate, Some(id)));
    }
    let opted_out = is_opted_out(connection, person_id).await?;
    let verdict = if opted_out {
        StoreVerdict::OptedOut
    } else {
        StoreVerdict::Limited
    };
    Ok(answer(verdict, None))
}

pub struct PostgresFeatureRequestStore {
    pool: PgPool,
}

impl PostgresFeatureRequestStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl FeatureRequestStore for PostgresFeatureRequestStore {
    async fn submit(
        &self,
        suggestion: &NewSuggestion,
        now: DateTime<Utc>,
        daily_limit: i64,
    ) -> anyhow::Result<StoreResult> {
        let mut tx = self.pool.begin().await?;
        let result = submit(&mut tx, suggestion, now, daily_limit).await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn for_person(
        &self,
        person: &PersonRef,
        limit: usize,
    ) -> anyhow::Result<Vec<FeatureRequest>> {
        let mut connection = self.pool.acquire().await?;
        let Some(person_id) = existing_person_id(&mut connection, person).await? else {
            return Ok(Vec::new());
        };
        let rows: Vec<RequestRow> = sqlx::query_as(sql::FOR_PERSON)
            .bind(person_id)
            .bind(bound(limit))
            .fetch_all(&mut *connection)
            .await?;
        rows.into_iter().map(RequestRow::into_request).collect()
    }

    async fn set_notify(
        &self,
        person: &PersonRef,
        request_id: i64,
        notify: bool,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = existing_person_id(&mut tx, person).await? else {
            return Ok(false);
        };
        let changed = sqlx::query(sql::SET_NOTIFY)
            .bind(notify)
            .bind(request_id)
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(changed.rows_affected() > 0)
    }
}

#[derive(FromRow)]
struct TriageRow {
    id: i64,
    text: String,
    language: Option<String>,
    status: String,
    admin_note: Option<String>,
    duplicate_of: Option<i64>,
    source_kind: String,
    person_name: String,
    same_text_elsewhere: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    updated_by: Option<String>,
}

impl TriageRow {
    fn into_entry(self) -> anyhow::Result<TriageEntry> {
        Ok(TriageEntry {
            id: self.id,
            text: self.text,
            language: self.language,
            status: known(&self.status, RequestStatus::parse)?,
            admin_note: self.admin_note,
            duplicate_of: self.duplicate_of,
            source_kind: known(&self.source_kind, SourceKind::parse)?,
            person_name: self.person_name,
            same_text_elsewhere: self.same_text_elsewhere,
            created_at: self.created_at,
            updated_at: self.updated_at,
            updated_by: self.updated_by,
        })
    }
}

async fn locked_row(
    connection: &mut PgConnection,
    request_id: i64,
) -> anyhow::Result<Option<TriageEntry>> {
    let row: Option<TriageRow> = sqlx::query_as(sql::TRIAGE_ROW)
        .bind(request_id)
        .fetch_optional(connection)
        .await?;
    row.map(TriageRow::into_entry).transpose()
}

/// Writes the triage fields of `before` with `change` applied. `false` when no row took them.
async fn apply(
    connection: &mut PgConnection,
    before: &TriageEntry,
    change: &TriageChange,
    actor: &str,
    now: DateTime<Utc>,
) -> sqlx::Result<bool> {
    let updated = sqlx::query(sql::TRIAGE_UPDATE)
        .bind(change.status.unwrap_or(before.status).as_str())
        .bind(change.admin_note.as_ref().unwrap_or(&before.admin_note))
        .bind(change.duplicate_of.unwrap_or(before.duplicate_of))
        .bind(now)
        .bind(actor)
        .bind(before.id)
        .execute(connection)
        .await?;
    Ok(updated.rows_affected() > 0)
}

async fn triage(
    connection: &mut PgConnection,
    request_id: i64,
    change: &TriageChange,
    actor: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<Result<Triaged, TriageRefusal>> {
    let Some(before) = locked_row(connection, request_id).await? else {
        return Ok(Err(TriageRefusal::NotFound));
    };
    if let Some(target) = change.duplicate_of.flatten() {
        let exists: bool = sqlx::query_scalar(sql::TRIAGE_EXISTS)
            .bind(target)
            .fetch_one(&mut *connection)
            .await?;
        if !exists {
            return Ok(Err(TriageRefusal::UnknownDuplicate));
        }
    }
    // The opt-out trigger drops an update to an opted-out person's row; their rows are purged
    // with the opt-out, so this is a race at most.
    if !apply(connection, &before, change, actor, now).await? {
        return Ok(Err(TriageRefusal::NotFound));
    }
    let Some(after) = locked_row(connection, request_id).await? else {
        return Ok(Err(TriageRefusal::NotFound));
    };
    Ok(Ok(Triaged { before, after }))
}

/// For the admin console.
pub struct PostgresFeatureRequestTriage {
    pool: PgPool,
}

impl PostgresFeatureRequestTriage {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl FeatureRequestTriage for PostgresFeatureRequestTriage {
    async fn triage_page(
        &self,
        status: Option<RequestStatus>,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<TriagePage> {
        let wanted = status.map(RequestStatus::as_str);
        let mut connection = self.pool.acquire().await?;
        let rows: Vec<TriageRow> = sqlx::query_as(sql::TRIAGE_PAGE)
            .bind(wanted)
            .bind(bound(limit))
            .bind(bound(offset))
            .fetch_all(&mut *connection)
            .await?;
        let total = sqlx::query_scalar(sql::TRIAGE_COUNT)
            .bind(wanted)
            .fetch_one(&mut *connection)
            .await?;
        let entries = rows.into_iter().map(TriageRow::into_entry);
        Ok(TriagePage {
            entries: entries.collect::<anyhow::Result<_>>()?,
            total,
        })
    }

    async fn triage(
        &self,
        request_id: i64,
        change: &TriageChange,
        actor: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Result<Triaged, TriageRefusal>> {
        let mut tx = self.pool.begin().await?;
        let triaged = triage(&mut tx, request_id, change, actor, now).await?;
        // Also after a refusal: the row is locked, and the sweep for news skips locked rows.
        tx.commit().await?;
        Ok(triaged)
    }
}

#[derive(FromRow)]
struct NewsRow {
    id: i64,
    status: String,
    language: Option<String>,
    text: String,
    previous: String,
    platform: String,
    platform_user_id: i64,
}

impl NewsRow {
    fn into_news(self) -> anyhow::Result<StatusNews> {
        Ok(StatusNews {
            request_id: self.id,
            person: PersonRef::new(self.platform, self.platform_user_id),
            status: known(&self.status, RequestStatus::parse)?,
            previous: self.previous,
            language: self.language,
            text: self.text,
        })
    }
}

/// For the bot's status sweep.
pub struct PostgresStatusNewsStore {
    pool: PgPool,
}

impl PostgresStatusNewsStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl StatusNewsStore for PostgresStatusNewsStore {
    async fn claim_status_news(&self, limit: usize) -> anyhow::Result<Vec<StatusNews>> {
        let mut tx = self.pool.begin().await?;
        let rows: Vec<NewsRow> = sqlx::query_as(sql::CLAIM_STATUS_NEWS)
            .bind(bound(limit))
            .fetch_all(&mut *tx)
            .await?;
        let news = rows.into_iter().map(NewsRow::into_news);
        let news = news.collect::<anyhow::Result<_>>()?;
        tx.commit().await?;
        Ok(news)
    }

    async fn release(&self, news: &StatusNews) -> anyhow::Result<()> {
        sqlx::query(sql::RELEASE_STATUS_NEWS)
            .bind(&news.previous)
            .bind(news.request_id)
            .bind(news.status.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The notification queue's own record, so `/notifications on` reopens both, and their queued
    /// notifications are settled as it would do.
    async fn record_undeliverable(
        &self,
        person: &PersonRef,
        now: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        let Some(person_id) = existing_person_id(&mut tx, person).await? else {
            return Ok(());
        };
        close_direct_messages(&mut tx, person_id, now).await?;
        tx.commit().await?;
        Ok(())
    }
}
