//! Capturing live messages, and forming windows out of what was captured.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::discord::source::DiscordChatSource;
use cyberfriend_core::{
    app::{clock::fixed_clock, scope::ScopeProvider},
    domain::messages::Message,
    ports::store::Store,
    testing::extraction_ledger::FakeLedger,
};
use cyberfriend_server::{
    entrypoints::ingest::loops::{
        ScopedExtractionLedger, WINDOW_BATCH, live_loop, rebuild_pending_windows,
    },
    health::HealthState,
};

use crate::{
    ingesting::{ShakyStore, assembled, live_source, run_for, said, service_for},
    support::{GENERAL, LEADERSHIP, channel, now},
};

async fn rebuild(store: &Arc<ShakyStore>) -> u64 {
    let service = service_for(store);
    rebuild_pending_windows(&service, &**store, WINDOW_BATCH)
        .await
        .unwrap()
}

/// A window is a concatenation of messages. Forming it again without the deleted one is what puts
/// the retracted words out of the reach of semantic retrieval.
#[tokio::test]
async fn a_rebuilt_window_excludes_a_deleted_message() {
    let store = ShakyStore::unwindowed([
        said(1, "standup moved to 10", 0),
        Message {
            deleted_at: Some(now()),
            ..said(2, "wrong channel, ignore", 1)
        },
        said(3, "see you then", 2),
    ]);
    assert_eq!(rebuild(&store).await, 1);
    let windows = store.inner.windows.get();
    let [window] = &windows[&channel(GENERAL)][..] else {
        panic!("{windows:?}")
    };
    assert_eq!(window.message_ids, [1, 3]);
    assert!(window.text.contains("standup moved to 10"));
    assert!(!window.text.contains("wrong channel"));
}

/// What a viewer may read is decided per channel, so a window never spans two.
#[tokio::test]
async fn rebuilds_are_grouped_per_channel() {
    let elsewhere = Message {
        channel: channel(LEADERSHIP),
        ..said(2, "b", 0)
    };
    let store = ShakyStore::unwindowed([said(1, "a", 0), elsewhere]);
    rebuild(&store).await;
    let windows = store.inner.windows.get();
    assert!(
        windows
            .into_keys()
            .eq([channel(GENERAL), channel(LEADERSHIP)])
    );
}

#[tokio::test]
async fn nothing_pending_is_not_work() {
    let store = ShakyStore::unwindowed([]);
    assert_eq!(rebuild(&store).await, 0);
    assert!(store.inner.windows.get().is_empty());
}

/// Otherwise the mark of a channel that left scope would be read again on every pass.
#[tokio::test]
async fn a_channel_out_of_scope_is_not_rebuilt_and_its_mark_is_cleared() {
    let store = ShakyStore::unwindowed([]);
    store
        .mark_windows_dirty(&channel(999), now())
        .await
        .unwrap();
    assert_eq!(rebuild(&store).await, 0);
    assert!(store.inner.dirty.get().is_empty());
}

async fn capture(
    store: &Arc<ShakyStore>,
    messages: impl IntoIterator<Item = Message>,
) -> HealthState {
    let (source, state): (Arc<DiscordChatSource>, _) = (live_source(), HealthState::default());
    for message in messages {
        source.publish(message);
    }
    let clock = fixed_clock(now());
    let live = live_loop(source, service_for(store), state.clone(), None, clock);
    run_for(Duration::from_secs(1), live).await;
    state
}

#[tokio::test(start_paused = true)]
async fn live_messages_are_persisted_as_they_arrive() {
    let store = ShakyStore::unwindowed([]);
    let state = capture(&store, [said(1, "deploy is green", 0)]).await;
    assert_eq!(store.inner.messages.get()[&1].content, "deploy is green");
    let ingested = state.report().last_message_ingested_at;
    assert_eq!(ingested, Some(now().timestamp() as f64));
    assert_eq!(state.report().details["live_queue"], 0);
}

/// A stalled database costs a message, not the rest of the day's.
#[tokio::test(start_paused = true)]
async fn one_failed_write_does_not_end_live_capture() {
    let store = ShakyStore::unwindowed([]);
    store.fail_next_write.set(true);
    capture(&store, [said(1, "lost", 0), said(2, "captured anyway", 1)]).await;
    let kept: Vec<_> = store.inner.messages.get().into_keys().collect();
    assert_eq!(kept, [2]);
}

#[tokio::test]
async fn indexed_channels_are_read_from_configuration() {
    let process = assembled(&[("INDEXED_CHANNEL_IDS", "300 100")]);
    assert_eq!(process.scope.current(), [GENERAL, LEADERSHIP].into());
    let elsewhere = channel(999);
    assert!(process.service.is_indexed(&channel(LEADERSHIP)));
    assert!(!process.service.is_indexed(&elsewhere));
}

/// The backlog worker is given its channels once; what it reads follows the scope in force.
#[tokio::test]
async fn the_backlog_reads_the_channels_in_scope_now() {
    use cyberfriend_core::{app::asks::worker::ExtractionLedger, testing::scope::FakeScope};
    let ledger = Arc::new(FakeLedger::default());
    ledger.import([said(1, "a", 0)]);
    let scope = Arc::new(FakeScope::new([GENERAL]));
    let scoped = ScopedExtractionLedger::new(ledger, scope.clone());
    let pending = async || {
        scoped
            .messages_pending_extraction(10, &[])
            .await
            .unwrap()
            .len()
    };
    assert_eq!(pending().await, 1);
    scope.become_only([LEADERSHIP]);
    assert_eq!(pending().await, 0);
}
