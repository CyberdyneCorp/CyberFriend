//! Exporting runs to Langfuse, and finding and deleting the traces they became.
//!
//! What is sent is the question as asked, the answer as sent, the decision trail and a reference to
//! each piece of evidence (its window, channel, source system and score), never its text. Evidence
//! quotes other people's messages, private channels included, and anyone with a Langfuse login could
//! read it there; the reference is enough to study a retrieval against the corpus, where viewer
//! scoping still applies. The trace index records which messages a trace drew on, so deleting one
//! withdraws the traces built from it.
//!
//! A trace is named by its feature and tagged with this application's tag, so every read and delete
//! against a shared project can be scoped to this application and environment.
//!
//! Each model call rides in the same batch as a `generation-create`, from which Langfuse prices the
//! run, and each federated tool call as a `span-create`. Tool arguments are never sent: they can
//! hold a wallet address or a query.
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::reasoning::{
        agent_loop::FEDERATION_CALL,
        budgets::{ModelUsage, ToolUsage},
        contract::{AnswerPath, Decision, RunTrace, RunTracer},
        evidence::Evidence,
        features::FEATURES,
    },
    ports::{
        answers::Citation,
        tracing::{ExpiredTraceFinder, TraceDeleter, TraceFinder, TraceIndex},
    },
};
use indexmap::IndexSet;
use serde_json::{Value, json};
use tracing::warn;
use uuid::Uuid;

use super::project::{LangfuseProject, Row, isoformat, listed, stamp, tags, text, timestamp};
use crate::http::{HttpClient, HttpError, Method, Request};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Carried by every trace this application exports; reads and deletes filter on it.
pub const APP_TAG: &str = "app:cyberfriend";
/// A row carrying an application tag that is not [`APP_TAG`] belongs to that other application,
/// whatever it is named.
const APP_TAG_PREFIX: &str = "app:";

/// The names traces were given before features and the app tag existed. Only these are recognised
/// without [`APP_TAG`]: they predate it.
pub const LEGACY_TRACE_NAMES: [&str; 2] = [AnswerPath::Fixed.as_str(), AnswerPath::Loop.as_str()];

/// No trace of ours is untagged after this, the start of the day [`APP_TAG`] shipped on.
///
/// The retention search only takes an untagged legacy-named trace from before it: that search has no
/// asker to narrow by, and `fixed` and `loop` are names another application may use as well.
pub static LEGACY_UNTIL: LazyLock<DateTime<Utc>> = LazyLock::new(|| {
    let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 25);
    let start = day.and_then(|day| day.and_hms_opt(0, 0, 0));
    start.expect("a real date").and_utc()
});

/// Langfuse's largest page for the traces list.
const SEARCH_PAGE_SIZE: u32 = 100;

/// Whether this application gives its traces this name: a feature id or a legacy path name. A
/// feature id is a generic word (`time`, `portfolio`), so a row with one is ours only if it also
/// carries [`APP_TAG`].
pub fn is_trace_name(name: &str) -> bool {
    FEATURES.contains(&name) || LEGACY_TRACE_NAMES.contains(&name)
}

/// Exports runs. A failed export is logged and never reaches the reply.
pub struct LangfuseTracer {
    project: LangfuseProject,
    index: Option<Arc<dyn TraceIndex>>,
}

impl LangfuseTracer {
    pub fn new(project: LangfuseProject) -> Self {
        Self {
            project,
            index: None,
        }
    }

    pub fn with_index(self, index: Arc<dyn TraceIndex>) -> Self {
        Self {
            index: Some(index),
            ..self
        }
    }

    async fn export(&self, trace_id: &str, run: &RunTrace) -> Result<(), HttpError> {
        let batch = batch(trace_id, run, &self.project.environment);
        let request = Request::post_json(&self.project.url("/ingestion"), &batch)?;
        self.project.send(request, DEFAULT_TIMEOUT).await?;
        Ok(())
    }
}

#[async_trait]
impl RunTracer for LangfuseTracer {
    async fn trace(&self, run: &RunTrace) -> anyhow::Result<()> {
        let trace_id = Uuid::new_v4().to_string();
        if let Err(error) = self.export(&trace_id, run).await {
            warn!(%error, "tracing.export_failed");
            return Ok(());
        }
        if let Some(index) = &self.index {
            // Only after the destination accepted it: a mapping for a trace that was never stored
            // would leave a deletion chasing something that does not exist.
            let asker = &run.question.asker.person;
            index
                .record_export(&trace_id, &message_ids(run), Some(asker))
                .await;
        }
        Ok(())
    }
}

