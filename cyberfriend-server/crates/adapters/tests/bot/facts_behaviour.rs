//! A fact is saved from a message to the bot, and from nothing else said in a channel.
use std::sync::Arc;

use cyberfriend_adapters::discord::bot::Features;
use cyberfriend_core::{
    app::facts::PersonalFactsService, ports::facts::FactKind, testing::fact_store::FakeFactStore,
};

use crate::{
    discord::person,
    support::{ALICE, Answers, Desk},
};

async fn remembering() -> (Desk, Arc<FakeFactStore>) {
    let store = Arc::new(FakeFactStore::default());
    let facts = Arc::new(PersonalFactsService::new(store.clone()));
    let answers = Answers::saying("ok");
    let desk = Desk::start(
        &answers,
        |asks| asks.with_facts(facts),
        |_| Features::default(),
    );
    (desk.await, store)
}

#[tokio::test]
async fn a_channel_message_not_addressed_to_the_assistant_stores_nothing() {
    let (desk, store) = remembering().await;
    desk.write(ALICE, "remember my email is leo@example.com");
    desk.settle().await;
    assert!(store.held().is_empty());
    assert!(desk.wire.sent().is_empty());
}

/// So that the test above does not pass on a dead path.
#[tokio::test]
async fn a_mention_from_the_person_themselves_does_store() {
    let (desk, store) = remembering().await;
    desk.mention(ALICE, "call me Leo");
    let reply = desk.only().await;
    assert_eq!(store.held(), [(person(ALICE), FactKind::PreferredName)]);
    assert!(reply.content.contains("Leo"));
}
