//! How a Discord message becomes one of ours, and how history is read.
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use chrono::TimeDelta;
use cyberfriend_adapters::discord::{
    model::{Author, ChatMessage},
    source::{
        DEFAULT_RETRY, DiscordChatSource, HistoryReader, MAX_RATE_LIMIT_ATTEMPTS, RateLimited,
        Sleeper, is_ingestable, to_message,
    },
};
use cyberfriend_core::{
    app::{ingest::IngestService, windowing::WindowBuilder},
    domain::{identity::ChannelRef, messages::Message},
    ports::sources::ChatSource as _,
    testing::{Shared, store::FakeStore},
};
use futures_util::StreamExt as _;

use crate::support::{at, bot_user, by_bot, ch, in_thread, person, raw, said, scope, user};

const CHANNEL: i64 = 100;
const THREAD: i64 = 555;

// --- conversion ----------------------------------------------------------------------

#[test]
fn conversion_keeps_author_channel_and_timestamps() {
    let edited_at = at(12, 1);
    let message = to_message(&ChatMessage {
        edited_at: Some(edited_at),
        ..raw(1)
    })
    .unwrap();
    assert_eq!(message.platform_message_id, 1);
    assert_eq!(message.channel, ch(CHANNEL));
    assert_eq!(message.author, person(7));
    assert_eq!(message.created_at, at(12, 0));
    assert_eq!(message.revision(), edited_at);
}

/// "What did people ask me?" must not depend on scanning message text.
#[test]
fn mentions_are_captured_as_structure() {
    let message = ChatMessage {
        mentions: vec![user(11), user(12)],
        ..raw(1)
    };
    assert_eq!(
        to_message(&message).unwrap().mentions,
        [person(11), person(12)].into()
    );
}

#[test]
fn reply_records_the_message_it_answers() {
    let message = to_message(&ChatMessage {
        reply_to: Some(42),
        ..raw(1)
    })
    .unwrap();
    assert_eq!(message.reply_to_id, Some(42));
}

/// Indexing scope and read permission are both defined on the parent. Indexing by thread id would drop
/// every threaded message, and check the permissions of a channel nobody configured.
#[test]
fn thread_message_is_indexed_under_its_parent_channel() {
    let message = to_message(&in_thread(raw(1), THREAD)).unwrap();
    assert_eq!(message.channel, ch(CHANNEL));
    assert_eq!(message.thread_id, Some(THREAD));
}

fn to_the_bot(content: &str) -> ChatMessage {
    ChatMessage {
        mentions: vec![bot_user(999)],
        ..said(1, content)
    }
}

/// A member setting their email in a channel: the bot promises to show an email only in its owner's
/// direct messages, so the message itself must never reach the corpus.
#[test]
fn a_message_stating_ones_own_email_is_never_indexed() {
    for content in [
        "<@999> my email is leo@x.com",
        "<@!999> please remember my e-mail address is leo@x.com",
        "hey <@999>, use leo@x.com as my email",
        "<@999> meu email é leo@x.com",
        "<@999> my email is not-an-email",
        "my email is leo@x.com",
    ] {
        let message = to_the_bot(content);
        assert_eq!(to_message(&message), None, "{content}");
        assert!(!is_ingestable(&message), "{content}");
    }
}

#[test]
fn other_messages_about_facts_or_email_are_still_indexed() {
    for content in [
        "<@999> call me Leo",
        "<@999> what is the email of Leo",
        "the email relay is down again",
        "<@999> why did my email bounce?",
    ] {
        let message = to_the_bot(content);
        let converted = to_message(&message).map(|message| message.content);
        assert_eq!(converted.as_deref(), Some(content));
        assert!(is_ingestable(&message), "{content}");
    }
}

#[test]
fn bot_messages_are_not_ingestable() {
    let by_a_bot = Author {
        user: bot_user(7),
        nick: None,
    };
    assert!(!is_ingestable(&ChatMessage {
        author: by_a_bot,
        ..raw(1)
    }));
    assert!(is_ingestable(&raw(2)));
}

/// A private thread is read by its members alone, which the parent's permissions do not say.
#[test]
fn a_message_in_a_private_thread_is_never_indexed() {
    let mut message = in_thread(raw(1), THREAD);
    message.place.kind = Some(12);
    assert_eq!(to_message(&message), None);
    assert!(!is_ingestable(&message));
}

