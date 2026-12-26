//! The answers of the Python release, from `parity/export_fixtures.py`.
use cyberfriend_core::{
    app::{asks::model::Addressee, decisions::model},
    ports::facts::{FactKind, normalise_fact},
};
use serde_json::{Map, Value, json};

/// The stored form of every kind that changes the text while accepting it.
fn facts(text: &str) -> Value {
    let mut changed = Map::new();
    for kind in FactKind::ALL {
        if let Ok(stored) = normalise_fact(kind, text)
            && stored != text
        {
            changed.insert(kind.as_str().into(), stored.into());
        }
    }
    if changed.is_empty() {
        Value::Null
    } else {
        changed.into()
    }
}

/// One letter of the reason per kind; "." for accepted.
fn refusals(text: &str) -> String {
    let letter = |kind| match normalise_fact(kind, text) {
        Ok(_) => ".",
        Err(refused) => &refused.reason.as_str()[..1],
    };
    FactKind::ALL.into_iter().map(letter).collect()
}

/// Every answer but null, which the fixtures leave out.
fn answers(text: &str) -> Map<String, Value> {
    let all = json!({
        "facts": facts(text),
        "group_slug": Addressee::group(text).slug(),
        "refusals": refusals(text),
        "search_terms": model::search_terms(text),
        "topic_slug": model::topic_slug(text),
    });
    let Value::Object(mut all) = all else {
        unreachable!()
    };
    all.retain(|_, value| !value.is_null());
    all
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/ports.json")).unwrap();
    let differences: Vec<_> = cases
        .iter()
        .map(|(text, expected)| (text, expected, answers(text)))
        .filter(|(_, expected, found)| found != *expected)
        .map(|(text, expected, found)| {
            format!("{text:?}\n  python {expected:?}\n  rust   {found:?}")
        })
        .collect();
    assert!(cases.len() > 1000);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
