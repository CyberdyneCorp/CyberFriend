//! Deleting everything held about a person.
//!
//! Every personal store is seeded for Alice and for Bob. Erasure, with either choice, leaves no row
//! of Alice's in any of them and a tombstone person row; Bob's rows are untouched. A backfill
//! re-reading Alice's old messages brings nothing back.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        clock::fixed_clock,
        erasure::{ErasureService, IDLE_BEFORE_RESUME},
        optout::{OptOutRegistry, OptOutService, PersonPurge},
        reasoning::tracing::TraceWithdrawal,
    },
    domain::{
        identity::{ChannelRef, PersonRef},
        messages::Message,
    },
    ports::{
        privacy::{
            ERASED_NAME, ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, ErasureStore,
            PrivacyStore,
        },
        store::Store,
        tracing::{TraceDeleter, TraceFinder, TraceIndex},
    },
};
use cyberfriend_postgres::{
    documents_store::PostgresDocumentStore, erasure_postgres::PostgresErasureStore, media_sql,
    postgres::PostgresStore, privacy_postgres::PostgresPrivacyStore,
    retention_sql::PostgresRetentionStore, trace_postgres::PostgresTraceIndex,
};

use super::support::TestDatabase;

const CHANNEL: i64 = 910;
const ALICE: i64 = 9101;
const BOB: i64 = 9102;
const NAME: &str = "Alice Real Name";
const WALLET: &str = "0xdd8a0000000000000000000000000000000063d6";
const MODES: [ErasureMode; 2] = [ErasureMode::Erase, ErasureMode::EraseAndOptOut];

fn person(user: i64) -> PersonRef {
    PersonRef::new("discord", user)
}

fn snowflake(at: DateTime<Utc>) -> i64 {
    (at.timestamp_millis() - 1_420_070_400_000) << 22
}

/// Every table the design promises holds no row of an erased person, with how a row is theirs.
fn personal(person_id: i64, user: i64, messages: &str) -> [(&'static str, String); 14] {
    let of_person = format!("person_id = {person_id}");
    let of_messages = format!("message_id IN ({messages})");
    [
        ("message", format!("author_person_id = {person_id}")),
        ("message_media", of_messages.clone()),
        ("media_usage", of_person.clone()),
        ("scheduled_task", of_person.clone()),
        ("person_fact", of_person.clone()),
        ("conversation_turn", of_person.clone()),
        ("conversation_summary", of_person.clone()),
        ("position_alert", of_person.clone()),
        ("feature_request", of_person.clone()),
        ("notification_preference", of_person.clone()),
        ("mcp_token", format!("platform_user_id = {user}")),
        ("document_fetch", of_messages),
        ("message_mention", of_person),
        (
            "document_entry",
            format!("uploader_person_id = {person_id}"),
        ),
    ]
}

/// One or more rows in every personal store.
fn personal_rows(id: i64, user: i64) -> String {
    format!(
        "INSERT INTO person_fact (person_id, kind, value) VALUES
             ({id}, 'email', 'a@example.com'), ({id}, 'eth_wallet', '{WALLET}');
         INSERT INTO conversation_turn (person_id, location_platform, location_id,
             location_direct, question, answer, channel_ids) VALUES
             ({id}, 'discord', 1, TRUE, 'first question', 'a', '{{}}'),
             ({id}, 'discord', 910, FALSE, 'second question', 'a', '{{}}');
         INSERT INTO conversation_summary (person_id, location_platform, location_id,
             location_direct, text, covered_channel_ids, through_turn_id, starts_at)
             VALUES ({id}, 'discord', 1, TRUE, 'summary', '{{}}', 1, now());
         INSERT INTO scheduled_task (person_id, question, interval_hours, next_run_at)
             VALUES ({id}, 'any news?', 12, now());
         INSERT INTO position_alert (person_id, kind, language, next_check_at, asset,
             direction, price_level) VALUES ({id}, 'price', 'en', now(), 'BTC', 'above', 100000);
         INSERT INTO notification_preference (person_id, enabled) VALUES ({id}, FALSE);
         INSERT INTO media_usage (person_id, month, purpose, seconds) VALUES
             ({id}, DATE '2026-09-01', 'question', 75), ({id}, DATE '2026-09-01', 'channel', 15),
             ({id}, DATE '2026-08-01', 'question', 500);
         INSERT INTO feature_request (person_id, text, normalized_hash, source_kind, platform)
             VALUES ({id}, 'a digest', decode(md5('{user}'), 'hex'), 'command', 'discord');
         INSERT INTO mcp_token (token_hash, platform, platform_user_id, label)
             VALUES ('h{user}', 'discord', {user}, 'laptop');
         INSERT INTO mcp_token (token_hash, platform, platform_user_id, label, revoked_at)
             VALUES ('r{user}', 'discord', {user}, 'old', now());
         INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id)
             VALUES ('t1-{user}', now(), {user});
         INSERT INTO trace_export (trace_id, created_at, asker_platform_user_id, deleted_at)
             VALUES ('t2-{user}', now(), {user}, now());
         UPDATE person SET tracing_notice_version = 1, tracing_notice_at = now()
             WHERE id = {id};"
    )
}

