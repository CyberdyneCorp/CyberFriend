//! The Langfuse usage reader: scoped queries, trimmed questions, unavailable when down.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use cyberfriend_adapters::{
    http::{HttpClient, HttpError, Request, Response},
    tracing::{
        langfuse::APP_TAG,
        langfuse_usage::{
            LangfuseUsageSource, MAX_EXCLUDED_TRACES, MAX_QUESTION_CHARS, ROW_LIMIT,
            UnconfiguredUsageSource,
        },
    },
};
use cyberfriend_core::{
    app::usage::window_of,
    ports::usage::{ModelCall, QuestionPage, ToolCall, TraceCount, UsageSource, UsageWindow},
    testing::Shared,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::support::{FakeServer, page, project};

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, day).unwrap()
}

fn window() -> UsageWindow {
    window_of(Some("2026-09-01"), Some("2026-09-04"), day(26)).unwrap()
}

fn midnight(day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, day, 0, 0, 0).unwrap()
}

fn since() -> DateTime<Utc> {
    midnight(1)
}

fn until() -> DateTime<Utc> {
    midnight(5)
}

/// Answers `/metrics` per view, and `/traces` with `traces`.
struct FakeMetrics {
    requests: Shared<Vec<Request>>,
    by_view: BTreeMap<&'static str, Vec<Value>>,
    traces: Vec<Value>,
    status: u16,
    /// Window lengths in days whose result reaches the row limit.
    full_days: Vec<i64>,
}

impl Default for FakeMetrics {
    fn default() -> Self {
        Self {
            requests: Shared::default(),
            by_view: BTreeMap::new(),
            traces: Vec::new(),
            status: 200,
            full_days: Vec::new(),
        }
    }
}

impl FakeMetrics {
    fn filled_at(full_days: impl Into<Vec<i64>>) -> Arc<Self> {
        Arc::new(Self {
            full_days: full_days.into(),
            ..Self::default()
        })
    }

    fn listing(trace: Value) -> Arc<Self> {
        Arc::new(Self {
            traces: vec![trace],
            ..Self::default()
        })
    }

    fn queries(&self) -> Vec<Value> {
        let requests = self.requests.lock();
        let queries = requests.iter().filter_map(|request| request.param("query"));
        queries.map(|q| serde_json::from_str(&q).unwrap()).collect()
    }

    fn rows(&self, query: &Value) -> Vec<Value> {
        let at = |bound: &str| -> DateTime<Utc> { query[bound].as_str().unwrap().parse().unwrap() };
        let days = (at("toTimestamp") - at("fromTimestamp")).num_days();
        if self.full_days.contains(&days) {
            let row = json!({"userId": "1", "time_dimension": "2026-09-01", "count_count": 1});
            return vec![row; ROW_LIMIT];
        }
        let filters = query["filters"].as_array().unwrap();
        let kind = filters.iter().find(|filter| filter["column"] == "type");
        let kind = kind.map_or(&query["view"], |filter| &filter["value"]);
        let rows = self.by_view.get(kind.as_str().unwrap());
        rows.cloned().unwrap_or_default()
    }
}

#[async_trait]
impl HttpClient for FakeMetrics {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        self.requests.lock().push(request.clone());
        if self.status != 200 {
            return Ok(Response::json(self.status, &json!({"message": "down"})));
        }
        let Some(query) = request.param("query") else {
            return Ok(Response::json(200, &page(&self.traces, 3)));
        };
        let query = serde_json::from_str(&query).unwrap();
        Ok(Response::json(200, &json!({"data": self.rows(&query)})))
    }
}

fn source(fake: &Arc<FakeMetrics>) -> LangfuseUsageSource {
    LangfuseUsageSource::new(project(fake.clone()).with_environment("production"))
}

fn ids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|&id| id.into()).collect()
}

