//! What each gateway event does to the archive and to the cached permissions.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_adapters::discord::{
    acl::CacheInvalidator,
    gateway::{GatewayEventHandler, IngestListener, IngestSink, LiveFeed},
    model::{ChatMessage, Place},
    source::CorrectionSink,
};
use cyberfriend_core::{
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    testing::Shared,
};

use serde_json::{Value, json};

use crate::{
    support::{GUILD, at, bot_user, by_bot, ch, in_thread, offline, person, raw, said, until},
    wire,
};

const INDEXED: i64 = 100;
const UNINDEXED: i64 = 999;
const THREAD: i64 = 555;

fn now() -> DateTime<Utc> {
    at(12, 0)
}

#[derive(Default)]
pub struct FakeSink {
    pub edited: Shared<Vec<Message>>,
    pub deleted: Shared<Vec<(i64, DateTime<Utc>)>>,
}

#[async_trait]
impl CorrectionSink for FakeSink {
    async fn handle_edit(&self, message: &Message) -> anyhow::Result<()> {
        self.edited.lock().push(message.clone());
        Ok(())
    }

    async fn handle_delete(&self, message_id: i64, at: DateTime<Utc>) -> anyhow::Result<()> {
        self.deleted.lock().push((message_id, at));
        Ok(())
    }
}

impl IngestSink for FakeSink {
    fn is_indexed(&self, channel: &ChannelRef) -> bool {
        channel.platform_channel_id == INDEXED
    }
}

#[derive(Default)]
pub struct FakeFeed {
    pub published: Shared<Vec<Message>>,
}

impl LiveFeed for FakeFeed {
    fn publish(&self, message: Message) {
        self.published.lock().push(message);
    }
}

/// A cache that only records which invalidations reached it.
#[derive(Default)]
pub struct RecordingCache(pub Shared<Vec<Option<PersonRef>>>);

impl CacheInvalidator for RecordingCache {
    fn invalidate(&self, person: Option<&PersonRef>) {
        self.0.lock().push(person.cloned());
    }
}

struct Setup {
    handler: GatewayEventHandler,
    sink: Arc<FakeSink>,
    feed: Arc<FakeFeed>,
    cache: Arc<RecordingCache>,
}

fn build() -> Setup {
    let (sink, feed) = (Arc::new(FakeSink::default()), Arc::new(FakeFeed::default()));
    let cache = Arc::new(RecordingCache::default());
    let handler = GatewayEventHandler::new(sink.clone(), feed.clone())
        .with_caches(vec![cache.clone()])
        .with_clock(Arc::new(now));
    Setup {
        handler,
        sink,
        feed,
        cache,
    }
}

impl Setup {
    fn published(&self) -> Vec<String> {
        self.feed
            .published
            .get()
            .into_iter()
            .map(|message| message.content)
            .collect()
    }

    fn edited(&self) -> Vec<String> {
        self.sink
            .edited
            .get()
            .into_iter()
            .map(|message| message.content)
            .collect()
    }
}

fn elsewhere(message: ChatMessage) -> ChatMessage {
    ChatMessage {
        place: Place::channel(UNINDEXED),
        ..message
    }
}

// --- live capture ------------------------------------------------------------------

#[test]
fn message_in_an_indexed_channel_is_published() {
    let setup = build();
    setup.handler.on_message(&said(1, "deploy is green"));
    assert_eq!(setup.published(), ["deploy is green"]);
}

#[test]
fn message_outside_indexing_scope_is_never_buffered() {
    let setup = build();
    setup.handler.on_message(&elsewhere(raw(1)));
    assert!(setup.published().is_empty());
}

/// The scope check must see the parent, or threads vanish from the corpus.
#[test]
fn thread_message_is_published_under_its_parent_channel() {
    let setup = build();
    setup.handler.on_message(&in_thread(raw(1), THREAD));
    let channels: Vec<_> = setup
        .feed
        .published
        .get()
        .into_iter()
        .map(|m| m.channel)
        .collect();
    assert_eq!(channels, [ch(INDEXED)]);
}

