//! What the bot says, against the Python functions that build the same texts.
use std::time::Duration;

use chrono::{TimeZone as _, Utc};
use cyberfriend_adapters::discord::{
    bot::{
        answering::{progress_note, question_limit_reply},
        channel_names::link_channel_names,
        confirmation::prompt_text,
        memory::{ask_label, forgotten_note},
    },
    cache::Guild,
};
use cyberfriend_core::{
    app::{
        asks::model::{Addressee, AskKind, AskStatus, ReportedAsk},
        authorization::ConfirmationPrompt,
        language::Language,
    },
    ports::memory::MemoryPurge,
    testing::builders::{ask_of, bob},
};
use serde_json::Value;

use crate::discord::{closed, guild};

fn cases(name: &str) -> Vec<Value> {
    let texts: Value = serde_json::from_str(include_str!("../fixtures/bot_texts.json")).unwrap();
    let cases = texts[name].as_array().unwrap().clone();
    assert!(!cases.is_empty(), "{name}");
    cases
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

#[test]
fn a_prompt_shows_the_exact_arguments_as_data() {
    for case in cases("prompts") {
        let prompt = ConfirmationPrompt {
            requester: bob(),
            qualified_name: "issues:close".to_owned(),
            server: "issues".to_owned(),
            arguments_rendered: text(&case["arguments"]),
            digest: "digest".to_owned(),
            issued_at: Utc::now(),
        };
        // Python cuts longer ones short. Here they are never shown.
        if prompt.arguments_rendered.chars().count() <= 1200 {
            assert_eq!(prompt_text(&prompt), case["text"]);
        }
    }
}

#[test]
fn an_ask_is_labelled_in_one_line() {
    for case in cases("ask_labels") {
        let kind = match case["kind"].as_str().unwrap() {
            "request" => AskKind::Request,
            "commitment" => AskKind::Commitment,
            "question" => AskKind::Question,
            other => panic!("{other}"),
        };
        let mut ask = ask_of(10, kind, Addressee::Person(bob()));
        ask.text = text(&case["text"]);
        ask.asked_at = Utc.with_ymd_and_hms(2026, 9, 10, 23, 30, 0).unwrap();
        if case["stale"] == true {
            ask.status = AskStatus::Stale;
        }
        let item = ReportedAsk {
            ask,
            requester_display: text(&case["who"]),
            source_excerpt: String::new(),
        };
        assert_eq!(ask_label(&item), case["label"]);
    }
}

#[test]
fn what_was_forgotten_is_said() {
    for case in cases("forgotten") {
        let purge = MemoryPurge {
            turns: case["turns"].as_u64().unwrap(),
            summaries: case["summaries"].as_u64().unwrap(),
        };
        let everywhere = case["everywhere"] == true;
        assert_eq!(forgotten_note(&purge, everywhere), case["note"], "{case}");
    }
}

#[test]
fn the_wait_is_said_in_minutes() {
    for case in cases("question_limits") {
        let wait = Duration::from_secs_f64(case["seconds"].as_f64().unwrap());
        assert_eq!(question_limit_reply(wait), case["reply"], "{case}");
    }
}

#[test]
fn a_slow_answer_is_excused_in_the_language_of_the_question() {
    let texts: Value = serde_json::from_str(include_str!("../fixtures/bot_texts.json")).unwrap();
    for (language, name) in [
        (Language::English, "English"),
        (Language::Portuguese, "Portuguese"),
        (Language::Unknown, "unknown"),
    ] {
        assert_eq!(progress_note(language), texts["progress"][name], "{name}");
    }
}

fn named_channels() -> Guild {
    let channel = |case: &Value| {
        let mut channel = closed(case["id"].as_i64().unwrap());
        channel.name = text(&case["name"]);
        channel
    };
    guild(Vec::new(), cases("channels").iter().map(channel).collect())
}

#[test]
fn a_channel_named_in_text_is_linked_when_one_has_the_name() {
    let guild = named_channels();
    for case in cases("channel_names") {
        let typed = text(&case["text"]);
        assert_eq!(link_channel_names(&typed, &guild), case["linked"]);
    }
}
