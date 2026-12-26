//! What every console handler shares: refusals, bodies and field checks.
//!
//! No function here echoes a submitted value back. The likeliest bad value on this surface is a
//! credential pasted into the wrong box, and a refusal that quoted it would put it into an error
//! body and into whatever logs the response.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use cyberfriend_core::{pynumber, pytext};
use serde_json::{Map, Value, json};

use crate::{
    admin::{auth::Actor, http},
    composition::whole_number,
};

/// A request the console will not carry out, with the status to send.
///
/// An error, not a value: a handler that decided to refuse cannot carry on and write something. The
/// detail describes the rule and never quotes the request.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{detail}")]
pub struct Refused {
    pub detail: String,
    pub status: StatusCode,
}

impl Refused {
    pub fn new(detail: impl Into<String>) -> Self {
        Self::with_status(StatusCode::BAD_REQUEST, detail)
    }

    pub fn with_status(status: StatusCode, detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            status,
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        http::json(self.status, &json!({"error": self.detail}))
    }
}

pub type Body = Map<String, Value>;

/// The request's JSON object, or a refusal. No body at all reads as an empty object.
pub async fn body_of(request: &mut http::Request) -> Result<Body, Refused> {
    let raw = request.body().await?;
    if raw.is_empty() {
        return Ok(Body::new());
    }
    match serde_json::from_slice(&raw) {
        Ok(Value::Object(body)) => Ok(body),
        Ok(_) => Err(Refused::new("the request body must be a JSON object")),
        Err(_) => Err(Refused::new("the request body is not valid JSON")),
    }
}

/// A required, non-empty string field.
pub fn text_field(body: &Body, name: &str) -> Result<String, Refused> {
    let value = body.get(name).and_then(Value::as_str).map(pytext::strip);
    match value {
        Some(value) if !value.is_empty() => Ok(value.to_owned()),
        _ => Err(Refused::new(format!(
            "{name} is required and must be a non-empty string"
        ))),
    }
}

/// The `value` of a setting: a string, kept as typed. What it means is the setting's own business,
/// and the change record has to hold exactly this.
pub fn value_field(body: &Body) -> Result<String, Refused> {
    let value = body.get("value").and_then(Value::as_str);
    let value = value.ok_or_else(|| Refused::new("value is required and must be a string"))?;
    Ok(pytext::strip(value).to_owned())
}

/// A required boolean, not coerced from a string: `read_only` decides whether a tool may change
/// things outside CyberFriend, and every truthiness rule gets `"false"` wrong in the dangerous
/// direction.
pub fn flag_field(body: &Body, name: &str) -> Result<bool, Refused> {
    let value = body.get(name).and_then(Value::as_bool);
    value.ok_or_else(|| Refused::new(format!("{name} is required and must be true or false")))
}

/// A platform account or channel id, as a number or as text: ids are 64-bit, and a browser's numbers
/// lose precision above 2^53.
pub fn account_id(body: &Body, name: &str) -> Result<i64, Refused> {
    let id = match body.get(name) {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => whole_number(pytext::strip(text)),
        _ => None,
    };
    id.ok_or_else(|| Refused::new(format!("{name} must be a numeric account id")))
}

pub fn path_int(request: &http::Request, name: &str) -> Result<i64, Refused> {
    let id = whole_number(request.param(name));
    id.ok_or_else(|| Refused::new(format!("{name} must be a numeric id")))
}

/// A count or an id written in digits only. One beyond 64 bits reads as the largest there is.
pub fn natural(text: &str) -> Option<i64> {
    let text = pytext::strip(text);
    let is_digit = |c: char| pynumber::int(c.encode_utf8(&mut [0; 4])).is_some();
    let is_number = !text.is_empty() && text.chars().all(is_digit);
    is_number.then(|| pynumber::int(text).unwrap_or(i64::MAX))
}

/// A timestamp as ISO 8601, with microseconds only when there are any.
pub fn isoformat(at: DateTime<Utc>) -> String {
    let format = if at.timestamp_subsec_micros() == 0 {
        "%Y-%m-%dT%H:%M:%S+00:00"
    } else {
        "%Y-%m-%dT%H:%M:%S%.6f+00:00"
    };
    at.format(format).to_string()
}

pub fn moment(at: Option<DateTime<Utc>>) -> Option<String> {
    at.map(isoformat)
}

/// Who this request acts as, from its credential and from nothing else.
pub fn acting(request: &http::Request) -> anyhow::Result<Actor> {
    Ok(request.principal()?.actor())
}

/// A successful change, as the console reads it: what changed rather than a bare 200, because the
/// console renders the answer instead of fetching again.
pub fn changed(what: &str, detail: &str, extra: Value) -> Response {
    let mut payload = Map::from_iter([("changed".to_owned(), json!(what))]);
    if !detail.is_empty() {
        payload.insert("detail".to_owned(), json!(detail));
    }
    if let Value::Object(extra) = extra {
        payload.extend(extra);
    }
    ok(&Value::Object(payload))
}

pub fn ok(body: &Value) -> Response {
    http::json(StatusCode::OK, body)
}
