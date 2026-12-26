//! Usage read from Langfuse's v1 APIs, scoped to this application and environment.
//!
//! Aggregates come from `GET /api/public/metrics` (the v2 metrics API needs Langfuse v4's data
//! model), questions from `GET /api/public/traces`. Every query filters on our environment and on
//! [`APP_TAG`], and every metrics query groups by asker and day, so the application can drop the
//! people it must not show before anything is summed.
//!
//! A result that reaches [`ROW_LIMIT`] rows may be truncated, so its window is split in halves until
//! each half fits. A single day that still reaches it is unavailable: partial counts are never shown
//! as current.
//!
//! The trace list is checked again row by row, so a server that ignored a filter still cannot put
//! another application's or another person's trace in front of an admin. Of a trace only the
//! question, time, feature, tools, tokens and cost are kept; the answer, the evidence references and
//! the decision trail are dropped here.
//!
//! Any failure is [`UsageUnavailable`]. The keys never leave this process.
use std::{collections::BTreeSet, time::Duration};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use cyberfriend_core::{
    ports::usage::{
        ModelCall, QuestionPage, ToolCall, TraceCount, TracedQuestion, UsageRows, UsageSource,
        UsageUnavailable, UsageWindow,
    },
    pyjson, pytext,
};
use serde_json::{Value, json};
use tracing::warn;

use super::{
    langfuse::{APP_TAG, is_trace_name},
    project::{LangfuseProject, Row, integer, number, stamp, tags, text, timestamp, total_pages},
};
use crate::http::{HttpError, Request};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
pub const ROW_LIMIT: usize = 1000;
const PAGE_SIZE: u32 = 50;
/// A question longer than this is cut: the view is for reading, not for export.
pub const MAX_QUESTION_CHARS: usize = 2000;
const TOOL_TAG: &str = "tool:";

/// The most traces awaiting deletion a query can leave out.
///
/// Their ids go in the query itself, and more would make a request line longer than servers accept
/// (Node's default header limit is 16 KiB). Above this the store is unavailable on purpose, until
/// the deletions are confirmed, rather than failing at random.
pub const MAX_EXCLUDED_TRACES: usize = 250;

fn unavailable(reason: &str) -> UsageUnavailable {
    UsageUnavailable(reason.into())
}

/// One of the three daily aggregates.
struct Daily {
    view: &'static str,
    dimensions: &'static [&'static str],
    metrics: &'static [(&'static str, &'static str)],
    /// The kind of observation counted, for the observations view.
    observation: Option<&'static str>,
    /// The column that holds the trace id.
    trace_column: &'static str,
}

const RUNS: Daily = Daily {
    view: "traces",
    dimensions: &["userId", "name"],
    metrics: &[("count", "count")],
    observation: None,
    trace_column: "id",
};
const MODELS: Daily = Daily {
    view: "observations",
    dimensions: &["userId", "traceName", "providedModelName"],
    metrics: &[
        ("inputTokens", "sum"),
        ("outputTokens", "sum"),
        ("totalCost", "sum"),
    ],
    observation: Some("GENERATION"),
    trace_column: "traceId",
};
const TOOLS: Daily = Daily {
    view: "observations",
    dimensions: &["userId", "traceName", "name"],
    metrics: &[("count", "count")],
    observation: Some("SPAN"),
    trace_column: "traceId",
};

#[derive(Debug)]
pub struct LangfuseUsageSource {
    project: LangfuseProject,
}

impl LangfuseUsageSource {
    pub fn new(project: LangfuseProject) -> Self {
        Self { project }
    }

    /// The rows of one aggregate, from as many windows as it takes to get them all.
    async fn daily(
        &self,
        aggregate: &Daily,
        window: UsageWindow,
        excluded: &[&str],
    ) -> Result<Vec<Row>, UsageUnavailable> {
        let mut found = Vec::new();
        let mut waiting = vec![window];
        while let Some(window) = waiting.pop() {
            let rows = self
                .metrics(&self.query(aggregate, &window, excluded))
                .await?;
            if rows.len() < ROW_LIMIT {
                found.extend(rows);
                continue;
            }
            if window.days() <= 1 {
                let day = window.start.date_naive();
                warn!(%day, "usage.row_limit_reached");
                return Err(unavailable(
                    "one day of usage is more than a metrics answer holds",
                ));
            }
            let middle = window.start + TimeDelta::days(window.days() / 2);
            waiting.push(UsageWindow {
                start: middle,
                ..window
            });
            waiting.push(UsageWindow {
                end: middle,
                ..window
            });
        }
        Ok(found)
    }

