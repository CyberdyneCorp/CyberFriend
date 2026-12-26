//! Forgetting everywhere reaches the facts through the conversations. The wiring of the running
//! process, and that an interaction without a channel is not a direct message, are tested with
//! composition and the Discord adapter.
use std::sync::Arc;

use cyberfriend_core::{
    app::conversation::{ConversationSummariser, Conversations, MemoryPolicy},
    ports::facts::{FactKind, FactStore, PersonalFact},
    testing::{
        fact_store::FakeFactStore, memory_store::FakeMemoryStore, reasoning::RecordingModel,
    },
};

use crate::support::person;

#[tokio::test]
async fn forget_everywhere_deletes_facts_through_conversations() {
    let (memory, facts) = (
        Arc::<FakeMemoryStore>::default(),
        Arc::<FakeFactStore>::default(),
    );
    let name = PersonalFact::new(FactKind::PreferredName, "Leo").unwrap();
    for who in [1, 3] {
        facts.set_fact(&person(who), &name).await.unwrap();
    }
    let model = Arc::new(RecordingModel::default());
    let summariser = ConversationSummariser::new(memory.clone(), model, MemoryPolicy::default());
    let conversations = Conversations::new(memory, summariser, Some(facts.clone())).unwrap();

    conversations.forget(&person(1), None).await.unwrap();

    assert_eq!(facts.held(), [(person(3), FactKind::PreferredName)]);
}