/// Alice and Bob, each with a row in every store.
struct Seeded {
    db: TestDatabase,
    store: PostgresStore,
    alice: i64,
    bob: i64,
    /// When Alice said her messages, and Bob his, two seconds later.
    before: DateTime<Utc>,
    alices: [i64; 2],
    bobs: i64,
}

impl Seeded {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let alice = db.person(&person(ALICE), NAME).await;
        let bob = db.person(&person(BOB), "Bob").await;
        let before = Utc::now() - TimeDelta::days(2);
        let [first, second, bobs] =
            [0, 1, 2].map(|seconds| snowflake(before + TimeDelta::seconds(seconds)));
        db.run(personal_rows(alice, ALICE)).await;
        db.run(personal_rows(bob, BOB)).await;
        db.channel(CHANNEL).await;
        // Bob's message mentions Alice: it stays, the mention index entry goes. One trace quotes
        // Alice's message, another Bob's.
        db.run(format!(
            "INSERT INTO message (id, channel_id, author_person_id, content, created_at)
                 SELECT id, {CHANNEL}, author, 'see https://example.com',
                        now() - interval '2 days' + second * interval '1 second'
                 FROM (VALUES ({first}, {alice}, 0), ({second}, {alice}, 1), ({bobs}, {bob}, 2))
                      AS said (id, author, second);
             INSERT INTO message_mention (message_id, person_id) VALUES ({bobs}, {alice});
             INSERT INTO message_media (message_id, attachment_id, kind, declared_type, byte_size,
                 source_url, text, status) VALUES
                 ({first}, {first} + 1, 'voice', 'x/y', 10, 'https://cdn.example/x',
                  'alice said this', 'done'),
                 ({bobs}, {bobs} + 1, 'image', 'x/y', 10, 'https://cdn.example/x',
                  'bob''s cat', 'done');
             INSERT INTO document_fetch
                 (target, outcome, channel_id, message_id, attempts, fetched_at)
                 SELECT 'https://example.com', 'fetched', {CHANNEL}, id, 1, now()
                 FROM (VALUES ({first}), ({bobs})) AS said (id);
             INSERT INTO trace_export (trace_id, created_at)
                 VALUES ('quotes-alice', now()), ('quotes-bob', now());
             INSERT INTO trace_export_message (trace_id, platform_message_id)
                 VALUES ('quotes-alice', {first}), ('quotes-bob', {bobs});"
        ))
        .await;
        let store = PostgresStore::new(db.pool(), None);
        let seeded = Self {
            db,
            store,
            alice,
            bob,
            before,
            alices: [first, second],
            bobs,
        };
        seeded.upload(first).await;
        seeded
    }

    /// Alice's document, shared by this message.
    async fn upload(&self, message_id: i64) {
        self.db
            .run(format!(
                "INSERT INTO document (identity_key, content_hash, origin, media_type)
                     VALUES ('doc', 'h', 'attachment', 'pdf') ON CONFLICT DO NOTHING;
                 INSERT INTO document_entry
                     (document_id, channel_id, message_id, uploader_person_id, entered_at)
                     SELECT id, {CHANNEL}, {message_id}, {}, now() FROM document",
                self.alice
            ))
            .await;
    }

    fn requests(&self) -> PostgresErasureStore {
        PostgresErasureStore::new(self.db.pool())
    }

    fn traces(&self) -> PostgresTraceIndex {
        PostgresTraceIndex::new(self.db.pool())
    }

    fn opt_outs(&self, registry: impl OptOutRegistry + 'static) -> Arc<OptOutService> {
        Arc::new(OptOutService::new(
            Arc::new(registry),
            Some(Arc::new(PostgresDocumentStore::new(self.db.pool()))),
            Some(Arc::new(self.traces())),
        ))
    }

    async fn erase(&self, mode: ErasureMode) {
        let registry = PostgresRetentionStore::new(self.db.pool());
        let service = ErasureService::new(Arc::new(self.requests()), self.opt_outs(registry));
        let counts = ErasureCounts {
            messages: 2,
            ..ErasureCounts::default()
        };
        let request = service.erase(&person(ALICE), mode, &counts).await.unwrap();
        assert_eq!(request.step, ErasureStep::Complete);
        assert_eq!(request.counts.messages, 2);
        // The asked trace and the quoting one.
        assert_eq!(request.counts.traces, 2);
    }

    async fn open_requests(&self, idle_since: DateTime<Utc>) -> Vec<ErasureRequest> {
        self.requests().open_requests(idle_since, 10).await.unwrap()
    }

    async fn left(&self, id: i64, user: i64, messages: &[i64]) -> BTreeMap<&'static str, i64> {
        let messages: Vec<_> = messages.iter().map(i64::to_string).collect();
        let mut left = BTreeMap::new();
        for (table, theirs) in personal(id, user, &messages.join(", ")) {
            let rows = self.db.count(&format!("{table} WHERE {theirs}")).await;
            left.insert(table, rows);
        }
        left
    }

    async fn assert_nothing_of_alice(&self, mode: ErasureMode) {
        let mut left = self.left(self.alice, ALICE, &self.alices).await;
        assert_eq!(left.len(), 14);
        left.retain(|_, rows| *rows > 0);
        assert!(left.is_empty(), "{mode:?}: {left:?}");
    }

    async fn alices_name(&self) -> String {
        let id = self.alice;
        self.db
            .value(format!("SELECT display_name FROM person WHERE id = {id}"))
            .await
    }

    async fn pending(&self) -> BTreeSet<String> {
        let pending = self.traces().pending_deletions(100).await.unwrap();
        pending.into_iter().collect()
    }

    /// The seconds the monthly ceiling counts.
    async fn everyone(&self, month: u32) -> i64 {
        let row = sqlx::query(media_sql::MONTH_USAGE)
            .bind(self.bob)
            .bind(NaiveDate::from_ymd_opt(2026, month, 1))
            .fetch_one(&*self.db)
            .await
            .unwrap();
        sqlx::Row::get(&row, "everyone")
    }

    /// A message of Alice's as history hands it over.
    async fn read_from_alice(&self, id: i64, at: DateTime<Utc>) {
        let channel = ChannelRef::new("discord", CHANNEL);
        let content = "re-read from Discord";
        let message = Message {
            author_display: NAME.into(),
            ..Message::new(id, channel, person(ALICE), content, at)
        };
        self.store.upsert_messages(&[message]).await.unwrap();
    }
}