    fn query(&self, aggregate: &Daily, window: &UsageWindow, excluded: &[&str]) -> Value {
        let metric = |(measure, aggregation): &(&str, &str)| json!({"measure": measure, "aggregation": aggregation});
        let dimensions = aggregate.dimensions.iter();
        let mut filters = self.scope();
        filters.extend(aggregate.observation.map(|kind| equals("type", kind)));
        filters.extend(none_of(aggregate.trace_column, excluded));
        json!({
            "view": aggregate.view,
            "dimensions": dimensions.map(|field| json!({"field": field})).collect::<Vec<_>>(),
            "metrics": aggregate.metrics.iter().map(metric).collect::<Vec<_>>(),
            "filters": filters,
            "timeDimension": {"granularity": "day"},
            "fromTimestamp": stamp(window.start),
            "toTimestamp": stamp(window.end),
            "config": {"row_limit": ROW_LIMIT},
        })
    }

    fn scope(&self) -> Vec<Value> {
        vec![
            equals("environment", &self.project.environment),
            json!({
                "column": "tags",
                "operator": "any of",
                "value": [APP_TAG],
                "type": "arrayOptions",
            }),
        ]
    }

    async fn metrics(&self, query: &Value) -> Result<Vec<Row>, UsageUnavailable> {
        let query = [("query", pyjson::dumps(query))];
        let body = self.get("/metrics", &query).await?;
        let missing = || unavailable("the metrics answer carried no data");
        let rows = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(missing)?;
        Ok(rows.iter().filter_map(Value::as_object).cloned().collect())
    }

