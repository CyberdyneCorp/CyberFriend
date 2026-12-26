//! Personal facts beside the memory of conversations, as they are composed.
use std::sync::Arc;

use cyberfriend_core::{
    app::{ask::conversation_location, conversation::Conversations, facts::PersonalFactsService},
    ports::{
        facts::{FactKind, FactStore, PersonalFact},
        memory::{ConversationLocation, MemoryStore},
    },
};
use cyberfriend_postgres::{
    facts_postgres::PostgresFactStore, memory_postgres::PostgresMemoryStore,
};
use cyberfriend_server::composition::{build_conversations, build_personal_facts};

use super::support::{ALICE, BOB, TestDatabase, viewer};
use crate::support::{Chat, GENERAL, channel, person, settings};

struct Remembered {
    db: TestDatabase,
    facts: PostgresFactStore,
    conversations: Conversations,
}

fn in_general() -> ConversationLocation {
    conversation_location(&person(ALICE), GENERAL, false)
}

async fn remembered() -> Remembered {
    let db = TestDatabase::new().await;
    let facts = PostgresFactStore::new(db.pool());
    for (who, kind, value) in [
        (ALICE, FactKind::PreferredName, "Leo"),
        (ALICE, FactKind::Email, "leo@example.com"),
        (BOB, FactKind::PreferredName, "Bob"),
    ] {
        let fact = PersonalFact::new(kind, value).unwrap();
        facts.set_fact(&person(who), &fact).await.unwrap();
    }
    let model = Arc::new(Chat::default());
    let conversations = build_conversations(&settings(&[]), &db, model).unwrap();
    Remembered {
        db,
        facts,
        conversations,
    }
}

impl Remembered {
    async fn fact(&self, who: i64, kind: FactKind) -> Option<String> {
        let facts = self.facts.facts_of(&viewer(who, &[GENERAL])).await.unwrap();
        facts.get(kind).map(str::to_owned)
    }
}

/// Built without the facts, memory would report them kept, wherever the ask path deleted them.
#[tokio::test]
async fn forget_everywhere_deletes_facts_with_history() {
    let held = remembered().await;
    let store = PostgresMemoryStore::new(held.db.pool());
    let channels = [channel(GENERAL)].into();
    let (alice, place) = (person(ALICE), in_general());
    let turn = store.record_turn(&alice, &place, "q", "a", &channels);
    assert!(turn.await.unwrap());

    let purge = held
        .conversations
        .forget(&person(ALICE), None)
        .await
        .unwrap();

    assert_eq!(purge.turns, 1);
    assert_eq!(held.fact(ALICE, FactKind::PreferredName).await, None);
    assert_eq!(held.fact(ALICE, FactKind::Email).await, None);
    assert_eq!(
        held.fact(BOB, FactKind::PreferredName).await.as_deref(),
        Some("Bob")
    );
}

#[tokio::test]
async fn forget_here_keeps_facts() {
    let held = remembered().await;
    let here = in_general();
    held.conversations
        .forget(&person(ALICE), Some(&here))
        .await
        .unwrap();
    assert_eq!(
        held.fact(ALICE, FactKind::Email).await.as_deref(),
        Some("leo@example.com")
    );
}

#[tokio::test]
async fn a_channel_view_through_the_service_omits_the_email() {
    let held = remembered().await;
    let service: PersonalFactsService = build_personal_facts(&held.db);
    let alice = viewer(ALICE, &[GENERAL]);
    let public = service.facts_for(&alice, &in_general()).await.unwrap();
    assert_eq!(public.get(FactKind::Email), None);
    assert_eq!(public.get(FactKind::PreferredName), Some("Leo"));
    let direct = conversation_location(&person(ALICE), ALICE, true);
    let private = service.facts_for(&alice, &direct).await.unwrap();
    assert_eq!(private.get(FactKind::Email), Some("leo@example.com"));
}
