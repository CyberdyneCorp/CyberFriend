//! Conversation memory. Each test names a way remembered conversation could leak: past a
//! revocation, across people, from a DM into a channel, past an opt-out.
use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        memory::{ConversationMemory, Provenance},
        optout::OptOutRegistry,
    },
    domain::identity::{ChannelRef, Channels, PersonRef, Viewer},
    ports::{
        answers::{Answer, Citation},
        memory::{ConversationLocation, MemoryPurge, MemoryStore, Recollection, RememberedTurn},
    },
};
use cyberfriend_postgres::{
    memory_postgres::{PostgresMemoryStore, UnverifiableProvenance},
    retention_sql::PostgresRetentionStore,
};

use super::support::{TestDatabase, viewer};

const GENERAL: i64 = 500;
const ENG: i64 = 501;
const HR: i64 = 502;

fn alice() -> PersonRef {
    PersonRef::new("discord", 1001)
}

fn bob() -> PersonRef {
    PersonRef::new("discord", 1002)
}

fn channels(ids: &[i64]) -> Channels {
    ids.iter()
        .map(|&id| ChannelRef::new("discord", id))
        .collect()
}

fn location(id: i64, direct: bool) -> ConversationLocation {
    ConversationLocation {
        platform: "discord".into(),
        platform_location_id: id,
        direct,
    }
}

fn in_general() -> ConversationLocation {
    location(GENERAL, false)
}

/// Deliberately the same numeric id as the channel: the kind alone must keep the two conversations
/// apart.
fn alice_dm() -> ConversationLocation {
    location(GENERAL, true)
}

/// The store under test, with shorthands.
struct Memory {
    db: TestDatabase,
    store: PostgresMemoryStore,
}

impl Memory {
    async fn new() -> Self {
        let db = TestDatabase::new().await;
        let store = PostgresMemoryStore::new(db.pool());
        Self { db, store }
    }

    async fn record(
        &self,
        person: &PersonRef,
        location: &ConversationLocation,
        question: &str,
        from: &[i64],
    ) {
        let answer = format!("answer to {question}");
        let stored = self
            .store
            .record_turn(person, location, question, &answer, &channels(from))
            .await
            .unwrap();
        assert!(stored);
    }

    async fn turns(&self, who: &Viewer, location: &ConversationLocation) -> Vec<RememberedTurn> {
        self.store.recall(who, location, 10).await.unwrap().turns
    }

    async fn questions(&self, who: &Viewer, location: &ConversationLocation) -> Vec<String> {
        self.latest(who, location, 10).await
    }

    async fn latest(
        &self,
        who: &Viewer,
        location: &ConversationLocation,
        limit: usize,
    ) -> Vec<String> {
        let recalled = self.store.recall(who, location, limit).await.unwrap();
        recalled.turns.into_iter().map(|t| t.question).collect()
    }

    async fn summaries(&self, who: &Viewer, location: &ConversationLocation) -> Vec<String> {
        let recalled = self.store.recall(who, location, 10).await.unwrap();
        recalled.summaries.into_iter().map(|s| s.text).collect()
    }

    async fn is_empty(&self, who: &Viewer, location: &ConversationLocation) -> bool {
        self.store
            .recall(who, location, 10)
            .await
            .unwrap()
            .is_empty()
    }

    /// Summarises alice's conversation up to `through`; whether it was written.
    async fn summarise(&self, at: &ConversationLocation, text: &str, through: i64) -> bool {
        self.store
            .record_summary(&alice(), at, text, through)
            .await
            .unwrap()
    }
}

// --- a revoked channel withholds the turn ---------------------------------

#[tokio::test]
async fn a_turn_drawing_on_a_revoked_channel_is_not_returned() {
    let memory = Memory::new().await;
    let place = in_general();
    memory
        .record(&alice(), &place, "what did eng decide", &[GENERAL, ENG])
        .await;
    memory
        .record(&alice(), &place, "and in general", &[GENERAL])
        .await;

    let then = viewer(&alice(), &[GENERAL, ENG]);
    assert_eq!(
        memory.questions(&then, &place).await,
        ["what did eng decide", "and in general"]
    );
    // Access to #eng revoked. The turn that quoted it must not come back, even though it also drew
    // on a channel that is still readable.
    let now = viewer(&alice(), &[GENERAL]);
    assert_eq!(memory.questions(&now, &place).await, ["and in general"]);
}

