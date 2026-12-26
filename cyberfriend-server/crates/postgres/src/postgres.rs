//! Implements the corpus [`Store`] and [`SearchBackend`], the hybrid search.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        fusion::reciprocal_rank_fusion,
        indexing::ChannelPurge,
        ingest::Rewinder,
        people::{matching, name_key},
        windowing::WindowBuilder,
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::{DirtyChannel, Message, Window},
        search::{PersonCandidate, RelevanceSource, SearchHit, SearchQuery},
    },
    ports::{
        sources::EmbeddingClient,
        store::{ExtractionContext, PendingExtraction, Revisions, SearchBackend, Store},
    },
    pytext,
};
use indexmap::IndexMap;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::{
    memory_postgres::existing_person_id,
    retention_sql::{CREATE_PERSON, LINK_PLATFORM_ID},
    sql,
};

pub const PLATFORM: &str = "discord";

/// How many messages one rebuild of a channel reads.
const REWINDOW_LIMIT: usize = 2000;

#[derive(FromRow)]
struct MessageRow {
    id: i64,
    channel_id: i64,
    content: String,
    created_at: DateTime<Utc>,
    edited_at: Option<DateTime<Utc>>,
    reply_to_id: Option<i64>,
    thread_id: Option<i64>,
    platform_user_id: i64,
    /// Missing when the statement does not read it, or the row predates display-name capture;
    /// windowing then falls back to the account id.
    #[sqlx(default)]
    author_display: Option<String>,
}

impl MessageRow {
    fn into_message(self) -> Message {
        Message {
            author_display: self.author_display.unwrap_or_default(),
            edited_at: self.edited_at,
            reply_to_id: self.reply_to_id,
            thread_id: self.thread_id,
            ..Message::new(
                self.id,
                channel(self.channel_id),
                person(self.platform_user_id),
                self.content,
                self.created_at,
            )
        }
    }
}

fn channel(id: i64) -> ChannelRef {
    ChannelRef::new(PLATFORM, id)
}

fn person(id: i64) -> PersonRef {
    PersonRef::new(PLATFORM, id)
}

fn platform_ids(channels: &[ChannelRef]) -> Vec<i64> {
    channels.iter().map(|c| c.platform_channel_id).collect()
}

