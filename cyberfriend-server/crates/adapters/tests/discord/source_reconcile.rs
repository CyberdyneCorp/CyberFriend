//! What reconciliation repairs after messages were edited, deleted or posted while we were away.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{
    model::ChatMessage,
    source::{
        DiscordChatSource, HistoryReader, Reconciler, RevisionLedger, reconcile_window, to_message,
    },
};
use cyberfriend_core::{
    domain::{identity::ChannelRef, messages::Message},
    ports::{sources::SourceUnavailable, store::Revisions},
    testing::{Shared, chat_source::FakeSource},
};

use crate::{
    gateway::FakeSink,
    source::{FakeReader, holding},
    support::{at, by_bot, ch, in_thread, person, raw, said},
};

const CHANNEL: i64 = 100;

fn now() -> DateTime<Utc> {
    at(12, 0)
}

fn since() -> DateTime<Utc> {
    now() - TimeDelta::hours(6)
}

/// Message `id`, posted `100 - id` minutes ago: a higher id is newer, as Discord's ids are.
fn msg(id: i64) -> Message {
    let said_at = now() - TimeDelta::minutes(100 - id);
    Message::new(id, ch(CHANNEL), person(7), "hi", said_at)
}

#[derive(Default)]
struct FakeLedger {
    revisions: Revisions,
    threads: BTreeMap<i64, Revisions>,
    asked_since: Shared<Option<DateTime<Utc>>>,
}

#[async_trait]
impl RevisionLedger for FakeLedger {
    async fn stored_revisions(
        &self,
        _channel: &ChannelRef,
        since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, DateTime<Utc>>> {
        self.asked_since.set(Some(since));
        Ok(self.revisions.clone())
    }

    async fn stored_thread_revisions(
        &self,
        _channel: &ChannelRef,
        _since: DateTime<Utc>,
    ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
        Ok(self.threads.clone())
    }
}

struct Setup {
    reconciler: Reconciler,
    sink: Arc<FakeSink>,
    ledger: Arc<FakeLedger>,
}

fn build(live: Vec<Message>, stored: impl IntoIterator<Item = Message>) -> Setup {
    let revisions = stored
        .into_iter()
        .map(|m| (m.platform_message_id, m.revision()))
        .collect();
    let ledger = Arc::new(FakeLedger {
        revisions,
        ..FakeLedger::default()
    });
    let sink = Arc::new(FakeSink::default());
    let source = Arc::new(FakeSource::holding(live));
    let reconciler =
        Reconciler::new(source, ledger.clone(), sink.clone()).with_clock(Arc::new(now));
    Setup {
        reconciler,
        sink,
        ledger,
    }
}

impl Setup {
    fn edited(&self) -> Vec<i64> {
        self.sink
            .edited
            .get()
            .iter()
            .map(|message| message.platform_message_id)
            .collect()
    }