/// Withheld, not destroyed: a re-grant brings the turn back.
#[tokio::test]
async fn the_check_is_against_current_access_not_a_deletion() {
    let memory = Memory::new().await;
    let place = in_general();
    memory.record(&alice(), &place, "hr question", &[HR]).await;

    let without = viewer(&alice(), &[GENERAL]);
    assert!(memory.questions(&without, &place).await.is_empty());
    let with = viewer(&alice(), &[GENERAL, HR]);
    assert_eq!(memory.questions(&with, &place).await, ["hr question"]);
}

#[tokio::test]
async fn a_viewer_with_no_channels_gets_only_channel_free_turns() {
    let memory = Memory::new().await;
    let place = in_general();
    memory
        .record(&alice(), &place, "grounded", &[GENERAL])
        .await;
    memory.record(&alice(), &place, "chit-chat", &[]).await;
    assert_eq!(
        memory.questions(&viewer(&alice(), &[]), &place).await,
        ["chit-chat"]
    );
}

/// The filter is ahead of the LIMIT. After it, revoked turns would crowd out readable ones.
#[tokio::test]
async fn the_limit_counts_only_permitted_turns() {
    let memory = Memory::new().await;
    let place = in_general();
    memory
        .record(&alice(), &place, "old readable", &[GENERAL])
        .await;
    for i in 0..5 {
        memory
            .record(&alice(), &place, &format!("revoked {i}"), &[HR])
            .await;
    }
    assert_eq!(
        memory
            .latest(&viewer(&alice(), &[GENERAL]), &place, 1)
            .await,
        ["old readable"]
    );
}

#[tokio::test]
async fn turns_come_back_oldest_first_and_bounded_to_the_newest() {
    let memory = Memory::new().await;
    let place = in_general();
    for question in ["one", "two", "three", "four"] {
        memory.record(&alice(), &place, question, &[GENERAL]).await;
    }
    assert_eq!(
        memory
            .latest(&viewer(&alice(), &[GENERAL]), &place, 2)
            .await,
        ["three", "four"]
    );
}

#[tokio::test]
async fn answers_are_remembered_with_their_provenance() {
    let memory = Memory::new().await;
    let place = in_general();
    memory.record(&alice(), &place, "q", &[ENG, GENERAL]).await;
    let turns = memory
        .turns(&viewer(&alice(), &[GENERAL, ENG]), &place)
        .await;
    assert_eq!(turns[0].answer, "answer to q");
    let stored: Vec<i64> = memory
        .db
        .value("SELECT channel_ids FROM conversation_turn")
        .await;
    assert_eq!(stored, [GENERAL, ENG]);
}

// --- a summary fails whole ------------------------------------------------

#[tokio::test]
async fn a_summary_touching_one_revoked_channel_is_not_returned_at_all() {
    let memory = Memory::new().await;
    let place = in_general();
    for (question, from) in [
        ("general 1", GENERAL),
        ("general 2", GENERAL),
        ("the one hr question", HR),
        ("recent", GENERAL),
    ] {
        memory.record(&alice(), &place, question, &[from]).await;
    }
    let full = viewer(&alice(), &[GENERAL, HR]);
    let through = memory.turns(&full, &place).await[2].turn_id;
    assert!(
        memory
            .summarise(&place, "digest of three turns", through)
            .await
    );
    assert_eq!(
        memory.summaries(&full, &place).await,
        ["digest of three turns"]
    );
    assert_eq!(memory.questions(&full, &place).await, ["recent"]);

    // HR revoked. Two of the three summarised turns are still readable; the summary is withheld
    // anyway, whole.
    let revoked = viewer(&alice(), &[GENERAL]);
    assert!(memory.summaries(&revoked, &place).await.is_empty());
    assert_eq!(memory.questions(&revoked, &place).await, ["recent"]);
}