/// The person's row id, creating the person under `display` if unseen.
///
/// Unlike [`memory_postgres::person_id`](crate::memory_postgres::person_id) it does not look again
/// after linking.
pub(crate) async fn person_id(
    connection: &mut PgConnection,
    person: &PersonRef,
    display: &str,
) -> sqlx::Result<i64> {
    if let Some(id) = existing_person_id(connection, person).await? {
        return Ok(id);
    }
    // The account id only as a last resort: it is what a reader sees in a citation when nothing
    // better is known.
    let name = match display {
        "" => person.platform_user_id.to_string(),
        name => name.to_owned(),
    };
    let created: i64 = sqlx::query_scalar(CREATE_PERSON)
        .bind(name)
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

pub struct PostgresStore {
    pool: PgPool,
    media_since: Option<DateTime<Utc>>,
}

impl PostgresStore {
    /// `media_since` is the oldest message whose attachments are recorded as pending media; `None`
    /// records none.
    pub fn new(pool: PgPool, media_since: Option<DateTime<Utc>>) -> Self {
        Self { pool, media_since }
    }

    /// People whose only name is their account id.
    pub async fn unnamed_people(&self, limit: usize) -> anyhow::Result<Vec<PersonRef>> {
        let ids: Vec<i64> = sqlx::query_scalar(sql::UNNAMED_PEOPLE)
            .bind(PLATFORM)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().map(person).collect())
    }

    async fn revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
        in_threads: bool,
    ) -> sqlx::Result<Vec<(i64, DateTime<Utc>, Option<i64>)>> {
        sqlx::query_as(sql::STORED_REVISIONS)
            .bind(channel.platform_channel_id)
            .bind(since)
            .bind(in_threads)
            .fetch_all(&self.pool)
            .await
    }

    async fn upsert_message(
        &self,
        connection: &mut PgConnection,
        message: &Message,
    ) -> sqlx::Result<u64> {
        // Serialises this write against a deletion of the same id: the upsert reads the deletion
        // ledger, and a read is only as good as the ordering around it.
        sqlx::query(sql::LOCK_MESSAGE)
            .bind(message.platform_message_id)
            .execute(&mut *connection)
            .await?;
        let author = person_id(connection, &message.author, &message.author_display).await?;
        if !message.author_display.is_empty() {
            // The latest name the platform gave us, so a rename does not leave every past citation
            // showing the old one.
            sqlx::query(sql::UPDATE_PERSON_DISPLAY)
                .bind(&message.author_display)
                .bind(author)
                .bind(message.created_at)
                .execute(&mut *connection)
                .await?;
        }
        sqlx::query(sql::KEEP_PERSON)
            .bind(author)
            .execute(&mut *connection)
            .await?;
        let written = sqlx::query(sql::UPSERT_MESSAGE)
            .bind(message.platform_message_id)
            .bind(message.channel.platform_channel_id)
            .bind(author)
            .bind(&message.content)
            .bind(message.created_at)
            .bind(message.edited_at)
            .bind(message.reply_to_id)
            .bind(message.thread_id)
            .execute(&mut *connection)
            .await?;
        replace_mentions(connection, message).await?;
        self.replace_media(connection, message).await?;
        Ok(written.rows_affected())
    }

    /// Matches the message's media rows to the attachments it carries now.
    ///
    /// Attachments an edit removed lose their row whatever `media_since` says. New rows are written
    /// only from `media_since` on, so switching media on never sweeps in what people posted before.
    async fn replace_media(
        &self,
        connection: &mut PgConnection,
        message: &Message,
    ) -> sqlx::Result<()> {
        let attached: Vec<i64> = message.media.iter().map(|m| m.attachment_id).collect();
        sqlx::query(sql::DROP_UNATTACHED_MEDIA)
            .bind(message.platform_message_id)
            .bind(attached)
            .execute(&mut *connection)
            .await?;
        if self
            .media_since
            .is_none_or(|since| message.created_at < since)
        {
            return Ok(());
        }
        for media in &message.media {
            sqlx::query(sql::UPSERT_MEDIA)
                .bind(media.attachment_id)
                .bind(media.kind.as_str())
                .bind(&media.content_type)
                .bind(&media.filename)
                .bind(media.byte_size)
                .bind(&media.url)
                .bind(media.duration_seconds)
                .bind(message.platform_message_id)
                .execute(&mut *connection)
                .await?;
        }
        Ok(())
    }
}

