//! The answers of the Python release, from `parity/export_fixtures.py answers`.
use std::collections::BTreeMap;

use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::{America, Tz};
use cyberfriend_core::{
    app::{
        alert_requests::alert_language,
        catchup::{AskedChannel, catch_up_period, catch_up_request},
        fact_replies::{fact_set_reply, facts_set_reply},
        facts::FactResult,
        language::detect,
        routing::{FactAction, Period, fact_intent},
        said_by::{PersonSlot, said_by_request, span_words},
        self_description::typed_command,
        suggestion_intent::{Asked, route_claiming, suggestion_intent},
        timespan::Span,
    },
    ports::{
        alerts::AlertLanguage,
        facts::{FactKind, PersonalFact},
    },
};
use serde_json::{Map, Value, json};

use crate::{renderings::renderings, support::utc};

type Answers = Map<String, Value>;

/// The clocks and follow-ups themselves are compared in `intents`: one other of each here.
const CLOCKS: [(&str, &str, Tz); 2] = [
    ("", "2026-09-24T18:00:00Z", America::Sao_Paulo),
    ("_long_day", "2026-11-02T17:00:00Z", America::New_York),
];

fn before() -> [(&'static str, Vec<String>); 2] {
    let pools = "liquidity pools of 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";
    [
        ("", Vec::new()),
        ("_after_address", vec![pools.into(), "obrigado".into()]),
    ]
}

fn instant(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn span(found: Option<&Span>) -> Value {
    json!(found.map(|s| json!([instant(s.start), instant(s.end), s.label])))
}

fn period(found: Period) -> Value {
    json!([found.days_back, found.days_wide])
}

fn catch_up(text: &str) -> Value {
    let Some(found) = catch_up_request(text) else {
        return Value::Null;
    };
    let channel = match found.channel {
        AskedChannel::Unnamed => "unnamed".to_owned(),
        AskedChannel::NameOnly => "name".to_owned(),
        AskedChannel::Id(id) => id.to_string(),
    };
    json!([channel, period(found.period), found.period_named])
}

fn said(text: &str, now: DateTime<Utc>, tz: Tz) -> Value {
    let Some(found) = said_by_request(text, now, tz) else {
        return Value::Null;
    };
    let who = match &found.person {
        PersonSlot::Mention(id) => id.to_string(),
        PersonSlot::Asker => String::new(),
        PersonSlot::Name(name) => name.clone(),
    };
    json!([
        found.person.kind(),
        who,
        found.topic,
        span(found.span.as_ref()),
        span_words(found.span.as_ref(), tz, found.language),
        found.language.as_str(),
    ])
}

pub fn outcome(kind: FactKind, value: &str) -> FactResult {
    match PersonalFact::new(kind, value) {
        Ok(fact) => FactResult::Stored(fact),
        Err(refused) => FactResult::Rejected(refused),
    }
}

fn fact_replies_to(text: &str) -> Value {
    let Some(found) = fact_intent(text) else {
        return Value::Null;
    };
    let language = detect(text);
    let both = |reply: &dyn Fn(bool) -> String| json!([reply(true), reply(false)]);
    match (found.action, found.kind, &found.value) {
        (FactAction::SetMany, ..) => {
            let outcomes = found.sets.iter().map(|(kind, value)| outcome(*kind, value));
            let results: Vec<_> = outcomes.collect();
            both(&|direct| facts_set_reply(&results, &found.not_kept, direct, language))
        }
        (FactAction::Set, Some(kind), Some(value)) => {
            let result = outcome(kind, value);
            both(&|direct| fact_set_reply(&result, direct, language))
        }
        _ => Value::Null,
    }
}

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str, before: &[(&str, Vec<String>)]) -> Answers {
    let suggested = suggestion_intent(text);
    let suggested = suggested.map(|s| json!([s.form, s.language.as_str(), s.text, s.remainder]));
    let portuguese = |found| (found == AlertLanguage::Portuguese).then_some(json!("pt"));
    let mut all = Answers::new();
    let mut put = |name: String, answer: Value| {
        if ![json!(null), json!(false), json!([])].contains(&answer) {
            all.insert(name, answer);
        }
    };
    put(
        "catch_up_period".into(),
        json!(catch_up_period(text).map(period)),
    );
    put("catch_up_request".into(), catch_up(text));
    put("suggestion_intent".into(), json!(suggested));
    put(
        "typed_command".into(),
        json!(typed_command(text).map(|c| c.name)),
    );
    put(
        "alert_language".into(),
        json!(portuguese(alert_language(text, None))),
    );
    put(
        "alert_language_saved".into(),
        json!(portuguese(alert_language("ok", Some(text)))),
    );
    put("fact_replies".into(), fact_replies_to(text));
    for (suffix, now, tz) in CLOCKS {
        put(format!("said_by_request{suffix}"), said(text, utc(now), tz));
    }
    for (suffix, previous) in before {
        let claimed = route_claiming(&Asked {
            text,
            previous,
            now: utc("2026-09-24T18:00:00Z"),
            tz: chrono_tz::UTC,
        });
        put(format!("route_claiming{suffix}"), json!(claimed));
    }
    all
}

/// The names whose answers differ, with both.
fn difference(text: &str, python: &Answers, rust: &Answers) -> String {
    let mut lines = vec![format!("{text:?}")];
    let names = python
        .keys()
        .chain(rust.keys().filter(|n| !python.contains_key(*n)));
    for name in names.filter(|name| python.get(*name) != rust.get(*name)) {
        lines.push(format!("  {name}"));
        lines.push(format!("    python {:?}", python.get(name)));
        lines.push(format!("    rust   {:?}", rust.get(name)));
    }
    lines.join("\n")
}

fn recorded() -> Vec<(String, Answers)> {
    serde_json::from_str(include_str!("../fixtures/answers.json")).unwrap()
}

#[test]
fn text_functions_answer_as_in_python() {
    let mut cases = recorded();
    assert!(cases.len() > 1000);
    for (_, python) in &mut cases {
        python.remove("renderings");
    }
    let before = before();
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let differences: Vec<String> = std::thread::scope(|scope| {
        let compare = |cases: &[(String, Answers)]| -> Vec<String> {
            cases
                .iter()
                .map(|(text, python)| (text, python, answers(text, &before)))
                .filter(|(_, python, rust)| *python != rust)
                .map(|(text, python, rust)| difference(text, python, &rust))
                .collect()
        };
        let running: Vec<_> = cases
            .chunks(cases.len().div_ceil(threads))
            .map(|part| scope.spawn(move || compare(part)))
            .collect();
        running
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    assert!(
        differences.is_empty(),
        "{} of {} texts differ\n{}",
        differences.len(),
        cases.len(),
        differences.join("\n")
    );
}

#[tokio::test]
async fn replies_written_in_code_read_as_in_python() {
    let cases = recorded();
    let (_, fixed) = cases.iter().find(|(text, _)| text.is_empty()).unwrap();
    let python: BTreeMap<String, String> =
        serde_json::from_value(fixed["renderings"].clone()).unwrap();
    let rust = renderings().await;
    let names: Vec<_> = python.keys().chain(rust.keys()).collect();
    let differences: Vec<_> = names
        .into_iter()
        .filter(|name| python.get(*name) != rust.get(*name))
        .map(|name| {
            format!(
                "{name}\n  python {:?}\n  rust   {:?}",
                python.get(name),
                rust.get(name)
            )
        })
        .collect();
    assert!(
        python.len() > 3000 && differences.is_empty(),
        "{} replies differ\n{}",
        differences.len(),
        differences.join("\n")
    );
}
