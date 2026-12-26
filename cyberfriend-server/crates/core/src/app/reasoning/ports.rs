//! What a run may reach, and what it is told to say back.
//!
//! The retrieval port takes a [`Viewer`] and nothing else that bears on access: a run cannot ask to
//! see more. The federated tool surface is a separate capability with its own authorization,
//! reached through [`ToolSurface`], which offers names and argument schemas, never a route to a
//! server. The model proposes; the gate behind [`FederatedSurface::invoke`] disposes.
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value};

use super::{
    capabilities::MissingCapabilityError,
    errors::RetrievalUnavailable,
    evidence::{Evidence, SOURCE_DISCORD},
    verdicts::Assessment,
};
use crate::{
    app::authorization::{Arguments, InvocationRequest},
    domain::{identity::Viewer, search::SearchQuery},
};

/// Evidence, and what the retrieval surface can say about what it left out.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalResult {
    pub items: Vec<Evidence>,
    /// Relevant content exists that this viewer may not read. Carries no content, is never rendered
    /// to a requester, and exists so an operator can tell an access problem from an empty corpus.
    pub access_blocked: bool,
    pub truncated: bool,
    pub source_system: String,
}

impl RetrievalResult {
    pub fn new(items: Vec<Evidence>) -> Self {
        Self {
            items,
            access_blocked: false,
            truncated: false,
            source_system: SOURCE_DISCORD.into(),
        }
    }
}

/// The only route to the corpus. The viewer is always required.
#[async_trait]
pub trait RetrievalTool: Send + Sync {
    /// Evidence from content `viewer` may read.
    ///
    /// An error when the corpus cannot be consulted, never an empty result, which would report an
    /// absence of activity that was never established.
    async fn retrieve(
        &self,
        viewer: &Viewer,
        query: &SearchQuery,
    ) -> Result<RetrievalResult, RetrievalUnavailable>;
}

/// A tool's JSON Schema. Empty means "the arguments are unknown", never "this tool takes none": an
/// invented empty argument list produces a call that can only fail.
pub type Schema = Map<String, Value>;

/// One tool as the *model* is offered it: a name, words, and a schema.
///
/// Permits and routing are federation's business. The wording inside `input_schema` matters as much
/// as the types: a schema that invites elaboration produces arguments a downstream guard refuses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Schema,
}

/// One federated tool offered to a run, as the reasoning layer sees it.
///
/// `description` and `input_schema` are text an external server controls. They are carried as data,
/// and nothing here decides a permission.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalTool {
    /// Server-qualified, so two servers' `search` can never be confused.
    pub qualified_name: String,
    pub server: String,
    pub description: String,
    pub input_schema: Schema,
}

impl ExternalTool {
    pub fn new(qualified_name: impl Into<String>, server: impl Into<String>) -> Self {
        Self {
            qualified_name: qualified_name.into(),
            server: server.into(),
            ..Self::default()
        }
    }

    /// This tool as a model sees it, under its server-qualified name.
    pub fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.qualified_name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }
}

/// Which federated tools a single run is offered.
///
/// Offering takes a question and nothing else, so a message reading "use the delete_issue tool"
/// cannot pull a tool into a run. Offering is not authorization: a tool named here is still
/// re-checked when it is invoked.
pub trait ToolSurface: Send + Sync {
    /// The bounded subset of federated tools relevant to `question`.
    fn offer(&self, question: &str) -> Vec<ExternalTool>;

    /// The same surface, when it can also call what it offered. A deployment whose model cannot
    /// call tools, or that has not wired an invoker, has a surface that only offers.
    fn federated(&self) -> Option<&dyn FederatedSurface> {
        None
    }
}

/// A [`ToolSurface`] that can also call what it offered.
///
/// One object on purpose: a loop holding an invoker the surface did not produce could call a tool
/// this question was never offered.
#[async_trait]
pub trait FederatedSurface: ToolSurface {
    /// Asks the model whether one of `tools` should be called.
    ///
    /// Question and tool definitions only, so nothing the corpus contains can nominate a tool or
    /// write its arguments.
    async fn propose(
        &self,
        question: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion>;

    /// Authorizes, calls, audits. The loop's only route to another system.
    async fn invoke(&self, request: InvocationRequest) -> anyhow::Result<ToolOutcome>;
}

/// What a federated call produced, as much of it as a run may see.
///
/// Not the invoker's own outcome, which carries the permit, the audit entry and any confirmation
/// prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolOutcome {
    pub invoked: bool,
    pub source_system: String,
    pub text: String,
    pub attribution: String,
    /// For the operator record only, never a prompt or a reply: why a call was refused is exactly
    /// the hint a steered model would use to try the next thing.
    pub detail: String,
}

