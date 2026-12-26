//! The parameters each method takes, for the refusals that come before a method runs.
//!
//! The refusal says nothing but "Invalid request parameters", so all that matters here is which
//! requests get it.
use serde_json::{Map, Value};

use super::arguments::whole;

/// One of the two generations of the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    /// Up to 2025-11-25: a client introduces itself with `initialize`.
    Handshake,
    /// 2026-07-28: each request carries everything, in `_meta`.
    PerRequest,
}

/// What the server does with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Serve,
    MethodNotFound,
    InvalidParams,
}

enum Shape {
    Text,
    OneOf(&'static [&'static str]),
    Whole,
    Flag,
    /// Text or a whole number.
    Token,
    Object,
    Fields(&'static [Field]),
    List(&'static Shape),
    Map(&'static Shape),
    Either(&'static [Shape]),
}

struct Field {
    name: &'static str,
    shape: Shape,
    /// Otherwise it may be absent or null.
    is_required: bool,
}

const fn must(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        is_required: true,
    }
}

const fn may(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        is_required: false,
    }
}

impl Shape {
    fn fits(&self, value: &Value) -> bool {
        match self {
            Self::Text => value.is_string(),
            Self::OneOf(known) => value.as_str().is_some_and(|text| known.contains(&text)),
            Self::Whole => whole(value).is_ok(),
            Self::Flag => is_flag(value),
            Self::Token => value.is_string() || whole(value).is_ok(),
            Self::Object => value.is_object(),
            Self::Fields(fields) => value.as_object().is_some_and(|given| fit(fields, given)),
            Self::List(item) => value
                .as_array()
                .is_some_and(|list| list.iter().all(|value| item.fits(value))),
            Self::Map(item) => value
                .as_object()
                .is_some_and(|map| map.values().all(|value| item.fits(value))),
            Self::Either(shapes) => shapes.iter().any(|shape| shape.fits(value)),
        }
    }
}

fn fit(fields: &[Field], given: &Map<String, Value>) -> bool {
    fields.iter().all(|field| match given.get(field.name) {
        None => !field.is_required,
        Some(Value::Null) if !field.is_required => true,
        Some(value) => field.shape.fits(value),
    })
}

fn is_flag(value: &Value) -> bool {
    const WORDS: [&str; 12] = [
        "0", "off", "f", "false", "n", "no", "1", "on", "t", "true", "y", "yes",
    ];
    match value {
        Value::Bool(_) => true,
        Value::Number(number) => matches!(number.as_f64(), Some(0.0 | 1.0)),
        Value::String(text) => WORDS.contains(&text.to_ascii_lowercase().as_str()),
        _ => false,
    }
}

const LEVELS: Shape = Shape::OneOf(&[
    "alert",
    "critical",
    "debug",
    "emergency",
    "error",
    "info",
    "notice",
    "warning",
]);

const ICON: Shape = Shape::Fields(&[
    may("mimeType", Shape::Text),
    may("sizes", Shape::List(&Shape::Text)),
    must("src", Shape::Text),
    may("theme", Shape::OneOf(&["light", "dark"])),
]);

const IMPLEMENTATION: Shape = Shape::Fields(&[
    may("description", Shape::Text),
    may("icons", Shape::List(&ICON)),
    must("name", Shape::Text),
    may("title", Shape::Text),
    must("version", Shape::Text),
    may("websiteUrl", Shape::Text),
]);

const FORM_AND_URL: Shape = Shape::Fields(&[may("form", Shape::Object), may("url", Shape::Object)]);
const CONTEXT_AND_TOOLS: Shape =
    Shape::Fields(&[may("context", Shape::Object), may("tools", Shape::Object)]);

const TASK_REQUESTS: Shape = Shape::Fields(&[
    may(
        "elicitation",
        Shape::Fields(&[may("create", Shape::Object)]),
    ),
    may(
        "sampling",
        Shape::Fields(&[may("createMessage", Shape::Object)]),
    ),
]);

const HANDSHAKE_CAPABILITIES: Shape = Shape::Fields(&[
    may("elicitation", FORM_AND_URL),
    may("experimental", Shape::Map(&Shape::Object)),
    may("roots", Shape::Fields(&[may("listChanged", Shape::Flag)])),
    may("sampling", CONTEXT_AND_TOOLS),
    may(
        "tasks",
        Shape::Fields(&[
            may("cancel", Shape::Object),
            may("list", Shape::Object),
            may("requests", TASK_REQUESTS),
        ]),
    ),
    may("extensions", Shape::Map(&Shape::Object)),
]);

const CAPABILITIES: Shape = Shape::Fields(&[
    may("elicitation", FORM_AND_URL),
    may("experimental", Shape::Map(&Shape::Object)),
    may("extensions", Shape::Map(&Shape::Object)),
    may("roots", Shape::Object),
    may("sampling", CONTEXT_AND_TOOLS),
]);

pub const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";

const HANDSHAKE_META: Field = may(
    "_meta",
    Shape::Fields(&[may("progressToken", Shape::Token)]),
);
const ENVELOPE: Field = must(
    "_meta",
    Shape::Fields(&[
        must(CAPABILITIES_KEY, CAPABILITIES),
        may("io.modelcontextprotocol/clientInfo", IMPLEMENTATION),
        may("io.modelcontextprotocol/logLevel", LEVELS),
        must(VERSION_KEY, Shape::Text),
        may("progressToken", Shape::Token),
    ]),
);

const COMPLETE: &[Field] = &[
    must(
        "argument",
        Shape::Fields(&[must("name", Shape::Text), must("value", Shape::Text)]),
    ),
    may(
        "context",
        Shape::Fields(&[may("arguments", Shape::Map(&Shape::Text))]),
    ),
    must(
        "ref",
        Shape::Either(&[
            Shape::Fields(&[
                must("name", Shape::Text),
                may("title", Shape::Text),
                must("type", Shape::OneOf(&["ref/prompt"])),
            ]),
            Shape::Fields(&[
                must("type", Shape::OneOf(&["ref/resource"])),
                must("uri", Shape::Text),
            ]),
        ]),
    ),
];
const INITIALIZE: &[Field] = &[
    must("capabilities", HANDSHAKE_CAPABILITIES),
    must("clientInfo", IMPLEMENTATION),
    must("protocolVersion", Shape::Text),
];
const PAGE: &[Field] = &[may("cursor", Shape::Text)];
const GET_PROMPT: &[Field] = &[
    may("arguments", Shape::Map(&Shape::Text)),
    must("name", Shape::Text),
];
const HANDSHAKE_CALL: &[Field] = &[
    may("arguments", Shape::Object),
    must("name", Shape::Text),
    may("task", Shape::Fields(&[may("ttl", Shape::Whole)])),
];
/// Answers to questions a tool asked back. No tool here asks any, so they are not looked into.
const ANSWERS: [Field; 2] = [
    may("inputResponses", Shape::Map(&Shape::Object)),
    may("requestState", Shape::Text),
];
const CALL: &[Field] = &[may("arguments", Shape::Object), must("name", Shape::Text)];
const URI: &[Field] = &[must("uri", Shape::Text)];
const LISTEN: &[Field] = &[must(
    "notifications",
    Shape::Fields(&[
        may("promptsListChanged", Shape::Flag),
        may("resourceSubscriptions", Shape::List(&Shape::Text)),
        may("resourcesListChanged", Shape::Flag),
        may("toolsListChanged", Shape::Flag),
    ]),
)];

/// The parameters of a method, and whether this server has it. `None`: the protocol does not.
fn method(era: Era, name: &str) -> Option<(&'static [Field], bool)> {
    let is_handshake = era == Era::Handshake;
    Some(match name {
        "initialize" if is_handshake => (INITIALIZE, true),
        "ping" if is_handshake => (&[], true),
        "logging/setLevel" if is_handshake => (const { &[must("level", LEVELS)] }, false),
        "resources/subscribe" | "resources/unsubscribe" if is_handshake => (URI, false),
        "tools/call" if is_handshake => (HANDSHAKE_CALL, true),
        "server/discover" if !is_handshake => (&[], true),
        "subscriptions/listen" if !is_handshake => (LISTEN, true),
        "tools/call" => (CALL, true),
        "completion/complete" => (COMPLETE, false),
        "prompts/get" => (GET_PROMPT, true),
        "resources/read" => (URI, true),
        "prompts/list" | "resources/list" | "resources/templates/list" | "tools/list" => {
            (PAGE, true)
        }
        _ => return None,
    })
}

/// Wrong parameters are reported also for a method that exists only in the protocol.
pub fn check(era: Era, name: &str, params: Option<&Map<String, Value>>) -> Verdict {
    let Some((fields, is_served)) = method(era, name) else {
        return Verdict::MethodNotFound;
    };
    let empty = Map::new();
    let given = params.unwrap_or(&empty);
    let general = match era {
        Era::Handshake => fit(&[HANDSHAKE_META], given),
        Era::PerRequest => fit(&[ENVELOPE], given) && fit(&ANSWERS, given),
    };
    if !general || !fit(fields, given) {
        Verdict::InvalidParams
    } else if is_served {
        Verdict::Serve
    } else {
        Verdict::MethodNotFound
    }
}

/// Whether `_meta` is in order: then what else is wrong is the method's business, not HTTP's.
pub fn has_valid_envelope(params: Option<&Map<String, Value>>) -> bool {
    params.is_some_and(|given| fit(&[ENVELOPE], given))
}

/// The parameters this server reads, without `_meta`. The others are not passed on: `rmcp` has its
/// own opinion on some that the Python release ignores.
pub fn needed(name: &str, params: Option<&Map<String, Value>>) -> Map<String, Value> {
    let names: &[&str] = match name {
        "initialize" => &["protocolVersion", "clientInfo"],
        "tools/call" => &["name", "arguments"],
        "prompts/get" => &["name"],
        "resources/read" => &["uri"],
        "subscriptions/listen" => &["notifications"],
        _ => &[],
    };
    let given = names.iter().filter_map(|&name| {
        let value = params?.get(name).filter(|value| !value.is_null())?;
        Some((name.to_owned(), value.clone()))
    });
    given.collect()
}
