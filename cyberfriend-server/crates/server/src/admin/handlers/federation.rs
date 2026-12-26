//! Federated servers and the tool allowlist: what the agent may reach outside CyberFriend.
//!
//! Three checks happen before anything is written:
//!
//! - **A server is probed before it is accepted.** Naming a server nobody can reach degrades
//!   silently: the agent boots, the tool is unavailable, and the answer says nothing was found.
//! - **A tool no configured server offers is refused.** Registration fails at startup for this, so
//!   storing it would turn an operator's typo into a failed deploy of the *bot*, hours later.
//! - **A mutating tool needs a confirmation naming it, and a credential holder on its server.**
//!   Without the holder the bot refuses to boot. Enabling one is recorded as an escalation, because
//!   it widens what the agent may do to the world.
//!
//! What is written is text, spelled as the environment variables spell it and read by the parsers in
//! `composition`, so the console and the bot cannot disagree about what an entry means.
//!
//! A tool's description is not returned: an external server controls that text, and the console is
//! read by the person who decides what the agent may call.
//!
//! A refusal never repeats a name the console did not recognise. Every refusal here also writes a
//! change record, which cannot be cleaned up, and the unrecognised name may be a credential pasted
//! into the wrong box. A configured server, or a tool the server advertised, is ours to print;
//! anything else is [`UNRECOGNISED`].
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::{http::StatusCode, response::Response};
use cyberfriend_adapters::mcp_client::{
    config::{AllowedTool, ConfigurationError, DEFAULT_TIMEOUT, QUALIFIER, ServerConfig, qualify},
    registry::ServerDiscovery,
    session::{DiscoveredTool, SessionFactory},
};
use cyberfriend_core::{
    admin::audit::{escalation, refused},
    app::{
        authorization::ToolEffect,
        configuration::{
            FEDERATION_CREDENTIAL_HOLDERS, FEDERATION_SERVERS, FEDERATION_TOOL_ALLOWLIST, Setting,
        },
    },
    pytext,
};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    services::{AdminServices, ServerProbe},
    support::{Refused, acting, body_of, changed, flag_field, ok, text_field},
};
use crate::{
    admin::{auth::Actor, http::Request, routing::Route},
    composition::{
        MUTATION_SUFFIX, READ_ONLY_SUFFIX, parse_allowed_tool, parse_credential_holder,
        parse_server, quoted,
    },
};

/// How long a probe may take. Shorter than the agent's own call timeout: an operator is watching
/// this request.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the console says of any failed connection. Fixed, because the error itself may repeat the
/// target, credentials included, and a refusal is recorded for good. The words are those the console
/// has always shown.
pub const CONNECTION_FAILED: &str = "unhandled errors in a TaskGroup (1 sub-exception)";

/// What a refusal calls a name the console did not recognise, in place of the name.
pub const UNRECOGNISED: &str = "the name that was submitted";

// --- probing ---------------------------------------------------------------

/// Opens a session, lists the tools, closes it. The console must not keep sessions to servers
/// nobody has approved.
pub struct SessionProbe {
    pub sessions: Arc<dyn SessionFactory>,
    pub timeout: Duration,
}

impl SessionProbe {
    pub fn new(sessions: Arc<dyn SessionFactory>) -> Self {
        Self {
            sessions,
            timeout: PROBE_TIMEOUT,
        }
    }

    async fn tools(&self, server: &ServerConfig) -> anyhow::Result<Vec<DiscoveredTool>> {
        let session = self.sessions.open(server).await?;
        let tools = session.list_tools().await;
        session.close().await;
        tools
    }
}

#[async_trait]
impl ServerProbe for SessionProbe {
    async fn probe(&self, server: &ServerConfig) -> ServerDiscovery {
        let found = match timeout(self.timeout, self.tools(server)).await {
            Ok(Ok(tools)) => Ok(tools),
            Ok(Err(_)) => Err(CONNECTION_FAILED.to_owned()),
            Err(_) => Err("unavailable".to_owned()),
        };
        if found.is_err() {
            tracing::info!(server = server.name, "admin.probe_failed");
        }
        ServerDiscovery {
            name: server.name.clone(),
            outcome: found,
        }
    }
}

