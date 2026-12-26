//! Asks and decisions: extracting them in ingest, and answering from them in the bot.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::HttpClient,
    llm::asks_extraction::{OpenAICompatibleAskExtractor, UsageMeter},
};
use cyberfriend_core::{
    app::{
        asks::{
            extraction::ExtractionService,
            model::AskPolicy,
            obligations::{ObligationService, discord_message_url},
            ports::AskExtractor,
            resolution::ObservedDirectory,
            state::AskStateService,
            worker::{ExtractionLedger, ExtractionWorker},
        },
        clock::Clock,
        decisions::{answering::DecisionAnswerService, model::DecisionPolicy},
        reasoning::{contract::RunAnswerService, errors::ConfigurationError},
    },
    ports::sources::EmbeddingClient,
};
use cyberfriend_postgres::{
    asks_postgres::PostgresAskStore, decisions_postgres::PostgresDecisionStore,
};
use sqlx::PgPool;

use super::{
    bounds::{count, days},
    models::llm_endpoint,
};
use crate::config::Settings;

/// The thresholds both halves are tuned by. One definition: a copy that drifts gives a store full of
/// asks nothing will ever show.
pub fn ask_policy(settings: &Settings) -> Result<AskPolicy, ConfigurationError> {
    Ok(AskPolicy {
        min_confidence: settings.ask_min_confidence,
        stale_after: days("ASK_STALE_AFTER_DAYS", settings.ask_stale_after_days)?,
        ..AskPolicy::default()
    })
}

/// The read path for "what did people ask me".
///
/// It links every ask to its message: an obligation is a claim the system made about a person, who
/// has to be able to check it in one click.
pub fn build_obligations(
    settings: &Settings,
    pool: &PgPool,
) -> Result<ObligationService, ConfigurationError> {
    let store = Arc::new(PostgresAskStore::new(pool.clone()));
    Ok(ObligationService::new(store, ask_policy(settings)?)
        .with_message_url(discord_message_url(settings.discord_guild_id)))
}

/// "What did we decide about Y?", answered from the decision rows. What it does not claim, or finds
/// nothing for, reaches `fallback` unchanged.
pub fn build_decision_answers(
    settings: &Settings,
    pool: &PgPool,
    embeddings: Arc<dyn EmbeddingClient>,
    fallback: Arc<dyn RunAnswerService>,
    clock: Clock,
) -> DecisionAnswerService {
    let store = Arc::new(build_decision_store(pool, embeddings.clone()));
    let policy = DecisionPolicy {
        min_similarity: settings.decision_min_similarity,
        ..DecisionPolicy::default()
    };
    DecisionAnswerService::new(store, embeddings, fallback, settings.answer_timezone)
        .with_clock(clock)
        .with_policy(policy)
        .with_message_url(discord_message_url(settings.discord_guild_id))
}

/// The decision log. Ingest needs it with extraction switched off too: deleting a message withdraws
/// the decisions recorded before that.
pub fn build_decision_store(
    pool: &PgPool,
    embeddings: Arc<dyn EmbeddingClient>,
) -> PostgresDecisionStore {
    PostgresDecisionStore::new(pool.clone(), embeddings)
}

/// The ingest half of the feature.
///
/// One value, because the parts are only correct together: the worker writes through the store the
/// state pass reads, and teaches the directory that resolution asks who a name refers to.
pub struct AskPipeline {
    pub store: Arc<PostgresAskStore>,
    pub worker: Arc<ExtractionWorker>,
    pub state: Arc<AskStateService>,
    pub directory: Arc<ObservedDirectory>,
    pub decisions: Arc<PostgresDecisionStore>,
}

/// What an [`AskPipeline`] is built over.
pub struct AskPipelineEdges {
    /// The one model call of the pass.
    pub extractor: Arc<dyn AskExtractor>,
    pub embeddings: Arc<dyn EmbeddingClient>,
    /// Where the live pass records what it has read. Without it the backlog pass would pay for every
    /// message a second time.
    pub ledger: Arc<dyn ExtractionLedger>,
}

/// The extractor, on the cheap model: it runs over traffic and not over questions, so a frontier
/// model here is a standing bill nobody asked for. `usage` counts what it spends.
pub fn build_ask_extractor(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
    usage: Arc<UsageMeter>,
) -> OpenAICompatibleAskExtractor {
    OpenAICompatibleAskExtractor::new(llm_endpoint(settings, http), &settings.extraction_model)
        .with_usage(usage)
}

pub fn build_ask_pipeline(
    settings: &Settings,
    pool: &PgPool,
    edges: AskPipelineEdges,
) -> Result<AskPipeline, ConfigurationError> {
    let policy = ask_policy(settings)?;
    let window_messages = settings.ask_extraction_window_messages;
    let store = Arc::new(PostgresAskStore::new(pool.clone()));
    let decisions = Arc::new(build_decision_store(pool, edges.embeddings));
    let directory = Arc::new(ObservedDirectory::default());
    let extraction = ExtractionService::new(edges.extractor, store.clone(), directory.clone())
        .with_policy(policy)
        .with_decisions(decisions.clone());
    let worker = ExtractionWorker::new(extraction)
        .with_window_messages(count("ASK_EXTRACTION_WINDOW_MESSAGES", window_messages)?)
        .with_directory(directory.clone())
        .records_through(edges.ledger);
    tracing::info!(
        extraction_model = settings.extraction_model,
        window_messages,
        min_confidence = settings.ask_min_confidence,
        stale_after_days = settings.ask_stale_after_days,
        "composition.ask_extraction"
    );
    Ok(AskPipeline {
        worker: Arc::new(worker),
        state: Arc::new(AskStateService::new(store.clone(), policy)),
        store,
        directory,
        decisions,
    })
}
