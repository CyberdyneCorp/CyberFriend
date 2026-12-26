//! One Langfuse project: where it is, its keys, and the environment this process works in.
use std::{fmt, sync::Arc, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use serde_json::{Map, Value};
use tokio::time;

use crate::http::{HttpClient, HttpError, Request, Response};

#[derive(Clone)]
pub struct LangfuseProject {
    http: Arc<dyn HttpClient>,
    host: String,
    authorization: String,
    pub(super) environment: String,
    timeout: Option<Duration>,
}

impl fmt::Debug for LangfuseProject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LangfuseProject")
            .field("environment", &self.environment)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl LangfuseProject {
    pub fn new(http: Arc<dyn HttpClient>, host: &str, public_key: &str, secret_key: &str) -> Self {
        let keys = STANDARD.encode(format!("{public_key}:{secret_key}"));
        Self {
            http,
            host: host.trim_end_matches('/').to_owned(),
            authorization: format!("Basic {keys}"),
            environment: "production".into(),
            timeout: None,
        }
    }

    pub fn with_environment(self, environment: impl Into<String>) -> Self {
        Self {
            environment: environment.into(),
            ..self
        }
    }

    /// Replaces each adapter's own limit.
    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            ..self
        }
    }

    pub(super) fn url(&self, path: &str) -> String {
        format!("{}/api/public{path}", self.host)
    }

    /// Sends one request. Anything but a 2xx within the limit is an error.
    ///
    /// Bounded here as well as in the client: an export sits between writing the answer and
    /// returning it, and a ceiling that depends on a library honouring an argument is not one.
    pub(super) async fn send(
        &self,
        request: Request,
        limit: Duration,
    ) -> Result<Response, HttpError> {
        let limit = self.timeout.unwrap_or(limit);
        let request = request
            .header("authorization", &self.authorization)?
            .timeout(limit);
        let answer = time::timeout(limit, self.http.send(request)).await;
        answer.map_err(|_| HttpError::Timeout)??.successful()
    }
}

/// One JSON object as Langfuse lists them.
pub(super) type Row = Map<String, Value>;

/// The rows and the number of pages of one listed page.
pub(super) fn listed(body: &Row) -> Result<(Vec<Row>, i64), HttpError> {
    let rows = match body.get("data") {
        None | Some(Value::Null) => Vec::new(),
        Some(data) => serde_json::from_value(data.clone()).map_err(|_| HttpError::Json)?,
    };
    Ok((rows, total_pages(body)))
}

pub(super) fn total_pages(body: &Row) -> i64 {
    let meta = body.get("meta").and_then(Value::as_object);
    meta.map_or(0, |meta| integer(meta.get("totalPages")))
}

/// A field as text; empty when it is absent.
pub(super) fn text(row: &Row, field: &str) -> String {
    match row.get(field) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

pub(super) fn tags(row: &Row) -> Vec<&str> {
    let tags = row.get("tags").and_then(Value::as_array);
    tags.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// A number Langfuse writes as a number or as a decimal string, depending on its version.
pub(super) fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => cyberfriend_core::pynumber::float(text),
        _ => None,
    }
}

/// The whole part of a number; zero for anything that is none.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn integer(value: Option<&Value>) -> i64 {
    number(value).unwrap_or_default() as i64
}

pub(super) fn timestamp(row: &Row) -> Option<DateTime<Utc>> {
    let text = row.get("timestamp")?.as_str()?;
    if let Ok(moment) = DateTime::parse_from_rfc3339(text) {
        return Some(moment.to_utc());
    }
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f").ok();
    let day = || text.parse::<NaiveDate>().ok()?.and_hms_opt(0, 0, 0);
    Some(naive.or_else(day)?.and_utc())
}

/// `isoformat()`, with the offset written as `Z`.
pub(super) fn stamp(moment: DateTime<Utc>) -> String {
    moment.to_rfc3339_opts(precision(moment), true)
}

pub(super) fn isoformat(moment: DateTime<Utc>) -> String {
    moment.to_rfc3339_opts(precision(moment), false)
}

fn precision(moment: DateTime<Utc>) -> SecondsFormat {
    if moment.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    }
}
