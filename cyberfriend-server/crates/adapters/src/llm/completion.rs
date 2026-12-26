//! What a chat completion says, read out of the JSON the endpoint returned.
//!
//! Endpoints differ in which fields they leave out, so everything here is optional and a missing
//! field reads as absent rather than failing the answer.
use serde_json::{Value, json};

pub(super) const PATH: &str = "/chat/completions";

pub(super) fn messages(system: &str, user: &str) -> Value {
    json!([
        {"role": "system", "content": system},
        {"role": "user", "content": user},
    ])
}

/// A tool call in the function shape.
pub(super) struct FunctionCall<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub arguments: &'a str,
}

pub(super) struct Completion(pub(super) Value);

impl Completion {
    /// The first choice's message, or `None` when the endpoint returned no choices.
    fn message(&self) -> Option<&Value> {
        Some(&self.0["choices"].as_array()?.first()?["message"])
    }

    pub(super) fn content(&self) -> Option<&str> {
        Some(self.message()?["content"].as_str().unwrap_or_default())
    }

    pub(super) fn has_tool_calls(&self) -> bool {
        !self.tool_calls().is_empty()
    }

    fn tool_calls(&self) -> &[Value] {
        let calls = self.message().and_then(|m| m["tool_calls"].as_array());
        calls.map(Vec::as_slice).unwrap_or_default()
    }

    pub(super) fn function_calls(&self) -> Vec<FunctionCall<'_>> {
        self.tool_calls().iter().filter_map(function_call).collect()
    }

    /// Prompt and completion tokens, when the endpoint counted them.
    pub(super) fn usage(&self) -> Option<(u64, u64)> {
        let usage = self.0["usage"].as_object()?;
        let count = |name| usage.get(name).and_then(Value::as_u64).unwrap_or_default();
        Some((count("prompt_tokens"), count("completion_tokens")))
    }
}

fn function_call(call: &Value) -> Option<FunctionCall<'_>> {
    let function = &call["function"];
    Some(FunctionCall {
        id: call["id"].as_str().unwrap_or_default(),
        name: function["name"].as_str()?,
        arguments: function["arguments"].as_str().unwrap_or_default(),
    })
}
