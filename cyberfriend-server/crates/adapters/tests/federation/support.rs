//! Fakes and a stack builder. Holds no tests.
//!
//! The fake server can misbehave (hang, die between calls, return oversized text, lie in its
//! annotations), because one that only does the right thing proves nothing about surviving the wrong.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock, Mutex, Once},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_adapters::mcp_client::{
    client::{Federation, connect},
    config::{AllowedTool, FederationConfig, FederationLimits, ServerConfig},
    invoker::GuardedInvoker,
    registry::FederationStartupError,
    routing::{RoutedTools, ToolRouter},
    session::{DiscoveredTool, SessionFactory, ToolResult, ToolSession, is_personal},
};
use cyberfriend_core::{
    app::{
        audit::InMemoryAuditTrail,
        authorization::{
            Arguments, Authorizer, ConfirmationLedger, CredentialBroker, CredentialScope,
            ToolEffect, ToolPermit,
        },
        clock::fixed_clock,
    },
    domain::identity::PersonRef,
};
use serde_json::Value;
use tracing_subscriber::{filter::LevelFilter, fmt::MakeWriter};

pub static ALICE: LazyLock<PersonRef> = LazyLock::new(|| PersonRef::new("discord", 1001));
pub static MALLORY: LazyLock<PersonRef> = LazyLock::new(|| PersonRef::new("discord", 1666));

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 13, 12, 0, 0).unwrap()
}

/// From `json!({...})`.
pub fn arguments(value: Value) -> Arguments {
    let Value::Object(arguments) = value else {
        panic!("not an object: {value}")
    };
    arguments
}

pub fn names<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
    names.map(str::to_owned).into()
}

pub fn server(name: &str, target: &str, seconds: f64) -> ServerConfig {
    ServerConfig::new(name, target, Duration::from_secs_f64(seconds)).unwrap()
}

pub fn github() -> ServerConfig {
    server("github", "https://github.example/mcp", 0.2)
}

pub fn linear() -> ServerConfig {
    server("linear", "https://linear.example/mcp", 0.2)
}

pub fn config(servers: Vec<ServerConfig>, allowlist: Vec<AllowedTool>) -> FederationConfig {
    FederationConfig::new(servers, allowlist, FederationLimits::default()).unwrap()
}

fn tool(name: &str, description: &str, effect: ToolEffect) -> DiscoveredTool {
    DiscoveredTool {
        name: name.to_owned(),
        description: description.to_owned(),
        effect,
        input_schema: Arguments::new(),
    }
}

pub fn read_tool(name: &str, description: &str) -> DiscoveredTool {
    tool(name, description, ToolEffect::ReadOnly)
}

pub fn write_tool(name: &str, description: &str) -> DiscoveredTool {
    tool(name, description, ToolEffect::Mutating)
}

/// A tool whose server never says whether it writes. Counts as mutating.
pub fn silent_tool(name: &str, description: &str) -> DiscoveredTool {
    tool(name, description, ToolEffect::Undetermined)
}

pub fn declared(server: &str, tool: &str, effect: ToolEffect) -> AllowedTool {
    AllowedTool {
        effect: Some(effect),
        ..AllowedTool::new(server, tool)
    }
}

pub fn per_requester(server: &str, tool: &str, mutating: bool) -> AllowedTool {
    AllowedTool {
        credential: CredentialScope::PerRequester,
        mutation_enabled: mutating,
        ..AllowedTool::new(server, tool)
    }
}

/// A connected server that can be made to fail in each way that matters.
#[derive(Default)]
pub struct FakeSession {
    pub tools: Vec<DiscoveredTool>,
    pub responses: HashMap<&'static str, String>,
    pub errors: Vec<&'static str>,
    pub hang: Mutex<Duration>,
    pub hang_listing: Duration,
    pub die_after: Option<usize>,
    pub calls: Mutex<Vec<(String, Arguments)>>,
    pub closed: Mutex<usize>,
}

impl FakeSession {
    pub fn offering<const N: usize>(tools: [DiscoveredTool; N]) -> Self {
        Self {
            tools: tools.into(),
            ..Self::default()
        }
    }

    pub fn call_names(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls.iter().map(|(name, _)| name.clone()).collect()
    }
}

#[async_trait]
impl ToolSession for FakeSession {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        tokio::time::sleep(self.hang_listing).await;
        Ok(self.tools.clone())
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        let made = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((name.to_owned(), arguments.clone()));
            calls.len()
        };
        if self.die_after.is_some_and(|limit| made > limit) {
            anyhow::bail!("the server went away");
        }
        let hang = *self.hang.lock().unwrap();
        tokio::time::sleep(hang).await;
        if self.errors.contains(&name) {
            return Ok(ToolResult {
                text: "boom".to_owned(),
                is_error: true,
                personal: false,
            });
        }
        let text = self.responses.get(name).cloned();
        let text = text.unwrap_or_else(|| format!("{name} says hello"));
        // As the real session reads it.
        let personal = is_personal(&text, None);
        Ok(ToolResult {
            text,
            is_error: false,
            personal,
        })
    }

    async fn close(&self) {
        *self.closed.lock().unwrap() += 1;
    }
}

