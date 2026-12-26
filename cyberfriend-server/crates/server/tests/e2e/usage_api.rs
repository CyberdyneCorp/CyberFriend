//! The usage API, built by the entrypoint of the admin process, over a real database and a Langfuse.
//!
//! This Langfuse still holds the traces of somebody who opted out, of somebody erased, and one whose
//! deletion is pending, as Langfuse does until its deletion runs. None of them may be counted or shown.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, NaiveTime, SecondsFormat, TimeDelta, Utc};
use cyberfriend_adapters::{
    http::{HttpClient, HttpError, Request, Response},
    tracing::langfuse::APP_TAG,
};
use cyberfriend_core::testing::Shared;
use serde_json::{Map, Value, json};

use crate::{browser::Browser, database::TestDatabase, harness::console::Console};

const LANGFUSE: &str = "langfuse.e2e.test";
const ANA: i64 = 1001;
const OLLY: i64 = 1002;
const ERIN: i64 = 1003;
const VIEWED: &str = "SELECT count(*) FROM config_audit WHERE setting = 'usage.questions_viewed'";

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn moment(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

/// When Ana was told that questions are recorded.
fn notice() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap())
        .and_utc()
        - TimeDelta::days(5)
}

fn trace(id: &str, user: i64, days_after_notice: i64, question: &str) -> Value {
    json!({
        "id": id,
        "name": "corpus.fixed",
        "timestamp": stamp(notice() + TimeDelta::days(days_after_notice)),
        "environment": "production",
        "tags": [APP_TAG, "feature:corpus.fixed"],
        "userId": user.to_string(),
        "input": {"question": question},
        "output": {"answer": "an answer that must never be shown"},
        "metadata": {"prompt_tokens": 10, "completion_tokens": 2, "evidence": []},
        "totalCost": 0.001,
    })
}

/// A generation as the view of observations has it, with an environment of its own.
fn generation(trace: &Value, tokens: u64) -> Value {
    json!({
        "traceId": trace["id"],
        "userId": trace["userId"],
        "traceName": trace["name"],
        "name": "synthesis",
        "type": "GENERATION",
        "providedModelName": "gpt-5.4-mini",
        "environment": trace["environment"],
        "tags": trace["tags"],
        "timestamp": trace["timestamp"],
        "inputTokens": tokens,
        "outputTokens": tokens / 10,
        "totalCost": tokens as f64 / 100_000.0,
    })
}

/// The reads of Langfuse over what it holds, honouring the filters a query sends.
///
/// The view of observations filters on the environment of the observation itself, as Langfuse's does:
/// one stored without it is "default" and never matches.
struct Langfuse {
    held: Vec<Value>,
    observations: Vec<Value>,
    /// Out of reach: every read answers 502.
    down: Shared<bool>,
}

impl Langfuse {
    fn new() -> Arc<Self> {
        let mut staging = trace("staging", ANA, 1, "staging");
        staging["environment"] = json!("staging");
        let held = vec![
            trace("ana-before", ANA, -1, "before the notice"),
            trace("ana-after", ANA, 1, "what did I miss?"),
            trace("ana-pending", ANA, 2, "a withdrawn question"),
            trace("olly", OLLY, 1, "olly opted out"),
            trace("erin", ERIN, -2, "erin erased this"),
            staging,
        ];
        let tokens = [200, 1000, 30_000, 40_000, 50_000, 60_000];
        let mut observations: Vec<Value> = held
            .iter()
            .zip(tokens)
            .map(|(trace, tokens)| generation(trace, tokens))
            .collect();
        // What the tracer sent before it named an environment on observations.
        let mut unnamed = generation(&held[1], 70_000);
        unnamed["environment"] = json!("default");
        observations.push(unnamed);
        Arc::new(Self {
            held,
            observations,
            down: Shared::new(false),
        })
    }

    fn answer(&self, request: &Request) -> Response {
        if self.down.get() {
            return Response::new(502, "bad gateway");
        }
        if request.url.path() == "/api/public/metrics" {
            let query: Value = serde_json::from_str(&request.param("query").unwrap()).unwrap();
            return Response::json(200, &json!({"data": self.metrics(&query)}));
        }
        let asked = |name: &str| request.param(name).unwrap();
        let between =
            json!({"fromTimestamp": asked("fromTimestamp"), "toTimestamp": asked("toTimestamp")});
        let (user, environment) = (asked("userId"), asked("environment"));
        let rows = self.held.iter().filter(|trace| {
            trace["userId"] == user
                && trace["environment"] == environment
                && within(trace, &between)
        });
        let rows: Vec<&Value> = rows.collect();
        Response::json(
            200,
            &json!({"data": rows, "meta": {"page": 1, "totalPages": 1}}),
        )
    }