    fn deleted(&self) -> Vec<i64> {
        self.sink
            .deleted
            .get()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }
}

#[tokio::test]
async fn message_deleted_while_offline_is_tombstoned() {
    let setup = build(vec![msg(1), msg(3)], [1, 2, 3].map(msg));
    let report = setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(setup.deleted(), [2]);
    assert_eq!(report.deleted, 1);
}

#[tokio::test]
async fn message_edited_while_offline_is_reapplied() {
    let mut edited = msg(1);
    edited.content = "after".to_owned();
    edited.edited_at = Some(now() - TimeDelta::minutes(5));
    let setup = build(vec![edited], [msg(1)]);
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    let contents: Vec<_> = setup
        .sink
        .edited
        .get()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert_eq!(contents, ["after"]);
}

/// The same comparison catches a message we never saw at all.
#[tokio::test]
async fn message_posted_while_offline_is_captured() {
    let setup = build(vec![msg(1), msg(2)], [msg(1)]);
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(setup.edited(), [2]);
    assert!(setup.deleted().is_empty());
}

/// The steady state must be free: reconciliation runs on every channel.
#[tokio::test]
async fn unchanged_history_is_left_alone() {
    let setup = build(vec![msg(1), msg(2)], [1, 2].map(msg));
    let report = setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert!(setup.edited().is_empty() && setup.deleted().is_empty());
    assert_eq!((report.updated, report.deleted), (0, 0));
}

/// Only messages inside the lookback are examined; older ones are another pass's problem, and
/// re-reading a whole channel would not be affordable.
#[tokio::test]
async fn history_is_paged_backwards_until_the_lookback_boundary() {
    let mut setup = build((1..8).map(msg).collect(), []);
    setup.reconciler = setup.reconciler.with_pages(2, 50);
    let lookback = now() - TimeDelta::minutes(96);
    let report = setup
        .reconciler
        .reconcile(&ch(CHANNEL), lookback)
        .await
        .unwrap();
    assert_eq!(report.scanned, 4);
    let mut edited = setup.edited();
    edited.sort_unstable();
    assert_eq!(edited, [4, 5, 6, 7]);
}

/// Absence *before* the lookback is not evidence of deletion. If the ledger returned messages older
/// than the scanned history, every one of them would look deleted.
#[tokio::test]
async fn the_ledger_is_asked_for_the_same_window_that_was_scanned() {
    let setup = build(vec![msg(7)], [msg(7)]);
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(setup.ledger.asked_since.get(), Some(since()));
    assert!(setup.deleted().is_empty());
}

// --- what is absent without having been deleted ---------------------------------------------

/// A reconciler over a channel as Discord has it, which holds `stored` already.
fn over(
    messages: impl IntoIterator<Item = ChatMessage>,
    stored: impl IntoIterator<Item = i64>,
) -> Setup {
    let stored = stored.into_iter().map(|id| to_message(&raw(id)).unwrap());
    let mut setup = build(Vec::new(), stored);
    let source = Arc::new(DiscordChatSource::new(holding(messages)));
    setup.reconciler =
        Reconciler::new(source, setup.ledger.clone(), setup.sink.clone()).with_clock(Arc::new(now));
    setup
}

/// Deleting is for good, so a bot's message on a page must not end the walk before the messages that
/// are older than it.
#[tokio::test]
async fn a_bot_message_does_not_make_older_messages_look_deleted() {
    let live = (1..=9).map(raw).chain([by_bot(raw(10))]);
    let mut setup = over(live, 1..=9);
    setup.reconciler = setup.reconciler.with_pages(3, 50);
    let report = setup.reconciler.reconcile(&ch(CHANNEL), since()).await;
    assert_eq!(report.unwrap().scanned, 9);
    assert!(setup.deleted().is_empty(), "{:?}", setup.deleted());
}

#[tokio::test]
async fn a_page_with_only_bot_messages_is_not_the_end_of_history() {
    let live = (1..=3).map(raw).chain((4..=9).map(|id| by_bot(raw(id))));
    let mut setup = over(live, 1..=3);
    setup.reconciler = setup.reconciler.with_pages(3, 50);
    let report = setup.reconciler.reconcile(&ch(CHANNEL), since()).await;
    assert_eq!(report.unwrap().scanned, 3);
    assert!(setup.deleted().is_empty(), "{:?}", setup.deleted());
}

/// More was said in the window than one pass reads. What it did not reach, it knows nothing about.
#[tokio::test]
async fn messages_beyond_the_last_page_read_are_left_alone() {
    let live = (1..=9).filter(|id| *id != 8).map(raw);
    let mut setup = over(live, 1..=9);
    setup.reconciler = setup.reconciler.with_pages(2, 2);
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(setup.deleted(), [8]);
}

/// A message is captured while the pass runs: it is stored, and the history read does not have it.
#[tokio::test]
async fn a_message_posted_during_the_pass_is_kept() {
    /// Holds a message from the moment the channel has been read.
    struct Capturing(Arc<FakeReader>);

    #[async_trait]
    impl RevisionLedger for Capturing {
        async fn stored_revisions(
            &self,
            _channel: &ChannelRef,
            _since: DateTime<Utc>,
        ) -> anyhow::Result<BTreeMap<i64, DateTime<Utc>>> {
            let was_read = self.0.fetches.get() > 0;
            Ok(was_read.then_some((2, now())).into_iter().collect())
        }

        async fn stored_thread_revisions(
            &self,
            _channel: &ChannelRef,
            _since: DateTime<Utc>,
        ) -> anyhow::Result<BTreeMap<i64, Revisions>> {
            Ok(BTreeMap::new())
        }
    }

    let reader = holding([raw(1)]);
    let sink = Arc::new(FakeSink::default());
    let source = Arc::new(DiscordChatSource::new(reader.clone()));
    let reconciler = Reconciler::new(source, Arc::new(Capturing(reader)), sink.clone());
    let report = reconciler.reconcile(&ch(CHANNEL), since()).await.unwrap();
    assert_eq!((report.scanned, report.deleted), (1, 0));
}

/// A place Discord reads, each with a history of its own: a channel does not list its threads.
#[derive(Default)]
struct Places(BTreeMap<i64, Arc<FakeReader>>);

#[async_trait]
impl HistoryReader for Places {
    async fn fetch(
        &self,
        place: &ChannelRef,
        before: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<ChatMessage>> {
        match self.0.get(&place.platform_channel_id) {
            Some(reader) => reader.fetch(place, before, limit).await,
            None => Err(SourceUnavailable(place.to_string()).into()),
        }
    }

    async fn message(&self, place: &ChannelRef, id: i64) -> anyhow::Result<Option<ChatMessage>> {
        self.0[&place.platform_channel_id].message(place, id).await
    }
}

const THREAD: i64 = 900;
const ARCHIVED: i64 = 901;

/// The messages of a public thread are stored under its channel. Each is compared with the thread.
#[tokio::test]
async fn messages_in_a_thread_are_compared_with_the_thread() {
    let in_channel = holding([raw(1)]);
    let threaded = holding([5, 7].map(|id| in_thread(raw(id), THREAD)));
    let places = Places([(CHANNEL, in_channel.clone()), (THREAD, threaded)].into());
    let held =
        |ids: &[i64]| -> Revisions { ids.iter().map(|id| (*id, raw(*id).created_at)).collect() };
    let ledger = FakeLedger {
        revisions: held(&[1]),
        threads: [(THREAD, held(&[5, 6, 7])), (ARCHIVED, held(&[8]))].into(),
        ..FakeLedger::default()
    };
    let sink = Arc::new(FakeSink::default());
    let source = Arc::new(DiscordChatSource::new(Arc::new(places)));
    let reconciler =
        Reconciler::new(source, Arc::new(ledger), sink.clone()).with_clock(Arc::new(now));

    for deleted in [1, 2] {
        let report = match deleted {
            1 => reconciler.reconcile(&ch(CHANNEL), since()).await,
            _ => reconciler.reconcile_history(&ch(CHANNEL)).await,
        };
        assert_eq!(report.unwrap().deleted, 1);
        // 6 is gone. What an archived thread holds cannot be read, so nothing is known about 8.
        assert_eq!(sink.deleted.get(), vec![(6, now()); deleted]);
        assert!(sink.edited.get().is_empty());
        assert!(in_channel.looked_up.get().is_empty());
    }
}

#[tokio::test]
async fn an_archived_thread_that_cannot_be_read_is_left_alone() {
    let ledger = FakeLedger {
        threads: [(ARCHIVED, [(8, now())].into())].into(),
        ..FakeLedger::default()
    };
    let sink = Arc::new(FakeSink::default());
    let places = Places([(CHANNEL, holding([]))].into());
    let source = Arc::new(DiscordChatSource::new(Arc::new(places)));
    let reconciler = Reconciler::new(source, Arc::new(ledger), sink.clone());
    let report = reconciler.reconcile(&ch(CHANNEL), since()).await;
    assert_eq!(report.unwrap().deleted, 0);
    assert!(sink.deleted.get().is_empty());
}

/// Whatever reason history had to leave a message out: only Discord's word that it does not exist
/// deletes it here.
#[tokio::test]
async fn a_message_history_omits_is_kept_when_the_platform_still_has_it() {
    let reader = Arc::new(FakeReader {
        messages: vec![raw(1), raw(4)],
        unlisted: vec![raw(2)],
        ..FakeReader::default()
    });
    let stored = (1..=4).map(|id| to_message(&raw(id)).unwrap());
    let mut setup = build(Vec::new(), stored);
    let source = Arc::new(DiscordChatSource::new(reader.clone()));
    setup.reconciler = Reconciler::new(source, setup.ledger.clone(), setup.sink.clone());
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(reader.looked_up.get(), [2, 3]);
    assert_eq!(setup.deleted(), [3]);
}

/// Without the permission to read history Discord answers with an empty page, and refuses the
/// message itself. Taken for a deletion, that would empty the whole memory. Which answers mean that a
/// message does not exist is tested in `connection.rs`.
#[tokio::test]
async fn only_unknown_message_is_an_answer() {
    struct Forbidden;

    #[async_trait]
    impl HistoryReader for Forbidden {
        async fn fetch(
            &self,
            _: &ChannelRef,
            _: Option<i64>,
            _: usize,
        ) -> anyhow::Result<Vec<ChatMessage>> {
            Ok(Vec::new())
        }

        async fn message(&self, _: &ChannelRef, _: i64) -> anyhow::Result<Option<ChatMessage>> {
            anyhow::bail!("Missing Access")
        }
    }

    let mut setup = build(Vec::new(), [1, 2].map(msg));
    let source = Arc::new(DiscordChatSource::new(Arc::new(Forbidden)));
    setup.reconciler = Reconciler::new(source, setup.ledger.clone(), setup.sink.clone());
    assert!(
        setup
            .reconciler
            .reconcile_history(&ch(CHANNEL))
            .await
            .is_err()
    );
    assert!(setup.deleted().is_empty());
}

/// A message its author has since made one we do not keep: it exists, and must go all the same.
#[tokio::test]
async fn a_message_edited_to_hold_a_personal_fact_is_withdrawn() {
    let withheld = said(2, "my email is ana@example.com");
    assert_eq!(to_message(&withheld), None);
    let setup = over([raw(1), withheld], 1..=2);
    setup
        .reconciler
        .reconcile(&ch(CHANNEL), since())
        .await
        .unwrap();
    assert_eq!(setup.deleted(), [2]);
}

/// The pass over all history is what finds a deletion older than a day, and an edit.
#[tokio::test]
async fn the_history_pass_reaches_everything_stored_and_nothing_older() {
    let mut live: Vec<_> = (1..=30).filter(|id| *id != 12).map(raw).collect();
    for message in &mut live {
        message.created_at -= TimeDelta::days(400);
    }
    live[19].edited_at = Some(now());
    let edited = live[19].id;
    let stored = (10..=30).map(|id| {
        let mut message = to_message(&raw(id)).unwrap();
        message.created_at -= TimeDelta::days(400);
        message
    });
    let mut setup = build(Vec::new(), stored);
    let source = Arc::new(DiscordChatSource::new(holding(live)));
    setup.reconciler =
        Reconciler::new(source, setup.ledger.clone(), setup.sink.clone()).with_pages(4, 1);
    let report = setup
        .reconciler
        .reconcile_history(&ch(CHANNEL))
        .await
        .unwrap();
    assert_eq!((report.scanned, report.updated, report.deleted), (20, 1, 1));
    assert_eq!(setup.deleted(), [12]);
    let updated = setup.sink.edited.get();
    // 1 to 9 are left to the history import, which has not come that far.
    assert_eq!(updated[0].platform_message_id, edited);
}

#[test]
fn reconcile_window_looks_back_from_now() {
    let lookback = TimeDelta::hours(6);
    assert_eq!(reconcile_window(lookback, now()), now() - lookback);
}
