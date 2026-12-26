//! What an exported trace carries, and what it never does; which traces are ours; the version check.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_adapters::{
    http::Response,
    tracing::langfuse::{
        APP_TAG, LEGACY_TRACE_NAMES, LangfuseTraceFinder, LangfuseTracer, is_trace_name,
        warn_unless_supported,
    },
};
use cyberfriend_core::{
    app::reasoning::{
        agent_loop::FEDERATION_CALL,
        contract::{
            AnswerPath, Decision, DecisionMaker, RunRecord, RunStatus, RunTrace, RunTracer,
            TerminalCause,
        },
        evidence::Evidence,
        features,
    },
    domain::identity::ChannelRef,
    ports::{
        answers::{Answer, Citation},
        tracing::TraceFinder,
    },
    testing::{
        reasoning::{evidence, question},
        traces::FakeTraceIndex,
    },
};
use serde_json::{Value, json};

use super::support::{FakeServer, accepting, capture_logs, page, project};

const EVIDENCE_TEXT: &str = "the offsite moved to Friday, budget is 40k";
const CITED_EXCERPT: &str = "offsite on Friday";

fn requested(tool: &str) -> Decision {
    Decision::by_stage(FEDERATION_CALL, "tool_requested", 1).with_detail(tool)
}

fn run(feature: &str) -> RunTrace {
    let channel = evidence(1).channel;
    let held = Evidence {
        text: EVIDENCE_TEXT.into(),
        score: 0.812_345_6,
        message_ids: vec![501],
        author_display: "Ana".into(),
        url: "https://discord.example/501".into(),
        ..evidence(7)
    };
    let at = "https://discord.example/502";
    let cited = Citation::corpus(channel.clone(), 502, "Ana", CITED_EXCERPT, at);
    // Not a corpus message, so nothing is indexed for it: no tombstone is coming for a web page, and
    // its id could collide with a real message's.
    let web = Citation {
        source_system: "web".into(),
        ..Citation::corpus(channel, 503, "", "", "https://example.com/offsite")
    };
    RunTrace {
        question: question("when is the offsite?"),
        answer: Answer {
            citations: vec![cited, web],
            ..Answer::new("The offsite is on Friday.")
        },
        record: RunRecord {
            feature: feature.into(),
            decisions: vec![requested("serpapi:search")],
            ..RunRecord::new(
                AnswerPath::Loop,
                RunStatus::Answered,
                TerminalCause::EvidenceSufficient,
            )
        },
        evidence: vec![held],
        language: "en".into(),
    }
}

/// The one request an export of `run` makes, and the index after it.
async fn exported(run: &RunTrace) -> (Value, Arc<FakeTraceIndex>) {
    let (server, index) = (accepting(), Arc::new(FakeTraceIndex::default()));
    let project = project(server.clone()).with_environment("staging");
    let tracer = LangfuseTracer::new(project).with_index(index.clone());
    tracer.trace(run).await.unwrap();
    assert_eq!(server.calls(), 1);
    (server.bodies().remove(0), index)
}

#[tokio::test]
async fn the_trace_is_named_by_its_feature_and_tagged_for_this_app() {
    let (payload, _) = exported(&run(features::CORPUS_LOOP)).await;
    let events = payload["batch"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "trace-create");
    let body = &events[0]["body"];
    assert_eq!(body["name"], features::CORPUS_LOOP);
    assert_eq!(body["environment"], "staging");
    let tags = json!([
        APP_TAG,
        format!("feature:{}", features::CORPUS_LOOP),
        "path:loop",
        "lang:en",
        "tool:serpapi:search",
    ]);
    assert_eq!(body["tags"], tags);
    assert_eq!(body["metadata"]["path"], "loop");
}

/// The author's name is part of what the evidence says.
#[tokio::test]
async fn no_evidence_text_or_excerpt_is_in_the_batch() {
    let (payload, _) = exported(&run(features::CORPUS_LOOP)).await;
    let dumped = payload.to_string();
    for never in [EVIDENCE_TEXT, CITED_EXCERPT, "Ana", "discord.example"] {
        assert!(!dumped.contains(never), "{never}");
    }
    let channel = evidence(1).channel.to_string();
    let metadata = &payload["batch"][0]["body"]["metadata"];
    let held = json!([{
        "window_id": 7, "channel": channel, "source_system": "discord", "score": 0.8123,
    }]);
    assert_eq!(metadata["evidence"], held);
    let cited = json!([
        {"channel": channel, "message_id": 502, "source_system": "discord"},
        {"channel": channel, "message_id": 503, "source_system": "web"},
    ]);
    assert_eq!(metadata["citations"], cited);
}

/// Deleting a message must still withdraw it, one only a citation points at included.
#[tokio::test]
async fn the_messages_a_trace_draws_on_are_still_indexed() {
    let (_, index) = exported(&run(features::CORPUS_LOOP)).await;
    assert!(index.by_message.lock().keys().eq(&[501, 502]));
}

