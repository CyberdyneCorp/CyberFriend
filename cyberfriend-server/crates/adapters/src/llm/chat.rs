//! Chat completion over any OpenAI-compatible endpoint.
//!
//! What sits behind the base URL matters here: schema-constrained output and tool calling vary
//! between serving stacks. So the model's capabilities are declared, checked against what the
//! enabled stages need at construction, and the process refuses to start when one is missing,
//! naming it. An unknown model is assumed to do chat and nothing else: the alternative is malformed
//! JSON on request four hundred rather than a message at boot. [`OpenAICompatibleChat::probe`] is
//! the same check against the live endpoint.
//!
//! `complete_with_tools` returns the model's request to call a named tool, never a call. Two
//! details of it are wire-level and belong nowhere else: the function-calling API's name grammar,
//! which a server-qualified `server:tool` violates, and the arguments, which arrive as a JSON string
//! and are parsed here.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::{
    app::reasoning::{
        capabilities::{
            MissingCapabilityError, ModelCapability, Stage, required_capabilities,
            validate_model_capabilities,
        },
        ports::{
            ChatModel, JsonCompletion, TextCompletion, ToolCall, ToolCapableChat, ToolCompletion,
            ToolDefinition,
        },
    },
    pytext,
};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use super::{
    completion::{self, Completion, FunctionCall},
    endpoint::{ApiError, Backoff, Endpoint},
};

pub const CHAT_ONLY: [ModelCapability; 1] = [ModelCapability::Chat];
pub const FULL: [ModelCapability; 3] = ModelCapability::ALL;

/// A hint, not an authority. It covers models whose behaviour is known; anything else must be
/// declared by the deployment, because a self-hosted stack serving a model of the same name may not
/// support the same things.
const FULLY_CAPABLE: [&str; 5] = [
    "gpt-6-luna",
    "gpt-4o",
    "gpt-4o-mini",
    "gpt-4.1",
    "gpt-4.1-mini",
];

/// What a model is assumed to provide when nothing was declared.
pub fn capabilities_for(model: &str) -> BTreeSet<ModelCapability> {
    if FULLY_CAPABLE.contains(&model) {
        return FULL.into();
    }
    CHAT_ONLY.into()
}

pub const MAX_TOOL_NAME_CHARS: usize = 64;
const MAX_RETRIES: u32 = 5;

/// Each offered tool under a name the function-calling API accepts: wire name to offered name, in
/// the order offered.
///
/// That API takes letters, digits, underscore and dash, at most 64 characters, so `server:tool`
/// cannot go on the wire as it stands. The translation is reversed on the way in by what was
/// actually sent rather than by deriving it again.
pub fn wire_names<'a>(names: impl IntoIterator<Item = &'a str>) -> IndexMap<String, String> {
    let mut mapping = IndexMap::new();
    for name in names {
        let is_wirable = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        let wire = name.chars().map(|c| if is_wirable(c) { c } else { '_' });
        let mut base: String = wire.take(MAX_TOOL_NAME_CHARS).collect();
        if base.is_empty() {
            base = "tool".into();
        }
        // `issues:search` and `issues_search` flatten onto one wire name. Letting them collide would
        // hand a call to whichever was offered first, so the second is made distinct.
        let mut wire = base.clone();
        let mut suffix = 2;
        while mapping.contains_key(&wire) {
            let tail = format!("_{suffix}");
            wire = pytext::head(&base, MAX_TOOL_NAME_CHARS - tail.len()).to_owned() + &tail;
            suffix += 1;
        }
        mapping.insert(wire, name.to_owned());
    }
    mapping
}

/// What is deployed behind the endpoint, and what it is used for.
#[derive(Clone, Debug)]
pub struct ChatConfig {
    pub model: String,
    pub stages: Vec<Stage>,
    /// `None` to assume what is known about the model.
    pub provides: Option<BTreeSet<ModelCapability>>,
    /// The cheaper model of [`OpenAICompatibleChat::scorer`]; the same one when `None`.
    pub scoring_model: Option<String>,
}