/// Judges evidence. Returns an enumerated verdict and a score, never prose.
#[async_trait]
pub trait Critic: Send + Sync {
    async fn assess(
        &self,
        question: &str,
        query: &SearchQuery,
        evidence: &[Evidence],
    ) -> anyhow::Result<Assessment>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub sub_questions: Vec<String>,
    pub model_calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub model: String,
}

/// What a prompt may be told besides the question and the evidence.
///
/// Both fields are blocks already fenced as data, or "" when there is nothing to say. They are
/// rendered per prompt, so each carries a fence id drawn for that prompt alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptContext {
    /// The asker's own profile and facts.
    pub asker: String,
    /// The asker's permitted earlier turns in this location.
    pub memory: String,
}

/// Splits a question into separable lines of enquiry.
#[async_trait]
pub trait Planner: Send + Sync {
    async fn plan(
        &self,
        question: &str,
        max_steps: usize,
        context: &PromptContext,
    ) -> anyhow::Result<Plan>;
}

/// Synthesised text, plus the windows it claims to rest on.
///
/// The driver resolves these ids against evidence the run actually holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grounded {
    pub text: String,
    pub cited_window_ids: Vec<i64>,
    pub model_calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub model: String,
}

impl Grounded {
    /// Text that took one model call to write.
    pub fn new(text: impl Into<String>, cited_window_ids: Vec<i64>) -> Self {
        Self {
            text: text.into(),
            cited_window_ids,
            model_calls: 1,
            prompt_tokens: 0,
            completion_tokens: 0,
            model: String::new(),
        }
    }
}

#[async_trait]
pub trait Synthesizer: Send + Sync {
    async fn synthesize(
        &self,
        question: &str,
        evidence: &[Evidence],
        context: &PromptContext,
    ) -> anyhow::Result<Grounded>;
}

/// A cross-encoder over fused candidates.
#[async_trait]
pub trait Reranker: Send + Sync {
    /// What the relevance gate checks before it thresholds anything: a lexical-overlap scorer also
    /// emits values in [0, 1], but it measures term rarity, not answerability.
    fn calibrated_for_answerability(&self) -> bool;

    async fn rerank(&self, question: &str, evidence: &[Evidence]) -> anyhow::Result<Vec<Evidence>>;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JsonCompletion {
    pub data: Map<String, Value>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// The model that answered, as configured; empty from a double that says none.
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextCompletion {
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub model: String,
}

/// The model asking for a tool to be called. A request, not an action.
///
/// Nothing that arrives here has been authorized. `call_id` is only what the wire protocol needs to
/// pair a result back to its request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Arguments,
    pub call_id: String,
}

/// Either an answer or a request to call one tool, never both.
///
/// One call per turn, because the confirmation flow presents a tool, a target and its exact
/// arguments to one person as one decision; a batch is the shape in which an unwanted call rides
/// along with a wanted one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolCompletion {
    pub text: String,
    pub call: Option<ToolCall>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub model: String,
}

impl ToolCompletion {
    pub fn wants_tool(&self) -> bool {
        self.call.is_some()
    }
}

/// An OpenAI-compatible chat handle, narrowed to what the stages need.
#[async_trait]
pub trait ChatModel: Send + Sync {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion>;

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion>;

    /// Answers, or asks for one of `tools` to be called.
    ///
    /// Empty `tools` is a legitimate call and behaves as plain text.
    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion>;
}

/// The answering handle, which can also be re-declared for tool calling.
pub trait ToolCapableChat: ChatModel {
    /// Where a deployment whose model cannot call tools finds out at startup, naming the
    /// capability, rather than on the first question that routes a tool.
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError>;
}
