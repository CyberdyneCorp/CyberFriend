//! Structured logging, shared by every entrypoint: one JSON object per line on standard output.
//!
//! A line holds the event's own fields, then `event`, `level` and `timestamp`.
//!
//! Several providers take their key in the URL (Infura in the path, SerpApi in the query), so a
//! URL in a log line is a credential in a log line. HTTP libraries are therefore kept from logging
//! their requests, and whatever URL still arrives, usually inside an error message, loses the
//! parts that can hold a secret.
use std::{fmt, sync::LazyLock};

use chrono::{SecondsFormat, Utc};
use regex::{Captures, Regex};
use serde_json::{Map, Value};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
    level_filters::LevelFilter,
};
use tracing_subscriber::{
    Layer,
    filter::Targets,
    fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter, format::Writer},
    layer::SubscriberExt,
    registry::LookupSpan,
};

/// Libraries whose request and connection logs name URLs, and `rmcp`, which writes whole messages,
/// personal results included. `WARN` keeps their errors.
pub const QUIET_TARGETS: [&str; 7] = [
    "reqwest",
    "hyper",
    "hyper_util",
    "h2",
    "rustls",
    "tower_http",
    "rmcp",
];

/// Installs the process-wide logger. Fails if there is one already.
pub fn configure(level: Level) -> anyhow::Result<()> {
    tracing::subscriber::set_global_default(subscriber(level, std::io::stdout))?;
    Ok(())
}

/// What [`configure`] installs, writing to `writer`.
pub fn subscriber<W>(level: Level, writer: W) -> impl Subscriber + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let lines = tracing_subscriber::fmt::layer()
        .event_format(JsonLine)
        .with_writer(writer);
    tracing_subscriber::registry().with(lines.with_filter(filter(level)))
}

pub fn filter(level: Level) -> Targets {
    let level = LevelFilter::from_level(level);
    let quiet = QUIET_TARGETS.map(|target| (target, level.min(LevelFilter::WARN)));
    Targets::new().with_default(level).with_targets(quiet)
}

struct JsonLine;

impl<S, N> FormatEvent<S, N> for JsonLine
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'w> FormatFields<'w> + 'static,
{
    fn format_event(
        &self,
        _: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let mut line = Line::default();
        event.record(&mut line);
        let timestamp = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
        let mut fields = line.fields;
        fields.insert("event".into(), line.message.into());
        fields.insert("level".into(), level_name(event.metadata().level()).into());
        fields.insert("timestamp".into(), timestamp.into());
        writeln!(
            writer,
            "{}",
            redact_urls(&Value::Object(fields).to_string())
        )
    }
}

fn level_name(level: &Level) -> &'static str {
    match *level {
        Level::ERROR => "error",
        Level::WARN => "warning",
        Level::INFO => "info",
        _ => "debug",
    }
}

#[derive(Default)]
struct Line {
    message: String,
    fields: Map<String, Value>,
}

impl Line {
    fn put(&mut self, field: &Field, value: impl Into<Value>) {
        self.fields.insert(field.name().to_owned(), value.into());
    }
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let text = format!("{value:?}");
        if field.name() == "message" {
            self.message = text;
        } else {
            self.put(field, text);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, value);
    }
}

const REDACTED: &str = "[redacted]";

/// A URL of any scheme, up to what would end it in prose or in a JSON string.
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x) (?P<scheme> [A-Za-z][A-Za-z0-9+.-]* :// )
                (?P<userinfo> [^\s"\\<>/?\#]* @ )?
                (?P<host> [^\s"\\<>/?\#]* )
                (?P<path> [^\s"\\<>?\#]* )
                (?P<query> [?\#] [^\s"\\<>]* )?"#,
    )
    .expect("valid pattern")
});

/// Long enough to be a key. Identifiers made of digits alone are kept: they are not secret, and
/// a line about an attachment is useless without them.
static KEY_LIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[A-Za-z0-9_%~+=-]{20,}").expect("valid pattern"));

/// `text` with every URL reduced to what identifies the resource: no user, password, query or
/// fragment, and no part of the path that looks like a key.
pub fn redact_urls(text: &str) -> String {
    let url = |found: &Captures<'_>| {
        let mut kept = found["scheme"].to_owned();
        if found.name("userinfo").is_some() {
            kept.push_str(REDACTED);
            kept.push('@');
        }
        kept.push_str(&found["host"]);
        kept.push_str(&KEY_LIKE.replace_all(&found["path"], redact_key));
        if let Some(query) = found.name("query") {
            kept.push_str(&query.as_str()[..1]);
            kept.push_str(REDACTED);
        }
        kept
    };
    URL.replace_all(text, url).into_owned()
}

fn redact_key(found: &Captures<'_>) -> String {
    let run = &found[0];
    if run.bytes().all(|b| b.is_ascii_digit()) {
        run.to_owned()
    } else {
        REDACTED.to_owned()
    }
}