#[tokio::test]
async fn the_summary_union_is_computed_by_the_store_not_the_caller() {
    let memory = Memory::new().await;
    let place = in_general();
    let full = viewer(&alice(), &[ENG, HR, GENERAL]);
    memory.record(&alice(), &place, "eng", &[ENG]).await;
    memory.record(&alice(), &place, "hr", &[HR]).await;
    let first = memory.turns(&full, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "first", first).await);
    memory.record(&alice(), &place, "general", &[GENERAL]).await;
    let latest = memory.turns(&full, &place).await.last().unwrap().turn_id;
    // Replaces the first summary as well as the turns after it, so it inherits its channels too.
    assert!(memory.summarise(&place, "second", latest).await);

    let rows: Vec<(String, Vec<i64>)> =
        sqlx::query_as("SELECT text, covered_channel_ids FROM conversation_summary")
            .fetch_all(&*memory.db)
            .await
            .unwrap();
    assert_eq!(rows, [("second".to_owned(), vec![GENERAL, ENG, HR])]);
    assert_eq!(memory.db.count("conversation_turn").await, 0);
}

#[tokio::test]
async fn a_stale_summariser_cannot_replace_a_newer_summary() {
    let memory = Memory::new().await;
    let place = in_general();
    for question in ["a", "b", "c"] {
        memory.record(&alice(), &place, question, &[GENERAL]).await;
    }
    let who = viewer(&alice(), &[GENERAL]);
    let turns = memory.turns(&who, &place).await;
    assert!(memory.summarise(&place, "newer", turns[2].turn_id).await);
    assert!(!memory.summarise(&place, "older", turns[1].turn_id).await);
    assert_eq!(memory.summaries(&who, &place).await, ["newer"]);
}

/// A summary with no rows behind it would carry an empty channel set and pass every check, whatever
/// text it holds.
#[tokio::test]
async fn nothing_to_replace_writes_no_provenance_free_summary() {
    let memory = Memory::new().await;
    assert!(!memory.summarise(&in_general(), "invented", 10_000).await);
    assert!(memory.is_empty(&viewer(&alice(), &[]), &in_general()).await);
}

// --- one person's conversation is theirs ----------------------------------

#[tokio::test]
async fn one_persons_turns_never_appear_for_another_in_the_same_channel() {
    let memory = Memory::new().await;
    let place = in_general();
    memory
        .record(&alice(), &place, "alice asks", &[GENERAL])
        .await;
    memory.record(&bob(), &place, "bob asks", &[GENERAL]).await;
    let who = viewer(&alice(), &[GENERAL]);
    let through = memory.turns(&who, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "alice digest", through).await);

    // Bob can read everything Alice's turns drew on. Access is not the key; the person is.
    let other = viewer(&bob(), &[GENERAL, ENG, HR]);
    assert_eq!(memory.questions(&other, &place).await, ["bob asks"]);
    assert!(memory.summaries(&other, &place).await.is_empty());

    assert!(memory.questions(&who, &place).await.is_empty());
    assert_eq!(memory.summaries(&who, &place).await, ["alice digest"]);
}

#[tokio::test]
async fn an_unknown_person_recalls_nothing() {
    let memory = Memory::new().await;
    memory
        .record(&alice(), &in_general(), "alice asks", &[])
        .await;
    let stranger = viewer(&PersonRef::new("discord", 9999), &[GENERAL]);
    assert!(memory.is_empty(&stranger, &in_general()).await);
}

#[tokio::test]
async fn the_same_account_id_on_another_platform_is_another_person() {
    let memory = Memory::new().await;
    memory
        .record(&alice(), &in_general(), "alice asks", &[])
        .await;
    let lookalike = PersonRef::new("slack", alice().platform_user_id);
    assert!(
        memory
            .is_empty(&viewer(&lookalike, &[GENERAL]), &in_general())
            .await
    );
}

// --- a DM never informs a channel answer ----------------------------------

#[tokio::test]
async fn dm_history_never_appears_for_a_channel_question() {
    let memory = Memory::new().await;
    let dm = alice_dm();
    let who = viewer(&alice(), &[GENERAL]);
    memory.record(&alice(), &dm, "private question", &[]).await;
    let through = memory.turns(&who, &dm).await[0].turn_id;
    assert!(memory.summarise(&dm, "dm digest", through).await);
    memory
        .record(&alice(), &dm, "second private question", &[])
        .await;

    assert!(memory.is_empty(&who, &in_general()).await);
    assert_eq!(
        memory.questions(&who, &dm).await,
        ["second private question"]
    );
    assert_eq!(memory.summaries(&who, &dm).await, ["dm digest"]);
}

