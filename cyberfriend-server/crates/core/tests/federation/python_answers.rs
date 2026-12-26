//! The answers of the Python release, from `parity/export_fixtures.py`.
use cyberfriend_core::{
    app::{
        authorization::{argument_digest, neutralise_marker},
        egress::{
            MARKET_CRYPTO_PROVIDER, MARKET_FX_PROVIDER, ProvenancedQuery, QueryOrigin,
            closed_vocabulary_for, keep_asker_words, refusal_for,
        },
        personal_keys::{find_key, mentions_key},
    },
    pytext::{head, len, split},
};
use serde_json::{Map, Value, json};

use super::arguments;

/// The adapters crate compares this one, whose code it holds.
const ELSEWHERE: &str = "routing_terms";

fn reordered(text: &str) -> String {
    let mut words: Vec<_> = split(text).collect();
    words.reverse();
    words.join(" ")
}

fn refusal(text: &str, question: &str, provider: &str) -> Option<&'static str> {
    let query = ProvenancedQuery {
        text: text.to_owned(),
        origin: QueryOrigin::ModelReformulation,
        ..ProvenancedQuery::from_asker(question)
    };
    refusal_for(&query, closed_vocabulary_for(provider)).map(|reason| reason.as_str())
}

/// `None` for an unchanged text, which keeps the fixtures small.
fn changed(answer: String, text: &str) -> Option<String> {
    (answer != text).then_some(answer)
}

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str) -> Map<String, Value> {
    let half = head(text, len(text) / 2);
    let reordered = reordered(text);
    let smuggling = format!("{reordered} zzforeign");
    let digest = argument_digest(&arguments(json!({text: [text, null]})));
    let mut all = arguments(json!({
        "argument_digest": digest[..12],
        "clears_crypto": refusal(text, "", MARKET_CRYPTO_PROVIDER).is_none(),
        "clears_from_first_half": refusal(text, half, "web").is_none(),
        "clears_fx": refusal(text, "", MARKET_FX_PROVIDER).is_none(),
        "clears_smuggling": refusal(&smuggling, text, "web").is_none(),
        "find_key": find_key(text),
        "keep_every_word": changed(keep_asker_words(&smuggling, text), &reordered),
        "keep_from_first_half": changed(keep_asker_words(text, half), half),
        "mentions_key": mentions_key(text),
        "neutralise_marker": changed(neutralise_marker(text), text),
        "refused_reordered": refusal(&reordered, text, "web"),
    }));
    all.retain(|_, value| ![json!(null), json!(false), json!([])].contains(value));
    all
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/federation.json")).unwrap();
    let mut differences = Vec::new();
    for (text, mut expected) in cases.iter().cloned() {
        expected.remove(ELSEWHERE);
        let answered = answers(&text);
        if answered != expected {
            differences.push(format!(
                "{text:?}\n  python {expected:?}\n  rust   {answered:?}"
            ));
        }
    }
    assert!(cases.len() > 1000);
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
