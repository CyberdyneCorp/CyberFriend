//! Connecting out to other MCP servers, and surviving them.
//!
//! A server may be down when we boot, hang in a call, return a megabyte, or die between two calls of
//! one run. Through all of it, an external system's *absence* must never be rendered as an absence of
//! *information*: "GitHub did not answer" and "nobody mentioned that" are different answers.
//!
//! Connections are established one at a time and independently, so one hanging handshake does not take
//! the healthy servers' tools with it.
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use cyberfriend_core::{
    app::authorization::{Arguments, ContentKind, FencedContent, ToolPermit, fence},
    pytext::{head, len},
};
use tokio::time::timeout;

use super::{
    config::{FederationConfig, ServerConfig},
    personal_auth::{KeyedSessionFactory, PersonalKeyRejected},
    registry::{FederationStartupError, Registration, ServerDiscovery, register},
    session::{DiscoveredTool, SessionFactory, ToolResult, ToolSession},
};

pub const TRUNCATION_SUFFIX: &str = "\n[... truncated]";

/// Why a federated call produced nothing. Never rendered as an empty result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    Unavailable,
    ToolError,
    PersonalWithheld,
    /// A personal tool on a server that takes each asker's own key, and this asker connected none.
    NoPersonalKey,
    /// The server answered 401 to the asker's own key: expired or revoked.
    KeyRejected,
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::ToolError => "tool_error",
            Self::PersonalWithheld => "personal_withheld",
            Self::NoPersonalKey => "no_personal_key",
            Self::KeyRejected => "key_rejected",
        }
    }
}

/// One external call's outcome, attributed to the system that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FederatedResult {
    pub qualified_name: String,
    pub server: String,
    pub tool: String,
    pub text: String,
    pub truncated: bool,
    pub failure: Option<Failure>,
    /// The server marked this result as one person's own data.
    pub personal: bool,
}

impl FederatedResult {
    fn failed(permit: &ToolPermit, failure: Failure) -> Self {
        Self {
            qualified_name: permit.qualified_name.clone(),
            server: permit.server.clone(),
            tool: permit.tool.clone(),
            text: String::new(),
            truncated: false,
            failure: Some(failure),
            personal: false,
        }
    }

    pub fn ok(&self) -> bool {
        self.failure.is_none()
    }

    /// How the answer names this contribution.
    pub fn attribution(&self) -> String {
        format!("{} ({})", self.server, self.tool)
    }

    /// The result as fenced data, the only form in which it may enter a prompt.
    pub fn as_evidence(&self) -> FencedContent {
        fence(
            ContentKind::ToolResult,
            &self.qualified_name,
            &self.text,
            self.truncated,
        )
    }

    /// This call with its personal text dropped: nothing of it reaches the run.
    #[must_use]
    pub fn withheld(self) -> Self {
        Self {
            text: String::new(),
            truncated: false,
            failure: Some(Failure::PersonalWithheld),
            ..self
        }
    }

    /// What the answer must say about this call, if anything.
    pub fn notice(&self) -> Option<String> {
        let server = &self.server;
        let notice = match self.failure {
            Some(Failure::Timeout) => {
                format!("{server} did not respond in time; its data is missing from this answer.")
            }
            Some(Failure::Unavailable) => was_unavailable(server),
            Some(Failure::ToolError) => format!("{server} reported an error for {}.", self.tool),
            Some(Failure::PersonalWithheld) => {
                format!("{server} returned personal data, which is only shown in a DM.")
            }
            Some(Failure::NoPersonalKey) => format!(
                "{server} answers this only with your own key; send it to me in a DM to connect it."
            ),
            Some(Failure::KeyRejected) => format!(
                "{server} refused your key (expired or revoked); send me a new one in a DM."
            ),
            None if self.truncated => format!("The result from {server} was truncated to fit."),
            None => return None,
        };
        Some(notice)
    }
}

fn was_unavailable(server: &str) -> String {
    format!("{server} was unavailable; its data is missing from this answer.")
}

/// Clips an external result, and reports whether anything was dropped.
pub fn truncate(text: String, limit: usize) -> (String, bool) {
    if len(&text) <= limit {
        return (text, false);
    }
    (format!("{}{TRUNCATION_SUFFIX}", head(&text, limit)), true)
}