// --- history reading ---------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("boom")]
struct Boom;

/// Newest first, with an optional run of failures before the first page.
#[derive(Default)]
pub struct FakeReader {
    pub messages: Vec<ChatMessage>,
    /// They exist, and no page of history has them.
    pub unlisted: Vec<ChatMessage>,
    pub failures: Shared<Vec<anyhow::Error>>,
    pub fetches: Shared<usize>,
    pub looked_up: Shared<Vec<i64>>,
}

#[async_trait]
impl HistoryReader for FakeReader {
    async fn fetch(
        &self,
        _channel: &ChannelRef,
        before: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        *self.fetches.lock() += 1;
        if let Some(failure) = self.failures.lock().pop() {
            return Err(failure);
        }
        let mut page = self.messages.clone();
        page.sort_by_key(|message| -message.id);
        page.retain(|message| before.is_none_or(|before| message.id < before));
        page.truncate(limit);
        Ok(page)
    }

    async fn message(&self, _: &ChannelRef, id: i64) -> anyhow::Result<Option<ChatMessage>> {
        self.looked_up.lock().push(id);
        if let Some(failure) = self.failures.lock().pop() {
            return Err(failure);
        }
        let unlisted = self.unlisted.iter();
        let mut messages = self.messages.iter().chain(unlisted);
        Ok(messages.find(|message| message.id == id).cloned())
    }
}

pub fn holding(messages: impl IntoIterator<Item = ChatMessage>) -> Arc<FakeReader> {
    Arc::new(FakeReader {
        messages: messages.into_iter().collect(),
        ..FakeReader::default()
    })
}

fn rate_limited(seconds: Option<f64>) -> anyhow::Error {
    RateLimited {
        retry_after: seconds.map(Duration::from_secs_f64),
    }
    .into()
}

/// How long the source slept each time, which it did not really do.
type Slept = Arc<Shared<Vec<Duration>>>;

fn noting(slept: &Slept) -> Sleeper {
    let slept = slept.clone();
    Arc::new(move |wait| {
        slept.lock().push(wait);
        Box::pin(async {})
    })
}

fn source(reader: &Arc<FakeReader>, slept: &Slept) -> DiscordChatSource {
    DiscordChatSource::new(reader.clone()).with_sleep(noting(slept), MAX_RATE_LIMIT_ATTEMPTS)
}

async fn page(reader: &Arc<FakeReader>, before: Option<i64>, limit: usize) -> Vec<i64> {
    let page = source(reader, &Slept::default())
        .backfill(&ch(CHANNEL), before, limit)
        .await;
    page.unwrap()
        .messages
        .iter()
        .map(|message| message.platform_message_id)
        .collect()
}

#[tokio::test]
async fn backfill_returns_a_page_newest_first() {
    assert_eq!(page(&holding((1..11).map(raw)), None, 3).await, [10, 9, 8]);
}

#[tokio::test]
async fn backfill_pages_backwards_from_the_cursor() {
    assert_eq!(
        page(&holding((1..11).map(raw)), Some(8), 3).await,
        [7, 6, 5]
    );
}

#[tokio::test]
async fn backfill_drops_bot_messages() {
    assert_eq!(
        page(&holding([raw(1), by_bot(raw(2))]), None, 10).await,
        [1]
    );
}

/// Only bots spoke on this page. It is neither the end of the history nor a page to ask for again.
#[tokio::test]
async fn a_page_of_nothing_but_bot_messages_does_not_end_the_backfill() {
    let bots = (3..9).map(|id| by_bot(raw(id)));
    let reader = holding([raw(1), raw(2)].into_iter().chain(bots).chain([raw(9)]));
    let store = Arc::new(FakeStore::default());
    let chat = Arc::new(source(&reader, &Slept::default()));
    let service = IngestService::new(
        chat,
        store.clone(),
        WindowBuilder::default(),
        scope(&[CHANNEL]),
    )
    .with_page_size(2);
    service.backfill_channel(&ch(CHANNEL), 100).await.unwrap();
    assert_eq!(
        store.messages.lock().keys().copied().collect::<Vec<_>>(),
        [1, 2, 9]
    );
}

