//! Which questions the decision route claims, and what it reads out of them.
//!
//! A labelled set in both languages. The negatives matter as much as the positives: a question this
//! claims wrongly is answered from the decision log instead of by retrieval.
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::{America, Tz};
use cyberfriend_core::app::{
    language::Language,
    routing::{DecisionQuestion, decision_question},
};

const TZ: Tz = America::Sao_Paulo;
const PT: Language = Language::Portuguese;
const EN: Language = Language::English;

/// Tuesday 1 September 2026, 12:00 UTC: 09:00 in Sao Paulo.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).unwrap()
}

fn claimed(text: &str) -> DecisionQuestion {
    decision_question(text, now(), TZ).unwrap_or_else(|| panic!("{text:?} is not claimed"))
}

#[test]
fn decision_questions_are_claimed() {
    let cases = [
        ("o que decidimos sobre o deploy?", ("o deploy", "", PT)),
        ("O que ficou decidido sobre o deploy?", ("o deploy", "", PT)),
        (
            "o que foi decidido sobre o Postgres semana passada?",
            ("o Postgres", "last_week", PT),
        ),
        ("o que a gente decidiu do banco?", ("banco", "", PT)),
        ("o que o time decidiu sobre o deploy?", ("o deploy", "", PT)),
        ("o que decidimos sobre o C#?", ("o C#", "", PT)),
        (
            "e o que nós combinamos sobre a migração?",
            ("a migração", "", PT),
        ),
        (
            "o que ficou definido ontem sobre o release",
            ("o release", "yesterday", PT),
        ),
        ("qual foi a decisão sobre o preço?", ("o preço", "", PT)),
        (
            "quais foram as decisões sobre o onboarding?",
            ("o onboarding", "", PT),
        ),
        ("que decisões tomamos sobre o deploy?", ("o deploy", "", PT)),
        ("teve alguma decisão sobre o deploy?", ("o deploy", "", PT)),
        ("decisões sobre o deploy?", ("o deploy", "", PT)),
        ("o que decidimos esta semana?", ("", "this_week", PT)),
        ("o que foi decidido?", ("", "", PT)),
        (
            "what did we decide about the deploy?",
            ("the deploy", "", EN),
        ),
        (
            "What was decided about the deploy last week?",
            ("the deploy", "last_week", EN),
        ),
        (
            "what have we agreed on regarding pricing?",
            ("pricing", "", EN),
        ),
        (
            "what did we settle on for the release",
            ("the release", "", EN),
        ),
        (
            "what did we decide to do about the outage?",
            ("the outage", "", EN),
        ),
        ("what did we agree on?", ("", "", EN)),
        ("what's the decision on pricing?", ("pricing", "", EN)),
        ("what were our decisions about hiring?", ("hiring", "", EN)),
        (
            "what decisions did we make about the roadmap?",
            ("the roadmap", "", EN),
        ),
        (
            "did we decide anything about the migration?",
            ("the migration", "", EN),
        ),
        (
            "were there any decisions on the rollout yesterday?",
            ("the rollout", "yesterday", EN),
        ),
        ("decisions about the deploy?", ("the deploy", "", EN)),
    ];
    for (text, (topic, label, language)) in cases {
        let found = claimed(text);
        let found_label = found.span.as_ref().map_or("", |span| &span.label);
        assert_eq!(found.topic, topic, "{text:?}");
        assert_eq!(found_label, label, "{text:?}");
        assert_eq!(found.language, language, "{text:?}");
    }
}

#[test]
fn everything_else_is_left_alone() {
    let cases = [
        "what did you decide?",
        "what did you decide about the deploy?",
        "o que você decidiu sobre o deploy?",
        "o que o João decidiu sobre o deploy?",
        "o que decidiu?",
        "o que decidiu sobre o deploy?",
        "help me decide between Postgres and MySQL",
        "what did we decide between Postgres and MySQL?",
        "o que decidimos entre Postgres e MySQL?",
        "should we decide on the deploy today?",
        "what should we decide about the deploy?",
        "o que decidimos sobre isso?",
        "what did we decide about it?",
        "what did we decide about me?",
        "o que decidimos sobre mim?",
        "o que decidimos sobre você?",
        "e o que decidimos?",
        "and what did we decide?",
        "so what was decided?",
        "o que decidiram no #leadership?",
        "what did we decide about <#123>?",
        "what did we decide about the deploy in #general?",
        "what did we decide about the deploy and who is doing it?",
        "o que decidimos de segunda a quarta?",
        "decisions?",
        "decisão",
        "any decisions on the btc price?",
        "what did Ana say about the deploy?",
        "o que o João disse sobre o deploy semana passada?",
        "what did I miss in #general?",
        "o que eu perdi?",
        "what did people ask me today?",
        "what do I need to do?",
        "what do you know about me?",
        "what is the bitcoin price?",
        "we decided to ship on friday",
    ];
    for text in cases {
        assert_eq!(decision_question(text, now(), TZ), None, "{text:?}");
    }
}

#[test]
fn the_span_is_a_calendar_week_in_the_deployment_zone() {
    let span = claimed("o que decidimos sobre o deploy semana passada?")
        .span
        .unwrap();
    // Monday 24 August to Monday 31 August, Sao Paulo midnights.
    let monday = |day| Utc.with_ymd_and_hms(2026, 8, day, 3, 0, 0).unwrap();
    assert_eq!((span.start, span.end), (monday(24), monday(31)));
}

#[test]
fn the_topic_keeps_what_was_typed() {
    let found = claimed("O que decidimos sobre a Migração do Banco?");
    assert_eq!(found.topic, "a Migração do Banco");
}

#[test]
fn deciding_costs_no_model_call() {
    let found = claimed("what did we decide about the deploy?");
    assert_eq!(found.model_calls, 0);
}
