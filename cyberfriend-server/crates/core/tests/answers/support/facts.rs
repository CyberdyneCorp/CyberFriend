//! The front door with personal facts, and what its store holds.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        ask::AskService,
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
        facts::PersonalFactsService,
        routing::{FactAction, fact_intent},
    },
    ports::facts::{FactKind, FactStore, PersonalFact},
    testing::{
        fact_store::FakeFactStore, memory_store::FakeMemoryStore, reasoning::RecordingModel,
    },
};
use serde_json::Value;

use super::{
    front::{Recording, Room, front, in_dm, in_general, reply},
    person,
};

pub const LEO: i64 = 1;
pub const JOAO: i64 = 3;

/// Whose, what and the value, as the store holds it.
pub type Row = (i64, FactKind, String);

pub fn row(who: i64, kind: FactKind, value: &str) -> Row {
    (who, kind, value.to_owned())
}

pub struct Desk {
    pub asks: AskService,
    pub store: Arc<FakeFactStore>,
    pub answers: Arc<Recording>,
}

impl Desk {
    pub fn new() -> Self {
        Self::answering(Recording::new())
    }

    pub fn answering(answers: Arc<Recording>) -> Self {
        Self::over(Arc::default(), answers)
    }

    pub fn over(store: Arc<FakeFactStore>, answers: Arc<Recording>) -> Self {
        let facts = PersonalFactsService::new(store.clone());
        let asks = front(&Room::open(), answers.clone()).with_facts(Arc::new(facts));
        Self {
            asks,
            store,
            answers,
        }
    }

    /// Remembers conversations in `memory`.
    pub fn remembering(mut self, memory: &Arc<FakeMemoryStore>) -> Self {
        self.asks = self.asks.with_conversations(conversations(memory));
        self
    }

    /// What Leo is told in a direct message.
    pub async fn dm(&self, text: &str) -> String {
        reply(&self.asks, in_dm(LEO, text)).await
    }

    /// What Leo is told in #general.
    pub async fn channel(&self, text: &str) -> String {
        reply(&self.asks, in_general(LEO, text)).await
    }

    pub async fn keep(&self, who: i64, kind: FactKind, value: &str) {
        let fact = PersonalFact::new(kind, value).unwrap();
        self.store.set_fact(&person(who), &fact).await.unwrap();
    }

    pub fn rows(&self) -> Vec<Row> {
        let rows = self.store.rows.lock();
        let held = |((who, kind), facts): (&(_, _), &Vec<PersonalFact>)| {
            let who: &cyberfriend_core::domain::identity::PersonRef = who;
            let (who, kind): (i64, FactKind) = (who.platform_user_id, *kind);
            let rows: Vec<_> = facts.iter().map(|f| row(who, kind, f.value())).collect();
            rows
        };
        rows.iter().flat_map(held).collect()
    }

    /// Leo's saved values of one kind.
    pub fn saved(&self, kind: FactKind) -> Vec<String> {
        let mut rows = self.rows();
        rows.retain(|(who, held, _)| (*who, *held) == (LEO, kind));
        rows.into_iter().map(|(_, _, value)| value).collect()
    }
}

/// Conversation memory over `store`, whose summaries are never due.
pub fn conversations(store: &Arc<FakeMemoryStore>) -> Arc<Conversations> {
    let model = Arc::new(RecordingModel::default());
    let summariser = ConversationSummariser::new(store.clone(), model, MemoryPolicy::default());
    Arc::new(Conversations::new(store.clone(), summariser, None).unwrap())
}

/// The asker's own block of a prompt.
pub fn asker_block(user: &str) -> Value {
    let (_, block) = user.split_once("<<<ASKER fence=").expect("an asker block");
    let (fence, block) = block.split_once(">>>\n").unwrap();
    let closing = format!("\n<<<END ASKER fence={fence}>>>");
    let (json, _) = block.split_once(&closing).expect("the block is closed");
    serde_json::from_str(json).unwrap()
}

/// The facts a message states about its author, one or several.
pub fn sets(text: &str) -> Vec<(FactKind, String)> {
    let intent = fact_intent(text).unwrap_or_else(|| panic!("{text}"));
    match intent.action {
        FactAction::Set => vec![(intent.kind.unwrap(), intent.value.unwrap())],
        FactAction::SetMany => intent.sets,
        other => panic!("{text}: {other:?}"),
    }
}