    fn metrics(&self, query: &Value) -> Vec<Value> {
        let held = if query["view"] == "traces" {
            &self.held
        } else {
            &self.observations
        };
        let filters = query["filters"].as_array().unwrap();
        let rows = held
            .iter()
            .filter(|row| within(row, query) && filters.iter().all(|filter| passes(row, filter)));
        let fields = query["dimensions"].as_array().unwrap().iter();
        let fields: Vec<&str> = fields.map(|by| by["field"].as_str().unwrap()).collect();
        if fields.is_empty() {
            return vec![json!({"count_count": rows.count()})];
        }
        let mut groups: BTreeMap<Vec<String>, Vec<&Value>> = BTreeMap::new();
        for row in rows {
            let mut key: Vec<String> = fields
                .iter()
                .map(|field| row[field].as_str().unwrap().to_owned())
                .collect();
            key.push(row["timestamp"].as_str().unwrap()[..10].to_owned());
            groups.entry(key).or_default().push(row);
        }
        let measures = query["metrics"].as_array().unwrap();
        groups
            .iter()
            .map(|(key, rows)| group(&fields, key, measures, rows))
            .collect()
    }
}

/// One row of an answer: the dimensions, the day, and each measure over the rows of the group.
fn group(fields: &[&str], key: &[String], measures: &[Value], rows: &[&Value]) -> Value {
    let named = fields
        .iter()
        .zip(key)
        .map(|(field, value)| ((*field).to_owned(), json!(value)));
    let mut row: Map<String, Value> = named.collect();
    row.insert("time_dimension".to_owned(), json!(key.last()));
    for measure in measures {
        let (how, what) = (
            measure["aggregation"].as_str().unwrap(),
            measure["measure"].as_str().unwrap(),
        );
        let value = match how {
            "count" => json!(rows.len()),
            _ => json!(
                rows.iter()
                    .map(|row| row[what].as_f64().unwrap())
                    .sum::<f64>()
            ),
        };
        row.insert(format!("{how}_{what}"), value);
    }
    row.into()
}

fn within(row: &Value, asked: &Value) -> bool {
    let at = moment(&row["timestamp"]);
    moment(&asked["fromTimestamp"]) <= at && at < moment(&asked["toTimestamp"])
}

fn passes(row: &Value, filter: &Value) -> bool {
    let value = &row[filter["column"].as_str().unwrap()];
    let wanted = &filter["value"];
    let among = |value: &Value| wanted.as_array().unwrap().contains(value);
    match filter["operator"].as_str().unwrap() {
        "=" => value == wanted,
        "any of" => match value {
            Value::Array(values) => values.iter().any(among),
            value => among(value),
        },
        "none of" => !among(value),
        other => panic!("no such operator here: {other}"),
    }
}

#[async_trait]
impl HttpClient for Langfuse {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        assert_eq!(request.host(), LANGFUSE);
        Ok(self.answer(&request))
    }
}

async fn person(database: &TestDatabase, id: i64, name: &str) -> i64 {
    let mut transaction = database.begin().await.unwrap();
    let person = sqlx::query_scalar("INSERT INTO person (display_name) VALUES ($1) RETURNING id");
    let person: i64 = person
        .bind(name)
        .fetch_one(&mut *transaction)
        .await
        .unwrap();
    let known = sqlx::query(
        "INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
         VALUES ('discord', $1, $2)",
    );
    known
        .bind(id)
        .bind(person)
        .execute(&mut *transaction)
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    person
}

async fn seed(database: &TestDatabase) {
    let ana = person(database, ANA, "Ana").await;
    let olly = person(database, OLLY, "Olly").await;
    let erin = person(database, ERIN, "").await;
    for (change, person) in [
        (
            "UPDATE person SET tracing_notice_at = $2 WHERE id = $1",
            ana,
        ),
        ("UPDATE person SET erased_before = $2 WHERE id = $1", erin),
    ] {
        let change = sqlx::query(change).bind(person).bind(notice());
        change.execute(&**database).await.unwrap();
    }
    let out = sqlx::query("INSERT INTO person_opt_out (person_id) VALUES ($1)").bind(olly);
    out.execute(&**database).await.unwrap();
    let pending = sqlx::query(
        "INSERT INTO trace_export (trace_id, created_at, deletion_requested_at) \
         VALUES ('ana-pending', $1, now())",
    );
    pending
        .bind(notice() + TimeDelta::days(2))
        .execute(&**database)
        .await
        .unwrap();
}

struct Usage {
    langfuse: Arc<Langfuse>,
    console: Console,
    database: TestDatabase,
}

