//! The usage routes: who may read what, what the answer holds, and what is recorded.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    admin::audit::ChangeKind,
    app::usage::UsageService,
    ports::usage::{
        ModelCall, TraceCount, TracedQuestion, UsageExclusions, UsageRows, ViewedPerson,
    },
    testing::{usage_directory::FakeUsageDirectory, usage_source::FakeUsageSource},
};
use serde_json::{Value, json};

use crate::{
    browser::{Answer, Browser, with_query},
    console::{Setup, TestConsole, by_key},
    signing::Rig,
};

const ANA_ID: &str = "101";
const BEA_ID: &str = "202";
const WINDOW: [(&str, &str); 2] = [("from", "2026-09-01"), ("to", "2026-09-20")];
const QUESTIONS: &str = "/api/usage/people/101/questions";
const SUMMARY: &str = "/api/usage/summary";

/// When Ana was told that questions are kept.
fn notice() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 10, 0, 0, 0).unwrap()
}

fn held() -> BTreeMap<String, Vec<TracedQuestion>> {
    let question = |id: &str, days: i64, feature: &str, text: &str| TracedQuestion {
        trace_id: id.into(),
        timestamp: notice() + TimeDelta::days(days),
        feature: feature.into(),
        tools: vec![],
        question: text.into(),
        input_tokens: 5,
        output_tokens: 1,
        cost: Some(0.001),
    };
    let price = TracedQuestion {
        tools: vec!["market:price".into()],
        input_tokens: 50,
        output_tokens: 10,
        cost: Some(0.002),
        ..question("new", 2, "market.price", "what is BTC at?")
    };
    let questions = vec![
        question("old", -2, "corpus.fixed", "asked before she was told"),
        price,
        question("gone", 3, "corpus.fixed", "withdrawn question"),
    ];
    BTreeMap::from([(ANA_ID.into(), questions)])
}

fn rows() -> UsageRows {
    let day = NaiveDate::from_ymd_opt(2026, 9, 12).unwrap();
    let count = |user: &str, feature: &str, count| TraceCount {
        user_id: user.into(),
        day,
        feature: feature.into(),
        count,
    };
    UsageRows {
        traces: vec![count(ANA_ID, "market.price", 2), count(BEA_ID, "time", 1)],
        models: vec![ModelCall {
            user_id: ANA_ID.into(),
            day,
            feature: "market.price".into(),
            model: "gpt-5.4-mini".into(),
            input_tokens: 100,
            output_tokens: 20,
            cost: 0.004,
        }],
        tools: vec![],
    }
}

fn withdrawn() -> UsageExclusions {
    UsageExclusions {
        trace_ids: BTreeSet::from(["gone".into()]),
        ..UsageExclusions::default()
    }
}

struct Rigged {
    source: Arc<FakeUsageSource>,
    console: TestConsole,
    signing: Rig,
}

impl Rigged {
    async fn new() -> Self {
        Self::with(false, withdrawn()).await
    }

    async fn with(down: bool, exclusion: UsageExclusions) -> Self {
        let source = Arc::new(FakeUsageSource {
            rows: rows(),
            questions_held: held(),
            down,
            ..FakeUsageSource::default()
        });
        let signing = Rig::new().await;
        let setup = Setup {
            sign_in: Some(signing.sign_in.clone()),
            usage: Some(service(&source, exclusion)),
            ..Setup::default()
        };
        Self {
            source,
            console: setup.build().await,
            signing,
        }
    }

    async fn browser(&self, sub: &str) -> Browser {
        let browser = Browser::new(self.console.client.app.clone());
        assert_eq!(self.signing.sign_in(&browser, sub).await, 302);
        browser
    }

    fn asked_the_store(&self) -> bool {
        !self.source.question_calls.lock().is_empty()
    }
}

fn service(source: &Arc<FakeUsageSource>, exclusion: UsageExclusions) -> UsageService {
    let mut directory = FakeUsageDirectory::excluding(exclusion);
    directory.display.insert(ANA_ID.into(), "Ana".into());
    let ana = ViewedPerson {
        person_id: 7,
        display_name: "Ana".into(),
        notice_at: Some(notice()),
    };
    directory.people.insert(ANA_ID.into(), ana);
    UsageService::new(source.clone(), Arc::new(directory), Some(90))
}