#[test]
fn our_own_output_is_never_ingested() {
    let setup = build();
    setup.handler.on_message(&by_bot(raw(1)));
    assert!(setup.published().is_empty());
}

/// "I only show your email in a DM" must hold for the message that set it.
#[test]
fn a_member_setting_their_email_in_a_channel_is_not_published() {
    let setup = build();
    let message = said(1, "<@2> my email is leo@x.com");
    setup.handler.on_message(&ChatMessage {
        mentions: vec![bot_user(2)],
        ..message
    });
    assert!(setup.published().is_empty());
}

// --- edits ----------------------------------------------------------------------------

/// The upsert would store the email; keeping the text from before the edit is stale.
#[tokio::test]
async fn an_edit_that_states_ones_own_email_retracts_the_stored_message() {
    let setup = build();
    let edited = ChatMessage {
        edited_at: Some(now()),
        ..said(1, "my email is leo@x.com")
    };
    setup.handler.on_message_edit(&edited).await.unwrap();
    assert!(setup.edited().is_empty());
    assert_eq!(setup.sink.deleted.get(), [(1, now())]);
}

#[tokio::test]
async fn edit_replaces_the_stored_content() {
    let setup = build();
    let edited = ChatMessage {
        edited_at: Some(now()),
        ..said(1, "after")
    };
    setup.handler.on_message_edit(&edited).await.unwrap();
    assert_eq!(setup.edited(), ["after"]);
}

#[tokio::test]
async fn edit_outside_indexing_scope_is_ignored() {
    let setup = build();
    setup
        .handler
        .on_message_edit(&elsewhere(raw(1)))
        .await
        .unwrap();
    assert!(setup.edited().is_empty());
}

// --- deletions ----------------------------------------------------------------------------

/// The cached and the raw event name the message the same way here. `connection` checks that both
/// reach this.
#[tokio::test]
async fn cached_delete_is_tombstoned() {
    let setup = build();
    setup.handler.on_message_delete(raw(1).id).await.unwrap();
    assert_eq!(setup.sink.deleted.get(), [(1, now())]);
}