#[tokio::test]
async fn channel_history_does_not_appear_in_another_channel() {
    let memory = Memory::new().await;
    memory
        .record(&alice(), &location(ENG, false), "asked in eng", &[GENERAL])
        .await;
    let who = viewer(&alice(), &[GENERAL, ENG]);
    assert!(memory.is_empty(&who, &in_general()).await);
}

/// What a restart looks like from here: nothing is held in the process.
#[tokio::test]
async fn history_survives_a_new_store_instance() {
    let mut memory = Memory::new().await;
    memory
        .record(&alice(), &in_general(), "before restart", &[GENERAL])
        .await;
    memory.store = PostgresMemoryStore::new(memory.db.pool());
    let who = viewer(&alice(), &[GENERAL]);
    assert_eq!(
        memory.questions(&who, &in_general()).await,
        ["before restart"]
    );
}

// --- provenance fails closed ----------------------------------------------

#[tokio::test]
async fn a_foreign_platform_source_channel_is_refused() {
    let memory = Memory::new().await;
    // Same numeric id as a readable Discord channel. Stored, it would pass the check for a reason
    // that has nothing to do with the channel it names.
    let foreign = Channels::from([ChannelRef::new("issues", GENERAL)]);
    let error = memory
        .store
        .record_turn(&alice(), &in_general(), "q", "a", &foreign)
        .await
        .unwrap_err();
    assert!(error.is::<UnverifiableProvenance>(), "{error}");
    let who = viewer(&alice(), &[GENERAL]);
    assert!(memory.is_empty(&who, &in_general()).await);
}

#[tokio::test]
async fn the_database_refuses_unknown_provenance() {
    let memory = Memory::new().await;
    memory.record(&alice(), &in_general(), "seed", &[]).await;
    for provenance in ["NULL", "ARRAY[500, NULL]::bigint[]"] {
        let sql = format!(
            "INSERT INTO conversation_turn (person_id, location_platform, location_id, \
             location_direct, question, answer, channel_ids) \
             SELECT person_id, 'discord', 500, false, 'q', 'a', {provenance} \
             FROM conversation_turn"
        );
        let refused = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&*memory.db)
            .await;
        let refused = refused.unwrap_err();
        let kind = refused.as_database_error().unwrap().kind();
        assert!(
            matches!(
                kind,
                sqlx::error::ErrorKind::NotNullViolation | sqlx::error::ErrorKind::CheckViolation
            ),
            "{provenance}: {refused}"
        );
    }
}

#[tokio::test]
async fn recall_returns_the_provenance_it_checked() {
    let memory = Memory::new().await;
    let place = in_general();
    let full = viewer(&alice(), &[GENERAL, ENG, HR]);
    memory
        .record(&alice(), &place, "eng", &[ENG, GENERAL])
        .await;
    memory.record(&alice(), &place, "hr", &[HR]).await;
    memory.record(&alice(), &place, "recent", &[GENERAL]).await;
    let through = memory.turns(&full, &place).await[1].turn_id;
    assert!(memory.summarise(&place, "digest", through).await);

    let recalled = memory.store.recall(&full, &place, 10).await.unwrap();
    let [summary] = &recalled.summaries[..] else {
        panic!("{recalled:?}")
    };
    assert_eq!(summary.covered_channels, channels(&[GENERAL, ENG, HR]));
    let [turn] = &recalled.turns[..] else {
        panic!("{recalled:?}")
    };
    assert_eq!(turn.source_channels, channels(&[GENERAL]));
    assert_eq!(recalled.source_channels(), channels(&[GENERAL, ENG, HR]));
}

// --- control: opt-out, forget, retention, deletion ------------------------

