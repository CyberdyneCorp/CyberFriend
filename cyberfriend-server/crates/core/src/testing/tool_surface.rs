//! A federated tool surface whose proposal and outcome are scripted.
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use super::Shared;
use crate::app::{
    authorization::InvocationRequest,
    reasoning::ports::{
        ExternalTool, FederatedSurface, ToolCall, ToolCompletion, ToolDefinition, ToolOutcome,
        ToolSurface,
    },
};

/// `value`, which must be an object.
pub fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        other => panic!("not an object: {other}"),
    }
}

pub fn issues() -> ExternalTool {
    ExternalTool {
        description: "search the issue tracker".into(),
        input_schema: object(
            json!({"type": "object", "properties": {"query": {"type": "string"}}}),
        ),
        ..ExternalTool::new("issues:search", "issues")
    }
}

pub fn wants_search() -> ToolCompletion {
    ToolCompletion {
        call: Some(ToolCall {
            name: "issues:search".into(),
            arguments: object(json!({"query": "deploys"})),
            call_id: "c1".into(),
        }),
        prompt_tokens: 40,
        ..ToolCompletion::default()
    }
}

pub fn found(text: &str) -> ToolOutcome {
    ToolOutcome {
        invoked: true,
        source_system: "issues".into(),
        text: text.into(),
        attribution: "issue tracker".into(),
        ..ToolOutcome::default()
    }
}

/// Proposal and outcome are scripted; an `Err` is a failure with that text. `events` is shared with
/// the retrieval, because "chosen before anything was retrieved" is a claim about sequence.
pub struct ScriptedSurface {
    pub tools: Vec<ExternalTool>,
    /// Without it this is a deployment whose model cannot call tools.
    pub can_call: bool,
    pub completion: Result<ToolCompletion, &'static str>,
    pub outcome: Result<ToolOutcome, &'static str>,
    pub events: Shared<Vec<&'static str>>,
    pub proposed: Shared<Vec<(String, Vec<String>)>>,
    pub invocations: Shared<Vec<InvocationRequest>>,
}

impl Default for ScriptedSurface {
    fn default() -> Self {
        Self {
            tools: vec![issues()],
            can_call: true,
            completion: Ok(wants_search()),
            outcome: Ok(found("ISSUE-12: the deploy was rolled back")),
            events: Shared::default(),
            proposed: Shared::default(),
            invocations: Shared::default(),
        }
    }
}

impl ScriptedSurface {
    pub fn returning(outcome: Result<ToolOutcome, &'static str>) -> Arc<Self> {
        Arc::new(Self {
            outcome,
            ..Self::default()
        })
    }

    pub fn offer_only() -> Arc<Self> {
        Arc::new(Self {
            can_call: false,
            ..Self::default()
        })
    }
}

impl ToolSurface for ScriptedSurface {
    fn offer(&self, _question: &str) -> Vec<ExternalTool> {
        self.tools.clone()
    }

    fn federated(&self) -> Option<&dyn FederatedSurface> {
        self.can_call.then_some(self as _)
    }
}

#[async_trait]
impl FederatedSurface for ScriptedSurface {
    async fn propose(
        &self,
        question: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        self.events.lock().push("propose");
        let names = tools.iter().map(|tool| tool.name.clone()).collect();
        self.proposed.lock().push((question.into(), names));
        self.completion.clone().map_err(anyhow::Error::msg)
    }

    async fn invoke(&self, request: InvocationRequest) -> anyhow::Result<ToolOutcome> {
        self.events.lock().push("invoke");
        self.invocations.lock().push(request);
        self.outcome.clone().map_err(anyhow::Error::msg)
    }
}
