//! The usage view's rules: exclusion every request, a short cache, text after the notice.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    app::usage::{
        Grouping, MAX_WINDOW_DAYS, QuestionsView, TOTALS_LABEL, UsageLine, UsageService,
        UsageSummary, page_of, platform_id, window_of,
    },
    ports::usage::{
        ModelCall, ToolCall, TraceCount, TracedQuestion, UsageExclusions, UsageRows,
        UsageUnavailable, UsageWindow, ViewedPerson, VoiceUsage,
    },
    testing::{usage_directory::FakeUsageDirectory, usage_source::FakeUsageSource},
};

const ANA: &str = "101";
const BEA: &str = "202";
const FIXED: &str = "corpus.fixed";
const PRICE: &str = "market.price";
const MINI: &str = "gpt-5.4-mini";

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, day).unwrap()
}

fn today() -> NaiveDate {
    day(26)
}

fn window() -> UsageWindow {
    window_of(Some("2026-09-01"), Some("2026-09-26"), today()).unwrap()
}

fn rows() -> UsageRows {
    let trace = |user: &str, on, feature: &str, count| TraceCount {
        user_id: user.into(),
        day: day(on),
        feature: feature.into(),
        count,
    };
    let model = |user: &str, on, feature: &str, model: &str, tokens, cost| ModelCall {
        user_id: user.into(),
        day: day(on),
        feature: feature.into(),
        model: model.into(),
        input_tokens: tokens,
        output_tokens: tokens / 10,
        cost,
    };
    let tool = |user: &str, feature: &str, tool: &str, calls| ToolCall {
        user_id: user.into(),
        day: day(20),
        feature: feature.into(),
        tool: tool.into(),
        calls,
    };
    UsageRows {
        traces: vec![
            trace(ANA, 10, FIXED, 3),
            trace(ANA, 20, PRICE, 1),
            trace(BEA, 10, FIXED, 2),
            trace(BEA, 20, FIXED, 4),
        ],
        models: vec![
            model(ANA, 10, FIXED, MINI, 300, 0.03),
            model(ANA, 20, PRICE, MINI, 100, 0.01),
            model(BEA, 10, FIXED, MINI, 200, 0.02),
            model(BEA, 20, FIXED, "chat-v1", 400, 0.0),
        ],
        tools: vec![
            tool(ANA, PRICE, "market:price", 1),
            tool(BEA, FIXED, "issues:search", 2),
        ],
    }
}

struct Usage {
    source: Arc<FakeUsageSource>,
    directory: Arc<FakeUsageDirectory>,
    service: UsageService,
}

impl Usage {
    fn new(source: FakeUsageSource, directory: FakeUsageDirectory) -> Self {
        let (source, directory) = (Arc::new(source), Arc::new(directory));
        Self {
            service: UsageService::new(source.clone(), directory.clone(), Some(90)),
            source,
            directory,
        }
    }

    fn of_rows(directory: FakeUsageDirectory) -> Self {
        let source = FakeUsageSource {
            rows: rows(),
            ..FakeUsageSource::default()
        };
        Self::new(source, directory)
    }

    async fn summary(&self, by: Grouping) -> UsageSummary {
        self.service.summary(&window(), by).await.unwrap()
    }

    /// Ana's questions.
    async fn questions(&self, person: Option<ViewedPerson>) -> QuestionsView {
        let window = window();
        let view = self.service.questions(ANA, person, &window, 1);
        view.await.unwrap()
    }
}

fn line<'a>(summary: &'a UsageSummary, key: &str) -> &'a UsageLine {
    let found = summary.lines.iter().find(|line| line.key == key);
    found.unwrap_or_else(|| panic!("no line for {key}"))
}

fn keys(summary: &UsageSummary) -> Vec<&str> {
    summary.lines.iter().map(|line| line.key.as_str()).collect()
}

fn set(texts: &[&str]) -> BTreeSet<String> {
    texts.iter().map(|text| (*text).into()).collect()
}

fn voice(by_user: &[(&str, i64)], anonymous: i64) -> VoiceUsage {
    let by_user = by_user.iter();
    VoiceUsage {
        by_user: by_user.map(|(user, s)| ((*user).into(), *s)).collect(),
        anonymous,
    }
}

// --- the window -------------------------------------------------------------

#[test]
fn the_default_window_is_the_last_thirty_days_in_whole_days() {
    let window = window_of(None, None, today()).unwrap();
    let midnight = |month, day| Utc.with_ymd_and_hms(2026, month, day, 0, 0, 0).unwrap();
    assert_eq!(window.start, midnight(8, 28));
    assert_eq!(window.end, midnight(9, 27));
    assert_eq!(window.days(), 30);
}