#[tokio::test]
async fn erasure_leaves_a_tombstone_and_nothing_else() {
    for mode in MODES {
        let seeded = Seeded::new().await;
        let (alice, bob) = (seeded.alice, seeded.bob);
        let alice_before = seeded.left(alice, ALICE, &seeded.alices).await;
        assert!(
            alice_before.values().all(|rows| *rows > 0),
            "{alice_before:?}"
        );
        let bob_before = seeded.left(bob, BOB, &[seeded.bobs]).await;

        seeded.erase(mode).await;

        seeded.assert_nothing_of_alice(mode).await;
        let bob_after = seeded.left(bob, BOB, &[seeded.bobs]).await;
        assert_eq!(bob_after, bob_before, "{mode:?}: Bob's rows are untouched");

        let tombstone: (String, bool, Option<i32>, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT display_name, erased_before IS NOT NULL, \
             CAST(tracing_notice_version AS integer), tracing_notice_at \
             FROM person WHERE id = $1",
        )
        .bind(alice)
        .fetch_one(&*seeded.db)
        .await
        .unwrap();
        // The notice is not in the kept list, so not kept: asking again brings it again.
        assert_eq!(
            tombstone,
            (ERASED_NAME.into(), true, None, None),
            "{mode:?}"
        );
        let noticed = format!("person WHERE id = {bob} AND tracing_notice_version = 1");
        assert_eq!(seeded.db.count(&noticed).await, 1, "{mode:?}");
        let accounts: Vec<i64> = seeded
            .db
            .values(format!(
                "SELECT platform_user_id FROM person_platform_id WHERE person_id = {alice}"
            ))
            .await;
        assert_eq!(accounts, [ALICE], "{mode:?}");
        let excluded = format!("person_opt_out WHERE person_id = {alice}");
        let expected = i64::from(mode == ErasureMode::EraseAndOptOut);
        assert_eq!(seeded.db.count(&excluded).await, expected, "{mode:?}");

        let pending = seeded.pending().await;
        let expected = BTreeSet::from(["quotes-alice".to_owned(), format!("t1-{ALICE}")]);
        assert_eq!(pending, expected, "{mode:?}");
        let searches = seeded.traces().open_asker_searches(10).await.unwrap();
        assert_eq!(searches, [ALICE], "{mode:?}");
    }
}