/// What the agent will treat this tool as, given what the operator declared.
///
/// A copy of the rule in `registry`, and a test holds the two together: a screen that said
/// "read-only" where the registry says "mutating" would be believed. A server's claim to be
/// read-only is never honoured; its claim to *mutate* is, because that costs only a confirmation.
pub fn effect_for(entry: Option<&AllowedTool>, advertised: ToolEffect) -> ToolEffect {
    if advertised == ToolEffect::Mutating {
        return ToolEffect::Mutating;
    }
    let declared = entry.and_then(|entry| entry.effect);
    declared.unwrap_or(ToolEffect::Undetermined)
}

// --- routes ----------------------------------------------------------------

pub fn routes(services: &Arc<AdminServices>) -> Vec<Route> {
    let (servers, allowlist) = ("/api/federation/servers", "/api/federation/allowlist");
    let server = "/api/federation/servers/{name}";
    let tool = "/api/federation/allowlist/{server}/{tool}";
    vec![
        Route::new(services, &["GET"], servers, list_servers),
        Route::new(services, &["POST"], servers, add_server),
        Route::new(services, &["DELETE"], server, remove_server),
        Route::new(services, &["GET"], allowlist, list_allowlist),
        Route::new(services, &["POST"], allowlist, add_allowed_tool),
        Route::new(services, &["DELETE"], tool, remove_allowed_tool),
    ]
}

async fn list_servers(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    let allowlist = allowlist(&services);
    let mut views = Vec::new();
    for server in servers(&services) {
        let found = services.probe.probe(&server).await;
        views.push(server_view(&server, &found.outcome, &allowlist));
    }
    Ok(ok(&Value::Array(views)))
}

async fn add_server(
    services: Arc<AdminServices>,
    mut request: Request,
) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let body = body_of(&mut request).await?;
    let server = server_config(&text_field(&body, "name")?, &text_field(&body, "target")?)?;
    if servers(&services).iter().any(|s| s.name == server.name) {
        let reason = format!(
            "{} is already configured; remove it before adding it again",
            server.name
        );
        let refusal = Refusal::of(&FEDERATION_SERVERS, reason).attempted(&server.name);
        return refusal.conflict().record(&services, &operator).await;
    }

    let found = services.probe.probe(&server).await.outcome;
    if let Err(failure) = &found {
        // Not named: it is not configured, so it is still only text that arrived in a body.
        let reason = format!("{UNRECOGNISED} could not be reached: {failure}");
        let refusal = Refusal::of(&FEDERATION_SERVERS, reason);
        return refusal.record(&services, &operator).await;
    }

    let mut words = words(&services, &FEDERATION_SERVERS);
    words.push(format!("{}={}", server.name, server.target));
    write(&services, &FEDERATION_SERVERS, &words, &operator).await?;
    let name = &server.name;
    tracing::info!(
        server = name,
        operator = operator.name,
        "admin.federation.server_added"
    );
    let offered = found.as_ref().map_or(0, Vec::len);
    let detail = format!("{name} answered and offers {offered} tool(s)");
    let view = server_view(&server, &found, &allowlist(&services));
    let key = FEDERATION_SERVERS.spec.key;
    Ok(changed(key, &detail, json!({"server": view})))
}

async fn remove_server(services: Arc<AdminServices>, request: Request) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let name = request.param("name");
    if !servers(&services).iter().any(|s| s.name == name) {
        let detail = format!("{UNRECOGNISED} is not a configured server");
        return Err(Refused::with_status(StatusCode::NOT_FOUND, detail).into());
    }

    let allowlist = allowlist(&services);
    let listed = allowlist.iter().filter(|entry| entry.server == name);
    let mut listed: Vec<String> = listed.map(AllowedTool::qualified_name).collect();
    if !listed.is_empty() {
        // A tool naming a server that is not configured stops the bot booting.
        listed.sort_unstable();
        let reason = format!(
            "{name} still provides allowlisted tools ({}); remove them first, or the agent will \
             refuse to start",
            listed.join(", ")
        );
        let attempted = format!("remove {name}");
        let refusal = Refusal::of(&FEDERATION_SERVERS, reason).attempted(&attempted);
        return refusal.conflict().record(&services, &operator).await;
    }

    let mut words = words(&services, &FEDERATION_SERVERS);
    words.retain(|word| pytext::strip(word.split('=').next().unwrap_or_default()) != name);
    write(&services, &FEDERATION_SERVERS, &words, &operator).await?;
    tracing::info!(
        server = name,
        operator = operator.name,
        "admin.federation.server_removed"
    );
    let key = FEDERATION_SERVERS.spec.key;
    Ok(changed(key, &format!("{name} removed"), json!({})))
}