/// Opens the named fake, or fails the way an unreachable server fails.
#[derive(Default)]
pub struct Fakes {
    sessions: HashMap<String, Arc<FakeSession>>,
    pub opened: Mutex<Vec<String>>,
}

impl Fakes {
    pub fn new<const N: usize>(sessions: [(&str, &Arc<FakeSession>); N]) -> Self {
        Self {
            sessions: sessions
                .map(|(name, session)| (name.to_owned(), session.clone()))
                .into(),
            opened: Mutex::default(),
        }
    }
}

#[async_trait]
impl SessionFactory for Fakes {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        self.opened.lock().unwrap().push(server.name.clone());
        match self.sessions.get(&server.name) {
            Some(session) => Ok(session.clone()),
            None => anyhow::bail!("{} is not listening", server.name),
        }
    }
}

pub fn permit(federation: &Federation, qualified_name: &str) -> ToolPermit {
    let tool = federation.registration().get(qualified_name).unwrap();
    tool.permit.clone()
}

/// Everything a run needs, wired the way production wires it.
pub struct Stack {
    pub federation: Arc<Federation>,
    pub invoker: Arc<GuardedInvoker>,
    pub audit: Arc<InMemoryAuditTrail>,
    pub confirmations: Arc<ConfirmationLedger>,
    pub authorizer: Arc<Authorizer>,
}

impl Stack {
    pub fn new(federation: Federation, holders: HashMap<String, BTreeSet<PersonRef>>) -> Self {
        Self::with(federation, holders, |invoker| invoker)
    }

    pub fn with(
        federation: Federation,
        holders: HashMap<String, BTreeSet<PersonRef>>,
        finish: impl FnOnce(GuardedInvoker) -> GuardedInvoker,
    ) -> Self {
        let federation = Arc::new(federation);
        let confirmations = Arc::new(ConfirmationLedger::default());
        let authorizer = Arc::new(Authorizer::new(
            federation.registration().permits(),
            confirmations.clone(),
            Arc::new(CredentialBroker::new(holders)),
        ));
        let audit = Arc::new(InMemoryAuditTrail::default());
        let invoker = GuardedInvoker::new(
            federation.clone(),
            authorizer.clone(),
            audit.clone(),
            confirmations.clone(),
            fixed_clock(t0()),
        );
        Self {
            federation,
            invoker: Arc::new(finish(invoker)),
            audit,
            confirmations,
            authorizer,
        }
    }

    pub fn route(&self, question: &str) -> RoutedTools {
        let router = ToolRouter::new(5).unwrap();
        router.route(question, self.federation.registration())
    }

    /// Offers every registered tool, bypassing relevance: an injection that only fails because the
    /// router happened not to surface the tool would be a coincidence, not a defence.
    pub fn offer_all(&self) -> RoutedTools {
        RoutedTools {
            question: String::new(),
            tools: self.federation.registration().tools.clone(),
        }
    }
}

/// One server, on whose credential `ALICE` may act.
pub async fn build_stack(
    server: ServerConfig,
    allowlist: Vec<AllowedTool>,
    session: &Arc<FakeSession>,
) -> Result<Stack, FederationStartupError> {
    let name = server.name.clone();
    let fakes = Fakes::new([(name.as_str(), session)]);
    let federation = connect(config(vec![server], allowlist), &fakes, None).await?;
    let holders = HashMap::from([(name, BTreeSet::from([ALICE.clone()]))]);
    Ok(Stack::new(federation, holders))
}

/// What this thread logs while it is alive.
pub struct Logs {
    written: Arc<Mutex<Vec<u8>>>,
    _installed: tracing::subscriber::DefaultGuard,
}

#[derive(Clone)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Sink {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

impl Logs {
    pub fn capture() -> Self {
        Self::down_to(LevelFilter::TRACE)
    }

    pub fn down_to(level: LevelFilter) -> Self {
        // Without a subscriber for the other threads, a call site that one of them reaches first is
        // switched off for this one too.
        static EVERYWHERE: Once = Once::new();
        EVERYWHERE.call_once(|| {
            let discarding = tracing_subscriber::fmt()
                .with_max_level(LevelFilter::TRACE)
                .with_writer(std::io::sink)
                .finish();
            tracing::subscriber::set_global_default(discarding).unwrap();
            tracing::callsite::rebuild_interest_cache();
        });
        let written = Arc::<Mutex<Vec<u8>>>::default();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_writer(Sink(written.clone()))
            .with_ansi(false)
            .finish();
        Self {
            written,
            _installed: tracing::subscriber::set_default(subscriber),
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.written.lock().unwrap()).into_owned()
    }
}