/// `invoked` has a source system for detail and `not_invoked` a reason: neither is a tool name.
#[tokio::test]
async fn only_requested_tools_are_tagged() {
    let mut run = run(features::CORPUS_LOOP);
    let driver = |outcome, detail| Decision::driver(FEDERATION_CALL, outcome).with_detail(detail);
    let elsewhere = Decision::by_stage("routing", "tool_requested", 0);
    assert_eq!(elsewhere.made_by(), DecisionMaker::Heuristic);
    run.record.decisions = vec![
        requested("defi:positions"),
        driver("invoked", "coingecko"),
        driver("not_invoked", "refused"),
        driver("not_offered", "jira:create"),
        elsewhere.with_detail("other:tool"),
    ];
    let (payload, _) = exported(&run).await;
    let tags = payload["batch"][0]["body"]["tags"].as_array().unwrap();
    let tags = tags.iter().map(|tag| tag.as_str().unwrap());
    let tools: Vec<_> = tags.filter(|tag| tag.starts_with("tool:")).collect();
    assert_eq!(tools, ["tool:defi:positions"]);
}

#[tokio::test]
async fn an_unnamed_record_falls_back_to_its_path() {
    let (payload, _) = exported(&run("")).await;
    let body = &payload["batch"][0]["body"];
    assert_eq!(body["name"], "loop");
    let tags = body["tags"].as_array().unwrap();
    assert!(tags.contains(&json!("feature:loop")));
}

// --- which traces are ours -------------------------------------------------

async fn found_among(rows: &[Value]) -> Vec<String> {
    let server = FakeServer::answering(&page(rows, 1));
    let finder = LangfuseTraceFinder::new(project(server));
    finder.find_traces_by_user(7).await.unwrap()
}

/// A trace is named by its feature, and an opt-out's search must recognise it as ours, as it does
/// the path names of older traces.
#[tokio::test]
async fn the_search_backstop_finds_feature_named_traces() {
    let names = features::FEATURES.iter().chain(&LEGACY_TRACE_NAMES);
    let names: BTreeSet<_> = names.copied().collect();
    assert!(names.iter().all(|name| is_trace_name(name)));
    assert!(names.contains("fixed") && names.contains("loop"));

    let named = |id, name, environment, tags| json!({"id": id, "name": name, "environment": environment, "tags": tags});
    let feature = format!("feature:{}", features::MARKET_PRICE);
    let rows = [
        named(
            "new",
            features::MARKET_PRICE,
            "production",
            json!([APP_TAG, feature]),
        ),
        json!({"id": "old", "name": "fixed", "environment": "production"}),
        named("foreign", "checkout", "production", json!([APP_TAG])),
        named("staging", features::TIME, "staging", json!([APP_TAG])),
    ];
    assert_eq!(found_among(&rows).await, ["new", "old"]);
}

/// Another application in a shared project may name a trace `time` for the same Discord user:
/// without our tag it is never deleted.
#[tokio::test]
async fn a_feature_named_trace_without_our_tag_is_not_ours() {
    let untagged = json!({"id": "theirs", "name": features::TIME, "environment": "production"});
    assert!(
        found_among(std::slice::from_ref(&untagged))
            .await
            .is_empty()
    );
    for tags in [json!([]), json!(["app:another"]), json!(["feature:time"])] {
        let mut row = untagged.clone();
        row["tags"] = tags.clone();
        assert!(found_among(&[row]).await.is_empty(), "{tags}");
    }
}

// --- the v4 trap is reported at startup ------------------------------------

#[tokio::test]
async fn a_langfuse_other_than_v3_is_warned_about_and_never_fatal() {
    let unsupported = Some("tracing.langfuse_unsupported_version");
    let unreadable = Some("tracing.langfuse_health_unreadable");
    for (version, status, major, warned) in [
        (Some("3.225.8"), 200, Some(3), None),
        (Some("4.0.1"), 200, Some(4), unsupported),
        (None, 200, None, unsupported),
        (Some("3.225.8"), 503, None, unreadable),
    ] {
        let mut body = json!({"status": "OK"});
        if let Some(version) = version {
            body["version"] = json!(version);
        }
        let server = FakeServer::trying([Ok(Response::json(status, &body))]);
        let logs = capture_logs();
        let seen = warn_unless_supported(&*server, "http://langfuse.invalid").await;
        let case = format!("{version:?} {status}");
        assert_eq!(seen, major, "{case}");
        let logged = logs.text();
        assert_eq!(
            logged.contains("WARN"),
            warned.is_some(),
            "{case}: {logged}"
        );
        assert!(logged.contains(warned.unwrap_or_default()), "{case}");
        let path = server.requests.lock()[0].url.path().to_owned();
        assert_eq!(path, "/api/public/health");
    }
}

/// The channel of a reference is its id, never a name.
#[test]
fn a_channel_is_referred_to_by_its_id() {
    assert_eq!(ChannelRef::new("discord", 9).to_string(), "discord:9");
}
