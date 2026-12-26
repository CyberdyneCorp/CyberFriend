//! The thin edge against a real MCP server.
//!
//! Everything above this module speaks [`ToolSession`], which knows two operations and no transport.
//!
//! A server's tool annotations are *claims by the server*. A missing or ambiguous one becomes
//! `Undetermined`, which behaves as mutating, and the registry decides what to do with the rest, so
//! nothing returned here can lower a tool's effect.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use async_trait::async_trait;
use cyberfriend_core::{
    app::authorization::{Arguments, ToolEffect},
    pytext::is_space,
};
use rmcp::{
    RoleClient,
    model::{CallToolRequestParams, CallToolResponse, ClientConfig, ContentBlock, ToolAnnotations},
    service::{Peer, RunningService, ServiceError},
};
use serde_json::Value;
use tokio::sync::Mutex;

use super::{config::ServerConfig, http};

/// How long closing a session may take. The server is told; it is not waited for.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// A tool a server says it has. Discovery alone confers nothing, and the schema is a claim like the
/// description: it can describe an argument, never grant the right to pass one.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredTool {
    pub name: String,
    pub description: String,
    pub effect: ToolEffect,
    pub input_schema: Arguments,
}

/// How a server marks a result as one person's own data (CyberWealth's rule).
pub const PERSONAL_MARKER: &str = "[personal]";
pub const PERSONAL_VISIBILITY: &str = "personal";

/// The text a tool returned, whether the server flagged it an error, and whether it is one person's
/// own data, which is shown only in their direct messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
    pub personal: bool,
}

/// A result is personal if either signal says so. Silence does not mean public.
pub fn is_personal(text: &str, structured: Option<&Value>) -> bool {
    text.trim_start_matches(is_space)
        .starts_with(PERSONAL_MARKER)
        || structured
            .and_then(|structured| structured.get("visibility"))
            .is_some_and(|visibility| visibility == PERSONAL_VISIBILITY)
}

/// One connected server, reduced to what federation needs of it.
#[async_trait]
pub trait ToolSession: Send + Sync {
    /// The tools this server advertises right now.
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>>;

    /// Invokes one tool by its *unqualified* name on this server.
    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult>;

    /// Ends the session. Nothing is called on it afterwards.
    async fn close(&self) {}
}

/// Opens the connection to a configured server that every asker shares.
#[async_trait]
pub trait SessionFactory: Send + Sync {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>>;
}

/// Opens a server over streamable HTTP, without a credential. The only place a target is read,
/// together with the two factories that attach one.
#[derive(Clone, Copy, Debug, Default)]
pub struct RemoteSessions;

#[async_trait]
impl SessionFactory for RemoteSessions {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        Ok(Arc::new(http::connect(server, None).await?))
    }
}

/// Reads a server's read-only hint. No claim is not a claim of safety: a server that never sets the
/// hint costs a confirmation prompt, not an unreviewed write.
pub fn effect_of(annotations: Option<&ToolAnnotations>) -> ToolEffect {
    match annotations.and_then(|claims| claims.read_only_hint) {
        None => ToolEffect::Undetermined,
        Some(true) => ToolEffect::ReadOnly,
        Some(false) => ToolEffect::Mutating,
    }
}

/// [`ToolSession`] over the MCP SDK's client.
pub struct McpToolSession {
    peer: Peer<RoleClient>,
    running: Mutex<RunningService<RoleClient, ClientConfig>>,
}

impl McpToolSession {
    pub fn new(running: RunningService<RoleClient, ClientConfig>) -> Self {
        Self {
            peer: running.peer().clone(),
            running: Mutex::new(running),
        }
    }
}

/// An error without the text a server wrote in it, which may repeat the bearer and gets logged.
fn unquoted(error: ServiceError) -> anyhow::Error {
    match error {
        ServiceError::McpError(error) => anyhow!("the server answered error {}", error.code.0),
        ServiceError::TransportSend(_)
        | ServiceError::TransportClosed
        | ServiceError::Timeout { .. } => error.into(),
        _ => anyhow!("the server's answer was not understood"),
    }
}

#[async_trait]
impl ToolSession for McpToolSession {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        let listing = self.peer.list_tools(None).await.map_err(unquoted)?;
        let tools = listing.tools.into_iter().map(|tool| DiscoveredTool {
            name: tool.name.into_owned(),
            description: tool.description.unwrap_or_default().into_owned(),
            effect: effect_of(tool.annotations.as_ref()),
            input_schema: Arc::unwrap_or_clone(tool.input_schema),
        });
        Ok(tools.collect())
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        let call = CallToolRequestParams::new(name.to_owned()).with_arguments(arguments.clone());
        // Once: a server that asks for more input instead of answering is not negotiated with.
        let response = self.peer.call_tool_once(call).await.map_err(unquoted)?;
        let CallToolResponse::Complete(result) = response else {
            anyhow::bail!("the server did not complete the call");
        };
        // Only text blocks are read. An image or an embedded resource is not something the reasoning
        // loop can cite, and rendering it into the prompt would smuggle unfenced bytes in.
        let texts: Vec<_> = result
            .content
            .into_iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect();
        let text = texts.join("\n");
        // Structured content is read for this one field. Its values never reach a prompt.
        let personal = is_personal(&text, result.structured_content.as_ref());
        Ok(ToolResult {
            text,
            is_error: result.is_error.unwrap_or(false),
            personal,
        })
    }

    async fn close(&self) {
        let closed = self
            .running
            .lock()
            .await
            .close_with_timeout(CLOSE_TIMEOUT)
            .await
            .context("the session task failed");
        if let Err(error) = closed {
            tracing::warn!(error = %error, "federation.session.close_failed");
        }
    }
}