/// The live outbound surface: connected sessions and the registered tools.
///
/// It holds no route to the corpus.
pub struct Federation {
    config: FederationConfig,
    /// In the order they were opened.
    sessions: Vec<(String, Arc<dyn ToolSession>)>,
    registration: Registration,
    keyed: Option<Arc<dyn KeyedSessionFactory>>,
    /// Servers that failed *after* connecting: in the answer, a different fact from "was never up".
    lost: Mutex<BTreeMap<String, Failure>>,
}

impl Federation {
    /// `keyed` opens a connection for a call that carries an asker's key. Without it such a call
    /// fails.
    pub fn new(
        config: FederationConfig,
        sessions: Vec<(String, Arc<dyn ToolSession>)>,
        registration: Registration,
        keyed: Option<Arc<dyn KeyedSessionFactory>>,
    ) -> Self {
        Self {
            config,
            sessions,
            registration,
            keyed,
            lost: Mutex::default(),
        }
    }

    pub fn registration(&self) -> &Registration {
        &self.registration
    }

    pub fn lost_servers(&self) -> BTreeMap<String, Failure> {
        self.lost().clone()
    }

    fn lost(&self) -> MutexGuard<'_, BTreeMap<String, Failure>> {
        // Entries are only inserted, so a poisoned map is still consistent.
        self.lost.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What an answer must disclose about systems it could not reach.
    pub fn degradation_notices(&self) -> Vec<String> {
        let startup = &self.registration.unreachable_servers;
        let lost = self.lost();
        let midrun = lost.keys().map(|server| {
            format!("{server} stopped responding during this run; its data may be incomplete.")
        });
        startup
            .iter()
            .map(|server| was_unavailable(server))
            .chain(midrun)
            .collect()
    }

    /// Invokes one registered tool, bounded in time and in size.
    ///
    /// Authorization is *not* checked here. This is the transport; the gate is
    /// [`GuardedInvoker`](super::invoker::GuardedInvoker), the only caller in production.
    ///
    /// `bearer` is one asker's own key. The call then goes over a connection opened for it alone,
    /// never the shared one.
    pub async fn call(
        &self,
        permit: &ToolPermit,
        arguments: &Arguments,
        bearer: Option<&str>,
    ) -> FederatedResult {
        let called = match bearer {
            Some(bearer) => self.call_keyed(permit, arguments, bearer).await,
            None => self.call_shared(permit, arguments).await,
        };
        match called {
            Ok(result) => self.completed(permit, result),
            Err(failure) => FederatedResult::failed(permit, failure),
        }
    }