/// The trace, its generations and its spans in one batch, so the answer path pays for one request.
fn batch(trace_id: &str, run: &RunTrace, environment: &str) -> Value {
    let now = isoformat(Utc::now());
    let spend = &run.record.spend;
    let mut events = vec![event(
        "trace-create",
        &now,
        trace(trace_id, &now, run, environment),
    )];
    let generations = spend.models.iter();
    events.extend(generations.map(|usage| {
        let body = generation(trace_id, usage, environment);
        event("generation-create", &now, body)
    }));
    let spans = spend.tools.iter();
    events
        .extend(spans.map(|usage| event("span-create", &now, span(trace_id, usage, environment))));
    json!({"batch": events})
}

fn event(kind: &str, now: &str, body: Value) -> Value {
    json!({"id": Uuid::new_v4().to_string(), "type": kind, "timestamp": now, "body": body})
}

fn trace(trace_id: &str, now: &str, run: &RunTrace, environment: &str) -> Value {
    let (record, spend) = (&run.record, &run.record.spend);
    let decision = |d: &Decision| {
        json!({
            "name": d.name(),
            "outcome": d.outcome(),
            "made_by": d.made_by().as_str(),
            "detail": d.detail(),
        })
    };
    let blocked = record.blocked_actions.iter().map(|b| b.action.as_str());
    json!({
        "id": trace_id,
        "name": name(run),
        "timestamp": now,
        "environment": environment,
        "tags": trace_tags(run),
        // The platform id, which is what the corpus keys on; no display name, because that is a
        // second copy of somebody's identity in a store that does not need one to be useful.
        "userId": run.question.asker.person.platform_user_id.to_string(),
        "input": {"question": run.question.text},
        "output": {
            "answer": run.answer.text,
            "abstained": run.answer.abstained,
            "partial": run.answer.partial,
        },
        "metadata": {
            "status": record.status.as_str(),
            "cause": record.cause.as_str(),
            "path": record.path.as_str(),
            "model_calls": spend.model_calls,
            "tool_calls": spend.tool_calls,
            "prompt_tokens": spend.prompt_tokens,
            "completion_tokens": spend.completion_tokens,
            "elapsed_seconds": rounded::<3>(spend.elapsed_seconds),
            "queries": record.queries,
            "sub_questions": record.sub_questions,
            "decisions": record.decisions.iter().map(decision).collect::<Vec<_>>(),
            "blocked": blocked.collect::<Vec<_>>(),
            "evidence": run.evidence.iter().map(evidence).collect::<Vec<_>>(),
            "citations": run.answer.citations.iter().map(citation).collect::<Vec<_>>(),
        },
    })
}

/// One model call. Langfuse prices it from `model` and `usageDetails`.
///
/// The environment is set on every observation, not only on the trace: Langfuse stores one without
/// it as "default", and the usage view filters observations by our environment.
fn generation(trace_id: &str, usage: &ModelUsage, environment: &str) -> Value {
    let stage = if usage.stage.is_empty() {
        "model"
    } else {
        &usage.stage
    };
    let mut body = json!({
        "id": Uuid::new_v4().to_string(),
        "traceId": trace_id,
        "environment": environment,
        "name": stage,
        "startTime": isoformat(usage.started_at),
        "endTime": isoformat(usage.ended_at),
        "usageDetails": {"input": usage.input_tokens, "output": usage.output_tokens},
    });
    if !usage.model.is_empty() {
        // Omitted rather than sent empty: an unnamed model matches no price.
        body["model"] = json!(usage.model);
    }
    body
}

/// One federated tool call: name, outcome and latency, never its arguments.
fn span(trace_id: &str, usage: &ToolUsage, environment: &str) -> Value {
    json!({
        "id": Uuid::new_v4().to_string(),
        "traceId": trace_id,
        "environment": environment,
        "name": usage.name,
        "startTime": isoformat(usage.started_at),
        "endTime": isoformat(usage.ended_at),
        "level": if usage.failed { "ERROR" } else { "DEFAULT" },
        "statusMessage": usage.outcome,
        "metadata": {"outcome": usage.outcome},
    })
}

/// The feature, or the path for a record no answer service named.
fn name(run: &RunTrace) -> &str {
    if run.record.feature.is_empty() {
        return run.record.path.as_str();
    }
    &run.record.feature
}

