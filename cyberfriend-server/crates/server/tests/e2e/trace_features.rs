//! What reaches Langfuse from the running bot: named, tagged, and quoting nothing.
//!
//! The trace is named by its feature and tagged for this application, the answers given in front of the
//! usual chain are traced through the same tracer, the evidence behind an answer leaves as references
//! only, and somebody who opted out is never exported.
use chrono::TimeDelta;
use cyberfriend_adapters::tracing::langfuse::APP_TAG;
use cyberfriend_core::app::reasoning::features;
use serde_json::{Value, json};

use crate::harness::{COFFEE, GENERAL, NOW, langfuse::traced, model::MODEL};

const QUESTION: &str = "when will the coffee maker be fixed?";

fn tagged(trace: &Value, tag: &str) -> bool {
    trace["tags"].as_array().unwrap().contains(&json!(tag))
}

/// The evidence is there, and each piece is a reference: no text.
fn assert_evidence_by_reference(trace: &Value) {
    let evidence = trace["metadata"]["evidence"].as_array().unwrap();
    assert!(!evidence.is_empty(), "the run held evidence");
    for item in evidence {
        let mut keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["channel", "score", "source_system", "window_id"]);
    }
    let metadata = trace["metadata"].to_string();
    assert!(
        !metadata.contains(COFFEE),
        "the text of the evidence reached Langfuse"
    );
}

#[tokio::test]
async fn a_corpus_answer_is_named_tagged_and_quotes_no_evidence() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    let turn = bot.channel(GENERAL, &bea).say(QUESTION).await;
    turn.assert_says(&[COFFEE]);

    let trace = bot.trace();
    let name = trace["name"].as_str().unwrap();
    assert!(
        [features::CORPUS_FIXED, features::CORPUS_LOOP].contains(&name),
        "{name}"
    );
    assert_eq!(trace["environment"], "production");
    for tag in [APP_TAG, &format!("feature:{name}"), "lang:en"] {
        assert!(tagged(&trace, tag), "{tag}: {}", trace["tags"]);
    }
    assert_evidence_by_reference(&trace);
    let citations = trace["metadata"]["citations"].as_array().unwrap();
    assert!(
        citations
            .iter()
            .all(|citation| citation.get("excerpt").is_none())
    );
}

#[tokio::test]
async fn a_capabilities_question_is_traced_as_capabilities() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    bot.dm(&bea).say("what can you do?").await;

    let trace = bot.trace();
    assert_eq!(trace["name"], features::CAPABILITIES);
    assert!(tagged(&trace, APP_TAG));
}

/// Answered in front of the usual chain, and traced anyway.
#[tokio::test]
async fn a_catch_up_is_traced_as_corpus_catchup() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    let turn = bot.dm(&bea).say("what did I miss in #general?").await;
    assert!(turn.searched, "catch-up did not search the channel");

    let trace = bot.trace();
    assert_eq!(trace["name"], features::CORPUS_CATCHUP);
    assert!(tagged(&trace, APP_TAG));
    assert!(tagged(
        &trace,
        &format!("feature:{}", features::CORPUS_CATCHUP)
    ));
    assert_evidence_by_reference(&trace);
}

#[tokio::test]
async fn a_said_by_answer_is_traced_as_corpus_said_by() {
    const LINE: &str = "the deploy is scheduled for friday night";
    let (bot, _langfuse) = traced().await;
    let leo = bot.person("Leo").await;
    let bea = bot.person("Bea").await;
    let said = [(leo.id, "Leo", LINE, NOW - TimeDelta::days(1))];
    bot.seed_conversation(GENERAL, &said).await;

    let turn = bot.dm(&bea).say("what did Leo say about the deploy?").await;
    turn.assert_says(&[LINE]);

    let trace = bot.trace();
    assert_eq!(trace["name"], features::CORPUS_SAID_BY);
    assert!(tagged(&trace, APP_TAG));
    let decisions = trace["metadata"]["decisions"].as_array().unwrap();
    let resolved = |d: &Value| d["name"] == "said_by" && d["outcome"] == "resolved";
    assert!(decisions.iter().any(resolved), "{decisions:#?}");
    let metadata = trace["metadata"].to_string();
    assert!(
        !metadata.contains(LINE),
        "the text of the evidence reached Langfuse"
    );
}

#[tokio::test]
async fn an_opted_out_person_is_not_exported() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    bot.admin_opt_out(bea.id).await;

    bot.dm(&bea).say("what can you do?").await;

    assert!(bot.traces().is_empty());
}

/// Tokens and model of each call are in the trace's own batch, so that Langfuse can price it.
#[tokio::test]
async fn a_corpus_answer_carries_a_generation_per_model_call() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;

    bot.channel(GENERAL, &bea).say(QUESTION).await;

    let trace = bot.trace();
    let generations = bot.traced_events("generation-create");
    assert!(
        !generations.is_empty(),
        "the call of the model must be exported"
    );
    for generation in &generations {
        assert_eq!(generation["traceId"], trace["id"]);
        assert_eq!(generation["model"], MODEL);
        let usage = generation["usageDetails"].as_object().unwrap();
        let mut counted: Vec<&str> = usage.keys().map(String::as_str).collect();
        counted.sort_unstable();
        assert_eq!(counted, ["input", "output"]);
        assert!(usage["output"].as_u64().unwrap() > 0);
    }
    assert!(
        generations
            .iter()
            .any(|generation| generation["name"] == "synthesis")
    );
    assert!(!json!(generations).to_string().contains(COFFEE));
}

/// Whoever reads the log of the process reads no question either.
#[tokio::test]
async fn a_traced_question_is_in_no_log_line_of_the_process() {
    let (bot, _langfuse) = traced().await;
    let bea = bot.person("Bea").await;
    bot.channel(GENERAL, &bea).say(QUESTION).await;

    let log = bot.log();
    let written = log
        .lines()
        .filter(|line| !line.contains(r#""level":"DEBUG""#));
    let quoting: Vec<&str> = written.filter(|line| line.contains(COFFEE)).collect();
    assert_eq!(quoting, [""; 0]);
}