async fn list_allowlist(services: Arc<AdminServices>, _: Request) -> anyhow::Result<Response> {
    Ok(ok(&allowlist(&services).iter().map(entry_view).collect()))
}

async fn add_allowed_tool(
    services: Arc<AdminServices>,
    mut request: Request,
) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let body = body_of(&mut request).await?;
    let server_name = text_field(&body, "server")?;
    let tool = text_field(&body, "tool")?;
    let read_only = flag_field(&body, "read_only")?;
    let confirmation = body.get("confirm_tool_name").and_then(Value::as_str);

    let server = configured_server(&services, &operator, &server_name).await?;
    let name = qualify(&server.name, &tool);
    let listed = allowlist(&services);
    if listed.iter().any(|entry| entry.qualified_name() == name) {
        let detail = format!("{name} is already allowlisted");
        return Err(Refused::with_status(StatusCode::CONFLICT, detail).into());
    }
    let advertised = offered_tool(&services, &operator, &server, &tool).await?;
    let suffix = if read_only {
        READ_ONLY_SUFFIX
    } else {
        check_mutation(&services, &operator, &server.name, &tool, confirmation).await?;
        MUTATION_SUFFIX
    };
    // Built by parsing the text that will be stored, so what the console shows is what the bot reads.
    let spec = format!("{name}:{suffix}");
    let entry = parse_allowed_tool(&spec).map_err(|error| Refused::new(error.to_string()))?;

    let mut words = words(&services, &FEDERATION_TOOL_ALLOWLIST);
    words.push(spec);
    write(&services, &FEDERATION_TOOL_ALLOWLIST, &words, &operator).await?;
    if entry.mutation_enabled {
        record_escalation(&services, &operator, &entry).await?;
    }
    tracing::info!(
        tool = name,
        mutating = entry.mutation_enabled,
        operator = operator.name,
        "admin.federation.tool_allowed"
    );
    Ok(changed(
        FEDERATION_TOOL_ALLOWLIST.spec.key,
        &format!("{name} is now available to the agent"),
        json!({"tool": entry_view(&entry), "warning": effect_warning(&entry, advertised)}),
    ))
}

async fn remove_allowed_tool(
    services: Arc<AdminServices>,
    request: Request,
) -> anyhow::Result<Response> {
    let operator = acting(&request)?;
    let name = qualify(request.param("server"), request.param("tool"));
    let listed = allowlist(&services);
    if !listed.iter().any(|entry| entry.qualified_name() == name) {
        let detail = format!("{UNRECOGNISED} is not allowlisted");
        return Err(Refused::with_status(StatusCode::NOT_FOUND, detail).into());
    }

    let mut words = words(&services, &FEDERATION_TOOL_ALLOWLIST);
    words.retain(|word| !is_entry(word, &name));
    write(&services, &FEDERATION_TOOL_ALLOWLIST, &words, &operator).await?;
    let operator = operator.name;
    tracing::info!(tool = name, operator, "admin.federation.tool_revoked");
    let detail = format!("{name} is no longer available");
    let key = FEDERATION_TOOL_ALLOWLIST.spec.key;
    Ok(changed(key, &detail, json!({})))
}

// --- refusing on the record ------------------------------------------------

/// A refusal that is also written to the change record.
///
/// `attempted` may only hold a name the console recognised before the request arrived.
struct Refusal<'a> {
    key: &'static str,
    reason: String,
    attempted: Option<&'a str>,
    status: StatusCode,
}

impl<'a> Refusal<'a> {
    fn of(setting: &Setting<Vec<String>>, reason: String) -> Self {
        Self {
            key: setting.spec.key,
            reason,
            attempted: None,
            status: StatusCode::BAD_REQUEST,
        }
    }

    fn attempted(mut self, name: &'a str) -> Self {
        self.attempted = Some(name);
        self
    }

    fn conflict(mut self) -> Self {
        self.status = StatusCode::CONFLICT;
        self
    }

    /// Records the refusal, and is then always an error.
    async fn record<T>(self, services: &AdminServices, operator: &Actor) -> anyhow::Result<T> {
        let change = refused(operator, self.key, &self.reason, None, self.attempted);
        services.record(change).await?;
        Err(Refused::with_status(self.status, self.reason).into())
    }
}

// --- checks ----------------------------------------------------------------