/// Deletes whatever it is asked to, and finds nothing more by asker.
#[derive(Default)]
struct Langfuse(Mutex<BTreeSet<String>>);

#[async_trait]
impl TraceDeleter for Langfuse {
    async fn delete_traces(&self, trace_ids: &[String]) -> bool {
        self.0.lock().unwrap().extend(trace_ids.iter().cloned());
        true
    }
}

#[async_trait]
impl TraceFinder for Langfuse {
    async fn find_traces_by_user(&self, _platform_user_id: i64) -> Option<Vec<String>> {
        Some(Vec::new())
    }
}

/// Nothing says when they asked or which trace quoted them: a confirmed trace keeps its id and
/// deletion time only.
#[tokio::test]
async fn once_langfuse_confirms_no_record_of_their_traces_is_left() {
    for mode in MODES {
        let seeded = Seeded::new().await;
        // Confirmed with the asker still on it, as only a row from before revision 0032 is.
        let confirmed = "DELETE FROM trace_export WHERE trace_id LIKE 't2-%'";
        seeded.db.run(confirmed).await;
        seeded.erase(mode).await;
        let [first, second] = seeded.alices;
        let records = [
            format!("trace_export WHERE asker_platform_user_id = {ALICE}"),
            format!("trace_export_message WHERE platform_message_id IN ({first}, {second})"),
            format!("trace_asker_search WHERE platform_user_id = {ALICE}"),
        ];
        // While the deletion is pending they are how the sweep finds the traces.
        for record in &records {
            assert_eq!(seeded.db.count(record).await, 1, "{mode:?}: {record}");
        }

        let langfuse = Arc::new(Langfuse::default());
        let index = Arc::new(seeded.traces());
        let withdrawal = TraceWithdrawal::new(index, langfuse.clone(), Some(langfuse.clone()));
        withdrawal.search_askers().await.unwrap();
        withdrawal.drain_pending().await.unwrap();
        let deleted = langfuse.0.lock().unwrap().clone();
        assert!(deleted.contains("quotes-alice"), "{mode:?}");
        assert!(deleted.contains(&format!("t1-{ALICE}")), "{mode:?}");

        for record in &records {
            assert_eq!(seeded.db.count(record).await, 0, "{mode:?}: {record}");
        }
        // The id stays, so a lagging Langfuse listing does not queue it again.
        let kept = "trace_export WHERE trace_id = 'quotes-alice' AND deleted_at IS NOT NULL";
        assert_eq!(seeded.db.count(kept).await, 1, "{mode:?}");
        let bobs = "trace_export_message WHERE trace_id = 'quotes-bob'";
        assert_eq!(seeded.db.count(bobs).await, 1, "{mode:?}");
    }
}

