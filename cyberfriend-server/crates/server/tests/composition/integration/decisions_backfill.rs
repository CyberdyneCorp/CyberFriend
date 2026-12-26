//! Which channels the decisions backfill resets. What it does to each message is tested with the
//! store.
use std::{collections::HashMap, sync::Arc};

use cyberfriend_core::{
    app::{configuration::ConfigurationEditor, scope::LiveScope},
    domain::messages::Message,
    ports::store::{PENDING_COUNT_CAP, Store},
    testing::configuration_store::FakeConfigurationStore,
};
use cyberfriend_postgres::{config_postgres::PostgresConfigurationStore, postgres::PostgresStore};
use cyberfriend_server::{
    composition::{build_live_scope, starting_settings},
    entrypoints::decisions_backfill::{Arguments, backfill, indexing_scope},
};

use super::support::{ALICE, TestDatabase, message, moment};
use crate::support::{GENERAL, LEADERSHIP, channel, settings};

/// Read by the ask pass before there were decisions.
async fn extracted_before_the_feature(db: &TestDatabase) -> PostgresStore {
    let store = PostgresStore::new(db.pool(), None);
    let at = moment("2026-07-10T09:00:00Z");
    let messages: [Message; 3] = [
        message(1, ALICE, "we decided to ship friday", GENERAL, at),
        message(2, ALICE, "can you check the logs?", GENERAL, at),
        message(5, ALICE, "combinado, retro quinzenal", LEADERSHIP, at),
    ];
    store.upsert_messages(&messages).await.unwrap();
    let pending = store
        .messages_pending_extraction(100, &both())
        .await
        .unwrap();
    assert_eq!(store.record_extraction(&pending).await.unwrap(), 3);
    store
}

fn both() -> [cyberfriend_core::domain::identity::ChannelRef; 2] {
    [channel(GENERAL), channel(LEADERSHIP)]
}

fn since_june() -> Arguments {
    Arguments::read(["--since", "2026-06-01"]).unwrap()
}

/// The environment names both channels, and an operator has since removed one.
#[tokio::test]
async fn the_command_resets_only_the_stored_scope() {
    let db = TestDatabase::new().await;
    let store = extracted_before_the_feature(&db).await;
    let configuration = Arc::new(PostgresConfigurationStore::new(db.pool()));
    let editor = ConfigurationEditor::new(configuration);
    editor
        .set("indexed_channel_ids", "100", "ana", None)
        .await
        .unwrap();

    let scope = build_live_scope(&settings(&[]), &db, &HashMap::new());
    let channels = indexing_scope(&scope).await.unwrap();
    let report = backfill(&db, since_june(), channels).await.unwrap();

    assert_eq!(report.reset, 1);
    let pending = store
        .messages_pending_extraction(100, &both())
        .await
        .unwrap();
    let pending: Vec<_> = pending
        .iter()
        .map(|e| e.message.platform_message_id)
        .collect();
    assert_eq!(pending, [1]);
}

#[tokio::test]
async fn the_command_refuses_when_stored_scope_cannot_be_read() {
    let db = TestDatabase::new().await;
    let store = extracted_before_the_feature(&db).await;
    let unreadable = FakeConfigurationStore::default();
    unreadable.fail("connection refused");
    let started = starting_settings(&settings(&[]));
    let scope = LiveScope::from_settings(Arc::new(unreadable), &started, &HashMap::new());

    let refused = indexing_scope(&scope).await.unwrap_err().to_string();

    assert!(refused.contains("nothing was reset"), "{refused}");
    let pending = store
        .pending_extraction_count(PENDING_COUNT_CAP, &both())
        .await;
    assert_eq!(pending.unwrap(), 0);
}