async fn configured_server(
    services: &AdminServices,
    operator: &Actor,
    name: &str,
) -> anyhow::Result<ServerConfig> {
    let configured = servers(services);
    if let Some(server) = configured.iter().find(|server| server.name == name) {
        return Ok(server.clone());
    }
    let names = configured.iter().map(|server| server.name.as_str());
    let known = listing(names, "none");
    let reason = format!(
        "{UNRECOGNISED} is not a configured server, so its tools cannot be allowlisted; the \
         configured servers are {known}"
    );
    let refusal = Refusal::of(&FEDERATION_TOOL_ALLOWLIST, reason);
    refusal.record(services, operator).await
}

/// The effect the server advertises for the tool. Here a submitted name becomes one the console
/// knows, so neither refusal repeats it.
async fn offered_tool(
    services: &AdminServices,
    operator: &Actor,
    server: &ServerConfig,
    tool: &str,
) -> anyhow::Result<ToolEffect> {
    let name = &server.name;
    let reason = match services.probe.probe(server).await.outcome {
        Err(failure) => format!(
            "{name} could not be reached ({failure}), so the console cannot confirm it offers \
             {UNRECOGNISED}"
        ),
        Ok(tools) => {
            if let Some(advertised) = tools.iter().find(|t| t.name == tool) {
                return Ok(advertised.effect);
            }
            let offered = listing(tools.iter().map(|t| t.name.as_str()), "nothing");
            format!("{name} does not offer {UNRECOGNISED}; it offers {offered}")
        }
    };
    let refusal = Refusal::of(&FEDERATION_TOOL_ALLOWLIST, reason);
    refusal.record(services, operator).await
}

/// A mutating tool needs a confirmation naming *that* tool, bare or qualified, and somebody who may
/// spend it: the bot refuses to boot with a mutating tool nobody holds a credential for.
async fn check_mutation(
    services: &AdminServices,
    operator: &Actor,
    server: &str,
    tool: &str,
    confirmation: Option<&str>,
) -> anyhow::Result<()> {
    let name = qualify(server, tool);
    let confirmed = confirmation.map(pytext::strip);
    let reason = if confirmed != Some(tool) && confirmed != Some(name.as_str()) {
        format!(
            "enabling {name} changes state on {server}; the request must confirm it by naming the \
             tool exactly ({})",
            quoted(tool)
        )
    } else if !has_credential_holder(services, server) {
        format!(
            "nobody holds a credential on {server}; name them in {} as server=platform:user_id \
             before enabling {name}, or the agent will refuse to start",
            FEDERATION_CREDENTIAL_HOLDERS.spec.key
        )
    } else {
        return Ok(());
    };
    let refusal = Refusal::of(&FEDERATION_TOOL_ALLOWLIST, reason).attempted(&name);
    refusal.record(services, operator).await
}

/// Records enabling a mutating tool as a widening. The store writes an entry for the setting's text;
/// this one says what that text *means*, which a diff of two allowlists does not at a glance.
async fn record_escalation(
    services: &AdminServices,
    operator: &Actor,
    entry: &AllowedTool,
) -> anyhow::Result<()> {
    let key = FEDERATION_TOOL_ALLOWLIST.spec.key;
    let setting = format!("{key}:{}", entry.qualified_name());
    let after = format!(
        "enabled; {} may change state on {}",
        entry.tool, entry.server
    );
    let reason = "confirmed by name from the console; every call is still put to the person who \
                  asked before it is made";
    let change = escalation(
        operator,
        &setting,
        Some("not enabled"),
        Some(&after),
        Some(reason),
    );
    services.record(change).await
}

// --- the settings ----------------------------------------------------------

fn words(services: &AdminServices, setting: &Setting<Vec<String>>) -> Vec<String> {
    services.configuration.current().get(setting)
}

fn servers(services: &AdminServices) -> Vec<ServerConfig> {
    parsed(&words(services, &FEDERATION_SERVERS), parse_server)
}

fn allowlist(services: &AdminServices) -> Vec<AllowedTool> {
    let words = words(services, &FEDERATION_TOOL_ALLOWLIST);
    parsed(&words, parse_allowed_tool)
}

fn has_credential_holder(services: &AdminServices, server: &str) -> bool {
    let words = words(services, &FEDERATION_CREDENTIAL_HOLDERS);
    words
        .iter()
        .any(|word| match parse_credential_holder(word) {
            Ok((held, _)) => held == server,
            Err(_) => {
                tracing::warn!(entry = word, "admin.federation.unreadable_holder");
                false
            }
        })
}