impl ChatConfig {
    pub fn new(model: impl Into<String>, stages: impl Into<Vec<Stage>>) -> Self {
        Self {
            model: model.into(),
            stages: stages.into(),
            provides: None,
            scoring_model: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OpenAICompatibleChat {
    endpoint: Endpoint,
    model: String,
    scoring_model: String,
    stages: Vec<Stage>,
    provides: BTreeSet<ModelCapability>,
}

impl OpenAICompatibleChat {
    /// Fails here, naming the capability, rather than in the middle of a request.
    pub fn new(endpoint: Endpoint, config: ChatConfig) -> Result<Self, MissingCapabilityError> {
        let model = config.model;
        let provides = config.provides.unwrap_or_else(|| capabilities_for(&model));
        validate_model_capabilities(&model, &provides, &config.stages)?;
        let scoring_model = config.scoring_model.filter(|name| !name.is_empty());
        Ok(Self {
            endpoint,
            scoring_model: scoring_model.unwrap_or_else(|| model.clone()),
            model,
            stages: config.stages,
            provides,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn provides(&self) -> &BTreeSet<ModelCapability> {
        &self.provides
    }

    /// The same endpoint and capabilities, for another model and stage.
    fn handle(&self, model: &str, stage: Stage) -> Result<Self, MissingCapabilityError> {
        let config = ChatConfig {
            provides: Some(self.provides.clone()),
            scoring_model: Some(self.scoring_model.clone()),
            ..ChatConfig::new(model, [stage])
        };
        Self::new(self.endpoint.clone(), config)
    }

    /// A cheaper handle on the same provider. Scoring fires once per surviving candidate and needs
    /// none of the deliberation the main judge does.
    pub fn scorer(&self) -> Result<Self, MissingCapabilityError> {
        self.handle(&self.scoring_model, Stage::Score)
    }

    /// The same model, declared for a stage that calls tools.
    ///
    /// Built at startup by a composition root that federates tools, so a model that cannot call them
    /// is refused there rather than by an endpoint's 400 on the first question that routes one.
    pub fn tool_calling_handle(&self) -> Result<Self, MissingCapabilityError> {
        self.handle(&self.model, Stage::FederatedTools)
    }

    /// Verifies that the live endpoint does what was declared, for the capabilities the enabled
    /// stages need.
    pub async fn probe(&self) -> anyhow::Result<()> {
        let needed = required_capabilities(&self.stages);
        if needed.contains(&ModelCapability::StructuredOutput) {
            self.probe_structured_output().await?;
        }
        if needed.contains(&ModelCapability::ToolCalling) {
            self.probe_tool_calling().await?;
        }
        Ok(())
    }

    async fn probe_structured_output(&self) -> anyhow::Result<()> {
        let schema = json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean"}},
            "required": ["ok"],
            "additionalProperties": false,
        });
        let system = "Reply in the given schema.";
        let answer = self
            .complete_json(system, "Return ok as true.", &schema, "capability_probe")
            .await?;
        if !answer.data.contains_key("ok") {
            return Err(self.missing(format!(
                "ignored the response schema; {} is not available",
                ModelCapability::StructuredOutput.as_str()
            )));
        }
        Ok(())
    }

    async fn probe_tool_calling(&self) -> anyhow::Result<()> {
        let parameters = json!({"type": "object", "properties": {}});
        let mut body = json!({
            "model": self.model,
            "messages": [{"role": "user", "content": "Call the ping tool."}],
        });
        completion::switch_reasoning_off(&mut body);
        body["temperature"] = json!(0.0);
        body["tools"] = json!([tool_param(
            "ping",
            "Answer a capability probe.",
            &parameters
        )]);
        let answer = Completion(self.endpoint.post(completion::PATH, &body).await?);
        if !answer.has_tool_calls() {
            return Err(self.missing(format!(
                "did not emit a tool call; {} is not available",
                ModelCapability::ToolCalling.as_str()
            )));
        }
        Ok(())
    }

    fn missing(&self, detail: impl AsRef<str>) -> anyhow::Error {
        let model = &self.model;
        MissingCapabilityError(format!("model '{model}' {}", detail.as_ref())).into()
    }

    /// The answer to one request, with `extra` fields beside the messages and the model.
    async fn ask(&self, system: &str, user: &str, extra: Value) -> Result<Completion, ApiError> {
        let mut body = json!({
            "model": self.model,
            "messages": completion::messages(system, user),
        });
        // The order in which the vendor's SDK writes the fields.
        completion::switch_reasoning_off(&mut body);
        let mut extra = extra;
        for (name, value) in [
            ("response_format", extra["response_format"].take()),
            ("temperature", json!(0.0)),
            ("tool_choice", extra["tool_choice"].take()),
            ("tools", extra["tools"].take()),
        ] {
            if !value.is_null() {
                body[name] = value;
            }
        }
        let mut backoff = Backoff::new();
        let mut attempt = 1;
        loop {
            match self.endpoint.post(completion::PATH, &body).await {
                Err(error) if error.may_pass() && attempt < MAX_RETRIES => {
                    warn!(attempt, error = error.name(), "chat.retry");
                }
                answer => return Ok(Completion(answer?)),
            }
            backoff.wait().await;
            attempt += 1;
        }
    }

    fn content<'a>(&self, answer: &'a Completion) -> anyhow::Result<&'a str> {
        let content = answer.content();
        content.ok_or_else(|| self.missing("returned no choices"))
    }

    fn tool_call(
        &self,
        answer: &Completion,
        offered: &IndexMap<String, String>,
    ) -> anyhow::Result<Option<ToolCall>> {
        if !answer.has_tool_calls() {
            return Ok(None);
        }
        let calls = answer.function_calls();
        let Some(first) = calls.first() else {
            // A provider extension we did not ask for. Not something to guess at.
            warn!(model = self.model, "chat.tool_call_unrecognised");
            return Ok(None);
        };
        if calls.len() > 1 {
            // One call per turn: the confirmation shows a person one tool and one set of arguments.
            let dropped = calls.len() - 1;
            info!(model = self.model, dropped, "chat.tool_calls_dropped");
        }
        // A name we cannot place is returned unchanged, so the invoke-time gate refuses an unknown
        // tool instead of this module inventing a plausible one.
        let name = offered.get(first.name).map_or(first.name, String::as_str);
        Ok(Some(ToolCall {
            name: name.to_owned(),
            arguments: self.arguments(first)?.into_iter().collect(),
            call_id: first.id.to_owned(),
        }))
    }

    /// The arguments, which the API sends as a JSON string.
    fn arguments(&self, call: &FunctionCall<'_>) -> anyhow::Result<Map<String, Value>> {
        let (tool, text) = (call.name, pytext::strip(call.arguments));
        if text.is_empty() {
            // OpenAI sends "{}" for a call with no arguments; some proxies send nothing at all.
            return Ok(Map::new());
        }
        match serde_json::from_str(text) {
            Ok(Value::Object(arguments)) => Ok(arguments),
            // Reported rather than coerced: a list passed on as a mapping would fail as the tool's
            // problem, not the endpoint's.
            Ok(other) => Err(self.missing(format!(
                "returned {} rather than an object as arguments for '{tool}'",
                type_name(&other)
            ))),
            Err(_) => Err(self.missing(format!(
                "returned arguments for '{tool}' that are not JSON; the endpoint does not honour {}",
                ModelCapability::ToolCalling.as_str()
            ))),
        }
    }
}

fn tool_param(name: &str, description: &str, parameters: &Value) -> Value {
    json!({
        "type": "function",
        "function": {"name": name, "description": description, "parameters": parameters},
    })
}

/// How Python names the type of a JSON value.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

#[async_trait]
impl ChatModel for OpenAICompatibleChat {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        let format = json!({
            "type": "json_schema",
            "json_schema": {"name": schema_name, "schema": schema, "strict": true},
        });
        let extra = json!({"response_format": format});
        let answer = self.ask(system, user, extra).await?;
        let data = match serde_json::from_str(self.content(&answer)?) {
            Ok(Value::Object(data)) => data,
            Ok(other) => {
                return Err(self.missing(format!(
                    "returned {} rather than an object for schema '{schema_name}'",
                    type_name(&other)
                )));
            }
            Err(_) => {
                return Err(self.missing(format!(
                    "returned output that is not JSON for schema '{schema_name}'; the endpoint \
                     does not honour {}",
                    ModelCapability::StructuredOutput.as_str()
                )));
            }
        };
        let (prompt_tokens, completion_tokens) = answer.usage().unwrap_or_default();
        Ok(JsonCompletion {
            data,
            prompt_tokens,
            completion_tokens,
            model: self.model.clone(),
        })
    }

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        let answer = self.ask(system, user, json!({})).await?;
        let (prompt_tokens, completion_tokens) = answer.usage().unwrap_or_default();
        Ok(TextCompletion {
            text: self.content(&answer)?.to_owned(),
            prompt_tokens,
            completion_tokens,
            model: self.model.clone(),
        })
    }

