//! The outbound surface: which external tools a run may be offered, and the one door to them.
//!
//! Federation is the part of the graph that may be missing. The model and embedding checks decide
//! whether the bot can answer at all; federation only widens where answers come from, so what goes
//! wrong here degrades to "no external tools". It never goes quiet: a missing tool, an unreachable
//! server and a malformed variable each leave a log line naming what is wrong.
use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use cyberfriend_adapters::mcp_client::{
    client::{Federation, connect},
    config::{ConfigurationError, FederationConfig, FederationLimits},
    invoker::{GuardedInvoker, PersonalBearers},
    registry::Registration,
    routing::ToolRouter,
    service_auth::{AuthenticatedSessions, ServiceTokenSource, is_secure, service_credentials},
    session::SessionFactory,
};
use cyberfriend_core::{
    app::{
        audit::{AuditTrail, InMemoryAuditTrail},
        authorization::{Authorizer, ConfirmationLedger, CredentialBroker},
        clock::Clock,
        configuration::Environment,
        personal_keys::{CYBERWEALTH, PersonalKeys},
        reasoning::{
            ports::{FederatedSurface, ToolCapableChat},
            stages::ModelToolProposer,
        },
    },
    domain::identity::PersonRef,
};

use super::{
    allowlist::{
        CredentialHolders, MUTATION_SUFFIX, build_credential_holders, parse_allowed_tool,
        parse_server, quoted,
    },
    edges::Edges,
    surface::RoutedToolSurface,
    tools::Outbound,
};
use crate::config::Settings;

/// The outbound surface a deployment runs with.
///
/// One value, because the parts are one arrangement: the surface offers from `federation`'s
/// registration, and `invoker` re-checks every call against the same registration's permits and the
/// same `confirmations` a desk must write into.
#[derive(Clone)]
pub struct FederatedTools {
    pub federation: Arc<Federation>,
    pub surface: Arc<dyn FederatedSurface>,
    pub invoker: Arc<GuardedInvoker>,
    pub audit: Arc<dyn AuditTrail>,
    pub confirmations: Arc<ConfirmationLedger>,
}

/// Whether any tool, remote or local, could be registered.
///
/// One predicate for the configuration and the proposer: a kind of tool known to one and not to the
/// other would be registered, offered and never called.
pub fn federates_anything(settings: &Settings) -> bool {
    !settings.federation_servers.is_empty()
        || settings.web_tools_enabled
        || settings.market_tools_enabled
        || settings.wallet_tools_enabled
}

/// The outbound surface an operator asked for, or `None` for no federation.
///
/// Fails for anything it cannot honour. The caller decides what that costs.
pub fn build_federation_config(
    settings: &Settings,
) -> Result<Option<FederationConfig>, ConfigurationError> {
    if !federates_anything(settings) {
        return Ok(None);
    }
    let servers = settings.federation_servers.iter();
    let tools = settings.federation_tool_allowlist.iter();
    let limits = FederationLimits {
        // Nothing below 1 is accepted, whatever it was.
        max_tools_per_run: usize::try_from(settings.federation_max_tools_per_run)
            .unwrap_or_default(),
        ..FederationLimits::default()
    };
    let config = FederationConfig::new(
        servers.map(|s| parse_server(s)).collect::<Result<_, _>>()?,
        tools
            .map(|t| parse_allowed_tool(t))
            .collect::<Result<_, _>>()?,
        limits,
    )?;
    check_mutation_is_spendable(&config, &build_credential_holders(settings)?)?;
    Ok(Some(config))
}

/// Refuses a half-written grant, in either direction.
///
/// An enabled mutating tool with no credential holder is refused at every call, which is safe and
/// looks exactly like a working configuration until somebody tries.
fn check_mutation_is_spendable(
    config: &FederationConfig,
    holders: &CredentialHolders,
) -> Result<(), ConfigurationError> {
    let unheld = |server: &String| holders.get(server).is_none_or(BTreeSet::is_empty);
    let mut enabled = config.allowlist().iter().filter(|e| e.mutation_enabled);
    if let Some(entry) = enabled.find(|entry| unheld(&entry.server)) {
        return Err(ConfigurationError(format!(
            "{} is declared {MUTATION_SUFFIX} but nobody holds a credential on {}; name them in \
             FEDERATION_CREDENTIAL_HOLDERS as server=platform:user_id",
            entry.qualified_name(),
            quoted(&entry.server)
        )));
    }
    match holders.keys().find(|name| config.server(name).is_none()) {
        Some(name) => Err(ConfigurationError(format!(
            "federation credential holder names server {}, which is not configured",
            quoted(name)
        ))),
        None => Ok(()),
    }
}