    async fn call_shared(
        &self,
        permit: &ToolPermit,
        arguments: &Arguments,
    ) -> Result<ToolResult, Failure> {
        let server = &permit.server;
        let connected = self.sessions.iter().find(|(name, _)| name == server);
        let Some((_, session)) = connected.filter(|_| !self.lost().contains_key(server)) else {
            return Err(Failure::Unavailable);
        };
        let limit = self.config.timeout_for(server);
        match timeout(limit, session.call_tool(&permit.tool, arguments)).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) => {
                tracing::warn!(
                    tool = permit.qualified_name,
                    error = format!("{error:#}"),
                    "federation.call.failed"
                );
                self.lost().insert(server.clone(), Failure::Unavailable);
                Err(Failure::Unavailable)
            }
            Err(_) => {
                // Not lost: a slow call is not a dead server, and one expensive query should not
                // take the rest of its tools away.
                tracing::warn!(
                    tool = permit.qualified_name,
                    timeout = limit.as_secs_f64(),
                    "federation.call.timeout"
                );
                Err(Failure::Timeout)
            }
        }
    }

    /// One call on a connection carrying the asker's key, then closed.
    ///
    /// A failure here is the asker's, not the server's. It never marks the server lost, so one
    /// person's expired key cannot take the shared connection's tools away from everybody else.
    async fn call_keyed(
        &self,
        permit: &ToolPermit,
        arguments: &Arguments,
        bearer: &str,
    ) -> Result<ToolResult, Failure> {
        let server = self.config.server(&permit.server);
        let (Some(keyed), Some(server)) = (&self.keyed, server) else {
            return Err(Failure::Unavailable);
        };
        let call = async {
            let session = keyed.open(server, bearer).await?;
            let result = session.call_tool(&permit.tool, arguments).await;
            session.close().await;
            result
        };
        match timeout(server.timeout, call).await {
            Ok(called) => called.map_err(|error| keyed_failure(permit, &error)),
            Err(_) => {
                tracing::warn!(
                    tool = permit.qualified_name,
                    "federation.keyed_call.timeout"
                );
                Err(Failure::Timeout)
            }
        }
    }

    fn completed(&self, permit: &ToolPermit, result: ToolResult) -> FederatedResult {
        if result.is_error {
            return FederatedResult::failed(permit, Failure::ToolError);
        }
        let (text, truncated) = truncate(result.text, self.config.limits().max_result_chars);
        FederatedResult {
            qualified_name: permit.qualified_name.clone(),
            server: permit.server.clone(),
            tool: permit.tool.clone(),
            text,
            truncated,
            failure: None,
            personal: result.personal,
        }
    }

    /// The result of a call the gate stopped before it reached the transport.
    pub fn not_called(&self, permit: &ToolPermit, failure: Failure) -> FederatedResult {
        FederatedResult::failed(permit, failure)
    }

    /// Closes every session, last opened first.
    pub async fn aclose(&self) {
        close_all(&self.sessions).await;
    }
}

fn keyed_failure(permit: &ToolPermit, error: &anyhow::Error) -> Failure {
    let tool = &permit.qualified_name;
    if error.is::<PersonalKeyRejected>() {
        tracing::info!(tool, "federation.keyed_call.key_rejected");
        return Failure::KeyRejected;
    }
    // Not the error: its text is not ours to vouch for, and this call carried a secret.
    tracing::warn!(tool, "federation.keyed_call.failed");
    Failure::Unavailable
}

async fn close_all(sessions: &[(String, Arc<dyn ToolSession>)]) {
    for (_, session) in sessions.iter().rev() {
        session.close().await;
    }
}

/// Opens every configured server, then registers the allowlist against it.
///
/// A server that refuses, times out or returns nonsense leaves the others working. What can stop a
/// boot is a reachable server that does not provide a listed tool (see [`register`]).
pub async fn connect(
    config: FederationConfig,
    factory: &dyn SessionFactory,
    keyed: Option<Arc<dyn KeyedSessionFactory>>,
) -> Result<Federation, FederationStartupError> {
    let mut sessions: Vec<(String, Arc<dyn ToolSession>)> = Vec::new();
    let mut discovery = Vec::new();
    for server in config.servers() {
        let outcome = open(factory, server).await.map(|(session, tools)| {
            sessions.push((server.name.clone(), session));
            tools
        });
        discovery.push(ServerDiscovery {
            name: server.name.clone(),
            outcome,
        });
    }
    match register(&config, &discovery) {
        Ok(registration) => Ok(Federation::new(config, sessions, registration, keyed)),
        Err(error) => {
            // A startup error must not leave half-open transports behind.
            close_all(&sessions).await;
            Err(error)
        }
    }
}

/// Opens one server and lists its tools. The error is why it could not be reached.
async fn open(
    factory: &dyn SessionFactory,
    server: &ServerConfig,
) -> Result<(Arc<dyn ToolSession>, Vec<DiscoveredTool>), String> {
    let attempt = async {
        let session = factory.open(server).await?;
        let listed = session.list_tools().await;
        if listed.is_err() {
            session.close().await;
        }
        anyhow::Ok((session, listed?))
    };
    let opened = match timeout(server.timeout, attempt).await {
        Ok(opened) => opened.map_err(|error| format!("{error:#}")),
        Err(_) => Err("unavailable".to_owned()),
    };
    let server = &server.name;
    match &opened {
        Ok((_, tools)) => tracing::info!(server, tools = tools.len(), "federation.connected"),
        Err(error) => tracing::warn!(server, error, "federation.connect.failed"),
    }
    opened
}
