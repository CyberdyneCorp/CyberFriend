//! What is held about a person: stating it, excluding them, and deleting it.
use std::sync::Arc;

use cyberfriend_core::app::{
    clock::Clock,
    erasure::ErasureService,
    feature_requests::FeatureRequestService,
    optout::OptOutService,
    privacy::{PrivacyService, RetentionFacts},
};
use cyberfriend_postgres::{
    documents_store::PostgresDocumentStore, erasure_postgres::PostgresErasureStore,
    feature_requests_postgres::PostgresFeatureRequestStore, privacy_postgres::PostgresPrivacyStore,
    retention_sql::PostgresRetentionStore, trace_postgres::PostgresTraceIndex,
};
use sqlx::PgPool;

use crate::config::Settings;

/// What `/privacy` states, read from the settings that enforce it.
///
/// `BACKUP_RETENTION_DAYS` is the one period enforced elsewhere, where backups run; unset, the reply
/// says none are kept.
pub fn retention_facts(settings: &Settings) -> RetentionFacts {
    RetentionFacts {
        tracing: settings.tracing_enabled && !settings.langfuse_host.is_empty(),
        trace_retention_days: settings.trace_retention_days,
        memory_retention_days: settings.memory_retention_days,
        backup_retention_days: settings.backup_retention_days,
    }
}

/// `/suggest` and the web area's suggestions.
pub fn build_feature_requests(pool: &PgPool, clock: Clock) -> FeatureRequestService {
    let store = PostgresFeatureRequestStore::new(pool.clone());
    FeatureRequestService::new(Arc::new(store)).with_clock(clock)
}

/// An opt-out purges the corpus and the person's documents, and marks their traces for deletion.
pub fn build_opt_out(pool: &PgPool) -> OptOutService {
    OptOutService::new(
        Arc::new(PostgresRetentionStore::new(pool.clone())),
        Some(Arc::new(PostgresDocumentStore::new(pool.clone()))),
        Some(Arc::new(PostgresTraceIndex::new(pool.clone()))),
    )
}

/// "Delete everything". Built over the opt-out's own steps, so an admin's opt-out and a person's
/// erasure purge through one path.
pub fn build_erasure(pool: &PgPool, clock: Clock) -> ErasureService {
    let store = PostgresErasureStore::new(pool.clone());
    ErasureService::new(Arc::new(store), Arc::new(build_opt_out(pool))).with_clock(clock)
}

/// What is held about a person, and erasing it. `retention` must state the periods the sweeps
/// enforce.
pub fn build_privacy(pool: &PgPool, retention: RetentionFacts, clock: Clock) -> PrivacyService {
    let store = PostgresPrivacyStore::new(pool.clone());
    PrivacyService::new(Arc::new(store), retention)
        .with_clock(clock.clone())
        .with_erasure(Arc::new(build_erasure(pool, clock)))
}
