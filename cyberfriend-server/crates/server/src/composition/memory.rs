//! Remembering conversations, and forgetting them on time.
use std::sync::Arc;

use cyberfriend_core::app::{
    conversation::{ConversationSummariser, Conversations, MemoryPolicy, MemoryRetention},
    reasoning::ports::ChatModel,
};
use cyberfriend_postgres::{
    facts_postgres::PostgresFactStore, memory_postgres::PostgresMemoryStore,
};
use sqlx::PgPool;

use super::bounds::{count, days};
use crate::config::Settings;

pub fn memory_policy(settings: &Settings) -> anyhow::Result<MemoryPolicy> {
    Ok(MemoryPolicy::new(
        count("MEMORY_RECENT_TURNS", settings.memory_recent_turns)?,
        count(
            "MEMORY_SUMMARISE_AFTER_TURNS",
            settings.memory_summarise_after_turns,
        )?,
    )?)
}

/// Conversation memory for the bot. `model` writes the summaries: the extraction model, because
/// nobody is waiting for one.
pub fn build_conversations(
    settings: &Settings,
    pool: &PgPool,
    model: Arc<dyn ChatModel>,
) -> anyhow::Result<Conversations> {
    let store = Arc::new(PostgresMemoryStore::new(pool.clone()));
    let policy = memory_policy(settings)?;
    tracing::info!(
        recent_turns = policy.recent_turns(),
        summarise_after_turns = policy.summarise_after_turns(),
        summary_model = settings.extraction_model,
        "composition.conversation_memory"
    );
    let summariser = ConversationSummariser::new(store.clone(), model, policy);
    let facts = Arc::new(PostgresFactStore::new(pool.clone()));
    Ok(Conversations::new(store, summariser, Some(facts))?)
}

/// The retention sweep, for the ingest process.
pub fn build_memory_retention(
    settings: &Settings,
    pool: &PgPool,
) -> anyhow::Result<MemoryRetention> {
    let store = Arc::new(PostgresMemoryStore::new(pool.clone()));
    let window = days("MEMORY_RETENTION_DAYS", settings.memory_retention_days)?;
    Ok(MemoryRetention::new(store, window)?)
}