/// Every entry that parses. An unreadable one cannot come from this console, so it is from the
/// environment or a hand-edited row; skipping it keeps the screen usable.
fn parsed<T>(words: &[String], read: fn(&str) -> Result<T, ConfigurationError>) -> Vec<T> {
    let entries = words.iter().filter_map(|word| {
        let entry = read(word);
        if entry.is_err() {
            tracing::warn!(entry = word, "admin.federation.unreadable_entry");
        }
        entry.ok()
    });
    entries.collect()
}

/// Stores the whole setting, then re-reads it so the console is current.
async fn write(
    services: &AdminServices,
    setting: &Setting<Vec<String>>,
    words: &[String],
    operator: &Actor,
) -> anyhow::Result<()> {
    let text = words.join(" ");
    let display = operator.display.as_deref();
    let editor = &services.editor;
    editor
        .set(setting.spec.key, &text, &operator.name, display)
        .await?;
    services.configuration.refresh().await;
    Ok(())
}

/// Validates a submitted server, including how it will be *stored*: one text row split on spaces and
/// commas, in which a target containing either would read back as two entries.
fn server_config(name: &str, target: &str) -> Result<ServerConfig, Refused> {
    if target.contains(|c| c == ',' || pytext::is_space(c)) {
        return Err(Refused::new(
            "a server target cannot contain spaces or commas; the stored setting separates \
             entries with them",
        ));
    }
    // The error quotes the name it rejected, which is wrong here: the name box sits next to the
    // target box, and a credential lands in the wrong one. So the rule is sent instead.
    ServerConfig::new(name, target, DEFAULT_TIMEOUT).map_err(|_| {
        Refused::new(format!(
            "a server name must be 1-64 characters of lowercase letters, digits, '_' or '-', and \
             must not contain '{QUALIFIER}'"
        ))
    })
}

fn is_entry(word: &str, qualified_name: &str) -> bool {
    let mut parts = word.splitn(3, ':');
    let server = parts.next().unwrap_or_default();
    qualify(server, parts.next().unwrap_or_default()) == qualified_name
}

fn listing<'a>(names: impl Iterator<Item = &'a str>, none: &str) -> String {
    let mut names: Vec<&str> = names.collect();
    names.sort_unstable();
    if names.is_empty() {
        return none.to_owned();
    }
    names.join(", ")
}

// --- rendering -------------------------------------------------------------

fn server_view(
    server: &ServerConfig,
    found: &Result<Vec<DiscoveredTool>, String>,
    allowlist: &[AllowedTool],
) -> Value {
    let tools = found.as_deref().unwrap_or_default().iter().map(|tool| {
        // The last of two entries for one tool counts.
        let mut entries = allowlist.iter().rev();
        let entry = entries.find(|e| e.server == server.name && e.tool == tool.name);
        tool_view(tool, entry)
    });
    json!({
        "name": server.name,
        "target": server.target,
        "reachable": found.is_ok(),
        "failure": found.as_ref().err(),
        "tools": tools.collect::<Value>(),
    })
}

fn tool_view(advertised: &DiscoveredTool, entry: Option<&AllowedTool>) -> Value {
    let effect = effect_for(entry, advertised.effect);
    json!({
        "name": advertised.name,
        // What the agent will treat it as, not what the server called it.
        "effect": effect.as_str(),
        "mutates": effect.mutates(),
        // Apart, so an operator sees that the claim grants nothing until they say so.
        "claims_read_only": advertised.effect == ToolEffect::ReadOnly,
        "allowlisted": entry.is_some(),
        "mutation_enabled": entry.is_some_and(|entry| entry.mutation_enabled),
    })
}

fn entry_view(entry: &AllowedTool) -> Value {
    json!({
        "server": entry.server,
        "tool": entry.tool,
        "effect": entry.effect.unwrap_or(ToolEffect::Undetermined).as_str(),
        "mutation_enabled": entry.mutation_enabled,
        "credential": entry.credential.as_str(),
    })
}

/// Said when an operator declares read-only a tool its server says mutates. The registry keeps the
/// server's claim, so storing that silently would look like it worked.
fn effect_warning(entry: &AllowedTool, advertised: ToolEffect) -> Option<String> {
    let disagree = !entry.mutation_enabled && advertised == ToolEffect::Mutating;
    disagree.then(|| {
        format!(
            "{} declares {} state-changing, so the agent will treat it as mutating and refuse to \
             call it until it is enabled as such",
            entry.server, entry.tool
        )
    })
}
