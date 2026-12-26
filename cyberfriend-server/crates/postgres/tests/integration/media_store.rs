//! Pending media rows: a row is written only for a message that was stored, a re-read refreshes the
//! URL and never the status, and every path that removes a message removes or withdraws what hangs
//! off it.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::{retention::CorpusRetention, windowing::WindowBuilder},
    domain::{
        identity::{ChannelRef, PersonRef},
        media::{MediaKind, MediaRef},
        messages::Message,
    },
    ports::store::Store,
};
use cyberfriend_postgres::{postgres::PostgresStore, retention_sql::PostgresRetentionStore};

use super::{
    ingest::Ingest,
    support::{TestDatabase, moment},
};

const URL: &str = "https://cdn.discordapp.com/a/1/v.ogg?ex=1";
const FRESH: &str = "https://cdn.discordapp.com/a/1/v.ogg?ex=2";

const CHANNEL: i64 = 710;

fn channel() -> ChannelRef {
    ChannelRef::new("discord", CHANNEL)
}

fn alice() -> PersonRef {
    PersonRef::new("discord", 7101)
}

fn now() -> DateTime<Utc> {
    moment("2026-09-13T12:00:00Z")
}

/// Since when media is recorded.
fn enabled() -> DateTime<Utc> {
    now() - TimeDelta::days(1)
}

fn note(attachment_id: i64) -> MediaRef {
    note_at(attachment_id, URL)
}

fn note_at(attachment_id: i64, url: &str) -> MediaRef {
    MediaRef {
        attachment_id,
        kind: MediaKind::Voice,
        content_type: "audio/ogg".into(),
        byte_size: 48_000,
        url: url.into(),
        filename: "voice-message.ogg".into(),
        duration_seconds: Some(6.5),
    }
}

/// Alice's message with these attachments.
fn message(id: i64, media: &[MediaRef]) -> Message {
    message_at(id, media, now())
}

fn message_at(id: i64, media: &[MediaRef], at: DateTime<Utc>) -> Message {
    Message {
        media: media.to_vec(),
        ..Message::new(id, channel(), alice(), "", at)
    }
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct MediaRow {
    message_id: i64,
    attachment_id: i64,
    kind: String,
    status: String,
    attempts: i16,
    source_url: String,
    text: Option<String>,
}

struct Media {
    db: TestDatabase,
}

impl Media {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        Self { db }
    }

    /// A store that records media of messages said from `since` on.
    fn store(&self, since: Option<DateTime<Utc>>) -> PostgresStore {
        PostgresStore::new(self.db.pool(), since)
    }

    async fn write(&self, messages: &[Message]) {
        let store = self.store(Some(enabled()));
        store.upsert_messages(messages).await.unwrap();
    }

    async fn update(&self, assignments: &str) {
        self.db
            .run(format!("UPDATE message_media SET {assignments}"))
            .await;
    }

    async fn rows(&self) -> Vec<MediaRow> {
        sqlx::query_as(
            "SELECT message_id, attachment_id, kind, status, attempts, source_url, text \
             FROM message_media ORDER BY message_id, attachment_id",
        )
        .fetch_all(&*self.db)
        .await
        .unwrap()
    }

    async fn message_ids(&self) -> Vec<i64> {
        self.rows().await.iter().map(|row| row.message_id).collect()
    }
}

// --- capture -----------------------------------------------------------

#[tokio::test]
async fn a_captured_voice_note_is_one_pending_row() {
    let media = Media::new().await;
    media.write(&[message(1, &[note(10)])]).await;
    let expected = MediaRow {
        message_id: 1,
        attachment_id: 10,
        kind: "voice".into(),
        status: "pending".into(),
        attempts: 0,
        source_url: URL.into(),
        text: None,
    };
    assert_eq!(media.rows().await, [expected]);
}

#[tokio::test]
async fn nothing_is_recorded_before_media_is_enabled() {
    let media = Media::new().await;
    let disabled = media.store(None);
    let first = [message(1, &[note(10)])];
    disabled.upsert_messages(&first).await.unwrap();
    let too_early = enabled() - TimeDelta::seconds(1);
    media.write(&[message_at(2, &[note(20)], too_early)]).await;
    assert!(media.rows().await.is_empty());
}

#[tokio::test]
async fn a_message_created_exactly_at_the_moment_is_recorded() {
    let media = Media::new().await;
    media.write(&[message_at(1, &[note(10)], enabled())]).await;
    assert_eq!(media.message_ids().await, [1]);
}

