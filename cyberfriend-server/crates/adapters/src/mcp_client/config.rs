//! What CyberFriend is allowed to reach, and with whose authority.
//!
//! Configuration is validated when it loads, not when a request fails. The vocabulary is closed: a
//! server, a tool, a credential scope and a boolean for mutation. There is no word for "allow anything
//! from this server", so the surface can only be widened one tool at a time.
use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    sync::LazyLock,
    time::Duration,
};

use cyberfriend_core::app::authorization::{CredentialScope, ToolEffect};
use regex::Regex;
use url::Url;

/// Separates server and tool name. Excluded from both name patterns, so a qualified name parses back
/// into exactly one pair and a server called `a:b` cannot be forged.
pub const QUALIFIER: &str = ":";

/// A tool named this way returns one person's own data (CyberWealth's `my_*`), and is answered only
/// in that person's direct messages. Decided from the name the operator allowlisted.
pub const PERSONAL_TOOL_PREFIX: &str = "my_";

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);

// A final newline is accepted, as Python's `$` does.
static SERVER_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[a-z0-9][a-z0-9_-]{0,63}\n?\z").expect("a constant pattern"));
static TOOL_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[A-Za-z0-9][A-Za-z0-9_.-]{0,127}\n?\z").expect("a constant pattern")
});

/// Configuration that cannot be honoured. Raised at load, never at request time.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigurationError(pub String);

fn refused<T>(reason: impl Into<String>) -> Result<T, ConfigurationError> {
    Err(ConfigurationError(reason.into()))
}

/// `repr(text)`, for the messages an operator reads.
pub(super) fn quoted(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    if escaped.contains('\'') && !escaped.contains('"') {
        format!("\"{escaped}\"")
    } else {
        format!("'{}'", escaped.replace('\'', "\\'"))
    }
}

pub fn qualify(server: &str, tool: &str) -> String {
    format!("{server}{QUALIFIER}{tool}")
}

/// Splits `server:tool`. Both halves are empty for anything malformed.
pub fn split_qualified(qualified_name: &str) -> (&str, &str) {
    qualified_name.split_once(QUALIFIER).unwrap_or(("", ""))
}

/// One external MCP server CyberFriend may connect to.
///
/// `target` is what the session factory knows how to open; nothing above it reads it.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    pub target: String,
    pub timeout: Duration,
}

impl ServerConfig {
    pub fn new(
        name: impl Into<String>,
        target: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ConfigurationError> {
        let server = Self {
            name: name.into(),
            target: target.into(),
            timeout,
        };
        server.validate()?;
        Ok(server)
    }

    fn validate(&self) -> Result<(), ConfigurationError> {
        let name = quoted(&self.name);
        if !SERVER_NAME.is_match(&self.name) {
            return refused(format!(
                "server name {name} must be lowercase alphanumeric, '_' or '-', and must not \
                 contain '{QUALIFIER}'"
            ));
        }
        if self.target.is_empty() {
            return refused(format!("server {name} has no target"));
        }
        if self.timeout.is_zero() {
            return refused(format!("server {name} needs a positive timeout"));
        }
        Ok(())
    }
}

/// Shows where the target is and no more: a path or a query may hold an API key.
impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let origin = Url::parse(&self.target).map(|url| url.origin().ascii_serialization());
        f.debug_struct("ServerConfig")
            .field("name", &self.name)
            .field("target", &origin.as_deref().unwrap_or("<hidden>"))
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// One tool an operator has explicitly made available.
///
/// `effect` is the operator's own declaration, and the only thing that can mark a tool read-only.
/// `None` means undetermined, which behaves as mutating. A server's `readOnlyHint` is a claim an
/// external party makes about itself, and is read only in the tightening direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedTool {
    pub server: String,
    pub tool: String,
    pub credential: CredentialScope,
    pub effect: Option<ToolEffect>,
    pub mutation_enabled: bool,
}

