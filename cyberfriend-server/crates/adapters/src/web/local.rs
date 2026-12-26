//! Tools that run in this process, shaped as federation configuration.
//!
//! Web search, market data and wallet reading are not MCP servers, but they are outbound calls, so
//! they enter through the same door: servers, an allowlist and a session factory, which are the three
//! things [`connect`](crate::mcp_client::client::connect) takes. They are then registered, routed,
//! authorized and audited by exactly the code that governs a remote server.
//!
//! Read-only is declared here, by us, and not claimed by a provider: the allowlist entry is the only
//! place the registry accepts that determination from.
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::app::authorization::{Arguments, ToolEffect};
use serde_json::Value;

use crate::mcp_client::{
    config::{AllowedTool, ConfigurationError, FederationConfig, ServerConfig},
    session::{DiscoveredTool, SessionFactory, ToolResult, ToolSession},
};

/// A refused call. An error and not an empty result: "it did not run" and "there is nothing" must
/// never look the same to the reasoning loop.
pub fn refusal(server: &str, tool: &str, reason: &str) -> ToolResult {
    ToolResult {
        text: format!("{server}:{tool} did not run ({reason})"),
        is_error: true,
        personal: false,
    }
}

/// An answer of one of these tools. Public data, so never one person's own.
pub fn answered(text: String) -> ToolResult {
    ToolResult {
        text,
        ..ToolResult::default()
    }
}

/// The tool as its provider advertises it. The effect is a claim, exactly like a remote server's
/// annotation, and the registry treats it as one.
pub fn read_only_tool(name: &str, description: &str, input_schema: &Value) -> DiscoveredTool {
    DiscoveredTool {
        name: name.into(),
        description: description.into(),
        effect: ToolEffect::ReadOnly,
        input_schema: input_schema.as_object().cloned().unwrap_or_default(),
    }
}

/// The operator's side of the same tool. Its credential is the deployment's own narrow one: these
/// keys return the same public data to anyone holding them, so there is nothing to lend a requester.
pub fn read_only_entry(server: &str, tool: &str) -> AllowedTool {
    AllowedTool {
        effect: Some(ToolEffect::ReadOnly),
        ..AllowedTool::new(server, tool)
    }
}

/// Local providers, ready to be handed to `connect`.
#[derive(Clone, Default)]
pub struct LocalTools {
    pub servers: Vec<ServerConfig>,
    pub allowlist: Vec<AllowedTool>,
    pub providers: BTreeMap<String, Arc<dyn ToolSession>>,
}

impl LocalTools {
    /// Registers one provider and the tools it may be called for.
    pub fn add<'a>(
        &mut self,
        server: ServerConfig,
        tools: impl IntoIterator<Item = &'a str>,
        provider: Arc<dyn ToolSession>,
    ) {
        let entries = tools.into_iter().map(|t| read_only_entry(&server.name, t));
        self.allowlist.extend(entries);
        self.providers.insert(server.name.clone(), provider);
        self.servers.push(server);
    }

    pub fn server_names(&self) -> Vec<&str> {
        self.servers.iter().map(|s| &*s.name).collect()
    }

    /// Opens these providers locally and anything else through `fallback`, so that one factory also
    /// serves a deployment that federates to real MCP servers.
    pub fn factory(&self, fallback: Arc<dyn SessionFactory>) -> Arc<dyn SessionFactory> {
        Arc::new(LocalSessions {
            providers: self.providers.clone(),
            fallback,
        })
    }

    /// Adds these servers and tools to an existing federation. Validated as a whole: a name that
    /// collides with a configured MCP server is a startup error, not a silent override.
    pub fn merge_into(
        &self,
        config: &FederationConfig,
    ) -> Result<FederationConfig, ConfigurationError> {
        FederationConfig::new(
            [config.servers(), &self.servers].concat(),
            [config.allowlist(), &self.allowlist].concat(),
            config.limits().clone(),
        )
    }
}

struct LocalSessions {
    providers: BTreeMap<String, Arc<dyn ToolSession>>,
    fallback: Arc<dyn SessionFactory>,
}

#[async_trait]
impl SessionFactory for LocalSessions {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        match self.providers.get(&server.name) {
            Some(provider) => Ok(provider.clone()),
            None => self.fallback.open(server).await,
        }
    }
}

/// The text argument `name`, or `None` for one that is missing or is not text.
pub fn text_argument<'a>(arguments: &'a Arguments, name: &str) -> Option<&'a str> {
    arguments.get(name).and_then(Value::as_str)
}
