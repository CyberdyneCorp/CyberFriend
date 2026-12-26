//! The decision backfill's matching and paging, over a fake ledger.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::{
    app::decisions::backfill::{
        BackfillLedger, BackfillReport, BackfillWindow, DecisionBackfill, ScannedMessage,
    },
    testing::Shared,
};

fn since() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap()
}

/// From [`since`] on, in one channel.
fn window() -> BackfillWindow {
    BackfillWindow {
        since: since(),
        until: None,
        channel_ids: BTreeSet::from([10]),
    }
}

struct FakeLedger {
    messages: Vec<ScannedMessage>,
    /// The window and the last id of each scan.
    scans: Shared<Vec<(BackfillWindow, i64)>>,
    resets: Shared<Vec<Vec<i64>>>,
}

impl FakeLedger {
    /// Messages numbered from one.
    fn holding(contents: &[&str]) -> Arc<Self> {
        let messages = (1..).zip(contents).map(|(id, content)| ScannedMessage {
            platform_message_id: id,
            content: (*content).into(),
        });
        Arc::new(Self {
            messages: messages.collect(),
            scans: Shared::default(),
            resets: Shared::default(),
        })
    }
}

#[async_trait]
impl BackfillLedger for FakeLedger {
    async fn live_messages_since(
        &self,
        window: &BackfillWindow,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<ScannedMessage>> {
        self.scans.lock().push((window.clone(), after_id));
        let later = self.messages.iter();
        let later = later.filter(|message| message.platform_message_id > after_id);
        Ok(later.take(limit).cloned().collect())
    }

    async fn reset_extraction(&self, message_ids: &[i64]) -> anyhow::Result<u64> {
        self.resets.lock().push(message_ids.to_vec());
        Ok(message_ids.len() as u64)
    }
}

fn report(scanned: u64, matched: u64, reset: u64) -> BackfillReport {
    BackfillReport {
        scanned,
        matched,
        reset,
    }
}

#[tokio::test]
async fn only_messages_the_candidate_filter_would_send_as_decisions_are_reset() {
    let ledger = FakeLedger::holding(&[
        "fechou, deploy na sexta então",
        "bora fazer o deploy na sexta?",
        "a máquina de café voltou",
        "We decided to keep Postgres",
        // "going with" was dropped from the markers; it must not match here either, or the backfill
        // pays for messages extraction declines.
        "going with my family this weekend",
    ]);

    let done = DecisionBackfill::new(ledger.clone()).run(&window()).await;

    assert_eq!(ledger.resets.get(), [[1, 2, 4]]);
    assert_eq!(done.unwrap(), report(5, 3, 3));
}

#[tokio::test]
async fn the_window_is_read_page_by_page_after_the_last_id() {
    let ledger = FakeLedger::holding(&["combinado", "nada", "fechado", "decidimos", "oi"]);

    let backfill = DecisionBackfill::new(ledger.clone()).with_page(2);
    let done = backfill.run(&window()).await.unwrap();

    let after: Vec<_> = ledger.scans.get().iter().map(|(_, after)| *after).collect();
    assert_eq!(after, [0, 2, 4, 5]);
    // A page with no match costs no statement.
    assert_eq!(ledger.resets.get(), [vec![1], vec![3, 4]]);
    assert_eq!(done, report(5, 3, 3));
}

#[tokio::test]
async fn an_empty_scope_reads_nothing() {
    let ledger = FakeLedger::holding(&["fechado"]);
    let nowhere = BackfillWindow {
        channel_ids: BTreeSet::new(),
        ..window()
    };

    let done = DecisionBackfill::new(ledger.clone()).run(&nowhere).await;

    assert!(ledger.scans.get().is_empty());
    assert_eq!(done.unwrap(), BackfillReport::default());
}

#[tokio::test]
async fn every_page_is_read_over_the_same_window() {
    let ledger = FakeLedger::holding(&["combinado", "fechado", "decidimos"]);
    let bounded = BackfillWindow {
        until: Utc.with_ymd_and_hms(2026, 9, 1, 0, 0, 0).single(),
        ..window()
    };

    let paged = DecisionBackfill::new(ledger.clone()).with_page(2);
    paged.run(&bounded).await.unwrap();
    let whole = DecisionBackfill::new(ledger.clone());
    whole.run(&window()).await.unwrap();

    let scans = ledger.scans.get().into_iter();
    let windows: Vec<_> = scans.map(|(window, _)| window).collect();
    let expected = [vec![bounded; 3], vec![window(); 2]].concat();
    assert_eq!(windows, expected);
}