    /// Answers, or asks for one of `tools` to be called.
    ///
    /// The capability is checked before anything is sent and before the empty case: a model that
    /// cannot call tools on the federated path is a misconfiguration whether or not this question
    /// routed one. Only the plain function-calling API is used, since the endpoint may be a proxy
    /// that silently ignores more than that.
    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        if !self.provides.contains(&ModelCapability::ToolCalling) {
            return Err(self.missing(format!(
                "was not declared to provide {}, which this call requires",
                ModelCapability::ToolCalling.as_str()
            )));
        }
        if tools.is_empty() {
            // Not an empty `tools` array on the wire: some endpoints reject one.
            let answer = self.complete_text(system, user).await?;
            return Ok(ToolCompletion {
                text: answer.text,
                call: None,
                prompt_tokens: answer.prompt_tokens,
                completion_tokens: answer.completion_tokens,
                model: answer.model,
            });
        }
        let offered = wire_names(tools.iter().map(|tool| tool.name.as_str()));
        // Paired by position: two tools that share a name still go out as two functions.
        let params = offered.keys().zip(tools).map(|(wire, tool)| {
            // An unstated schema is sent as an unconstrained object, never as "no arguments":
            // telling a model a search tool takes nothing produces a call that can only fail.
            let parameters = if tool.input_schema.is_empty() {
                json!({"type": "object"})
            } else {
                Value::Object(tool.input_schema.clone())
            };
            tool_param(wire, &tool.description, &parameters)
        });
        // "auto", not "required": forcing a call would turn every federated run into an outbound
        // request, which is the opposite of what the egress boundary is for.
        let extra = json!({"tool_choice": "auto", "tools": params.collect::<Vec<_>>()});
        let answer = self.ask(system, user, extra).await?;
        let (prompt_tokens, completion_tokens) = answer.usage().unwrap_or_default();
        Ok(ToolCompletion {
            text: self.content(&answer)?.to_owned(),
            call: self.tool_call(&answer, &offered)?,
            prompt_tokens,
            completion_tokens,
            model: self.model.clone(),
        })
    }
}

impl ToolCapableChat for OpenAICompatibleChat {
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError> {
        Ok(Arc::new(self.tool_calling_handle()?))
    }
}