/// What reaches the sink when Discord sends this event to a process that ingests.
async fn deleted_by(kind: &str, data: Value, count: usize) -> Vec<i64> {
    let setup = build();
    let client = offline();
    client.listen(Arc::new(IngestListener::new(
        Arc::new(setup.handler),
        GUILD,
        |_| {},
    )));
    client.dispatch(kind, data);
    until(|| (setup.sink.deleted.get().len() == count).then_some(())).await;
    setup
        .sink
        .deleted
        .get()
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

/// The case that matters: an older message, deleted after a restart. It was never cached, and if this
/// event were not handled, the deleted text would stay retrievable indefinitely.
#[tokio::test]
async fn uncached_delete_arrives_only_as_a_raw_event() {
    let deleted = json!({"id": "42", "channel_id": INDEXED.to_string()});
    assert_eq!(deleted_by("MESSAGE_DELETE", deleted, 1).await, [42]);
}

/// Tombstoning an unstored message is free; missing one is not. The event names the thread rather
/// than its parent, so a scope check would reject exactly the deletions that came from threads.
#[tokio::test]
async fn a_delete_is_not_gated_on_indexing_scope() {
    let deleted = json!({"id": "7", "channel_id": THREAD.to_string()});
    assert_eq!(deleted_by("MESSAGE_DELETE", deleted, 1).await, [7]);
    let deleted = json!({"ids": ["8", "9"], "channel_id": UNINDEXED.to_string()});
    assert_eq!(deleted_by("MESSAGE_DELETE_BULK", deleted, 2).await, [8, 9]);
}

#[tokio::test]
async fn bulk_delete_tombstones_every_message() {
    let setup = build();
    setup.handler.on_bulk_delete(&[1, 2, 3]).await.unwrap();
    assert_eq!(
        setup.sink.deleted.get(),
        [(1, now()), (2, now()), (3, now())]
    );
}

/// Fails for these messages, as often as it says.
struct Failing {
    sink: Arc<FakeSink>,
    left: Shared<BTreeMap<i64, usize>>,
}

#[async_trait]
impl CorrectionSink for Failing {
    async fn handle_edit(&self, message: &Message) -> anyhow::Result<()> {
        self.sink.handle_edit(message).await
    }

    async fn handle_delete(&self, message_id: i64, at: DateTime<Utc>) -> anyhow::Result<()> {
        if let Some(left) = self
            .left
            .lock()
            .get_mut(&message_id)
            .filter(|left| **left > 0)
        {
            *left -= 1;
            anyhow::bail!("the database went away");
        }
        self.sink.handle_delete(message_id, at).await
    }
}

impl IngestSink for Failing {
    fn is_indexed(&self, channel: &ChannelRef) -> bool {
        self.sink.is_indexed(channel)
    }
}

/// The deletions made when Discord sends `events` and the sink fails like this.
async fn deleted_despite(
    failures: &[(i64, usize)],
    events: Vec<(&str, Value)>,
    last: i64,
) -> Vec<i64> {
    let sink = Arc::new(FakeSink::default());
    let failing = Arc::new(Failing {
        sink: sink.clone(),
        left: Shared::new(failures.iter().copied().collect()),
    });
    let handler = GatewayEventHandler::new(failing, Arc::new(FakeFeed::default()));
    let client = offline();
    let listener = IngestListener::new(Arc::new(handler), GUILD, |_| {});
    client.listen(Arc::new(listener));
    for (kind, data) in events {
        client.dispatch(kind, data);
    }
    let ids = || -> Vec<i64> { sink.deleted.get().into_iter().map(|(id, _)| id).collect() };
    while !ids().contains(&last) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ids()
}

/// Nothing sends a missed deletion again.
#[tokio::test(start_paused = true)]
async fn a_deletion_that_failed_is_tried_again_and_does_not_stop_the_next() {
    let gone = |id: i64| {
        let data = json!({"id": id.to_string(), "channel_id": INDEXED.to_string()});
        ("MESSAGE_DELETE", data)
    };
    let deleted = deleted_despite(
        &[(1, 2), (2, usize::MAX)],
        vec![gone(1), gone(2), gone(3)],
        3,
    );
    assert_eq!(deleted.await, [1, 3]);
}

#[tokio::test(start_paused = true)]
async fn a_failure_in_a_bulk_delete_spares_none_of_the_others() {
    let bulk = json!({"ids": ["1", "2", "3"], "channel_id": INDEXED.to_string()});
    let deleted = deleted_despite(&[(2, usize::MAX)], vec![("MESSAGE_DELETE_BULK", bulk)], 3).await;
    assert_eq!(deleted[..2], [1, 3]);
}

/// Every restart empties the cache, and the text from before the edit must not stay searchable.
#[tokio::test]
async fn an_edit_of_a_message_that_is_not_cached_is_applied() {
    let setup = build();
    let client = offline();
    client.listen(Arc::new(IngestListener::new(
        Arc::new(setup.handler),
        GUILD,
        |_| {},
    )));
    let author = wire::user(7, "ana");
    client.dispatch(
        "MESSAGE_UPDATE",
        wire::message(42, INDEXED, &author, "after"),
    );
    until(|| (!setup.sink.edited.get().is_empty()).then_some(())).await;
    assert_eq!(setup.sink.edited.get()[0].content, "after");
}

/// Discord dispatches the cached and raw events for the same deletion.
#[tokio::test]
async fn both_delete_events_for_one_message_are_harmless() {
    let setup = build();
    for _ in 0..2 {
        setup.handler.on_message_delete(5).await.unwrap();
    }
    assert!(setup.sink.deleted.get().iter().all(|(id, _)| *id == 5));
}

// --- permission invalidation ------------------------------------------------------------------

#[test]
fn member_update_invalidates_only_that_person() {
    let setup = build();
    setup.handler.on_member_changed(Some(&person(7)));
    assert_eq!(setup.cache.0.get(), [Some(person(7))]);
}

#[test]
fn channel_permission_change_invalidates_everyone() {
    let setup = build();
    setup.handler.on_permissions_changed();
    assert_eq!(setup.cache.0.get(), [None]);
}