/// No memory-specific call: the purge hangs off the exclusion record.
#[tokio::test]
async fn opting_out_purges_memory_through_the_existing_mechanism() {
    let memory = Memory::new().await;
    let place = in_general();
    let who = viewer(&alice(), &[GENERAL]);
    memory.record(&alice(), &place, "alice 1", &[GENERAL]).await;
    memory.record(&alice(), &alice_dm(), "alice dm", &[]).await;
    let through = memory.turns(&who, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "digest", through).await);
    memory.record(&alice(), &place, "alice 2", &[GENERAL]).await;
    memory.record(&bob(), &place, "bob", &[GENERAL]).await;

    memory.db.opt_out(&alice()).await;

    assert_eq!(memory.db.count("conversation_turn").await, 1);
    assert_eq!(memory.db.count("conversation_summary").await, 0);
    let other = viewer(&bob(), &[GENERAL]);
    assert_eq!(memory.questions(&other, &place).await, ["bob"]);
}

#[tokio::test]
async fn an_opted_out_person_has_no_turns_stored() {
    let memory = Memory::new().await;
    PostgresRetentionStore::new(memory.db.pool())
        .record_opt_out(&alice(), "never")
        .await
        .unwrap();
    let stored = memory
        .store
        .record_turn(&alice(), &in_general(), "q", "a", &Channels::new())
        .await
        .unwrap();
    assert!(!stored);
    let who = viewer(&alice(), &[GENERAL]);
    assert!(memory.is_empty(&who, &in_general()).await);
    assert_eq!(memory.db.count("conversation_turn").await, 0);
}

#[tokio::test]
async fn opting_back_in_restores_nothing_but_allows_new_turns() {
    let memory = Memory::new().await;
    let place = in_general();
    memory.record(&alice(), &place, "before", &[GENERAL]).await;
    memory.db.opt_out(&alice()).await;
    PostgresRetentionStore::new(memory.db.pool())
        .clear_opt_out(&alice())
        .await
        .unwrap();
    memory.record(&alice(), &place, "after", &[GENERAL]).await;
    let who = viewer(&alice(), &[GENERAL]);
    assert_eq!(memory.questions(&who, &place).await, ["after"]);
}

#[tokio::test]
async fn forget_here_leaves_other_locations() {
    let memory = Memory::new().await;
    let place = in_general();
    memory.record(&alice(), &place, "channel", &[GENERAL]).await;
    memory.record(&alice(), &alice_dm(), "dm", &[]).await;
    memory.record(&bob(), &place, "bob", &[GENERAL]).await;

    let purge = memory.store.forget(&alice(), Some(&place)).await.unwrap();
    assert_eq!(purge.turns, 1);

    let who = viewer(&alice(), &[GENERAL]);
    assert!(memory.is_empty(&who, &place).await);
    assert_eq!(memory.questions(&who, &alice_dm()).await, ["dm"]);
    let other = viewer(&bob(), &[GENERAL]);
    assert_eq!(memory.questions(&other, &place).await, ["bob"]);
}

#[tokio::test]
async fn forget_everywhere_removes_turns_and_summaries() {
    let memory = Memory::new().await;
    let place = in_general();
    let who = viewer(&alice(), &[GENERAL]);
    memory.record(&alice(), &place, "channel", &[GENERAL]).await;
    let through = memory.turns(&who, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "digest", through).await);
    memory.record(&alice(), &alice_dm(), "dm", &[]).await;
    memory.record(&bob(), &place, "bob", &[GENERAL]).await;

    let purge = memory.store.forget(&alice(), None).await.unwrap();
    assert_eq!(
        purge,
        MemoryPurge {
            turns: 1,
            summaries: 1
        }
    );
    assert!(memory.is_empty(&who, &place).await);
    assert!(memory.is_empty(&who, &alice_dm()).await);
    let other = viewer(&bob(), &[GENERAL]);
    assert_eq!(memory.questions(&other, &place).await, ["bob"]);
}

#[tokio::test]
async fn retention_keys_a_summary_on_its_oldest_content() {
    let memory = Memory::new().await;
    let place = in_general();
    let who = viewer(&alice(), &[GENERAL]);
    memory.record(&alice(), &place, "old", &[GENERAL]).await;
    memory.record(&alice(), &place, "new", &[GENERAL]).await;
    memory
        .db
        .run(
            "UPDATE conversation_turn SET created_at = now() - interval '100 days' \
             WHERE question = 'old'",
        )
        .await;
    // Summarise only the old turn: the summary is written today but holds content from 100 days
    // ago.
    let through = memory.turns(&who, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "digest", through).await);

    let cutoff = Utc::now() - TimeDelta::days(30);
    let purge = memory.store.purge_before(cutoff).await.unwrap();
    assert_eq!(
        purge,
        MemoryPurge {
            turns: 0,
            summaries: 1
        }
    );
    assert_eq!(memory.questions(&who, &place).await, ["new"]);
}