/// Says, at startup, exactly what is callable and what is not.
///
/// Tools that can change something are reported apart and as a warning: a deployment where the agent
/// may write must not start with the same output as one where it may only read.
pub fn report_federation(
    config: &FederationConfig,
    registration: &Registration,
    holders: &CredentialHolders,
) {
    let servers: Vec<_> = config.servers().iter().map(|s| s.name.as_str()).collect();
    let tools = registration.names();
    let mutating: BTreeSet<_> = registration
        .permits()
        .filter(|permit| permit.mutation_enabled)
        .map(|permit| permit.qualified_name)
        .collect();
    let read_only: Vec<_> = tools.difference(&mutating).collect();
    let unreachable = &registration.unreachable_servers;
    let unavailable = &registration.unavailable_tools;
    let max_tools_per_run = config.limits().max_tools_per_run;
    tracing::info!(
        ?servers,
        ?tools,
        ?read_only,
        ?mutating,
        ?unreachable,
        ?unavailable,
        max_tools_per_run,
        "composition.federation.registered"
    );
    if !mutating.is_empty() {
        let holders = holders_of(&mutating, holders);
        tracing::warn!(
            tools = ?mutating,
            ?holders,
            hint = "these tools change state on their server; every call is put to the person who \
                    asked before it is made",
            "composition.federation.mutation_enabled"
        );
    }
    if !unreachable.is_empty() {
        tracing::warn!(
            ?unreachable,
            ?unavailable,
            "composition.federation.degraded"
        );
    }
    if tools.is_empty() {
        tracing::warn!(
            ?servers,
            allowlisted = config.allowlist().len(),
            hint = "FEDERATION_TOOL_ALLOWLIST names no tool a reachable server provides",
            "composition.federation.no_tools_registered"
        );
    }
}

fn holders_of(mutating: &BTreeSet<String>, holders: &CredentialHolders) -> Vec<String> {
    let is_mutated = |server: &str| {
        let prefix = format!("{server}:");
        mutating.iter().any(|tool| tool.starts_with(&prefix))
    };
    let mut people: Vec<_> = holders
        .iter()
        .filter(|(server, _)| is_mutated(server))
        .flat_map(|(_, people)| people.iter().map(ToString::to_string))
        .collect();
    people.sort();
    people
}

/// Gives each credentialled server its own bearer and leaves the rest to `sessions`.
///
/// Fails for a credential that cannot be honoured safely.
pub fn with_service_auth(
    config: &FederationConfig,
    sessions: Arc<dyn SessionFactory>,
    environ: &Environment,
) -> Result<Arc<dyn SessionFactory>, ConfigurationError> {
    let credentials = service_credentials(config.servers(), environ.clone())?;
    if credentials.is_empty() {
        return Ok(sessions);
    }
    let servers: Vec<_> = credentials.keys().collect();
    tracing::info!(?servers, "composition.federation.service_auth");
    let sources = credentials
        .into_values()
        .map(|credential| Arc::new(ServiceTokenSource::new(credential)));
    Ok(Arc::new(AuthenticatedSessions::with_fallback(
        sources, sessions,
    )))
}

/// [`with_service_auth`], or, for a credential it refuses, no remote servers.
///
/// That costs the servers whose calls it was meant to authenticate and nothing else: the local tools
/// merged in afterwards never carry one.
fn authenticate_remote_servers(outbound: &mut Outbound, environ: &Environment) {
    match with_service_auth(&outbound.config, outbound.sessions.clone(), environ) {
        Ok(sessions) => outbound.sessions = sessions,
        Err(error) => {
            let mut dropped: Vec<_> = outbound.config.servers().iter().map(|s| &s.name).collect();
            dropped.sort();
            tracing::error!(
                %error,
                ?dropped,
                "composition.federation.service_auth_misconfigured"
            );
            outbound.config = without_remote_servers(&outbound.config);
        }
    }
}

/// `config` without its servers and tools. Before the local tools are merged in, all are remote.
pub fn without_remote_servers(config: &FederationConfig) -> FederationConfig {
    // Limits that were accepted once are accepted again.
    FederationConfig::new(Vec::new(), Vec::new(), config.limits().clone()).unwrap_or_default()
}

/// Has CyberWealth's `my_*` tools called with each asker's own key, when possible.
///
/// Needs the keys and a `cyberwealth` server over HTTPS: a key on plain HTTP can be replayed by
/// anybody on the path. Otherwise nothing changes.
pub fn with_personal_keys(config: FederationConfig, has_keys: bool) -> FederationConfig {
    let Some(server) = config.server(CYBERWEALTH).filter(|_| has_keys) else {
        return config;
    };
    let server_name = server.name.as_str();
    if !is_secure(&server.target) {
        tracing::error!(
            server = server_name,
            reason = "target is not https",
            "composition.federation.personal_keys_refused"
        );
        return config;
    }
    tracing::info!(servers = ?[server_name], "composition.federation.personal_keys");
    let limits = FederationLimits {
        personal_key_servers: BTreeSet::from([server_name.to_owned()]),
        ..config.limits().clone()
    };
    let keyed = FederationConfig::new(
        config.servers().to_vec(),
        config.allowlist().to_vec(),
        limits,
    );
    keyed.unwrap_or(config)
}