async fn replace_mentions(connection: &mut PgConnection, message: &Message) -> sqlx::Result<()> {
    sqlx::query(sql::DELETE_MENTIONS)
        .bind(message.platform_message_id)
        .execute(&mut *connection)
        .await?;
    for mentioned in &message.mentions {
        let mentioned = person_id(connection, mentioned, "").await?;
        sqlx::query(sql::INSERT_MENTION)
            .bind(message.platform_message_id)
            .bind(mentioned)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

/// Writes rebuilt windows, in the transaction that deleted the ones they replace.
///
/// `embeddings` holds the vectors of the replaced windows by their text. They are carried over when
/// the text is identical: a window is re-formed whenever any of its messages changes, so without
/// this a single edit re-embeds the whole conversation around it.
async fn insert_windows(
    connection: &mut PgConnection,
    channel_id: i64,
    windows: &[Window],
    embeddings: &HashMap<String, String>,
) -> sqlx::Result<()> {
    for window in windows {
        let window_id: i64 = sqlx::query_scalar(sql::INSERT_WINDOW)
            .bind(channel_id)
            .bind(&window.text)
            .bind(window.starts_at)
            .bind(window.ends_at)
            .bind(window.thread_id)
            .bind(embeddings.get(&window.text))
            .fetch_one(&mut *connection)
            .await?;
        sqlx::query(sql::INSERT_WINDOW_MESSAGES)
            .bind(window_id)
            .bind(&window.message_ids)
            .execute(&mut *connection)
            .await?;
    }
    sqlx::query(sql::TOMBSTONE_WINDOWS_WITH_DEAD_MESSAGES)
        .bind(channel_id)
        .execute(connection)
        .await?;
    Ok(())
}

#[derive(FromRow)]
struct WindowRow {
    id: i64,
    channel_id: i64,
    text: String,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    thread_id: Option<i64>,
    message_ids: Vec<i64>,
}

#[derive(FromRow)]
struct PendingRow {
    #[sqlx(flatten)]
    message: MessageRow,
    asks_extraction_seq: i64,
    mention_ids: Vec<i64>,
}

#[derive(FromRow)]
struct ContextRow {
    #[sqlx(flatten)]
    message: MessageRow,
    context_for: i64,
    role: String,
}

#[async_trait]
impl Rewinder for PostgresStore {
    /// Reading the messages and writing the windows is one transaction: otherwise a deletion
    /// landing in the gap tombstones nothing (no window holds the message yet) and the rebuild then
    /// publishes the retracted text in a fresh live window.
    async fn rewindow_channel(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
        builder: &WindowBuilder,
    ) -> anyhow::Result<u64> {
        let channel_id = channel.platform_channel_id;
        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::LOCK_WINDOWS_SHARED)
            .execute(&mut *tx)
            .await?;
        let rows: Vec<MessageRow> = sqlx::query_as(sql::MESSAGES_FOR_REWINDOW)
            .bind(PLATFORM)
            .bind(channel_id)
            .bind(since)
            .bind(sql::limit(REWINDOW_LIMIT))
            .fetch_all(&mut *tx)
            .await?;
        let messages = rows.into_iter().map(|row| Message {
            channel: channel.clone(),
            ..row.into_message()
        });
        let windows = builder.build(channel, &messages.collect::<Vec<_>>());

        let kept: Vec<(String, String)> = sqlx::query_as(sql::EMBEDDINGS_FROM)
            .bind(channel_id)
            .bind(since)
            .fetch_all(&mut *tx)
            .await?;
        sqlx::query(sql::DELETE_WINDOWS_FROM)
            .bind(channel_id)
            .bind(since)
            .execute(&mut *tx)
            .await?;
        insert_windows(&mut tx, channel_id, &windows, &kept.into_iter().collect()).await?;
        tx.commit().await?;
        Ok(windows.len() as u64)
    }
}

#[async_trait]
impl ChannelPurge for PostgresStore {
    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        Store::purge_channel(self, channel).await
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn upsert_messages(&self, messages: &[Message]) -> anyhow::Result<u64> {
        if messages.is_empty() {
            return Ok(0);
        }
        let mut tx = self.pool.begin().await?;
        let channels: BTreeSet<_> = messages.iter().map(|m| &m.channel).collect();
        for channel in channels {
            sqlx::query(sql::ENSURE_CHANNEL)
                .bind(channel.platform_channel_id)
                .bind(&channel.platform)
                .bind("")
                .execute(&mut *tx)
                .await?;
        }
        // By id, so that two batches overlapping on the same message take the per-message locks in
        // the same order and cannot deadlock against each other.
        let mut ordered: Vec<_> = messages.iter().collect();
        ordered.sort_by_key(|message| message.platform_message_id);
        let mut written = 0;
        for message in ordered {
            written += self.upsert_message(&mut tx, message).await?;
        }
        tx.commit().await?;
        Ok(written)
    }

    /// The ledger write comes first and is unconditional: the insert of a message whose deletion
    /// arrived first reads the ledger and is born withdrawn.
    async fn tombstone_message(
        &self,
        platform_message_id: i64,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::LOCK_MESSAGE)
            .bind(platform_message_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(sql::RECORD_TOMBSTONE)
            .bind(platform_message_id)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        sqlx::query(sql::TOMBSTONE_MESSAGE)
            .bind(at)
            .bind(platform_message_id)
            .execute(&mut *tx)
            .await?;
        // Until the window containing it is rebuilt it must not be retrievable, or the deleted text
        // resurfaces inside it.
        sqlx::query(sql::TOMBSTONE_WINDOWS_FOR_MESSAGE)
            .bind(at)
            .bind(platform_message_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(sql::WITHDRAW_MEDIA_FOR_MESSAGE)
            .bind(platform_message_id)
            .execute(&mut *tx)
            .await?;
        // And the neighbours it was windowed with must come back.
        sqlx::query(sql::MARK_DIRTY_FOR_MESSAGE)
            .bind(platform_message_id)
            .execute(&mut *tx)
            .await?;
        Ok(tx.commit().await?)
    }

    async fn stored_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<Revisions> {
        let rows = self.revisions(channel, since, false).await?;
        Ok(rows.into_iter().map(|(id, at, _)| (id, at)).collect())
    }

    async fn stored_thread_revisions(
        &self,
        channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
        let mut threads: BTreeMap<i64, Revisions> = BTreeMap::new();
        for (id, at, thread) in self.revisions(channel, since, true).await? {
            threads
                .entry(thread.unwrap_or_default())
                .or_default()
                .insert(id, at);
        }
        Ok(threads)
    }

    async fn purge_channel(&self, channel: &ChannelRef) -> anyhow::Result<u64> {
        let done = sqlx::query(sql::PURGE_CHANNEL)
            .bind(channel.platform_channel_id)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }

    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64> {
        let mut tx = self.pool.begin().await?;
        let person_id = person_id(&mut tx, person, "").await?;
        if !display_name.is_empty() {
            // A person row named after an account id is unreadable in every operator query.
            sqlx::query(sql::SET_DISPLAY_NAME)
                .bind(display_name)
                .bind(person_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(person_id)
    }

    async fn get_cursor(&self, channel: &ChannelRef) -> anyhow::Result<Option<i64>> {
        let row: Option<Option<i64>> = sqlx::query_scalar(sql::GET_CURSOR)
            .bind(channel.platform_channel_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.flatten())
    }

    async fn set_cursor(&self, channel: &ChannelRef, oldest_message_id: i64) -> anyhow::Result<()> {
        sqlx::query(sql::SET_CURSOR)
            .bind(channel.platform_channel_id)
            .bind(oldest_message_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- window maintenance ----------------------------------------------

    async fn messages_without_window(&self, limit: usize) -> anyhow::Result<Vec<Message>> {
        let rows: Vec<MessageRow> = sqlx::query_as(sql::MESSAGES_WITHOUT_WINDOW)
            .bind(PLATFORM)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(MessageRow::into_message).collect())
    }

    async fn mark_windows_dirty(
        &self,
        channel: &ChannelRef,
        at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(sql::MARK_WINDOWS_DIRTY)
            .bind(channel.platform_channel_id)
            .bind(at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn dirty_channels(&self, limit: usize) -> anyhow::Result<Vec<DirtyChannel>> {
        let rows: Vec<(i64, DateTime<Utc>, i64)> = sqlx::query_as(sql::DIRTY_CHANNELS)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        let dirty = rows
            .into_iter()
            .map(|(id, since, generation)| DirtyChannel {
                channel: channel(id),
                since,
                generation,
            });
        Ok(dirty.collect())
    }

    async fn clear_windows_dirty(
        &self,
        channel: &ChannelRef,
        generation: i64,
    ) -> anyhow::Result<()> {
        sqlx::query(sql::CLEAR_WINDOWS_DIRTY)
            .bind(channel.platform_channel_id)
            .bind(generation)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Re-runnable: the incoming windows supersede exactly the stored windows holding the same
    /// messages, so running it twice leaves the same rows rather than a second copy. One
    /// transaction, so a crash leaves the channel with its old windows rather than none.
    async fn replace_windows(
        &self,
        channel: &ChannelRef,
        windows: &[Window],
    ) -> anyhow::Result<u64> {
        if windows.is_empty() {
            return Ok(0);
        }
        let channel_id = channel.platform_channel_id;
        let message_ids: BTreeSet<i64> = windows
            .iter()
            .flat_map(|w| w.message_ids.iter().copied())
            .collect();
        let message_ids: Vec<i64> = message_ids.into_iter().collect();

        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::LOCK_WINDOWS_SHARED)
            .execute(&mut *tx)
            .await?;
        let kept: Vec<(String, String)> = sqlx::query_as(sql::SUPERSEDED_EMBEDDINGS)
            .bind(channel_id)
            .bind(&message_ids)
            .fetch_all(&mut *tx)
            .await?;
        sqlx::query(sql::DELETE_WINDOWS_FOR_MESSAGES)
            .bind(channel_id)
            .bind(&message_ids)
            .execute(&mut *tx)
            .await?;
        insert_windows(&mut tx, channel_id, windows, &kept.into_iter().collect()).await?;
        tx.commit().await?;
        Ok(windows.len() as u64)
    }

    // --- ask extraction --------------------------------------------------

    async fn messages_pending_extraction(
        &self,
        limit: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<Vec<PendingExtraction>> {
        let rows: Vec<PendingRow> = sqlx::query_as(sql::MESSAGES_PENDING_EXTRACTION)
            .bind(PLATFORM)
            .bind(platform_ids(channels))
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        let pending = rows.into_iter().map(|row| PendingExtraction {
            message: Message {
                mentions: row.mention_ids.into_iter().map(person).collect(),
                ..row.message.into_message()
            },
            generation: Some(row.asks_extraction_seq),
        });
        Ok(pending.collect())
    }

    async fn record_extraction(&self, entries: &[PendingExtraction]) -> anyhow::Result<u64> {
        if entries.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = entries
            .iter()
            .map(|e| e.message.platform_message_id)
            .collect();
        let generations: Vec<Option<i64>> = entries.iter().map(|e| e.generation).collect();
        let done = sqlx::query(sql::RECORD_EXTRACTION)
            .bind(ids)
            .bind(generations)
            .execute(&self.pool)
            .await?;
        Ok(done.rows_affected())
    }

    async fn extraction_context(
        &self,
        messages: &[Message],
        limit: usize,
    ) -> anyhow::Result<ExtractionContext> {
        let ids: Vec<i64> = messages.iter().map(|m| m.platform_message_id).collect();
        if ids.is_empty() {
            return Ok(ExtractionContext::default());
        }
        let rows: Vec<ContextRow> = sqlx::query_as(sql::EXTRACTION_CONTEXT)
            .bind(&ids)
            .bind(sql::limit(limit))
            .bind(PLATFORM)
            .fetch_all(&self.pool)
            .await?;
        // Every message asked about gets an entry, empty or not: an absent entry would send the
        // caller back to the batch's partial context.
        let mut context = ExtractionContext {
            preceding: ids.into_iter().map(|id| (id, Vec::new())).collect(),
            parents: BTreeMap::new(),
        };
        for row in rows {
            let shown = row.message.into_message();
            if row.role == "parent" {
                context.parents.insert(shown.platform_message_id, shown);
            } else {
                let before = context.preceding.entry(row.context_for);
                before.or_default().push(shown);
            }
        }
        for before in context.preceding.values_mut() {
            before.sort_by_key(|m| (m.created_at, m.platform_message_id));
        }
        Ok(context)
    }

    async fn pending_extraction_count(
        &self,
        cap: usize,
        channels: &[ChannelRef],
    ) -> anyhow::Result<i64> {
        let count = sqlx::query_scalar(sql::PENDING_EXTRACTION_COUNT)
            .bind(platform_ids(channels))
            .bind(sql::limit(cap))
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    async fn windows_missing_embeddings(&self, limit: usize) -> anyhow::Result<Vec<Window>> {
        let rows: Vec<WindowRow> = sqlx::query_as(sql::WINDOWS_MISSING_EMBEDDINGS)
            .bind(sql::limit(limit))
            .fetch_all(&self.pool)
            .await?;
        let windows = rows.into_iter().map(|row| Window {
            channel: channel(row.channel_id),
            message_ids: row.message_ids,
            text: row.text,
            starts_at: row.starts_at,
            ends_at: row.ends_at,
            thread_id: row.thread_id,
            // So the worker can write the vector back.
            window_id: Some(row.id),
        });
        Ok(windows.collect())
    }

    async fn store_embedding(&self, window_id: i64, embedding: &[f32]) -> anyhow::Result<()> {
        sqlx::query(sql::STORE_EMBEDDING)
            .bind(sql::vector_literal(embedding))
            .bind(window_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// How many of a person's best-ranked messages in the span are grouped into hits.
///
/// The topic is ranked over all of their messages in the span first, so this caps what is grouped,
/// not what is considered. With no topic the order is newest first, and a span in which one person
/// wrote more than this is answered from the newest.
pub const AUTHOR_CANDIDATES: usize = 200;

/// How many visible people whose name contains the typed word are compared.
///
/// Far more than any real server shares one; it only bounds a pathological name.
const PEOPLE_SCANNED: usize = 200;

// Accents folded in SQL the way `timespan::fold` folds them, for the narrowing LIKE. The exact
// decision is made in `app::people` on the full fold.
const ACCENTED: &str = "áàâãäåéèêëíìîïóòôõöúùûüçñý";
const PLAIN: &str = "aaaaaaeeeeiiiiooooouuuucny";

/// How many candidates each ranking returns per result wanted.
pub const OVERFETCH: usize = 3;

fn like_escape(word: &str) -> String {
    word.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(FromRow)]
struct AuthoredRow {
    message_id: i64,
    channel_id: i64,
    content: String,
    created_at: DateTime<Utc>,
    author_display: String,
    window_id: i64,
    /// `None` when no topic was ranked.
    score: Option<f64>,
}

/// Groups ranked author rows by window: best window first, lines in order.
///
/// A window's rank is its best message's. Its text is only the authors' lines, oldest first, so the
/// model reads what was said in the order it was said, and nothing anybody else said beside it.
fn authored_hits(rows: Vec<AuthoredRow>, limit: usize) -> Vec<SearchHit> {
    let mut grouped: IndexMap<i64, Vec<AuthoredRow>> = IndexMap::new();
    let mut seen = HashSet::new();
    for row in rows {
        // A message held by two live windows is cited from the better one.
        if seen.insert(row.message_id) {
            grouped.entry(row.window_id).or_default().push(row);
        }
    }
    let best = grouped.into_iter().take(limit);
    best.filter_map(|(window_id, members)| authored_hit(window_id, members))
        .collect()
}

fn authored_hit(window_id: i64, mut members: Vec<AuthoredRow>) -> Option<SearchHit> {
    // Exact cosine against the window; 0 when no topic was ranked.
    let score = members.first()?.score.unwrap_or(0.0);
    members.sort_by_key(|row| row.created_at);
    let (first, last) = (members.first()?, members.last()?);
    let lines = members.iter().map(|row| {
        let at = row.created_at.format("%Y-%m-%d %H:%M");
        format!("[{at} UTC] {}: {}", row.author_display, row.content)
    });
    Some(SearchHit {
        window_id,
        channel: channel(first.channel_id),
        text: lines.collect::<Vec<_>>().join("\n"),
        starts_at: first.created_at,
        ends_at: last.created_at,
        score,
        relevance_source: RelevanceSource::Vector,
        message_ids: members.iter().map(|row| row.message_id).collect(),
        author_display: first.author_display.clone(),
    })
}

/// A ranked window. `S` is the type of the ranking's score.
#[derive(FromRow)]
struct HitRow<S> {
    id: i64,
    channel_id: i64,
    text: String,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    score: S,
}

fn hits<S: Into<f64>>(rows: Vec<HitRow<S>>, source: RelevanceSource) -> Vec<SearchHit> {
    let hits = rows.into_iter().map(|row| SearchHit {
        window_id: row.id,
        channel: channel(row.channel_id),
        text: row.text,
        starts_at: row.starts_at,
        ends_at: row.ends_at,
        score: row.score.into(),
        relevance_source: source,
        message_ids: Vec::new(),
        author_display: String::new(),
    });
    hits.collect()
}

/// The vector of one text.
pub(crate) async fn embed_one(
    embeddings: &dyn EmbeddingClient,
    text: &str,
) -> anyhow::Result<String> {
    let vectors = embeddings.embed(&[text.to_owned()]).await?;
    let vector = vectors
        .first()
        .ok_or_else(|| anyhow::anyhow!("the embedding client returned no vector"))?;
    Ok(sql::vector_literal(vector))
}

/// Lexical and vector retrieval, fused.
///
/// Both rankings bind the viewer's channel set into their own statement, so the permission filter
/// constrains each scan rather than the fused output.
pub struct HybridSearch {
    pool: PgPool,
    embeddings: Arc<dyn EmbeddingClient>,
    overfetch: usize,
}

impl HybridSearch {
    pub fn new(pool: PgPool, embeddings: Arc<dyn EmbeddingClient>) -> Self {
        Self {
            pool,
            embeddings,
            overfetch: OVERFETCH,
        }
    }

    /// The authors' own messages, grouped into the windows that cite them.
    ///
    /// One statement carries the viewer's channels, tombstones, the authors and the span; see
    /// [`sql::AUTHOR_SEARCH`]. Each hit holds only the authors' lines and message ids, so the model
    /// never reads what anyone else said in the same conversation, and the citation lands on the
    /// author's own message.
    async fn authored(
        &self,
        channels: &[i64],
        authors: &BTreeSet<PersonRef>,
        query: &SearchQuery,
    ) -> anyhow::Result<Vec<SearchHit>> {
        let authors: Vec<i64> = authors
            .iter()
            .filter(|author| author.platform == PLATFORM)
            .map(|author| author.platform_user_id)
            .collect();
        if authors.is_empty() {
            return Ok(Vec::new());
        }
        let topic = pytext::strip(&query.text);
        // No embedding without a topic: the order is then simply newest first.
        let embedding = match topic {
            "" => None,
            topic => Some(embed_one(&*self.embeddings, topic).await?),
        };
        let rows: Vec<AuthoredRow> = sqlx::query_as(sql::AUTHOR_SEARCH)
            .bind(embedding)
            .bind(channels)
            .bind(PLATFORM)
            .bind(authors)
            .bind(query.since)
            .bind(query.until)
            .bind(topic)
            .bind(sql::limit(AUTHOR_CANDIDATES))
            .fetch_all(&self.pool)
            .await?;
        Ok(authored_hits(rows, query.limit))
    }
}

/// Attaches each window's messages, in the order they were said.
///
/// A window without its message ids can only be cited as a link to the channel, and a citation
/// nobody can check is not a citation. Only the fused survivors are resolved, so the cost is one
/// statement per search.
async fn with_message_ids(
    connection: &mut PgConnection,
    mut hits: Vec<SearchHit>,
) -> sqlx::Result<Vec<SearchHit>> {
    if hits.is_empty() {
        return Ok(hits);
    }
    let window_ids: Vec<i64> = hits.iter().map(|hit| hit.window_id).collect();
    let rows: Vec<(i64, i64)> = sqlx::query_as(sql::WINDOW_MESSAGE_IDS)
        .bind(window_ids)
        .fetch_all(connection)
        .await?;
    // Ordered by window and position, so this reconstructs each window's own sequence.
    let mut by_window: HashMap<i64, Vec<i64>> = HashMap::new();
    for (window_id, message_id) in rows {
        by_window.entry(window_id).or_default().push(message_id);
    }
    for hit in &mut hits {
        hit.message_ids = by_window.remove(&hit.window_id).unwrap_or_default();
    }
    Ok(hits)
}

#[async_trait]
impl SearchBackend for HybridSearch {
    async fn search(&self, viewer: &Viewer, query: &SearchQuery) -> anyhow::Result<Vec<SearchHit>> {
        let channels = sql::channel_ids(viewer);
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(authors) = &query.authors {
            // Set, even to nobody, means "what these people said": an empty set is a search for no
            // one, never a fall back to everyone.
            return self.authored(&channels, authors, query).await;
        }
        let candidates = sql::limit(query.limit.saturating_mul(self.overfetch));

        // Rolled back at the end, which also takes back the session setting before the connection
        // returns to the pool.
        let mut tx = self.pool.begin().await?;
        sqlx::query(sql::SESSION_SETUP).execute(&mut *tx).await?;
        let lexical: Vec<HitRow<f32>> = sqlx::query_as(sql::LEXICAL_SEARCH)
            .bind(&query.text)
            .bind(&channels)
            .bind(query.since)
            .bind(query.until)
            .bind(candidates)
            .fetch_all(&mut *tx)
            .await?;
        let embedding = embed_one(&*self.embeddings, &query.text).await?;
        let vector: Vec<HitRow<f64>> = sqlx::query_as(sql::VECTOR_SEARCH)
            .bind(embedding)
            .bind(&channels)
            .bind(query.since)
            .bind(query.until)
            .bind(candidates)
            .fetch_all(&mut *tx)
            .await?;
        let rankings = [
            hits(lexical, RelevanceSource::Lexical),
            hits(vector, RelevanceSource::Vector),
        ];
        let fused = reciprocal_rank_fusion(&rankings, Some(query.limit));
        let found = with_message_ids(&mut tx, fused).await?;
        tx.rollback().await?;
        Ok(found)
    }

    async fn thread_context(
        &self,
        viewer: &Viewer,
        platform_message_id: i64,
        radius: usize,
    ) -> anyhow::Result<Vec<Message>> {
        let channels = sql::channel_ids(viewer);
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<MessageRow> = sqlx::query_as(sql::THREAD_CONTEXT)
            .bind(platform_message_id)
            .bind(channels)
            .bind(PLATFORM)
            .bind(sql::limit(radius.saturating_mul(2)))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(MessageRow::into_message).collect())
    }

    async fn list_channels(&self, viewer: &Viewer) -> anyhow::Result<Vec<ChannelRef>> {
        let channels = sql::channel_ids(viewer);
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = sqlx::query_scalar(sql::LIST_CHANNELS)
            .bind(channels)
            .fetch_all(&self.pool)
            .await?;
        Ok(ids.into_iter().map(channel).collect())
    }

    async fn people_named(
        &self,
        viewer: &Viewer,
        name: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<PersonCandidate>> {
        let channels = sql::channel_ids(viewer);
        let key = name_key(name);
        let Some(first) = pytext::split(&key).next() else {
            return Ok(Vec::new());
        };
        if channels.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<(String, Option<i64>)> = sqlx::query_as(sql::PEOPLE_VISIBLE)
            .bind(PLATFORM)
            .bind(ACCENTED)
            .bind(PLAIN)
            .bind(format!("%{}%", like_escape(first)))
            .bind(channels)
            .bind(sql::limit(PEOPLE_SCANNED))
            .fetch_all(&self.pool)
            .await?;
        let visible = rows.into_iter().filter_map(|(display, id)| {
            Some(PersonCandidate {
                ref_: person(id?),
                display,
            })
        });
        Ok(matching(name, visible, limit))
    }
}