/// What the metrics API groups by and the traces list filters by.
fn trace_tags(run: &RunTrace) -> Vec<String> {
    let language = if run.language.is_empty() {
        "unknown"
    } else {
        &run.language
    };
    let mut tags = vec![
        APP_TAG.to_owned(),
        format!("feature:{}", name(run)),
        format!("path:{}", run.record.path.as_str()),
        format!("lang:{language}"),
    ];
    tags.extend(
        requested_tools(run)
            .iter()
            .map(|tool| format!("tool:{tool}")),
    );
    tags
}

/// The federated tools the run asked to call, by qualified name and nothing else.
fn requested_tools(run: &RunTrace) -> BTreeSet<&str> {
    let requests = run.record.decisions.iter().filter(|decision| {
        decision.name() == FEDERATION_CALL && decision.outcome() == "tool_requested"
    });
    let tools = requests.map(Decision::detail);
    tools.filter(|tool| !tool.is_empty()).collect()
}

/// A reference to the evidence, never its text or any excerpt of it.
fn evidence(item: &Evidence) -> Value {
    json!({
        "window_id": item.window_id,
        "channel": item.channel.to_string(),
        "source_system": item.source_system,
        "score": rounded::<4>(item.score),
    })
}

/// Which message a citation points at, never what it quotes.
fn citation(item: &Citation) -> Value {
    json!({
        "channel": item.channel.to_string(),
        "message_id": item.message_id,
        "source_system": item.source_system,
    })
}

fn rounded<const PLACES: usize>(value: f64) -> f64 {
    format!("{value:.PLACES$}").parse().unwrap_or(value)
}

/// Every corpus message the trace draws on: its evidence and its citations.
///
/// Citations count because an answer given from records (an obligation, a decision) quotes its
/// source message without holding evidence for it. Nothing is recorded for external evidence: no
/// tombstone is coming for a Wikipedia article.
fn message_ids(run: &RunTrace) -> Vec<i64> {
    let held = run.evidence.iter().filter(|item| item.from_corpus());
    let held = held.flat_map(|item| item.message_ids.iter().copied());
    let cited = run.answer.citations.iter().filter(|c| c.is_corpus());
    let ids: BTreeSet<_> = held.chain(cited.map(|c| c.message_id)).collect();
    ids.into_iter().collect()
}

/// Deletes traces. Reports a failure rather than returning an error: a deletion is retried.
#[derive(Debug)]
pub struct LangfuseTraceDeleter {
    project: LangfuseProject,
}

impl LangfuseTraceDeleter {
    pub fn new(project: LangfuseProject) -> Self {
        Self { project }
    }

    async fn delete(&self, trace_ids: &[String]) -> Result<(), HttpError> {
        let url = self.project.url("/traces");
        let request = Request {
            method: Method::DELETE,
            ..Request::post_json(&url, &json!({"traceIds": trace_ids}))?
        };
        self.project.send(request, DEFAULT_TIMEOUT).await?;
        Ok(())
    }
}

#[async_trait]
impl TraceDeleter for LangfuseTraceDeleter {
    async fn delete_traces(&self, trace_ids: &[String]) -> bool {
        if trace_ids.is_empty() {
            return true;
        }
        let deleted = self.delete(trace_ids).await;
        if let Err(error) = &deleted {
            warn!(count = trace_ids.len(), %error, "tracing.delete_failed");
        }
        deleted.is_ok()
    }
}

/// Finds this application's traces in a project it may share.
///
/// Filtered twice: the query asks for our environment, and every row is checked for our environment
/// and one of our trace names before its id is returned, so a server that ignores a filter still
/// cannot widen a deletion to another application's traces. A row named by a feature must also carry
/// [`APP_TAG`]; only the legacy path names pass without it, and never when another application's tag
/// is on the row.
#[derive(Debug)]
pub struct LangfuseTraceFinder {
    project: LangfuseProject,
}