#[tokio::test]
async fn the_monthly_ceiling_is_unchanged_after_the_fold() {
    let seeded = Seeded::new().await;
    let before = (seeded.everyone(9).await, seeded.everyone(8).await);
    seeded.erase(ErasureMode::Erase).await;
    let after = (seeded.everyone(9).await, seeded.everyone(8).await);
    assert_eq!(after, before);
    let folded: i64 = seeded
        .db
        .value("SELECT CAST(sum(seconds) AS bigint) FROM media_usage_anonymous")
        .await;
    assert_eq!(folded, 590);
    // Per month and purpose, with no person.
    let september = "media_usage_anonymous WHERE month = '2026-09-01'";
    assert_eq!(seeded.db.count(september).await, 2);
}

#[tokio::test]
async fn a_backfill_does_not_reimport_what_was_erased() {
    for mode in MODES {
        let seeded = Seeded::new().await;
        seeded.erase(mode).await;
        for id in seeded.alices {
            seeded.read_from_alice(id, seeded.before).await;
        }
        let bobs = Message {
            mentions: [person(ALICE)].into(),
            author_display: "Bob".into(),
            ..Message::new(
                seeded.bobs,
                ChannelRef::new("discord", CHANNEL),
                person(BOB),
                "re-read, mentioning Alice",
                seeded.before + TimeDelta::seconds(2),
            )
        };
        seeded.store.upsert_messages(&[bobs]).await.unwrap();
        seeded.upload(seeded.alices[0]).await;

        seeded.assert_nothing_of_alice(mode).await;
        // An old message does not write her name back.
        assert_eq!(seeded.alices_name().await, ERASED_NAME, "{mode:?}");
    }
}

/// How many of Alice's messages are stored after she sends one a minute from now.
async fn sent_after_erasure(seeded: &Seeded) -> i64 {
    let later = Utc::now() + TimeDelta::minutes(1);
    seeded.read_from_alice(snowflake(later), later).await;
    let theirs = format!("message WHERE author_person_id = {}", seeded.alice);
    seeded.db.count(&theirs).await
}

#[tokio::test]
async fn after_erasing_and_staying_a_new_message_is_archived() {
    let seeded = Seeded::new().await;
    seeded.erase(ErasureMode::Erase).await;
    assert_eq!(sent_after_erasure(&seeded).await, 1);
    // A message she sends now carries her name, as anyone's does.
    assert_eq!(seeded.alices_name().await, NAME);
}

#[tokio::test]
async fn after_erasing_and_leaving_a_new_message_is_not_archived() {
    let seeded = Seeded::new().await;
    seeded.erase(ErasureMode::EraseAndOptOut).await;
    assert_eq!(sent_after_erasure(&seeded).await, 0);
    assert_eq!(seeded.alices_name().await, ERASED_NAME);
}