async fn get(browser: &Browser, path: &str, fields: &[(&str, &str)]) -> Answer {
    browser.get(&with_query(path, fields)).send().await
}

#[tokio::test]
async fn an_operator_signed_in_is_refused_question_text() {
    let rigged = Rigged::new().await;
    let ben = rigged.browser("ben-sub").await;
    assert_eq!(get(&ben, QUESTIONS, &WINDOW).await.status, 403);
    assert!(!rigged.asked_the_store());
    assert!(rigged.console.recorded().await.is_empty());
}

/// Without an issuer the token is admin; still not a person signed in.
#[tokio::test]
async fn a_token_is_refused_question_text_whatever_its_role() {
    for oidc_configured in [true, false] {
        let source = Arc::new(FakeUsageSource {
            questions_held: held(),
            ..FakeUsageSource::default()
        });
        let setup = Setup {
            oidc_configured,
            usage: Some(service(&source, UsageExclusions::default())),
            ..Setup::default()
        };
        let console = setup.build().await;
        let answer = console.get(&with_query(QUESTIONS, &WINDOW)).send().await;
        assert_eq!(answer.status, 403, "{oidc_configured}");
        assert!(source.question_calls.lock().is_empty());
    }
}

#[tokio::test]
async fn an_admin_reads_only_the_askers_words_after_the_notice() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    let answer = get(&ana, QUESTIONS, &WINDOW).await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    assert_eq!(answer.header("cache-control"), "no-store");
    let body = answer.json();
    // Every key of a question: no answer, evidence or metadata is among them.
    let question = json!({
        "timestamp": "2026-09-12T00:00:00+00:00",
        "feature": "market.price",
        "tools": ["market:price"],
        "question": "what is BTC at?",
        "input_tokens": 50,
        "output_tokens": 10,
        "cost": 0.002,
    });
    assert_eq!(body["questions"], json!([question]));
    assert_eq!(body["hidden_before_notice"], 1);
    let person = json!({"platform_user_id": ANA_ID, "person_id": 7, "name": "Ana"});
    assert_eq!(body["person"], person);
    for forbidden in [
        "answer",
        "evidence",
        "output",
        "metadata",
        "citations",
        "decisions",
    ] {
        assert!(
            !answer.text.contains(&format!("\"{forbidden}\"")),
            "{forbidden}"
        );
    }
}

#[tokio::test]
async fn viewing_is_recorded_against_the_viewer_and_the_viewed_person() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    let page = [WINDOW[0], WINDOW[1], ("page", "2")];
    get(&ana, QUESTIONS, &page).await;
    let entries = rigged.console.recorded().await;
    let [entry] = &entries[..] else {
        panic!("{entries:?}");
    };
    assert_eq!(entry.kind, ChangeKind::Applied);
    assert_eq!(entry.setting, "usage.questions_viewed");
    assert_eq!(entry.operator, "oidc:ana-sub");
    assert_eq!(
        entry.operator_display.as_deref(),
        Some("ana@cyberdyne.test")
    );
    let viewed = "person 7 (Ana), platform id 101, 2026-09-01..2026-09-20, page 2";
    assert_eq!(entry.after.as_deref(), Some(viewed));
    // The record names who was viewed, never what they asked.
    assert!(!format!("{entry:?}").contains("BTC"));
}

#[tokio::test]
async fn a_person_with_no_record_is_audited_and_shows_nothing() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    let path = format!("/api/usage/people/{BEA_ID}/questions");
    let body = get(&ana, &path, &WINDOW).await.json();
    assert_eq!(body["questions"], json!([]));
    let entries = rigged.console.recorded().await;
    assert_eq!(entries.len(), 1);
    let after = entries[0].after.as_deref().unwrap();
    assert!(after.starts_with("no person on record"), "{after}");
}

#[tokio::test]
async fn excluded_peoples_text_is_absent_while_the_store_still_holds_it() {
    let opted_out = UsageExclusions {
        people: BTreeSet::from([ANA_ID.into()]),
        ..UsageExclusions::default()
    };
    let erased = UsageExclusions {
        erased_before: BTreeMap::from([(ANA_ID.into(), notice() + TimeDelta::days(5))]),
        ..UsageExclusions::default()
    };
    for (case, exclusion) in [("opted out or erasing", opted_out), ("erased", erased)] {
        let rigged = Rigged::with(false, exclusion).await;
        let ana = rigged.browser("ana-sub").await;
        let questions = get(&ana, QUESTIONS, &WINDOW).await;
        let summary = get(&ana, SUMMARY, &WINDOW).await.json();
        assert_eq!(questions.json()["questions"], json!([]), "{case}");
        assert!(!questions.text.contains("BTC"), "{case}");
        assert!(
            !by_key(&summary["rows"], "key").contains_key(ANA_ID),
            "{case}"
        );
        assert!(!rigged.source.questions_held[ANA_ID].is_empty());
    }
}