#[test]
fn ninety_days_is_allowed_and_ninety_one_is_refused() {
    let until_today = |start| window_of(Some(start), Some("2026-09-26"), today());
    assert_eq!(until_today("2026-06-29").unwrap().days(), MAX_WINDOW_DAYS);
    let refused = until_today("2026-06-28").unwrap_err().to_string();
    assert!(refused.contains("at most 90 days"), "{refused}");
}

#[test]
fn a_reversed_or_malformed_window_is_refused() {
    let reversed = window_of(Some("2026-09-10"), Some("2026-09-01"), today());
    assert!(reversed.is_err());
    assert!(window_of(Some("yesterday"), None, today()).is_err());
}

#[test]
fn a_page_is_one_based() {
    let pages = [
        (None, 1),
        (Some(""), 1),
        (Some("1"), 1),
        (Some("3"), 3),
        (Some("1000"), 1000),
    ];
    for (raw, page) in pages {
        assert_eq!(page_of(raw), Ok(page), "{raw:?}");
    }
}

/// Regression: a superscript and thousands of digits were both a server error.
#[test]
fn a_malformed_or_huge_page_is_refused_not_a_crash() {
    let huge = "9".repeat(5000);
    for raw in ["0", "-2", "x", "1001", "²", "٣", &huge, " 3"] {
        assert!(page_of(Some(raw)).is_err(), "{raw:.10}");
    }
}

#[test]
fn a_platform_id_is_ascii_digits_that_fit_a_bigint() {
    let long = "1".repeat(25);
    for kept in ["101", "9223372036854775807"] {
        assert_eq!(platform_id(kept), Some(kept));
    }
    for refused in ["9223372036854775808", "²", "٣", &long, "", "-1"] {
        assert_eq!(platform_id(refused), None, "{refused}");
    }
}

// --- the summary ------------------------------------------------------------

#[tokio::test]
async fn per_person_counts_tokens_cost_tools_and_names() {
    let usage = Usage::of_rows(FakeUsageDirectory {
        display: BTreeMap::from([(ANA.into(), "Ana".into())]),
        voice_usage: voice(&[(BEA, 90)], 30),
        ..FakeUsageDirectory::default()
    });
    let summary = usage.summary(Grouping::Person).await;

    let ana = line(&summary, ANA);
    assert_eq!(ana.name.as_deref(), Some("Ana"));
    assert_eq!((ana.questions, ana.input_tokens), (Some(4), Some(400)));
    assert!((ana.cost.unwrap() - 0.04).abs() < 1e-9);
    assert_eq!(ana.tool_calls, Some(1));
    assert_eq!(ana.tools, set(&["market:price"]));
    // No name on record: shown by platform id.
    let bea = line(&summary, BEA);
    assert_eq!((&bea.name, bea.questions), (&None, Some(6)));
    assert_eq!(bea.voice_seconds, Some(90));
    // The dearest first.
    assert_eq!(keys(&summary), [ANA, BEA]);
    assert_eq!(summary.totals.questions, 10);
    // The anonymous erased total counts here only.
    assert_eq!(summary.totals.voice_seconds, 120);
    assert_eq!(TOTALS_LABEL, "traced question runs");
}

#[tokio::test]
async fn per_feature_carries_voice_as_its_own_feature() {
    let usage = Usage::of_rows(FakeUsageDirectory {
        voice_usage: voice(&[(BEA, 90)], 30),
        ..FakeUsageDirectory::default()
    });
    let summary = usage.summary(Grouping::Feature).await;

    let fixed = line(&summary, FIXED);
    assert_eq!(fixed.questions, Some(9));
    assert_eq!(fixed.tools, set(&["issues:search"]));
    assert_eq!(line(&summary, PRICE).questions, Some(1));
    let heard = line(&summary, "voice");
    assert_eq!((heard.voice_seconds, heard.questions), (Some(120), None));
}

#[tokio::test]
async fn per_model_and_per_tool_carry_only_what_applies() {
    let usage = Usage::of_rows(FakeUsageDirectory::default());

    let models = usage.summary(Grouping::Model).await;
    let chat = line(&models, "chat-v1");
    assert_eq!((chat.input_tokens, chat.questions), (Some(400), None));

    let tools = usage.summary(Grouping::Tool).await;
    let issues = line(&tools, "issues:search");
    assert_eq!((issues.tool_calls, issues.input_tokens), (Some(2), None));
}

fn without_people(people: &[&str]) -> UsageExclusions {
    UsageExclusions {
        people: set(people),
        ..UsageExclusions::default()
    }
}