#[tokio::test]
async fn asking_again_returns_the_open_request_and_can_upgrade_it() {
    let seeded = Seeded::new().await;
    let store = seeded.requests();
    let alice = person(ALICE);
    let two = ErasureCounts {
        messages: 2,
        ..ErasureCounts::default()
    };
    let none = ErasureCounts::default();
    let first = store.open(&alice, ErasureMode::Erase, &two).await.unwrap();
    store.advance(&first, ErasureStep::Purged).await.unwrap();
    let again = store.open(&alice, ErasureMode::Erase, &none).await.unwrap();
    assert_eq!((again.id, again.step), (first.id, ErasureStep::Purged));
    // The counts of the first confirmation stay.
    assert_eq!(again.counts.messages, 2);

    let leaving = ErasureMode::EraseAndOptOut;
    let upgraded = store.open(&alice, leaving, &none).await.unwrap();
    assert_eq!((upgraded.id, upgraded.mode), (first.id, leaving));
    // The opt-out step runs again.
    assert_eq!(upgraded.step, ErasureStep::Recorded);
}

/// Dies in the purge the first time: the steps before it have finished.
struct CrashingRegistry {
    inner: PostgresRetentionStore,
    crashed: AtomicBool,
}

#[async_trait]
impl OptOutRegistry for CrashingRegistry {
    async fn record_opt_out(&self, person: &PersonRef, reason: &str) -> anyhow::Result<()> {
        self.inner.record_opt_out(person, reason).await
    }

    async fn clear_opt_out(&self, person: &PersonRef) -> anyhow::Result<()> {
        self.inner.clear_opt_out(person).await
    }

    async fn is_opted_out(&self, person: &PersonRef) -> anyhow::Result<bool> {
        self.inner.is_opted_out(person).await
    }

    async fn purge_person(&self, person: &PersonRef) -> anyhow::Result<PersonPurge> {
        if !self.crashed.swap(true, Ordering::Relaxed) {
            anyhow::bail!("process killed");
        }
        self.inner.purge_person(person).await
    }
}

#[tokio::test]
async fn a_crash_after_step_4_is_finished_by_the_sweep() {
    let seeded = Seeded::new().await;
    let opt_outs = seeded.opt_outs(CrashingRegistry {
        inner: PostgresRetentionStore::new(seeded.db.pool()),
        crashed: AtomicBool::new(false),
    });
    let mode = ErasureMode::Erase;
    let service = || ErasureService::new(Arc::new(seeded.requests()), opt_outs.clone());
    let killed = service()
        .erase(&person(ALICE), mode, &ErasureCounts::default())
        .await;
    assert!(killed.is_err());

    let stalled = seeded
        .open_requests(Utc::now() + TimeDelta::seconds(1))
        .await;
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0].step, ErasureStep::TracesMarked);
    assert_eq!(stalled[0].counts.traces, 2);
    let theirs = format!("message WHERE author_person_id = {}", seeded.alice);
    assert_eq!(seeded.db.count(&theirs).await, 2, "nothing purged yet");

    // A request just advanced is left to its owner.
    assert_eq!(service().resume_stalled().await.unwrap(), 0);
    let later = fixed_clock(Utc::now() + IDLE_BEFORE_RESUME * 2);
    let resumed = service().with_clock(later).resume_stalled().await;
    assert_eq!(resumed.unwrap(), 1);
    seeded.assert_nothing_of_alice(mode).await;
    let open = seeded.open_requests(Utc::now() + TimeDelta::days(1)).await;
    assert!(open.is_empty());
}

/// The database half of the Python test that compares the kept list with the rows that remain; the
/// list itself is text of the Discord adapter.
#[tokio::test]
async fn after_erasure_the_inventory_holds_only_defaults() {
    let seeded = Seeded::new().await;
    seeded.erase(ErasureMode::Erase).await;
    let month = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    let held = PostgresPrivacyStore::new(seeded.db.pool())
        .inventory(&person(ALICE), &[CHANNEL], month)
        .await
        .unwrap();
    assert_eq!(seeded.alices_name().await, ERASED_NAME);
    // The preference is back to the default.
    assert_eq!(held.notifications.enabled, None);
    assert_eq!(held.voice_seconds_this_month, 0);
    assert!(held.facts.is_empty() && held.archiving);
}
