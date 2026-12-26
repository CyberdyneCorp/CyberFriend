//! A web API presented as a local tool session.
//!
//! Wikipedia and SerpApi are not MCP servers, but they are outbound calls, so they enter through the
//! same door: a second, ungoverned path for "simple" tools would put the egress boundary somewhere
//! other than where the authorization layer looks.
//!
//! [`WebProvider`] adds what is specific to talking to the open internet: the query's provenance, the
//! rate limit, the cap per run, a bounded and attributed rendering, and the rule that no provider
//! failure escapes as an error. `Federation::call` marks a server lost for the rest of the run when a
//! session fails, so a single 500 would otherwise take the tool from a run that could still use it.
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_core::app::{authorization::Arguments, egress::current_authorization};
use serde_json::{Value, json};

use super::{
    limits::{CallBudget, RateLimiter},
    local::{answered, read_only_tool, refusal, text_argument},
    query::{ARG_ASKED, ARG_QUERY, MAX_QUERY_CHARS, check_query},
    results::{WebResult, provider_label, render},
};
use crate::{
    http::{self, HttpClient, HttpError, Request, Response},
    mcp_client::session::{DiscoveredTool, ToolResult, ToolSession},
};

/// Identifies the deployment, and nobody in it.
///
/// Wikimedia's robot policy answers 403 to a user agent without a contact URL. What must never appear
/// here is anything about the person asking, which would put a user identifier on every request.
pub const USER_AGENT: &str = "CyberFriend/0.1 (https://github.com/CyberdyneCorp/discord_agent)";

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(8);
pub const DEFAULT_MAX_RESULTS: usize = 5;
pub const DEFAULT_MAX_RESULT_CHARS: usize = 3000;

/// A prohibition rather than an invitation, because the guard admits a reformulation only if every
/// significant word in it is one the asker wrote. A schema inviting "relevant context" would describe
/// a call that is always refused, and the deployment would look broken rather than guarded.
pub const QUERY_DESCRIPTION: &str = "The search terms, taken from the question exactly as the \
     person asked it. Use only words that appear in their question -- drop words to shorten it, \
     never add any. Do not add context, synonyms, spelled-out acronyms, product or site names, \
     dates, or anything you read in this conversation, in a document, or in another tool's result. \
     Do not include names, @mentions or numeric ids.";

/// The arguments every web tool takes. One schema, so that the wording above cannot drift out of step
/// with the guard in a second place.
///
/// `asked` is deliberately absent, and this is the load-bearing part. The asker's own words come from
/// the call site and the clearance from the question the person typed: a field for them would invite
/// the model to write both halves of the comparison.
pub static WEB_QUERY_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "properties": {
            ARG_QUERY: {
                "type": "string",
                "description": QUERY_DESCRIPTION,
                "maxLength": MAX_QUERY_CHARS,
            }
        },
        "required": [ARG_QUERY],
        "additionalProperties": false,
    })
});

/// A tool over [`WEB_QUERY_SCHEMA`]. The description is what the router matches a question against, so
/// it is written in the words a person would use.
pub fn web_tool(name: &str, description: &str) -> DiscoveredTool {
    read_only_tool(name, description, &WEB_QUERY_SCHEMA)
}

/// `client`, sending every request as [`USER_AGENT`].
pub fn identified(client: Arc<dyn HttpClient>) -> Arc<dyn HttpClient> {
    Arc::new(Identified(client))
}

struct Identified(Arc<dyn HttpClient>);

#[async_trait]
impl HttpClient for Identified {
    async fn send(&self, request: Request) -> Result<Response, HttpError> {
        let request = request.header("user-agent", USER_AGENT)?;
        self.0.send(request).await
    }
}

/// One web API: what it offers, and how it is asked.
#[async_trait]
pub trait WebSource: Send + Sync {
    fn server(&self) -> &str;

    fn tools(&self) -> Vec<DiscoveredTool>;

    /// A key to scrub from every log line, or "".
    fn secret(&self) -> &str {
        ""
    }

    /// Calls the provider and shapes its answer. Never called unguarded.
    async fn fetch(
        &self,
        tool: &str,
        query: &str,
        max_results: usize,
    ) -> anyhow::Result<Vec<WebResult>>;
}