    async fn get(
        &self,
        path: &str,
        params: &[(&'static str, String)],
    ) -> Result<Row, UsageUnavailable> {
        let body = self.fetch(path, params).await.map_err(|error| {
            warn!(path, %error, "usage.langfuse_unreadable");
            unavailable("the trace store could not be read")
        })?;
        match body {
            Value::Object(body) => Ok(body),
            _ => Err(unavailable(
                "the trace store answered with something unexpected",
            )),
        }
    }

    async fn fetch(
        &self,
        path: &str,
        params: &[(&'static str, String)],
    ) -> Result<Value, HttpError> {
        let request = Request::get(&self.project.url(path))?;
        let request = request.query(params.iter().map(|(name, value)| (*name, value)));
        self.project.send(request, DEFAULT_TIMEOUT).await?.parse()
    }

    fn is_ours(&self, row: &Row, user_id: &str) -> bool {
        text(row, "environment") == self.project.environment
            && tags(row).contains(&APP_TAG)
            && is_trace_name(&text(row, "name"))
            && text(row, "userId") == user_id
    }
}

#[async_trait]
impl UsageSource for LangfuseUsageSource {
    async fn aggregate(
        &self,
        window: &UsageWindow,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<UsageRows, UsageUnavailable> {
        let excluded = excluded(excluded_trace_ids)?;
        let (traces, models, tools) = tokio::try_join!(
            self.daily(&RUNS, *window, &excluded),
            self.daily(&MODELS, *window, &excluded),
            self.daily(&TOOLS, *window, &excluded),
        )?;
        Ok(UsageRows {
            traces: attributed(&traces, trace_count)?,
            models: attributed(&models, model_call)?,
            tools: attributed(&tools, tool_call)?,
        })
    }

    async fn count(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        excluded_trace_ids: &BTreeSet<String>,
    ) -> Result<i64, UsageUnavailable> {
        let mut filters = self.scope();
        filters.push(equals("userId", user_id));
        filters.extend(none_of("id", &excluded(excluded_trace_ids)?));
        let query = json!({
            "view": "traces",
            "dimensions": [],
            "metrics": [{"measure": "count", "aggregation": "count"}],
            "filters": filters,
            "fromTimestamp": stamp(since),
            "toTimestamp": stamp(until),
        });
        let rows = self.metrics(&query).await?;
        Ok(rows.iter().map(count_of).sum())
    }

    async fn questions(
        &self,
        user_id: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        page: i64,
    ) -> Result<QuestionPage, UsageUnavailable> {
        let params = [
            ("userId", user_id.to_owned()),
            ("environment", self.project.environment.clone()),
            ("tags", APP_TAG.into()),
            ("fields", "core,io,metrics".into()),
            ("fromTimestamp", stamp(since)),
            ("toTimestamp", stamp(until)),
            ("orderBy", "timestamp.desc".into()),
            ("limit", PAGE_SIZE.to_string()),
            ("page", page.to_string()),
        ];
        let body = self.get("/traces", &params).await?;
        let missing = || unavailable("the traces answer carried no data");
        let rows = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(missing)?;
        let rows = rows.iter().filter_map(Value::as_object);
        let ours = rows.filter(|row| self.is_ours(row, user_id));
        Ok(QuestionPage {
            questions: ours.filter_map(traced_question).collect(),
            page,
            total_pages: total_pages(&body),
        })
    }
}

fn equals(column: &str, value: &str) -> Value {
    json!({"column": column, "operator": "=", "value": value, "type": "string"})
}

fn none_of(column: &str, values: &[&str]) -> Option<Value> {
    let filter = || json!({"column": column, "operator": "none of", "value": values, "type": "stringOptions"});
    (!values.is_empty()).then(filter)
}

fn excluded(trace_ids: &BTreeSet<String>) -> Result<Vec<&str>, UsageUnavailable> {
    if trace_ids.len() > MAX_EXCLUDED_TRACES {
        warn!(count = trace_ids.len(), "usage.too_many_pending_deletions");
        return Err(unavailable(
            "too many traces are awaiting deletion to leave them out",
        ));
    }
    Ok(trace_ids.iter().map(String::as_str).collect())
}

/// The rows that name an asker. One without is not anybody's.
fn attributed<T>(
    rows: &[Row],
    read: fn(&Row) -> Result<T, UsageUnavailable>,
) -> Result<Vec<T>, UsageUnavailable> {
    let named = rows.iter();
    let named = named.filter(|row| !pytext::strip(&text(row, "userId")).is_empty());
    named.map(read).collect()
}

fn day(row: &Row) -> Result<NaiveDate, UsageUnavailable> {
    let raw = text(row, "time_dimension");
    let day = pytext::head(&raw, 10).parse();
    day.map_err(|_| unavailable("a metrics row carried no day"))
}

fn count_of(row: &Row) -> i64 {
    integer(row.get("count_count"))
}

fn trace_count(row: &Row) -> Result<TraceCount, UsageUnavailable> {
    Ok(TraceCount {
        user_id: text(row, "userId"),
        day: day(row)?,
        feature: text(row, "name"),
        count: count_of(row),
    })
}

fn model_call(row: &Row) -> Result<ModelCall, UsageUnavailable> {
    let model = text(row, "providedModelName");
    Ok(ModelCall {
        user_id: text(row, "userId"),
        day: day(row)?,
        feature: text(row, "traceName"),
        model: if model.is_empty() {
            "unknown".into()
        } else {
            model
        },
        input_tokens: integer(row.get("sum_inputTokens")),
        output_tokens: integer(row.get("sum_outputTokens")),
        cost: number(row.get("sum_totalCost")).unwrap_or_default(),
    })
}

fn tool_call(row: &Row) -> Result<ToolCall, UsageUnavailable> {
    Ok(ToolCall {
        user_id: text(row, "userId"),
        day: day(row)?,
        feature: text(row, "traceName"),
        tool: text(row, "name"),
        calls: count_of(row),
    })
}

/// The asker's words and metadata; the rest of the trace is dropped here. `None` for a row without a
/// readable time.
fn traced_question(row: &Row) -> Option<TracedQuestion> {
    let field = |of: &str, name: &str| row.get(of).and_then(|value| value.get(name));
    let question = field("input", "question").and_then(Value::as_str);
    let mut tools: Vec<_> = tags(row)
        .into_iter()
        .filter_map(|tag| Some(tag.strip_prefix(TOOL_TAG)?.to_owned()))
        .collect();
    tools.sort_unstable();
    Some(TracedQuestion {
        trace_id: text(row, "id"),
        timestamp: timestamp(row)?,
        feature: text(row, "name"),
        tools,
        question: pytext::head(question.unwrap_or_default(), MAX_QUESTION_CHARS).into(),
        input_tokens: integer(field("metadata", "prompt_tokens")),
        output_tokens: integer(field("metadata", "completion_tokens")),
        cost: number(row.get("totalCost")),
    })
}

/// The trace store when no Langfuse keys are configured: always unavailable.
///
/// The usage screen then says usage is unavailable, which is true, rather than showing zeros, which
/// would not be.
pub struct UnconfiguredUsageSource;

const UNCONFIGURED: &str = "no trace store is configured";

#[async_trait]
impl UsageSource for UnconfiguredUsageSource {
    async fn aggregate(
        &self,
        _: &UsageWindow,
        _: &BTreeSet<String>,
    ) -> Result<UsageRows, UsageUnavailable> {
        Err(unavailable(UNCONFIGURED))
    }

    async fn count(
        &self,
        _: &str,
        _: DateTime<Utc>,
        _: DateTime<Utc>,
        _: &BTreeSet<String>,
    ) -> Result<i64, UsageUnavailable> {
        Err(unavailable(UNCONFIGURED))
    }

    async fn questions(
        &self,
        _: &str,
        _: DateTime<Utc>,
        _: DateTime<Utc>,
        _: i64,
    ) -> Result<QuestionPage, UsageUnavailable> {
        Err(unavailable(UNCONFIGURED))
    }
}
