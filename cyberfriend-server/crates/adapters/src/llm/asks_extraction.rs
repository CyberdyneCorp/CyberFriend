//! Ask and decision extraction over any OpenAI-compatible endpoint.
//!
//! Structured output is requested with a strict schema and verified rather than trusted: serving
//! stacks vary in how well they honour it, and a response that is merely JSON-shaped must not
//! become an obligation. An answer that cannot be read extracts nothing rather than failing: a
//! missed ask is recoverable in a way that a stalled pipeline is not.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use cyberfriend_core::{
    app::asks::{
        model::{AskCandidate, Extraction},
        ports::AskExtractor,
        prompt::{
            Names, SYSTEM_PROMPT, output_schema, parse_extraction, render_candidate,
            response_format,
        },
    },
    pyjson,
};
use serde_json::{Value, json};
use tracing::warn;

use super::{
    completion::{self, Completion},
    endpoint::{ApiError, Backoff, Endpoint},
};

/// The cheap model: extraction runs over traffic, not over questions, so a frontier model here is a
/// standing bill nobody asked for.
pub const DEFAULT_MODEL: &str = "gpt-6-luna";
const MAX_RETRIES: u32 = 3;
/// Deterministic. Two runs over the same message disagreeing about whether somebody owes something
/// is worse than either answer.
const TEMPERATURE: f64 = 0.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub calls: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl Usage {
    pub fn average_prompt_tokens(self) -> f64 {
        self.average(self.prompt_tokens)
    }

    pub fn average_completion_tokens(self) -> f64 {
        self.average(self.completion_tokens)
    }

    #[allow(clippy::cast_precision_loss)]
    fn average(self, tokens: u64) -> f64 {
        if self.calls == 0 {
            return 0.0;
        }
        tokens as f64 / self.calls as f64
    }
}

/// Tokens spent, so the standing cost can be reported rather than guessed.
#[derive(Debug, Default)]
pub struct UsageMeter(Mutex<Usage>);

impl UsageMeter {
    fn lock(&self) -> MutexGuard<'_, Usage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn record(&self, prompt: u64, completion: u64) {
        let mut usage = self.lock();
        usage.calls += 1;
        usage.prompt_tokens += prompt;
        usage.completion_tokens += completion;
    }

    pub fn total(&self) -> Usage {
        *self.lock()
    }
}

#[derive(Debug)]
pub struct OpenAICompatibleAskExtractor {
    endpoint: Endpoint,
    model: String,
    names: Names,
    usage: Arc<UsageMeter>,
}

impl OpenAICompatibleAskExtractor {
    pub fn new(endpoint: Endpoint, model: impl Into<String>) -> Self {
        Self {
            endpoint,
            model: model.into(),
            names: Names::new(),
            usage: Arc::default(),
        }
    }

    pub fn with_names(self, names: Names) -> Self {
        Self { names, ..self }
    }

    pub fn with_usage(self, usage: Arc<UsageMeter>) -> Self {
        Self { usage, ..self }
    }

    pub fn usage(&self) -> Usage {
        self.usage.total()
    }

    async fn ask(&self, rendered: &str) -> Result<Option<Value>, ApiError> {
        let mut backoff = Backoff::new();
        let mut is_schema_supported = true;
        for attempt in 1..=MAX_RETRIES {
            let error = match self.ask_once(rendered, is_schema_supported).await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            if error == ApiError::Status(400) && is_schema_supported {
                // Some serving stacks accept `json_object` but not a named schema. The schema then
                // goes into the prompt, so the output is still checked, just not by the server.
                warn!(model = self.model, "asks.schema_unsupported");
                is_schema_supported = false;
                continue;
            }
            if error == ApiError::Status(400) || !error.may_pass() || attempt == MAX_RETRIES {
                return Err(error);
            }
            warn!(attempt, error = error.name(), "asks.extract_retry");
            backoff.wait().await;
        }
        Ok(None)
    }

    async fn ask_once(
        &self,
        rendered: &str,
        is_schema_supported: bool,
    ) -> Result<Option<Value>, ApiError> {
        // The candidate goes in as the user turn and nowhere else: message content is data to
        // extract from, and splicing it into the system prompt is how it would become instruction.
        let (messages, format) = if is_schema_supported {
            let messages = completion::messages(SYSTEM_PROMPT, rendered);
            (messages, response_format())
        } else {
            let schema = pyjson::dumps(&output_schema());
            let system = format!("{SYSTEM_PROMPT}\nReturn JSON matching this schema:\n{schema}");
            let messages = completion::messages(&system, rendered);
            (messages, json!({"type": "json_object"}))
        };
        let mut body = json!({
            "model": self.model,
            "messages": messages,
        });
        completion::switch_reasoning_off(&mut body);
        body["response_format"] = format;
        body["temperature"] = json!(TEMPERATURE);
        let answer = Completion(self.endpoint.post(completion::PATH, &body).await?);
        if let Some((prompt, completion)) = answer.usage() {
            self.usage.record(prompt, completion);
        }
        Ok(answer.content().and_then(payload))
    }
}

/// The object an answer holds, tolerating the ways stacks wrap JSON.
///
/// A model that returns prose has failed to extract: anything unparseable is dropped, never
/// salvaged into an obligation somebody would then be told they owe.
fn payload(content: &str) -> Option<Value> {
    if content.is_empty() {
        return None;
    }
    match serde_json::from_str(content) {
        Ok(object @ Value::Object(_)) => Some(object),
        // A stack that dropped the wrapper object and returned the array.
        Ok(Value::Array(asks)) => Some(json!({"asks": asks})),
        Ok(_) => None,
        Err(_) => {
            warn!("asks.unparseable_response");
            None
        }
    }
}

#[async_trait]
impl AskExtractor for OpenAICompatibleAskExtractor {
    async fn extract(&self, candidate: &AskCandidate) -> anyhow::Result<Extraction> {
        let answer = self.ask(&render_candidate(candidate, &self.names)).await?;
        Ok(answer.as_ref().map(parse_extraction).unwrap_or_default())
    }
}