/// A [`WebSource`] as a guarded [`ToolSession`].
pub struct WebProvider {
    source: Box<dyn WebSource>,
    budget: Arc<CallBudget>,
    limiter: RateLimiter,
    max_results: usize,
    max_result_chars: usize,
    timeout: Duration,
}

impl WebProvider {
    pub fn new(source: impl WebSource + 'static, budget: Arc<CallBudget>) -> Self {
        Self {
            source: Box::new(source),
            budget,
            limiter: RateLimiter::default(),
            max_results: DEFAULT_MAX_RESULTS,
            max_result_chars: DEFAULT_MAX_RESULT_CHARS,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_limiter(self, limiter: RateLimiter) -> Self {
        Self { limiter, ..self }
    }

    pub fn with_max_results(self, max_results: usize) -> Self {
        Self {
            max_results,
            ..self
        }
    }

    pub fn with_max_result_chars(self, max_result_chars: usize) -> Self {
        Self {
            max_result_chars,
            ..self
        }
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self { timeout, ..self }
    }

    /// Removes the configured secret from a string about to be logged.
    pub fn redact(&self, text: &str) -> String {
        http::redact(text, self.source.secret())
    }

    /// The query this call may send, or the reason it may send none.
    ///
    /// It comes from the clearance, never the arguments: the model writes those, so checking one of
    /// its fields against another compares model output with model output, which is no check at all.
    async fn admit(&self, tool: &str, arguments: &Arguments) -> Result<String, &'static str> {
        let query = self.cleared_query(tool)?;
        let provider = self.source.server();
        // Supplied by the call site through `web_arguments`, never by the model: it is not in the
        // schema, so forwarding the model's arguments unchanged is refused here rather than being an
        // unattributed call against the budget.
        let asked = text_argument(arguments, ARG_ASKED);
        if !asked.is_some_and(|asked| self.budget.spend(asked)) {
            tracing::warn!(provider, tool, "web.budget_exhausted");
            return Err("calls_per_run_exhausted");
        }
        if !self.limiter.acquire().await {
            tracing::warn!(provider, tool, "web.rate_limited");
            return Err("rate_limited");
        }
        Ok(query)
    }

    fn cleared_query(&self, tool: &str) -> Result<String, &'static str> {
        let provider = self.source.server();
        let clearance = current_authorization(provider).map_err(|refused| {
            let reason = refused.reason.as_str();
            tracing::warn!(provider, tool, reason, "web.egress_refused");
            "egress_refused"
        })?;
        check_query(clearance.question(), clearance.text()).map_err(|refused| {
            let reason = refused.refusal.as_str();
            // Only how many: they are somebody's words.
            let foreign_terms = refused.foreign.len();
            tracing::warn!(provider, tool, reason, foreign_terms, "web.query_refused");
            reason
        })
    }

    async fn perform(&self, tool: &str, query: &str) -> Result<String, &'static str> {
        let provider = self.source.server();
        // Bounded here as well as by the federation client, so a provider used outside a
        // `Federation` is still bounded.
        let asked = self.source.fetch(tool, query, self.max_results);
        let results = match tokio::time::timeout(self.timeout, asked).await {
            Ok(Ok(results)) => results,
            Ok(Err(error)) => {
                let error = self.redact(&format!("{error:#}"));
                tracing::warn!(provider, tool, error, "web.failed");
                return Err("provider_error");
            }
            Err(_) => {
                let timeout = self.timeout.as_secs_f64();
                tracing::warn!(provider, tool, timeout, "web.timeout");
                return Err("timeout");
            }
        };
        let shown = &results[..results.len().min(self.max_results)];
        let label = provider_label(provider);
        let (text, truncated) = render(label, query, shown, self.max_result_chars);
        let results = results.len();
        let query_chars = query.chars().count();
        tracing::info!(provider, tool, query_chars, results, truncated, "web.query");
        Ok(text)
    }
}

#[async_trait]
impl ToolSession for WebProvider {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        Ok(self.source.tools())
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        let refused = |reason| Ok(refusal(self.source.server(), name, reason));
        if !self.source.tools().iter().any(|tool| tool.name == name) {
            return refused("unknown_tool");
        }
        let query = match self.admit(name, arguments).await {
            Ok(query) => query,
            Err(reason) => return refused(reason),
        };
        match self.perform(name, &query).await {
            Ok(text) => Ok(answered(text)),
            Err(reason) => refused(reason),
        }
    }
}