impl Usage {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        seed(&database).await;
        let langfuse = Langfuse::new();
        let traced = [
            ("LANGFUSE_HOST", "https://langfuse.e2e.test"),
            ("LANGFUSE_PUBLIC_KEY", "pk-e2e"),
            ("LANGFUSE_SECRET_KEY", "sk-e2e"),
            ("TRACE_RETENTION_DAYS", "45"),
        ];
        let console =
            Console::start(&database, "https://admin.test", &traced, langfuse.clone()).await;
        console.issuer.add(
            "ana-sub",
            "ana@cyberdyne.test",
            Some(&["cyberfriend:admin"]),
        );
        console.issuer.add(
            "ben-sub",
            "ben@cyberdyne.test",
            Some(&["cyberfriend:operator"]),
        );
        Self {
            langfuse,
            console,
            database,
        }
    }

    async fn signed_in(&self, sub: &str) -> Browser {
        let browser = self.console.browser();
        self.console.sign_in(&browser, "/auth/login", sub).await;
        browser
    }
}

fn questions_of(person: i64) -> String {
    format!("/api/usage/people/{person}/questions")
}

#[tokio::test]
async fn counts_leave_out_opted_out_erased_pending_and_foreign_traces() {
    let usage = Usage::new().await;
    let ben = usage.signed_in("ben-sub").await;

    let summary = ben.get("/api/usage/summary?group=person").send().await;
    let refused = ben.get(&questions_of(ANA)).send().await;

    assert_eq!(summary.status, 200, "{}", summary.text);
    let body = summary.json();
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0]["key"], ANA.to_string());
    assert_eq!(
        (&rows[0]["name"], &rows[0]["questions"]),
        (&json!("Ana"), &json!(2))
    );
    // Of Ana's two generations in production only: not the one pending, nor those of somebody opted
    // out, erased or in staging, nor the one stored as "default".
    let totals = &body["totals"];
    assert_eq!(
        (&totals["input_tokens"], &totals["output_tokens"]),
        (&json!(1200), &json!(120))
    );
    assert_eq!(totals["cost"], 0.012);
    // The period shown is that of the deployment, not of the console.
    assert_eq!(
        (&body["label"], &body["retention_days"]),
        (&json!("traced question runs"), &json!(45))
    );
    assert_eq!(refused.status, 403);
}

#[tokio::test]
async fn an_admin_reads_only_questions_after_the_notice_and_it_is_recorded() {
    let usage = Usage::new().await;
    let ana = usage.signed_in("ana-sub").await;

    let answer = ana.get(&questions_of(ANA)).send().await;
    let erased = ana.get(&questions_of(ERIN)).send().await;

    assert_eq!(answer.status, 200, "{}", answer.text);
    assert_eq!(answer.header("cache-control"), "no-store");
    let body = answer.json();
    let questions = body["questions"].as_array().unwrap();
    let asked: Vec<&Value> = questions.iter().map(|one| &one["question"]).collect();
    assert_eq!(asked, ["what did I miss?"]);
    assert_eq!(body["hidden_before_notice"], 1);
    assert!(!answer.text.contains("never be shown"));
    assert_eq!(erased.json()["questions"], json!([]));
    assert!(!erased.text.contains("erin erased"));
    let viewed = sqlx::query_as(
        "SELECT operator, operator_display, after_value FROM config_audit \
         WHERE setting = 'usage.questions_viewed' ORDER BY id",
    );
    let viewed: Vec<(String, String, String)> = viewed.fetch_all(&*usage.database).await.unwrap();
    assert_eq!(viewed.len(), 2);
    for (operator, display, _) in &viewed {
        assert_eq!(
            (&**operator, &**display),
            ("oidc:ana-sub", "ana@cyberdyne.test")
        );
    }
    assert!(
        viewed[0].2.contains(&format!("(Ana), platform id {ANA}")),
        "{}",
        viewed[0].2
    );
}

#[tokio::test]
async fn langfuse_down_is_usage_unavailable_and_the_attempt_is_still_recorded() {
    let usage = Usage::new().await;
    usage.langfuse.down.set(true);
    let ben = usage.signed_in("ben-sub").await;
    let ana = usage.signed_in("ana-sub").await;

    let summary = ben.get("/api/usage/summary").send().await;
    let questions = ana.get(&questions_of(ANA)).send().await;

    let unavailable = (503, json!({"error": "usage unavailable"}));
    assert_eq!(summary.both(), unavailable);
    assert_eq!(questions.both(), unavailable);
    assert_eq!(questions.header("cache-control"), "no-store");
    assert_eq!(usage.database.value::<i64>(VIEWED).await, 1);
}