/// The backfill days apply to what ingest writes from now on, not to what it already holds: an
/// unchanged message is never written again. docs/operations.md promises this.
#[tokio::test]
async fn a_backfill_window_does_not_reach_history_already_imported() {
    let media = Media::new().await;
    let in_window = enabled() - TimeDelta::days(2);
    let imported = message_at(1, &[note(10)], in_window);
    let before = media.store(None);
    before
        .upsert_messages(std::slice::from_ref(&imported))
        .await
        .unwrap();

    // Posted while the process was down.
    let missed = message_at(2, &[note(20)], in_window + TimeDelta::hours(1));
    let widened = enabled() - TimeDelta::days(7);
    let store = media.store(Some(widened));
    let repaired = Ingest::over(store, CHANNEL, WindowBuilder::default())
        .reconcile(&channel(), widened, &[imported, missed], now())
        .await;
    assert_eq!(repaired, (1, 0));
    assert_eq!(media.message_ids().await, [2]);
}

#[tokio::test]
async fn a_re_read_refreshes_the_url_and_never_the_status() {
    let media = Media::new().await;
    let both = [message(1, &[note(10)]), message(2, &[note(20)])];
    media.write(&both).await;
    media.update("attempts = 2 WHERE message_id = 1").await;
    media
        .update("status = 'failed', skip_reason = 'fetch_failed' WHERE message_id = 2")
        .await;
    let fresh = |id| message(id, &[note_at(id * 10, FRESH)]);
    media.write(&[fresh(1), fresh(2)]).await;

    let rows = media.rows().await;
    let pending = (&*rows[0].status, rows[0].attempts, &*rows[0].source_url);
    assert_eq!(pending, ("pending", 2, FRESH));
    // Finished with: a new URL is no reason to try it again.
    let failed = (&*rows[1].status, &*rows[1].source_url);
    assert_eq!(failed, ("failed", URL));
}

#[tokio::test]
async fn an_edit_that_drops_an_attachment_drops_its_row() {
    let media = Media::new().await;
    media.write(&[message(1, &[note(10), note(11)])]).await;
    let edited = Message {
        edited_at: Some(now() + TimeDelta::minutes(1)),
        ..message(1, &[note(11)])
    };
    media.write(&[edited]).await;
    let kept: Vec<_> = media.rows().await.iter().map(|r| r.attachment_id).collect();
    assert_eq!(kept, [11]);
}

#[tokio::test]
async fn a_message_deleted_before_it_landed_gets_no_row() {
    let media = Media::new().await;
    media.store(None).tombstone_message(1, now()).await.unwrap();
    media.write(&[message(1, &[note(10)])]).await;
    assert!(media.rows().await.is_empty());
}

/// The trigger refuses the message, and the row has nothing to hang off.
#[tokio::test]
async fn an_opted_out_authors_voice_note_gets_no_row() {
    let media = Media::new().await;
    media.write(&[message(1, &[])]).await;
    media.db.opt_out(&alice()).await;
    media.write(&[message(2, &[note(20)])]).await;
    assert!(media.rows().await.is_empty());
}

// --- removal -----------------------------------------------------------

#[tokio::test]
async fn deleting_a_message_withdraws_its_media_in_the_same_step() {
    let media = Media::new().await;
    let both = [message(1, &[note(10)]), message(2, &[note(20)])];
    media.write(&both).await;
    media
        .update("status = 'done', text = 'o deploy é sexta' WHERE message_id = 1")
        .await;
    media.store(None).tombstone_message(1, now()).await.unwrap();

    let rows = media.rows().await;
    let withdrawn = (
        &*rows[0].status,
        rows[0].text.as_deref(),
        &*rows[0].source_url,
    );
    assert_eq!(withdrawn, ("withdrawn", None, ""));
    assert_eq!(rows[1].status, "pending");
    // And a re-read of the deleted message brings nothing back.
    media.write(&both[..1]).await;
    assert_eq!(media.rows().await[0].status, "withdrawn");
}

#[tokio::test]
async fn retention_takes_the_rows_with_the_messages() {
    let media = Media::new().await;
    let old = message_at(1, &[note(10)], now() - TimeDelta::days(40));
    let long_enabled = media.store(Some(now() - TimeDelta::days(90)));
    long_enabled
        .upsert_messages(&[old, message(2, &[note(20)])])
        .await
        .unwrap();
    assert_eq!(media.message_ids().await, [1, 2]);
    PostgresRetentionStore::new(media.db.pool())
        .purge_corpus_before(now() - TimeDelta::days(30))
        .await
        .unwrap();
    assert_eq!(media.message_ids().await, [2]);
}

#[tokio::test]
async fn opting_out_takes_the_rows_with_the_messages() {
    let media = Media::new().await;
    let bobs = Message {
        author: PersonRef::new("discord", 7102),
        ..message(2, &[note(20)])
    };
    media.write(&[message(1, &[note(10)]), bobs]).await;
    media.db.opt_out(&alice()).await;
    assert_eq!(media.message_ids().await, [2]);
}

#[tokio::test]
async fn a_channel_leaving_scope_takes_the_rows_with_it() {
    let media = Media::new().await;
    media.write(&[message(1, &[note(10)])]).await;
    assert_eq!(media.message_ids().await, [1]);
    media.store(None).purge_channel(&channel()).await.unwrap();
    assert!(media.rows().await.is_empty());
}