/// The names of a query's dimensions.
fn dimensions(query: &Value) -> Vec<&str> {
    let dimensions = query["dimensions"].as_array().unwrap();
    dimensions
        .iter()
        .map(|d| d["field"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn every_query_is_scoped_grouped_by_asker_and_day_and_leaves_out_pending() {
    let fake = Arc::new(FakeMetrics::default());
    source(&fake)
        .aggregate(&window(), &ids(&["t-2", "t-1"]))
        .await
        .unwrap();

    let queries = fake.queries();
    assert_eq!(queries.len(), 3);
    let environment = json!({
        "column": "environment", "operator": "=", "value": "production", "type": "string",
    });
    let tagged = json!({
        "column": "tags", "operator": "any of", "value": [APP_TAG], "type": "arrayOptions",
    });
    for query in &queries {
        let filters = query["filters"].as_array().unwrap();
        assert!(filters.contains(&environment) && filters.contains(&tagged));
        let excluded = filters.iter().filter(|f| f["operator"] == "none of");
        let excluded: Vec<_> = excluded.map(|filter| &filter["value"]).collect();
        assert_eq!(excluded, [&json!(["t-1", "t-2"])]);
        assert_eq!(query["timeDimension"], json!({"granularity": "day"}));
        assert_eq!(query["config"]["row_limit"], ROW_LIMIT);
        assert_eq!(query["fromTimestamp"], "2026-09-01T00:00:00Z");
        assert_eq!(query["toTimestamp"], "2026-09-05T00:00:00Z");
    }
    let mut views: Vec<_> = queries
        .iter()
        .map(|query| (query["view"].as_str().unwrap(), dimensions(query)))
        .collect();
    views.sort();
    let expected = [
        ("observations", vec!["userId", "traceName", "name"]),
        (
            "observations",
            vec!["userId", "traceName", "providedModelName"],
        ),
        ("traces", vec!["userId", "name"]),
    ];
    assert_eq!(views, expected);
    for request in fake.requests.get() {
        let credentials = request.headers["authorization"].to_str().unwrap();
        assert!(credentials.starts_with("Basic "));
    }
}

#[tokio::test]
async fn metrics_rows_become_usage_rows() {
    let runs = vec![
        json!({
            "userId": "42", "name": "market.price", "count_count": "3",
            "time_dimension": "2026-09-02T00:00:00.000Z",
        }),
        // The row without an asker is not anybody's.
        json!({
            "userId": null, "name": "market.price", "count_count": "9",
            "time_dimension": "2026-09-02",
        }),
    ];
    let models = vec![json!({
        "userId": "42", "traceName": "market.price", "providedModelName": "gpt-5.4-mini",
        "time_dimension": "2026-09-02", "sum_inputTokens": 1200, "sum_outputTokens": "80",
        "sum_totalCost": "0.0021",
    })];
    let tools = vec![json!({
        "userId": "42", "traceName": "market.price", "name": "market:price",
        "time_dimension": "2026-09-02", "count_count": 2,
    })];
    let by_view = [("traces", runs), ("GENERATION", models), ("SPAN", tools)];
    let fake = Arc::new(FakeMetrics {
        by_view: by_view.into(),
        ..FakeMetrics::default()
    });
    let rows = source(&fake).aggregate(&window(), &ids(&[])).await.unwrap();

    let (user_id, feature) = (|| "42".to_owned(), || "market.price".to_owned());
    let run = TraceCount {
        user_id: user_id(),
        day: day(2),
        feature: feature(),
        count: 3,
    };
    let model = ModelCall {
        user_id: user_id(),
        day: day(2),
        feature: feature(),
        model: "gpt-5.4-mini".into(),
        input_tokens: 1200,
        output_tokens: 80,
        cost: 0.0021,
    };
    let tool = ToolCall {
        user_id: user_id(),
        day: day(2),
        feature: feature(),
        tool: "market:price".into(),
        calls: 2,
    };
    assert_eq!(rows.traces, [run]);
    assert_eq!(rows.models, [model]);
    assert_eq!(rows.tools, [tool]);
}

#[tokio::test]
async fn a_result_at_the_row_limit_is_split_until_it_fits() {
    let fake = FakeMetrics::filled_at([4]);
    source(&fake).aggregate(&window(), &ids(&[])).await.unwrap();
    let day = |query: &Value, bound: &str| query[bound].as_str().unwrap()[..10].to_owned();
    let queries = fake.queries();
    let spans = queries
        .iter()
        .map(|query| (day(query, "fromTimestamp"), day(query, "toTimestamp")));
    let expected = [
        ("2026-09-01", "2026-09-03"),
        ("2026-09-01", "2026-09-05"),
        ("2026-09-03", "2026-09-05"),
    ];
    let expected = expected.map(|(start, end)| (start.to_owned(), end.to_owned()));
    assert_eq!(spans.collect::<BTreeSet<_>>(), expected.into());
}

/// Regression: a one-day slice at the limit came back truncated, and the summary showed partial
/// counts as current.
#[tokio::test]
async fn a_single_day_still_at_the_row_limit_is_unavailable_not_partial() {
    let fake = FakeMetrics::filled_at([4, 2, 1]);
    let rows = source(&fake).aggregate(&window(), &ids(&[])).await;
    assert!(rows.is_err());
}

fn pending(count: usize) -> BTreeSet<String> {
    (0..count).map(|_| Uuid::new_v4().to_string()).collect()
}

#[tokio::test]
async fn the_most_pending_deletions_still_fit_a_request_line() {
    let fake = Arc::new(FakeMetrics::default());
    let (source, pending) = (source(&fake), pending(MAX_EXCLUDED_TRACES));
    source.aggregate(&window(), &pending).await.unwrap();
    let count = source.count("42", since(), until(), &pending).await;
    count.unwrap();

    let requests = fake.requests.get();
    assert_eq!(requests.len(), 4);
    // Node's default limit for the request line plus headers is 16 KiB.
    let longest = requests.iter().map(|r| r.url.as_str().len()).max().unwrap();
    assert!(longest < 14 * 1024, "{longest}");
    for query in fake.queries() {
        let filters = query["filters"].as_array().unwrap();
        let excluded = filters.iter().find(|f| f["operator"] == "none of").unwrap();
        assert_eq!(excluded["value"], json!(pending));
    }
}

/// Regression: every id went into the GET query unbounded, and a few hundred made the request line
/// longer than the server accepts. Now it is deliberate, and nothing is sent.
#[tokio::test]
async fn more_pending_deletions_than_a_request_holds_is_unavailable() {
    let fake = Arc::new(FakeMetrics::default());
    let (source, pending) = (source(&fake), pending(MAX_EXCLUDED_TRACES + 1));
    assert!(source.aggregate(&window(), &pending).await.is_err());
    let count = source.count("42", since(), until(), &pending).await;
    assert!(count.is_err());
    assert!(fake.requests.lock().is_empty());
}

#[tokio::test]
async fn a_failing_store_is_unavailable() {
    for status in [500, 404, 401] {
        let fake = Arc::new(FakeMetrics {
            status,
            ..FakeMetrics::default()
        });
        let source = source(&fake);
        let rows = source.aggregate(&window(), &ids(&[])).await;
        assert!(rows.is_err(), "{status}");
        let page = source.questions("42", since(), until(), 1).await;
        assert!(page.is_err(), "{status}");
    }
}

#[tokio::test]
async fn an_unreachable_store_is_unavailable() {
    let refused = HttpError::Connection("refused".into());
    let source = LangfuseUsageSource::new(project(FakeServer::trying([Err(refused)])));
    let count = source.count("42", since(), until(), &ids(&[])).await;
    assert!(count.is_err());
}

#[tokio::test]
async fn no_keys_means_unavailable() {
    let rows = UnconfiguredUsageSource
        .aggregate(&window(), &ids(&[]))
        .await;
    assert!(rows.is_err());
}

#[tokio::test]
async fn the_count_is_one_askers_runs_in_the_range() {
    let fake = Arc::new(FakeMetrics {
        by_view: [("traces", vec![json!({"count_count": "5"})])].into(),
        ..FakeMetrics::default()
    });
    let (source, pending) = (source(&fake), ids(&["t-1"]));
    let count = source.count("42", since(), until(), &pending).await;
    assert_eq!(count.unwrap(), 5);
    let queries = fake.queries();
    assert_eq!(queries.len(), 1);
    let theirs = json!({"column": "userId", "operator": "=", "value": "42", "type": "string"});
    assert!(queries[0]["filters"].as_array().unwrap().contains(&theirs));
    assert_eq!(queries[0].get("timeDimension"), None);
}

// --- one asker's questions -------------------------------------------------

fn trace() -> Value {
    json!({
        "id": "t-1",
        "name": "corpus.fixed",
        "timestamp": "2026-09-02T10:00:00.000Z",
        "environment": "production",
        "tags": [APP_TAG, "feature:corpus.fixed", "tool:issues:search", "lang:en"],
        "userId": "42",
        "input": {"question": "when is the coffee maker fixed?"},
        "output": {"answer": "Friday, says Bea in #ops"},
        "metadata": {
            "prompt_tokens": 900,
            "completion_tokens": 60,
            "evidence": [{"window_id": 3, "channel": "9"}],
            "decisions": [{"name": "route"}],
        },
        "totalCost": 0.0012,
    })
}

async fn questions(fake: &Arc<FakeMetrics>, page: i64) -> QuestionPage {
    let page = source(fake).questions("42", since(), until(), page).await;
    page.unwrap()
}

#[tokio::test]
async fn questions_keep_the_askers_words_and_metadata_only() {
    let mut long = trace();
    long["input"]["question"] = json!("x".repeat(MAX_QUESTION_CHARS + 50));
    let fake = FakeMetrics::listing(long);
    let page = questions(&fake, 2).await;

    assert_eq!(page.questions.len(), 1);
    let question = &page.questions[0];
    assert_eq!(question.question, "x".repeat(MAX_QUESTION_CHARS));
    assert_eq!(question.feature, "corpus.fixed");
    assert_eq!(question.tools, ["issues:search"]);
    assert_eq!((question.input_tokens, question.output_tokens), (900, 60));
    assert_eq!(question.cost, Some(0.0012));
    let asked = Utc.with_ymd_and_hms(2026, 9, 2, 10, 0, 0).unwrap();
    assert_eq!(question.timestamp, asked);
    assert_eq!((page.page, page.total_pages), (2, 3));
    let request = fake.requests.get().remove(0);
    for (name, value) in [
        ("userId", "42"),
        ("environment", "production"),
        ("tags", APP_TAG),
        ("limit", "50"),
        ("fromTimestamp", "2026-09-01T00:00:00Z"),
    ] {
        assert_eq!(request.param(name).as_deref(), Some(value), "{name}");
    }
    // The answer, the evidence and the decision trail are dropped here.
    let kept = format!("{page:?}");
    assert!(!kept.contains("Friday") && !kept.contains("window_id"));
}

#[tokio::test]
async fn a_row_the_server_should_have_filtered_is_dropped() {
    assert_eq!(
        questions(&FakeMetrics::listing(trace()), 1)
            .await
            .questions
            .len(),
        1
    );
    for (field, value) in [
        ("environment", json!("staging")),
        ("tags", json!(["app:other", "feature:corpus.fixed"])),
        ("tags", json!([])),
        ("name", json!("some-other-trace")),
        ("userId", json!("43")),
        ("timestamp", json!("not a time")),
    ] {
        let mut foreign = trace();
        foreign[field] = value.clone();
        let page = questions(&FakeMetrics::listing(foreign), 1).await;
        assert!(page.questions.is_empty(), "{field}: {value}");
    }
}
