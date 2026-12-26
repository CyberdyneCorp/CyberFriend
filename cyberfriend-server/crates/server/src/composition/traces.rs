//! Recording runs in Langfuse, telling people so, and taking the recordings back.
use std::sync::Arc;

use cyberfriend_adapters::{
    http::HttpClient,
    tracing::{
        LangfuseProject,
        langfuse::{LangfuseTraceDeleter, LangfuseTraceFinder, LangfuseTracer},
    },
};
use cyberfriend_core::app::{
    clock::Clock,
    reasoning::{
        contract::RunTracer,
        errors::ConfigurationError,
        tracing::{OptOutAwareTracer, TraceRetention, TraceWithdrawal},
    },
    tracing_notice::TracingNotice,
};
use cyberfriend_postgres::{
    retention_sql::PostgresRetentionStore, trace_postgres::PostgresTraceIndex,
    tracing_notice_postgres::PostgresTracingNoticeStore,
};
use sqlx::PgPool;

use super::bounds::{days, seconds};
use crate::config::Settings;

/// The project traces go to, or the names of the settings it lacks.
fn langfuse_project(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
) -> Result<LangfuseProject, ConfigurationError> {
    let secret = |key: &Option<crate::config::SecretStr>| {
        key.as_ref().map_or("", |key| key.expose()).to_owned()
    };
    let host = &settings.langfuse_host;
    let public_key = secret(&settings.langfuse_public_key);
    let secret_key = secret(&settings.langfuse_secret_key);
    let missing: Vec<_> = [
        ("LANGFUSE_HOST", host),
        ("LANGFUSE_PUBLIC_KEY", &public_key),
        ("LANGFUSE_SECRET_KEY", &secret_key),
    ]
    .into_iter()
    .filter(|(_, value)| value.is_empty())
    .map(|(name, _)| name)
    .collect();
    if !missing.is_empty() {
        return Err(ConfigurationError(format!(
            "TRACING_ENABLED is on but {} is not set",
            missing.join(", ")
        )));
    }
    let limit = seconds("TRACING_TIMEOUT_SECONDS", settings.tracing_timeout_seconds)?;
    Ok(
        LangfuseProject::new(http.clone(), host, &public_key, &secret_key)
            .with_environment(&settings.langfuse_environment)
            .with_timeout(limit),
    )
}

/// The trace exporter, or `None` when tracing is off.
///
/// Half-configured tracing fails: a deployment that believes it records and does not finds out the
/// day somebody asks what went wrong.
pub fn build_tracer(
    settings: &Settings,
    pool: &PgPool,
    http: &Arc<dyn HttpClient>,
) -> Result<Option<Arc<dyn RunTracer>>, ConfigurationError> {
    if !settings.tracing_enabled {
        return Ok(None);
    }
    let index = Arc::new(PostgresTraceIndex::new(pool.clone()));
    let exporter = LangfuseTracer::new(langfuse_project(settings, http)?).with_index(index);
    let registry = Arc::new(PostgresRetentionStore::new(pool.clone()));
    Ok(Some(Arc::new(OptOutAwareTracer::new(
        Arc::new(exporter),
        registry,
    ))))
}

/// The one-time tracing notice, or `None` when nothing is traced.
///
/// On the switch [`build_tracer`] exports on, so the notice exists exactly where questions are
/// recorded.
pub fn build_tracing_notice(
    settings: &Settings,
    pool: &PgPool,
    clock: Clock,
) -> Option<TracingNotice> {
    let store = Arc::new(PostgresTracingNoticeStore::new(pool.clone()));
    let notice = || TracingNotice::new(store, settings.trace_retention_days).with_clock(clock);
    settings.tracing_enabled.then(notice)
}

/// The project ingest deletes from, or `None` when tracing is not configured: a deployment that does
/// not export has nothing to withdraw.
fn exported(
    settings: &Settings,
    http: &Arc<dyn HttpClient>,
) -> Result<Option<LangfuseProject>, ConfigurationError> {
    let is_configured = settings.tracing_enabled
        && !settings.langfuse_host.is_empty()
        && settings.langfuse_public_key.is_some()
        && settings.langfuse_secret_key.is_some();
    is_configured
        .then(|| langfuse_project(settings, http))
        .transpose()
}

/// The deletion side of tracing, for the ingest process.
pub fn build_trace_withdrawal(
    settings: &Settings,
    pool: &PgPool,
    http: &Arc<dyn HttpClient>,
) -> Result<Option<TraceWithdrawal>, ConfigurationError> {
    let Some(project) = exported(settings, http)? else {
        return Ok(None);
    };
    Ok(Some(TraceWithdrawal::new(
        Arc::new(PostgresTraceIndex::new(pool.clone())),
        Arc::new(LangfuseTraceDeleter::new(project.clone())),
        // For traces exported before the index recorded who asked them: an opt-out queues a search
        // by platform id, and this runs it.
        Some(Arc::new(LangfuseTraceFinder::new(project))),
    )))
}

/// The retention sweep over exported traces. It only marks; the withdrawal's retry pass deletes.
pub fn build_trace_retention(
    settings: &Settings,
    pool: &PgPool,
    http: &Arc<dyn HttpClient>,
) -> Result<Option<TraceRetention>, ConfigurationError> {
    let Some(project) = exported(settings, http)? else {
        return Ok(None);
    };
    Ok(Some(TraceRetention::new(
        Arc::new(PostgresTraceIndex::new(pool.clone())),
        Arc::new(LangfuseTraceFinder::new(project)),
        days("TRACE_RETENTION_DAYS", settings.trace_retention_days)?,
    )))
}