type Query = Vec<(&'static str, String)>;

impl LangfuseTraceFinder {
    pub fn new(project: LangfuseProject) -> Self {
        Self { project }
    }

    async fn search(
        &self,
        queries: Vec<Query>,
        keep: impl Fn(&Row) -> bool + Send + Sync,
    ) -> Option<Vec<String>> {
        let mut found = IndexSet::new();
        for query in queries {
            let rows = match self.all_pages(&query).await {
                Ok(rows) => rows,
                Err(error) => {
                    warn!(%error, "tracing.search_failed");
                    return None;
                }
            };
            let ours = rows.iter().filter(|row| keep(row));
            found.extend(ours.map(|row| text(row, "id")).filter(|id| !id.is_empty()));
        }
        Some(found.into_iter().collect())
    }

    async fn all_pages(&self, query: &Query) -> Result<Vec<Row>, HttpError> {
        let mut found = Vec::new();
        for page in 1.. {
            let request = Request::get(&self.project.url("/traces"))?
                .query(query.iter().map(|(name, value)| (*name, value)))
                .query([
                    ("environment", self.project.environment.as_str()),
                    ("fields", "core"),
                    ("limit", &SEARCH_PAGE_SIZE.to_string()),
                    ("page", &page.to_string()),
                ]);
            let answer = self.project.send(request, DEFAULT_TIMEOUT).await?;
            let (rows, total_pages) = listed(&answer.parse()?)?;
            let is_last = rows.is_empty() || page >= total_pages;
            found.extend(rows);
            if is_last {
                break;
            }
        }
        Ok(found)
    }

    fn is_ours(&self, row: &Row) -> bool {
        if text(row, "environment") != self.project.environment {
            return false;
        }
        let (name, tags) = (text(row, "name"), tags(row));
        if tags.contains(&APP_TAG) {
            return is_trace_name(&name);
        }
        let is_another_apps = tags.iter().any(|tag| tag.starts_with(APP_TAG_PREFIX));
        !is_another_apps && LEGACY_TRACE_NAMES.contains(&name.as_str())
    }

    /// Ours and older than `cutoff`; an untagged one also from before the tag, naming a Discord
    /// user.
    fn is_expired(&self, row: &Row, cutoff: DateTime<Utc>) -> bool {
        let is_before = |bound| timestamp(row).is_some_and(|moment| moment < bound);
        if !self.is_ours(row) || !is_before(cutoff) {
            return false;
        }
        let user = text(row, "userId");
        let names_discord_user = !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit());
        tags(row).contains(&APP_TAG) || (is_before(*LEGACY_UNTIL) && names_discord_user)
    }
}

#[async_trait]
impl TraceFinder for LangfuseTraceFinder {
    async fn find_traces_by_user(&self, platform_user_id: i64) -> Option<Vec<String>> {
        let query = vec![("userId", platform_user_id.to_string())];
        self.search(vec![query], |row| self.is_ours(row)).await
    }
}

#[async_trait]
impl ExpiredTraceFinder for LangfuseTraceFinder {
    async fn find_traces_before(&self, cutoff: DateTime<Utc>) -> Option<Vec<String>> {
        let tagged = vec![("toTimestamp", stamp(cutoff)), ("tags", APP_TAG.into())];
        let legacy_cutoff = stamp(cutoff.min(*LEGACY_UNTIL));
        let legacy = LEGACY_TRACE_NAMES.map(|name| {
            vec![
                ("toTimestamp", legacy_cutoff.clone()),
                ("name", name.into()),
            ]
        });
        let queries = [tagged].into_iter().chain(legacy).collect();
        self.search(queries, |row| self.is_expired(row, cutoff))
            .await
    }
}

/// The Langfuse major version this adapter is written against.
///
/// v4 answers `trace-create` ingestion with a 400 and drops the v1 reads, so a v4 deployment would
/// silently stop recording. The deployed service is pinned; this is the check that says so when the
/// pin slips.
pub const SUPPORTED_MAJOR: u32 = 3;

/// The major version Langfuse reports, or `None` if it reports none.
pub async fn langfuse_major_version(
    http: &dyn HttpClient,
    host: &str,
) -> Result<Option<u32>, HttpError> {
    let url = format!("{}/api/public/health", host.trim_end_matches('/'));
    let request = Request::get(&url)?.timeout(DEFAULT_TIMEOUT);
    let answer = tokio::time::timeout(DEFAULT_TIMEOUT, http.send(request)).await;
    let answer = answer.map_err(|_| HttpError::Timeout)??.successful()?;
    let version = text(&answer.parse()?, "version");
    let major = version.split('.').next().unwrap_or_default();
    Ok(major.parse().ok())
}

/// Logs a warning when Langfuse is not on the supported major version. Returns the one seen.
///
/// Best effort: a trace store that cannot be reached must not stop a process from starting.
pub async fn warn_unless_supported(http: &dyn HttpClient, host: &str) -> Option<u32> {
    let major = match langfuse_major_version(http, host).await {
        Ok(major) => major,
        Err(error) => {
            warn!(%error, "tracing.langfuse_health_unreadable");
            return None;
        }
    };
    if major != Some(SUPPORTED_MAJOR) {
        let supported = SUPPORTED_MAJOR;
        warn!(major, supported, "tracing.langfuse_unsupported_version");
    }
    major
}
