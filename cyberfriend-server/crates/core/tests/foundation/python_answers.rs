//! The answers of the Python release, from `parity/export_fixtures.py`.
use cyberfriend_core::{
    app::{language, windowing},
    domain::{chain, currency},
};
use serde_json::{Map, Value, json};

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str) -> Map<String, Value> {
    let all = json!({
        "approximate_tokens": windowing::approximate_tokens(text),
        "currency_code": currency::currency_code(text),
        "detect": language::detect(text).as_str(),
        "find_addresses": chain::find_addresses(text),
        "is_address": chain::is_address(text),
        "language_named": language::language_named(Some(text)).as_str(),
        "names_a_currency": currency::names_a_currency(text),
        "suffixes_named": chain::suffixes_named(text),
    });
    let Value::Object(mut all) = all else {
        unreachable!()
    };
    all.retain(|_, value| ![json!(null), json!(false), json!([])].contains(value));
    all
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/foundation.json")).unwrap();
    let differences: Vec<_> = cases
        .iter()
        .filter(|(text, expected)| answers(text) != *expected)
        .map(|(text, expected)| {
            format!(
                "{text:?}\n  python {expected:?}\n  rust   {:?}",
                answers(text)
            )
        })
        .collect();
    assert!(cases.len() > 1000);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