impl AllowedTool {
    /// A tool called with a narrow read-only identity, whose effect nobody declared.
    pub fn new(server: impl Into<String>, tool: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            tool: tool.into(),
            credential: CredentialScope::NarrowReadOnly,
            effect: None,
            mutation_enabled: false,
        }
    }

    pub fn qualified_name(&self) -> String {
        qualify(&self.server, &self.tool)
    }

    pub fn personal(&self) -> bool {
        self.tool.starts_with(PERSONAL_TOOL_PREFIX)
    }

    /// Checks one entry on its own. [`FederationConfig::new`] does this for every entry.
    pub fn validate(&self) -> Result<(), ConfigurationError> {
        if !SERVER_NAME.is_match(&self.server) {
            let server = quoted(&self.server);
            return refused(format!("allowlist entry names invalid server {server}"));
        }
        if !TOOL_NAME.is_match(&self.tool) {
            let tool = quoted(&self.tool);
            return refused(format!(
                "tool name {tool} must not be empty or contain '{QUALIFIER}'"
            ));
        }
        let contradiction = if self.credential == CredentialScope::Ambient {
            // The check at invocation catches a permit built in code; this one catches the
            // deployment that would have made it routine.
            "ambient credentials are never granted; use per-requester or a narrow read-only identity"
        } else if self.mutation_enabled && self.credential == CredentialScope::NarrowReadOnly {
            "a read-only identity cannot be granted mutation; mutating tools must act per-requester"
        } else if self.mutation_enabled && self.effect == Some(ToolEffect::ReadOnly) {
            "declared read-only but mutation_enabled is set"
        } else {
            return Ok(());
        };
        refused(format!("{}: {contradiction}", self.qualified_name()))
    }
}

/// The parts of a [`FederationConfig`] that have defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederationLimits {
    pub max_tools_per_run: usize,
    pub max_result_chars: usize,
    pub call_timeout: Duration,
    /// Servers whose personal (`my_`) tools are called with the asker's own key. Such a tool is
    /// registered even when the deployment's identity is not shown it: a server lists only what the
    /// credential asking may call.
    pub personal_key_servers: BTreeSet<String>,
}

impl Default for FederationLimits {
    fn default() -> Self {
        Self {
            max_tools_per_run: 5,
            max_result_chars: 4000,
            call_timeout: DEFAULT_TIMEOUT,
            personal_key_servers: BTreeSet::new(),
        }
    }
}

/// The complete outbound surface. The default is empty and means "no federation", which is right for
/// a deployment that has not thought about external credentials.
///
/// Its fields are private, so there is none that was not validated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FederationConfig {
    servers: Vec<ServerConfig>,
    allowlist: Vec<AllowedTool>,
    limits: FederationLimits,
}

impl FederationConfig {
    pub fn new(
        servers: Vec<ServerConfig>,
        allowlist: Vec<AllowedTool>,
        limits: FederationLimits,
    ) -> Result<Self, ConfigurationError> {
        if limits.max_tools_per_run < 1 {
            return refused("max_tools_per_run must be at least 1");
        }
        if limits.max_result_chars < 1 {
            return refused("max_result_chars must be at least 1");
        }
        if limits.call_timeout.is_zero() {
            return refused("call_timeout_seconds must be positive");
        }
        let mut names = HashSet::new();
        for server in &servers {
            server.validate()?;
            if !names.insert(server.name.as_str()) {
                return refused(format!("duplicate server {}", quoted(&server.name)));
            }
        }
        let mut seen = HashSet::new();
        for entry in &allowlist {
            entry.validate()?;
            let qualified = entry.qualified_name();
            if !names.contains(entry.server.as_str()) {
                let server = quoted(&entry.server);
                return refused(format!(
                    "{qualified} names server {server}, which is not configured"
                ));
            }
            if !seen.insert(qualified.clone()) {
                return refused(format!("duplicate allowlist entry {qualified}"));
            }
        }
        Ok(Self {
            servers,
            allowlist,
            limits,
        })
    }

    pub fn servers(&self) -> &[ServerConfig] {
        &self.servers
    }

    pub fn allowlist(&self) -> &[AllowedTool] {
        &self.allowlist
    }

    pub fn limits(&self) -> &FederationLimits {
        &self.limits
    }

    pub fn server(&self, name: &str) -> Option<&ServerConfig> {
        self.servers.iter().find(|server| server.name == name)
    }

    pub fn allowed_for<'a>(&'a self, server: &'a str) -> impl Iterator<Item = &'a AllowedTool> {
        self.allowlist
            .iter()
            .filter(move |entry| entry.server == server)
    }

    pub fn timeout_for(&self, server: &str) -> Duration {
        self.server(server)
            .map_or(self.limits.call_timeout, |found| found.timeout)
    }
}