// --- rate limits ---------------------------------------------------------------------------

#[tokio::test]
async fn rate_limit_waits_the_interval_the_platform_named() {
    let (reader, slept) = (holding([raw(1)]), Slept::default());
    reader.failures.set_to(rate_limited(Some(7.5)));
    let page = source(&reader, &slept)
        .backfill(&ch(CHANNEL), None, 10)
        .await
        .unwrap();

    assert_eq!(slept.get(), [Duration::from_secs_f64(7.5)]);
    assert_eq!(page.messages.len(), 1);
    assert_eq!(reader.fetches.get(), 2, "the same page, retried");
}

#[tokio::test]
async fn rate_limit_without_an_interval_falls_back_to_a_default() {
    let (reader, slept) = (holding([raw(1)]), Slept::default());
    reader.failures.set_to(rate_limited(None));
    source(&reader, &slept)
        .backfill(&ch(CHANNEL), None, 10)
        .await
        .unwrap();
    assert_eq!(slept.get(), [DEFAULT_RETRY]);
}

#[tokio::test]
async fn errors_that_are_not_rate_limits_are_not_retried() {
    let (reader, slept) = (holding([raw(1)]), Slept::default());
    reader.failures.set_to(Boom.into());
    let error = source(&reader, &slept)
        .backfill(&ch(CHANNEL), None, 10)
        .await
        .unwrap_err();
    assert!(error.is::<Boom>());
    assert!(slept.get().is_empty());
}

/// Giving up must cost a page, never the position in the channel.
#[tokio::test]
async fn a_rate_limit_that_outlasts_our_patience_keeps_its_place() {
    let (reader, slept) = (holding((1..11).map(raw)), Slept::default());
    let chat = DiscordChatSource::new(reader.clone()).with_sleep(noting(&slept), 2);
    let store = Arc::new(FakeStore::default());
    let service = IngestService::new(
        Arc::new(chat),
        store.clone(),
        WindowBuilder::default(),
        scope(&[CHANNEL]),
    )
    .with_page_size(3);

    service.backfill_page(&ch(CHANNEL)).await.unwrap();
    assert_eq!(store.cursors.get()[&ch(CHANNEL)], 8);

    reader
        .failures
        .lock()
        .extend([rate_limited(Some(1.0)), rate_limited(Some(1.0))]);
    let error = service.backfill_page(&ch(CHANNEL)).await.unwrap_err();
    assert!(error.is::<RateLimited>());

    assert_eq!(
        store.cursors.get()[&ch(CHANNEL)],
        8,
        "the next attempt resumes here"
    );
    assert_eq!(
        slept.get(),
        [Duration::from_secs(1)],
        "waited once, then ran out of attempts"
    );
}

/// `failures` is a stack of what fails next.
trait FailsOnce {
    fn set_to(&self, failure: anyhow::Error);
}

impl FailsOnce for Shared<Vec<anyhow::Error>> {
    fn set_to(&self, failure: anyhow::Error) {
        *self.lock() = vec![failure];
    }
}

// --- the live feed ----------------------------------------------------------------------------

fn live(id: i64) -> Message {
    Message::new(
        id,
        ch(CHANNEL),
        person(7),
        "hi",
        at(12, 0) + TimeDelta::zero(),
    )
}

#[tokio::test]
async fn published_messages_arrive_on_the_stream_in_order() {
    let chat = source(&holding([]), &Slept::default());
    chat.publish(live(1));
    chat.publish(live(2));
    let arrived: Vec<_> = chat
        .stream()
        .take(2)
        .map(|message| message.platform_message_id)
        .collect()
        .await;
    assert_eq!(arrived, [1, 2]);
}

/// Buffer depth is health: a stalled store shows up here before anywhere else.
#[tokio::test]
async fn pending_reports_what_has_not_been_persisted_yet() {
    let chat = source(&holding([]), &Slept::default());
    assert_eq!(chat.pending(), 0);
    chat.publish(live(1));
    assert_eq!(chat.pending(), 1);
    chat.stream().next().await.unwrap();
    assert_eq!(chat.pending(), 0);
}