#[tokio::test]
async fn deleting_a_person_cascades_to_their_memory() {
    let memory = Memory::new().await;
    let place = in_general();
    memory.record(&alice(), &place, "q", &[GENERAL]).await;
    let who = viewer(&alice(), &[GENERAL]);
    let through = memory.turns(&who, &place).await[0].turn_id;
    assert!(memory.summarise(&place, "digest", through).await);
    memory
        .db
        .run("DELETE FROM person_platform_id; DELETE FROM person")
        .await;
    assert_eq!(memory.db.count("conversation_turn").await, 0);
    assert_eq!(memory.db.count("conversation_summary").await, 0);
}

// --- through the service --------------------------------------------------

impl Memory {
    fn service(&self) -> ConversationMemory {
        let store = PostgresMemoryStore::new(self.db.pool());
        ConversationMemory::new(Arc::new(store), 8, None).unwrap()
    }
}

#[tokio::test]
async fn the_service_does_not_store_a_turn_from_an_unverifiable_source() {
    let memory = Memory::new().await;
    let service = memory.service();
    let asker = viewer(&alice(), &[GENERAL]);
    let remember = async |question, citation, consulted: &[i64]| {
        let answer = Answer {
            citations: vec![citation],
            ..Answer::new("an answer")
        };
        let read = Provenance {
            consulted: &channels(consulted),
            informed_by: &Recollection::default(),
        };
        service
            .remember(&asker, &in_general(), question, &answer, read)
            .await
            .unwrap()
    };
    let tracker = Citation {
        source_system: "issues".into(),
        ..Citation::corpus(ChannelRef::new("issues", 0), 0, "", "", "")
    };
    assert!(!remember("q", tracker, &[]).await);
    let channel = ChannelRef::new("discord", GENERAL);
    let grounded = Citation::corpus(channel, 1, "bob", "x", "https://example");
    assert!(remember("q2", grounded, &[ENG]).await);

    // Provenance includes the channel that was consulted and not cited.
    let recalled = service.recall(&asker, &in_general()).await.unwrap();
    assert!(recalled.is_empty());
    let wider = viewer(&alice(), &[GENERAL, ENG]);
    let recalled = service.recall(&wider, &in_general()).await.unwrap();
    let questions: Vec<_> = recalled.turns.iter().map(|t| &*t.question).collect();
    assert_eq!(questions, ["q2"]);
}

/// A turn answered with #eng memory in its prompt drew on #eng. Its own evidence was the web, so
/// without inheritance it was stored with no channels, and `'{}' <@ anything` returned it to a
/// person who had lost every channel.
#[tokio::test]
async fn a_web_only_follow_up_restating_memory_is_withheld_after_revocation() {
    let memory = Memory::new().await;
    let service = memory.service();
    let first = "what did eng decide";
    memory.record(&alice(), &in_general(), first, &[ENG]).await;
    let then = viewer(&alice(), &[GENERAL, ENG]);
    let shown = service.recall(&then, &in_general()).await.unwrap();
    assert_eq!(shown.turns.len(), 1);
    assert_eq!(shown.turns[0].question, first);

    let web: Channels = [ChannelRef::new("web", 0)].into();
    let web_only = Answer {
        consulted_channels: Some(web.clone()),
        ..Answer::new("about that (answer to what did eng decide): the web agrees")
    };
    let read = Provenance {
        consulted: &web,
        informed_by: &shown,
    };
    let stored = service
        .remember(&then, &in_general(), "and online?", &web_only, read)
        .await;
    assert!(stored.unwrap());

    let questions = memory.questions(&then, &in_general()).await;
    assert_eq!(questions, [first, "and online?"]);
    for left in [&[GENERAL][..], &[]] {
        let now = viewer(&alice(), left);
        let questions = memory.questions(&now, &in_general()).await;
        assert!(questions.is_empty(), "{left:?}");
    }
}