fn erased_at(user: &str, at: DateTime<Utc>) -> UsageExclusions {
    UsageExclusions {
        erased_before: BTreeMap::from([(user.into(), at)]),
        ..UsageExclusions::default()
    }
}

#[tokio::test]
async fn opted_out_and_erasing_people_are_never_counted() {
    let usage = Usage::of_rows(FakeUsageDirectory {
        voice_usage: voice(&[(ANA, 60), (BEA, 90)], 0),
        ..FakeUsageDirectory::excluding(without_people(&[ANA]))
    });
    let summary = usage.summary(Grouping::Person).await;
    assert_eq!(keys(&summary), [BEA]);
    assert_eq!(summary.totals.questions, 6);
    assert_eq!(summary.totals.voice_seconds, 90);
}

#[tokio::test]
async fn an_erased_persons_runs_up_to_and_including_that_day_are_dropped() {
    let erased = Utc.with_ymd_and_hms(2026, 9, 10, 15, 0, 0).unwrap();
    let directory = FakeUsageDirectory::excluding(erased_at(BEA, erased));
    let summary = Usage::of_rows(directory).summary(Grouping::Person).await;
    // The runs on the day of the erasure are gone.
    let bea = line(&summary, BEA);
    assert_eq!((bea.questions, bea.input_tokens), (Some(4), Some(400)));
}

fn without_traces(trace_ids: &[&str]) -> UsageExclusions {
    UsageExclusions {
        trace_ids: set(trace_ids),
        ..UsageExclusions::default()
    }
}

#[tokio::test]
async fn pending_deletions_are_left_out_by_the_stores_query_and_key_the_cache() {
    let usage = Usage::of_rows(FakeUsageDirectory::default());

    usage.summary(Grouping::Person).await;
    usage.directory.exclusion.set(without_traces(&["t-1"]));
    usage.summary(Grouping::Person).await;

    let calls = usage.source.aggregate_calls.get().into_iter();
    let excluded: Vec<_> = calls.map(|(_, ids)| ids).collect();
    assert_eq!(excluded, [set(&[]), set(&["t-1"])]);
}

#[tokio::test(start_paused = true)]
async fn rows_are_cached_for_five_minutes_and_exclusion_is_not() {
    let usage = Usage::of_rows(FakeUsageDirectory::default());
    let reads = || usage.source.aggregate_calls.get().len();

    usage.summary(Grouping::Person).await;
    usage.summary(Grouping::Feature).await; // same window: cached
    // Ana opts out while the rows are cached: the next request drops them.
    usage.directory.exclusion.set(without_people(&[ANA]));
    assert_eq!(keys(&usage.summary(Grouping::Person).await), [BEA]);

    tokio::time::advance(Duration::from_secs(299)).await;
    usage.summary(Grouping::Person).await;
    assert_eq!(reads(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    usage.summary(Grouping::Person).await;
    assert_eq!(reads(), 2);
}

#[tokio::test]
async fn a_store_that_is_down_is_unavailable_not_zero() {
    let source = FakeUsageSource {
        down: true,
        ..FakeUsageSource::default()
    };
    let usage = Usage::new(source, FakeUsageDirectory::default());
    let summary = usage.service.summary(&window(), Grouping::Person).await;
    assert!(summary.unwrap_err().is::<UsageUnavailable>());
}

// --- questions --------------------------------------------------------------

fn notice() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 15, 12, 0, 0).unwrap()
}

fn question(trace_id: &str, timestamp: DateTime<Utc>, text: &str) -> TracedQuestion {
    TracedQuestion {
        trace_id: trace_id.into(),
        timestamp,
        feature: FIXED.into(),
        tools: Vec::new(),
        question: text.into(),
        input_tokens: 10,
        output_tokens: 5,
        cost: Some(0.001),
    }
}

/// Ana's: two before the notice, two after, and `more`.
fn held(more: impl IntoIterator<Item = TracedQuestion>) -> FakeUsageSource {
    let mut questions = vec![
        question(
            "before-1",
            notice() - TimeDelta::days(3),
            "asked before the notice",
        ),
        question(
            "before-2",
            notice() - TimeDelta::seconds(1),
            "the one that earned it",
        ),
        question(
            "after-1",
            notice() + TimeDelta::hours(1),
            "after the notice",
        ),
        question("after-2", notice() + TimeDelta::days(2), "withdrawn later"),
    ];
    questions.extend(more);
    FakeUsageSource {
        questions_held: BTreeMap::from([(ANA.into(), questions)]),
        ..FakeUsageSource::default()
    }
}

