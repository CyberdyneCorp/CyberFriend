//! The answers of the Python release, from `parity/export_fixtures.py`.
use std::{collections::BTreeSet, thread};

use chrono::NaiveDate;
use cyberfriend_core::{
    app::{
        accounts,
        asks::{
            candidates::signal_in,
            model::{Addressee, AskKind, ExtractedAsk, ask_key},
            resolution::{StaticDirectory, normalise_name, resolve_addressee},
            state::canonical_reaction,
        },
        configuration::SETTINGS,
        feature_requests::{contact_in, language_code, normalized_hash},
        language::Language,
        usage, voice,
    },
    ports::configuration::SettingValue,
    pytext,
    testing::builders::{alice, bob, candidate, extracted, message},
};
use serde_json::{Map, Value, json};

/// The first of a digest, as many as the fixtures hold.
fn digest(bytes: &[u8]) -> String {
    bytes[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What a function made of `text`, if it is not the text itself.
fn changed(found: String, text: &str) -> Option<String> {
    (found != text).then_some(found)
}

/// The key of a request whose addressee the model called `text`, if that names anybody.
fn hinted(text: &str) -> Option<String> {
    let asked = ExtractedAsk {
        addressee_hint: Some(text.into()),
        ..extracted()
    };
    let source = candidate(message(1, alice(), "the report"));
    let directory = StaticDirectory::new([("Bob", bob())]);
    let addressee = resolve_addressee(&source, &asked, &directory);
    (addressee != Addressee::Unattributed).then(|| ask_key(1, AskKind::Request, &addressee))
}

fn setting(key: &str, text: &str) -> Option<SettingValue> {
    let spec = SETTINGS.iter().find(|spec| spec.key == key).unwrap();
    spec.value_type.read(text)
}

/// A list setting, where it is not split as any text is.
fn words(text: &str) -> Option<Vec<String>> {
    let SettingValue::Words(found) = setting("federation_tool_allowlist", text)? else {
        return None;
    };
    (!pytext::split(text).eq(found.iter().map(String::as_str))).then_some(found)
}

/// Each setting that `text` is a value of, with the value.
fn settings(text: &str) -> Vec<Value> {
    let keys = [
        "indexed_channel_ids",
        "web_tools_enabled",
        "ask_min_confidence",
        "window_gap_seconds",
        "web_timeout_seconds",
    ];
    let read = |key| {
        let value = match setting(key, text)? {
            SettingValue::ChannelIds(ids) => json!(ids),
            SettingValue::Words(words) => json!(words),
            SettingValue::Flag(on) => json!(on),
            SettingValue::Integer(whole) => json!(whole),
            // JSON has no infinity.
            SettingValue::Number(number) if !number.is_finite() => {
                json!(number.to_string().to_lowercase())
            }
            SettingValue::Number(number) => json!(number),
        };
        Some(json!([key, value]))
    };
    keys.into_iter().filter_map(read).collect()
}

fn window(text: &str) -> Value {
    let today = NaiveDate::from_ymd_opt(2026, 9, 26).unwrap();
    match usage::window_of(Some(text), None, today) {
        Ok(found) => json!([found.start.date_naive(), found.end.date_naive()]),
        Err(refused) if refused.to_string().contains("YYYY-MM-DD") => Value::Null,
        Err(refused) => json!([refused.to_string()]),
    }
}

/// Every answer but null, false and [], which the fixtures leave out.
fn answers(text: &str) -> Map<String, Value> {
    let all = json!({
        "account_name": accounts::account_name(text),
        "canonical_reaction": canonical_reaction(text),
        "contact_in": contact_in(text).map(|kind| kind.as_str()),
        "declared_type": changed(voice::declared_type(Some(text)), text),
        "email_hmac": digest(&accounts::email_hmac(&[b'k'; 32], text)),
        "from_discord_cdn": voice::from_discord_cdn(text),
        "heard_excerpt": changed(voice::heard_excerpt(text), text),
        "hinted": hinted(text),
        "language_code": language_code(text, Language::Unknown),
        "mask_email": text.contains('@').then(|| accounts::mask_email(text)),
        "normalise_name": changed(normalise_name(text), text),
        "normalized_hash": digest(&normalized_hash(text)),
        "page_of": usage::page_of(Some(text)).ok(),
        "platform_id": usage::platform_id(text),
        "settings": settings(text),
        "signal": signal_in(text).map(|signal| signal.as_str()),
        "window_of": window(text),
        "words": words(text),
    });
    let Value::Object(mut all) = all else {
        unreachable!()
    };
    all.retain(|_, value| ![json!(null), json!(false), json!([])].contains(value));
    all
}

/// The answers that differ, one line each.
fn differences(text: &str, expected: &Map<String, Value>) -> Vec<String> {
    let found = answers(text);
    let names: BTreeSet<_> = found.keys().chain(expected.keys()).collect();
    let differing = names
        .into_iter()
        .filter(|n| found.get(*n) != expected.get(*n));
    let line = |name: &String| {
        let (python, rust) = (expected.get(name), found.get(name));
        format!("{name}({text:?})\n  python {python:?}\n  rust   {rust:?}")
    };
    differing.map(line).collect()
}

#[test]
fn text_functions_answer_as_in_python() {
    let cases: Vec<(String, Map<String, Value>)> =
        serde_json::from_str(include_str!("../fixtures/asks.json")).unwrap();
    assert!(cases.len() > 1000);
    let differ = |some: &[(String, Map<String, Value>)]| -> Vec<String> {
        some.iter()
            .flat_map(|(text, e)| differences(text, e))
            .collect()
    };
    // In parts, because without optimization one thread takes more than ten seconds.
    let differences: Vec<_> = thread::scope(|scope| {
        let parts = cases.chunks(cases.len().div_ceil(8));
        let parts: Vec<_> = parts
            .map(|part| scope.spawn(move || differ(part)))
            .collect();
        parts
            .into_iter()
            .flat_map(|part| part.join().unwrap())
            .collect()
    });
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}