#[tokio::test]
async fn the_summary_is_counts_for_an_operator() {
    let rigged = Rigged::new().await;
    let ben = rigged.browser("ben-sub").await;
    let by_person = [WINDOW[0], WINDOW[1], ("group", "person")];
    let answer = get(&ben, SUMMARY, &by_person).await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let body = answer.json();
    assert_eq!(body["label"], "traced question runs");
    assert_eq!(body["retention_days"], 90);
    assert_eq!(
        (&body["from"], &body["to"]),
        (&json!("2026-09-01"), &json!("2026-09-20"))
    );
    let rows = by_key(&body["rows"], "key");
    let ana = &rows[ANA_ID];
    assert_eq!(ana["name"], "Ana");
    assert_eq!(ana["questions"], 2);
    assert_eq!(ana["input_tokens"], 100);
    assert_eq!(ana["cost"], 0.004);
    assert_eq!(rows[BEA_ID]["name"], Value::Null);
    assert_eq!(body["totals"]["questions"], 3);
    // No text on the operator's screen.
    assert!(!answer.text.contains("question\""));
    let calls = rigged.source.aggregate_calls.lock();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, BTreeSet::from(["gone".to_owned()]));
}

#[tokio::test]
async fn a_token_reads_the_summary() {
    let rigged = Rigged::new().await;
    assert_eq!(rigged.console.get(SUMMARY).send().await.status, 200);
}

#[tokio::test]
async fn a_bad_window_or_grouping_is_refused() {
    let rigged = Rigged::new().await;
    let cases: [(&str, &[(&str, &str)]); 4] = [
        (
            "over 90 days",
            &[("from", "2026-01-01"), ("to", "2026-09-20")],
        ),
        ("reversed", &[("from", "2026-09-20"), ("to", "2026-09-01")]),
        ("malformed", &[("from", "soon")]),
        ("unknown group", &[("group", "channel")]),
    ];
    for (case, fields) in cases {
        let answer = rigged
            .console
            .get(&with_query(SUMMARY, fields))
            .send()
            .await;
        assert_eq!(answer.status, 400, "{case}");
    }
    assert!(rigged.source.aggregate_calls.lock().is_empty());
}

#[tokio::test]
async fn a_store_that_is_down_is_a_503() {
    let rigged = Rigged::with(true, withdrawn()).await;
    let ana = rigged.browser("ana-sub").await;
    let unavailable = (503, json!({"error": "usage unavailable"}));
    assert_eq!(get(&ana, SUMMARY, &WINDOW).await.both(), unavailable);
    let questions = get(&ana, QUESTIONS, &WINDOW).await;
    assert_eq!(questions.both(), unavailable);
    assert_eq!(questions.header("cache-control"), "no-store");
}

#[tokio::test]
async fn a_non_numeric_person_is_refused() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    assert_eq!(
        get(&ana, "/api/usage/people/ana/questions", &[])
            .await
            .status,
        400
    );
}

#[tokio::test]
async fn a_non_ascii_or_oversized_id_is_a_400_not_a_500() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    for id in ["%C2%B2", "%D9%A3", &"1".repeat(25)] {
        let path = format!("/api/usage/people/{id}/questions");
        assert_eq!(get(&ana, &path, &[]).await.status, 400, "{id}");
    }
    assert!(!rigged.asked_the_store());
}

#[tokio::test]
async fn a_bad_page_is_a_400_not_a_500() {
    let rigged = Rigged::new().await;
    let ana = rigged.browser("ana-sub").await;
    for page in [&*"9".repeat(5000), "1001", "0", "x"] {
        let fields = [WINDOW[0], WINDOW[1], ("page", page)];
        let answer = get(&ana, QUESTIONS, &fields).await;
        assert_eq!(answer.status, 400, "{page:.10}");
    }
    assert!(!rigged.asked_the_store());
}