fn ana_told(notice_at: Option<DateTime<Utc>>) -> Option<ViewedPerson> {
    Some(ViewedPerson {
        person_id: 7,
        display_name: "Ana".into(),
        notice_at,
    })
}

fn ana() -> Option<ViewedPerson> {
    ana_told(Some(notice()))
}

fn texts(view: &QuestionsView) -> Vec<&str> {
    view.questions.iter().map(|q| q.question.as_str()).collect()
}

#[tokio::test]
async fn only_questions_after_the_notice_are_shown_and_earlier_ones_counted() {
    let usage = Usage::new(held([]), FakeUsageDirectory::default());
    let view = usage.questions(ana()).await;
    assert_eq!(texts(&view), ["withdrawn later", "after the notice"]);
    assert_eq!(view.hidden_before_notice, 2);
}

#[tokio::test]
async fn a_person_never_told_has_no_readable_text() {
    let usage = Usage::new(held([]), FakeUsageDirectory::default());
    let view = usage.questions(ana_told(None)).await;
    assert!(view.questions.is_empty());
    assert_eq!(view.hidden_before_notice, 4);
    assert!(usage.source.question_calls.get().is_empty());
}

#[tokio::test]
async fn an_unknown_person_has_no_readable_text() {
    let usage = Usage::new(held([]), FakeUsageDirectory::default());
    assert!(usage.questions(None).await.questions.is_empty());
    assert!(usage.source.question_calls.get().is_empty());
}

#[tokio::test]
async fn a_pending_deletion_is_not_shown_or_counted() {
    let exclusion = without_traces(&["after-2", "before-1"]);
    let usage = Usage::new(held([]), FakeUsageDirectory::excluding(exclusion));
    let view = usage.questions(ana()).await;
    assert_eq!(texts(&view), ["after the notice"]);
    assert_eq!(view.hidden_before_notice, 1);
}

/// Opted out or erasing: the directory gives both as one set.
#[tokio::test]
async fn an_excluded_person_gets_an_empty_page() {
    let exclusion = without_people(&[ANA]);
    let usage = Usage::new(held([]), FakeUsageDirectory::excluding(exclusion));
    let view = usage.questions(ana()).await;
    assert!(view.questions.is_empty());
    assert_eq!(view.hidden_before_notice, 0);
    assert!(usage.source.question_calls.get().is_empty());
}

/// Erased after the first shown question; told again afterwards.
#[tokio::test]
async fn an_erased_persons_questions_up_to_the_erasure_are_gone() {
    let erased = notice() + TimeDelta::hours(1);
    let new = question("new", erased + TimeDelta::days(3), "asked after erasing");
    let directory = FakeUsageDirectory::excluding(erased_at(ANA, erased));
    let told_again = ana_told(Some(erased + TimeDelta::hours(71)));

    let usage = Usage::new(held([new]), directory);
    let view = usage.questions(told_again).await;
    assert_eq!(texts(&view), ["asked after erasing"]);
    // Only what was asked between the erasure and the new notice is counted.
    assert_eq!(view.hidden_before_notice, 1);
}

fn ignoring_since(source: FakeUsageSource) -> FakeUsageSource {
    FakeUsageSource {
        ignores_since: true,
        ..source
    }
}

/// Defence in depth: the store is asked from the notice on; a store that answers with older questions
/// anyway must not get them shown.
#[tokio::test]
async fn text_before_the_notice_is_dropped_even_if_the_store_returns_it() {
    let source = ignoring_since(held([]));
    let usage = Usage::new(source, FakeUsageDirectory::default());
    let view = usage.questions(ana()).await;
    assert_eq!(texts(&view), ["withdrawn later", "after the notice"]);
}

/// Told before the erasure, so only the erasure cut stands between the store's answer and the
/// screen; the erasure moment itself is gone too.
#[tokio::test]
async fn text_up_to_an_erasure_is_dropped_even_if_the_store_returns_it() {
    let erased = notice() + TimeDelta::hours(1);
    let new = question("new", erased + TimeDelta::days(3), "asked after erasing");
    let directory = FakeUsageDirectory::excluding(erased_at(ANA, erased));
    let usage = Usage::new(ignoring_since(held([new])), directory);
    let view = usage.questions(ana()).await;
    assert_eq!(texts(&view), ["asked after erasing", "withdrawn later"]);
}

#[tokio::test]
async fn questions_are_never_cached() {
    let usage = Usage::new(held([]), FakeUsageDirectory::default());
    usage.questions(ana()).await;
    usage.questions(ana()).await;
    assert_eq!(usage.source.question_calls.get().len(), 2);
}
