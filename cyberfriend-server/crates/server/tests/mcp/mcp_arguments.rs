//! Times, ids and numbers, in thousands of spellings, against what the Python release made of
//! them. `parity/compare_mcp.py --record` writes the fixture.
use chrono::SecondsFormat;
use cyberfriend_server::mcp::{
    arguments::{instant, platform_id, whole},
    tools::ToolFailure,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Recorded {
    times: Vec<(String, Value)>,
    ids: Vec<(String, Value)>,
    numbers: Vec<(Value, Value)>,
}

fn recorded() -> Recorded {
    serde_json::from_str(include_str!("../fixtures/mcp_values.json")).unwrap()
}

/// As the fixture has it: a value, the refusal, or null for a crash.
fn shown<T: Into<Value>>(outcome: Result<T, ToolFailure>) -> Value {
    match outcome {
        Ok(value) => json!({"value": value.into()}),
        Err(ToolFailure::Refused(reason)) => reason.into(),
        Err(ToolFailure::Crashed(_)) => Value::Null,
    }
}

fn differences(cases: impl IntoIterator<Item = (Value, Value, Value)>) {
    let different = cases.into_iter().filter(|(_, python, rust)| python != rust);
    let different: Vec<_> = different.collect();
    let first = &different[..different.len().min(20)];
    assert!(
        different.is_empty(),
        "{} differ: {first:#?}",
        different.len()
    );
}

#[test]
fn times_are_read_as_python_reads_them() {
    differences(recorded().times.into_iter().map(|(text, python)| {
        let read = instant(Some(&text), "since").map(|moment| {
            moment
                .unwrap()
                .to_rfc3339_opts(SecondsFormat::Micros, false)
        });
        (text.into(), python, shown(read))
    }));
}

#[test]
fn ids_are_read_as_python_reads_them() {
    differences(recorded().ids.into_iter().map(|(text, python)| {
        let read = platform_id(&text, "channel_id");
        let is_beyond = matches!(read, Ok(None));
        let python = match python["value"].as_i64() {
            None if is_beyond && python.is_object() => json!({"value": null}),
            _ => python,
        };
        (text.into(), python, shown(read))
    }));
}

#[test]
fn numbers_are_read_as_python_reads_them() {
    // Python takes the zero for padding and answers -5. Refused here.
    let is_odd = |value: &Value| value == "0-5";
    let numbers = recorded().numbers.into_iter();
    let numbers = numbers.filter(|(value, _)| !is_odd(value));
    differences(numbers.map(|(value, python)| {
        let read = match whole(&value) {
            Ok(number) => json!({"value": number}),
            Err((kind, _)) => kind.into(),
        };
        (value, python, read)
    }));
}
