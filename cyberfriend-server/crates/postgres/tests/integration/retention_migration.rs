//! The opt-out the schema enforces. That a backfill cannot re-import what somebody asked us to
//! forget rests on triggers and on no caller, so the statements here are ones no store would run.
use chrono::{TimeDelta, Utc};
use cyberfriend_core::{
    app::optout::OptOutRegistry,
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::store::Store,
};
use cyberfriend_postgres::{postgres::PostgresStore, retention_sql::PostgresRetentionStore};

use super::support::TestDatabase;

const CHANNEL: i64 = 700;

fn alice() -> PersonRef {
    PersonRef::new("discord", 7001)
}

fn alices_other_account() -> PersonRef {
    PersonRef::new("discord", 7003)
}

fn bob() -> PersonRef {
    PersonRef::new("discord", 7002)
}

struct Archive {
    db: TestDatabase,
    registry: PostgresRetentionStore,
    alice: i64,
    bob: i64,
}

impl Archive {
    /// Alice and Bob, a channel and a document nobody shared yet.
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        db.channel(CHANNEL).await;
        let (alice, bob) = (
            db.person(&alice(), "alice").await,
            db.person(&bob(), "bob").await,
        );
        db.run(
            "INSERT INTO document (identity_key, content_hash, origin, media_type) \
             VALUES ('k', 'h', 'attachment', 'pdf')",
        )
        .await;
        let registry = PostgresRetentionStore::new(db.pool());
        Self {
            db,
            registry,
            alice,
            bob,
        }
    }

    /// Records Alice's opt-out without a purge, so that what is hers stays to be written to.
    async fn exclude_alice(&self) {
        self.registry
            .record_opt_out(&alice(), "asked")
            .await
            .unwrap();
    }

    /// One statement that shares the document once for each message and uploader.
    async fn share<const N: usize>(&self, shares: [(i64, i64); N]) {
        let rows = shares.map(|(message, uploader)| {
            format!("((SELECT id FROM document), {CHANNEL}, {message}, {uploader}, now())")
        });
        self.db
            .run(format!(
                "INSERT INTO document_entry \
                 (document_id, channel_id, message_id, uploader_person_id, entered_at) VALUES {}",
                rows.join(", ")
            ))
            .await;
    }

    /// One statement that stores a message for each id and author.
    async fn say<const N: usize>(&self, messages: [(i64, i64); N]) {
        let rows =
            messages.map(|(id, author)| format!("({id}, {CHANNEL}, {author}, 'before', now())"));
        self.db
            .run(format!(
                "INSERT INTO message (id, channel_id, author_person_id, content, created_at) \
                 VALUES {}",
                rows.join(", ")
            ))
            .await;
    }

    async fn message_ids(&self) -> Vec<i64> {
        self.db.values("SELECT id FROM message ORDER BY id").await
    }

    async fn shared_in(&self) -> Vec<i64> {
        self.db
            .values("SELECT message_id FROM document_entry ORDER BY message_id")
            .await
    }
}

#[tokio::test]
async fn the_exclusion_list_has_the_columns_the_adapter_writes() {
    let archive = Archive::new().await;
    archive.exclude_alice().await;
    let (person, reason, at): (i64, String, chrono::DateTime<Utc>) =
        sqlx::query_as("SELECT person_id, reason, opted_out_at FROM person_opt_out")
            .fetch_one(&*archive.db)
            .await
            .unwrap();
    assert_eq!((person, &*reason), (archive.alice, "asked"));
    assert!((Utc::now() - at).abs() < TimeDelta::minutes(5), "{at}");
}

/// Somebody with two Discord accounts opted out once, not once per account.
#[tokio::test]
async fn the_exclusion_is_keyed_on_the_person_not_the_account() {
    let archive = Archive::new().await;
    let other = alices_other_account();
    archive
        .db
        .run(format!(
            "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
             VALUES ('discord', {}, {})",
            other.platform_user_id, archive.alice
        ))
        .await;
    archive.exclude_alice().await;
    assert!(archive.registry.is_opted_out(&other).await.unwrap());

    let channel = ChannelRef::new("discord", CHANNEL);
    let message = Message::new(1, channel, other, "from the other account", Utc::now());
    let store = PostgresStore::new(archive.db.pool(), None);
    store.upsert_messages(&[message]).await.unwrap();
    assert!(archive.message_ids().await.is_empty());
}

/// Messages and uploads. A guard on one is not an opt-out.
#[tokio::test]
async fn both_corpora_are_guarded() {
    let archive = Archive::new().await;
    archive.exclude_alice().await;
    archive.say([(1, archive.alice)]).await;
    archive.share([(1, archive.alice)]).await;
    assert!(archive.message_ids().await.is_empty());
    assert!(archive.shared_in().await.is_empty());
}

/// Blocking an UPDATE that sets `deleted_at` would make a half-purged person's rows permanently
/// impossible to withdraw.
#[tokio::test]
async fn a_withdrawal_is_exempt_from_the_guard() {
    let archive = Archive::new().await;
    archive.say([(1, archive.alice)]).await;
    archive.share([(1, archive.alice)]).await;
    archive.exclude_alice().await;
    for table in ["message", "document_entry"] {
        archive
            .db
            .run(format!("UPDATE {table} SET deleted_at = now()"))
            .await;
        let withdrawn = archive
            .db
            .count(&format!("{table} WHERE deleted_at IS NOT NULL"))
            .await;
        assert_eq!(withdrawn, 1, "{table}");
    }
}

/// An edit that arrives late writes a row that is already there.
#[tokio::test]
async fn the_triggers_fire_on_insert_and_update() {
    let archive = Archive::new().await;
    let changes = [
        ("message", "content = 'after'"),
        ("document_entry", "source_url = 'after'"),
    ];
    archive.say([(1, archive.alice), (2, archive.bob)]).await;
    archive.share([(1, archive.alice), (2, archive.bob)]).await;
    archive.exclude_alice().await;
    for (table, change) in changes {
        archive.db.run(format!("UPDATE {table} SET {change}")).await;
        let changed = archive.db.count(&format!("{table} WHERE {change}")).await;
        assert_eq!(changed, 1, "only Bob's {table} is written");
    }
    archive.say([(3, archive.alice)]).await;
    archive.share([(3, archive.alice)]).await;
    assert_eq!(archive.message_ids().await, [1, 2]);
    assert_eq!(archive.shared_in().await, [1, 2]);
}

/// An error would abort the whole page of a backfill, and stop ingestion for everybody else in the
/// channel rather than drop one row.
#[tokio::test]
async fn the_guards_skip_rather_than_raise() {
    let archive = Archive::new().await;
    archive.exclude_alice().await;
    let (alice, bob) = (archive.alice, archive.bob);
    archive.say([(1, bob), (2, alice), (3, bob)]).await;
    archive.share([(1, bob), (2, alice), (3, bob)]).await;
    assert_eq!(archive.message_ids().await, [1, 3]);
    assert_eq!(archive.shared_in().await, [1, 3]);
}
