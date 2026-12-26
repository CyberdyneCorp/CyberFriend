//! The reasoning layer's federated surface, backed by the router and the guard.
//!
//! It lives here because this is the one place allowed to know both sides. The loop sees a port that
//! answers a question with names and takes a call back; the permits and sessions stay on this side.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::{
    mcp_client::{
        client::Federation,
        invoker::{GuardedInvoker, InvocationOutcome},
        routing::ToolRouter,
    },
    web::{
        query::{ARG_QUERY, web_arguments},
        results::source_system_for,
    },
};
use cyberfriend_core::app::{
    authorization::InvocationRequest,
    confirmation::{DEFAULT_CONFIRMATION_ROUNDS, with_confirmation},
    reasoning::{
        evidence::SOURCE_WEB,
        ports::{
            ExternalTool, FederatedSurface, ToolCompletion, ToolDefinition, ToolOutcome,
            ToolSurface,
        },
        stages::ModelToolProposer,
    },
};
use serde_json::Value;

/// Offering and invoking are one object on purpose. The check at invocation asks whether this run was
/// offered the tool, and answers by routing the *question* again: the loop never holds the offer that
/// decides its own call.
pub struct RoutedToolSurface {
    router: ToolRouter,
    federation: Arc<Federation>,
    invoker: Arc<GuardedInvoker>,
    /// `None` when the deployed model cannot call tools. Runs are still offered them, so an operator
    /// reading the record sees that the federation is there, and never ask for one.
    proposer: Option<ModelToolProposer>,
}

impl RoutedToolSurface {
    pub fn new(
        router: ToolRouter,
        federation: Arc<Federation>,
        invoker: Arc<GuardedInvoker>,
        proposer: Option<ModelToolProposer>,
    ) -> Self {
        Self {
            router,
            federation,
            invoker,
            proposer,
        }
    }
}

impl ToolSurface for RoutedToolSurface {
    fn offer(&self, question: &str) -> Vec<ExternalTool> {
        let routed = self.router.route(question, self.federation.registration());
        let offered = routed.tools.into_iter().map(|tool| ExternalTool {
            qualified_name: tool.permit.qualified_name,
            server: tool.permit.server,
            description: tool.description,
            // A name without an argument shape is a tool the model can only guess at, and a guessed
            // call is one the egress guard refuses.
            input_schema: tool.input_schema,
        });
        offered.collect()
    }

    fn federated(&self) -> Option<&dyn FederatedSurface> {
        Some(self)
    }
}

#[async_trait]
impl FederatedSurface for RoutedToolSurface {
    async fn propose(
        &self,
        question: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        match &self.proposer {
            Some(proposer) => proposer.propose(question, tools).await,
            None => Ok(ToolCompletion::default()),
        }
    }

    /// Authorizes, calls and audits, through the one door.
    ///
    /// A mutating call comes back refused, with a prompt for the person who asked. It is put to them,
    /// and then the same door is tried again, so the gate re-checks the arguments about to be sent.
    async fn invoke(&self, request: InvocationRequest) -> anyhow::Result<ToolOutcome> {
        let routed = self
            .router
            .route(&request.question, self.federation.registration());
        let call = with_call_site_arguments(request);
        let outcome = with_confirmation(
            || self.invoker.invoke(&call, &routed),
            |attempt: &InvocationOutcome| attempt.prompt.clone(),
            DEFAULT_CONFIRMATION_ROUNDS,
        )
        .await?;
        let Some(result) = outcome.result.as_ref().filter(|result| result.ok()) else {
            return Ok(ToolOutcome {
                detail: refusal_detail(&outcome),
                ..ToolOutcome::default()
            });
        };
        // Web providers are one source system: a reader needs to know "the internet", not which
        // vendor answered. Everything else is named by its own server.
        let source = source_system_for(&call.qualified_name).unwrap_or(&result.server);
        Ok(ToolOutcome {
            invoked: true,
            source_system: source.to_owned(),
            // The federation's own fenced form, the only one a prompt may be given.
            text: result.as_evidence().body,
            attribution: result.attribution(),
            detail: result.notice().unwrap_or_default(),
        })
    }
}

/// Supplies the argument a web tool needs and the model is never shown.
///
/// A web provider checks its query against the asker's own words, so it needs both. A model that
/// wrote both halves of that comparison would be comparing nothing.
fn with_call_site_arguments(request: InvocationRequest) -> InvocationRequest {
    if source_system_for(&request.qualified_name) != Some(SOURCE_WEB) {
        return request;
    }
    let proposed = request.arguments.get(ARG_QUERY).and_then(Value::as_str);
    let arguments = web_arguments(&request.question, proposed.unwrap_or_default());
    InvocationRequest {
        arguments,
        ..request
    }
}

/// Why a call produced nothing. For the operator's record only: it describes the guard, and the one
/// reader who must not have that is the one trying to get past it.
fn refusal_detail(outcome: &InvocationOutcome) -> String {
    match outcome.decision.refusal {
        Some(refusal) => refusal.as_str().to_owned(),
        None => outcome.notice().unwrap_or_else(|| "no result".to_owned()),
    }
}