/// The stage that asks the model whether a tool should be called.
///
/// `None` for a deployment that federates nothing and, loudly, for one whose model cannot call
/// tools: somebody else's capability is no prerequisite for answering questions about Discord.
pub fn build_tool_proposer(
    settings: &Settings,
    chat: &dyn ToolCapableChat,
) -> Option<ModelToolProposer> {
    if !federates_anything(settings) {
        return None;
    }
    match chat.tool_caller() {
        Ok(caller) => Some(ModelToolProposer::new(caller)),
        Err(error) => {
            tracing::error!(%error, "composition.federation.tool_calling_unavailable");
            None
        }
    }
}

/// Connects to the configured servers, or runs without any.
///
/// `Err` only for local tools that cannot be built as configured, or whose names collide with a
/// server's. Every other failure is logged and answers `None`.
pub async fn build_federation(
    settings: &Settings,
    edges: &Edges,
    proposer: Option<ModelToolProposer>,
    personal_keys: Option<Arc<PersonalKeys>>,
) -> anyhow::Result<Option<FederatedTools>> {
    let asked = build_federation_config(settings).and_then(|config| {
        let holders = build_credential_holders(settings)?;
        Ok((config.unwrap_or_default(), holders))
    });
    let (config, holders) = match asked {
        Ok(asked) => asked,
        Err(error) => {
            tracing::error!(%error, "composition.federation.misconfigured");
            return Ok(None);
        }
    };
    let mut outbound = Outbound {
        config,
        sessions: edges.sessions.clone(),
    };
    // Innermost: only remote servers carry a service credential.
    authenticate_remote_servers(&mut outbound, &edges.federation_auth);
    outbound.config = with_personal_keys(outbound.config, personal_keys.is_some());
    outbound.add_local_tools(settings, &edges.http, &edges.clock)?;

    let Outbound { config, sessions } = outbound;
    if config.servers().is_empty() {
        let reason = "no servers configured";
        tracing::info!(reason, "composition.federation.disabled");
        return Ok(None);
    }
    let keyed = Some(edges.keyed_sessions.clone());
    let federation = match connect(config.clone(), &*sessions, keyed).await {
        Ok(federation) => federation,
        Err(error) => {
            // The whole surface is dropped rather than half-honoured: a registry missing a tool the
            // operator listed is not the configuration they wrote.
            tracing::error!(%error, "composition.federation.startup_failed");
            return Ok(None);
        }
    };
    report_federation(&config, federation.registration(), &holders);
    if proposer.is_none() {
        tracing::warn!(
            hint = "no tool-calling model handle; runs will be offered tools but call none",
            "composition.federation.offer_only"
        );
    }
    let router = ToolRouter::new(config.limits().max_tools_per_run)?;
    // Only where a server takes each asker's own key; elsewhere personal tools are called as others.
    let keys = personal_keys.filter(|_| !config.limits().personal_key_servers.is_empty());
    let clock = edges.clock.clone();
    Ok(Some(guarded(
        federation, router, proposer, holders, keys, clock,
    )))
}

/// The guarded door around a connected federation.
///
/// The broker holds only the people an operator wrote down: a per-requester tool is refused until
/// somebody's credential is registered, and never falls back to the bot's own identity.
fn guarded(
    federation: Federation,
    router: ToolRouter,
    proposer: Option<ModelToolProposer>,
    holders: CredentialHolders,
    personal_keys: Option<Arc<PersonalKeys>>,
    clock: Clock,
) -> FederatedTools {
    let federation = Arc::new(federation);
    let confirmations = Arc::new(ConfirmationLedger::default());
    let audit: Arc<dyn AuditTrail> = Arc::new(InMemoryAuditTrail::default());
    let authorizer = Authorizer::new(
        federation.registration().permits(),
        confirmations.clone(),
        Arc::new(CredentialBroker::new(holders)),
    );
    let mut invoker = GuardedInvoker::new(
        federation.clone(),
        Arc::new(authorizer),
        audit.clone(),
        confirmations.clone(),
        clock,
    );
    if let Some(keys) = personal_keys {
        invoker = invoker.with_personal_keys(Arc::new(AskerKeys(keys)));
    }
    let invoker = Arc::new(invoker);
    let surface = RoutedToolSurface::new(router, federation.clone(), invoker.clone(), proposer);
    FederatedTools {
        federation,
        surface: Arc::new(surface),
        invoker,
        audit,
        confirmations,
    }
}

/// People's stored keys, as the guarded door asks for them.
struct AskerKeys(Arc<PersonalKeys>);

#[async_trait]
impl PersonalBearers for AskerKeys {
    fn covers(&self, server: &str) -> bool {
        self.0.covers(server)
    }

    async fn bearer(&self, person: &PersonRef, server: &str) -> anyhow::Result<Option<String>> {
        self.0.bearer(person, server).await
    }
}
