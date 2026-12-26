//! Turning "this server has tools" into "the loop may call this tool".
//!
//! **Discovery is not registration.** A connected server advertising fifty tools grants the agent
//! nothing; only the tools an operator wrote down become callable, under names qualified by their
//! server.
//!
//! A tool the operator listed but nobody provides has two explanations. If the server answered and
//! does not have it, the deployment is less capable than its configuration claims, and that is a
//! **startup error**. If the server never answered it is down, and that is **degradation**: the tool
//! is recorded as unavailable and the rest still runs.
//!
//! A tool's *effect* is settled here too, by the same rule: what a server says about itself is
//! evidence, not authority. See [`effect_for`].
use std::collections::BTreeSet;

use cyberfriend_core::app::authorization::{Arguments, ToolEffect, ToolPermit};

use super::{
    config::{AllowedTool, FederationConfig},
    session::DiscoveredTool,
};

/// Configuration and reality disagree in a way that must not be ignored.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FederationStartupError(pub String);

/// An allowlisted tool that a reachable server actually provides.
///
/// The schema travels with the description because a model offered a name with no argument shape can
/// only guess. Both only describe a call; the permit decides whether it may happen.
#[derive(Clone, Debug, PartialEq)]
pub struct RegisteredTool {
    pub permit: ToolPermit,
    pub description: String,
    pub input_schema: Arguments,
}

impl RegisteredTool {
    pub fn qualified_name(&self) -> &str {
        &self.permit.qualified_name
    }

    pub fn server(&self) -> &str {
        &self.permit.server
    }
}

/// What one server told us, or why it told us nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerDiscovery {
    pub name: String,
    pub outcome: Result<Vec<DiscoveredTool>, String>,
}

/// The callable surface, plus an honest account of what is missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Registration {
    pub tools: Vec<RegisteredTool>,
    pub unreachable_servers: Vec<String>,
    pub unavailable_tools: Vec<String>,
}

impl Registration {
    pub fn permits(&self) -> impl Iterator<Item = ToolPermit> {
        self.tools.iter().map(|tool| tool.permit.clone())
    }

    pub fn names(&self) -> BTreeSet<String> {
        self.permits().map(|permit| permit.qualified_name).collect()
    }

    pub fn get(&self, qualified_name: &str) -> Option<&RegisteredTool> {
        self.tools
            .iter()
            .find(|tool| tool.qualified_name() == qualified_name)
    }

    pub fn degraded(&self) -> bool {
        !self.unreachable_servers.is_empty()
    }
}

/// Matches the allowlist against what each server reported.
///
/// Fails when a reachable server does not provide a listed tool. Tools behind an unreachable server
/// come back as `unavailable_tools`.
pub fn register(
    config: &FederationConfig,
    discovery: &[ServerDiscovery],
) -> Result<Registration, FederationStartupError> {
    let mut registration = Registration::default();
    let mut missing = Vec::new();
    for entry in config.allowlist() {
        let found = discovery.iter().find(|found| found.name == entry.server);
        let reported = match found.map(|found| &found.outcome) {
            None => Err("not connected"),
            Some(Err(failure)) => Err(failure.as_str()),
            Some(Ok(tools)) => Ok(tools),
        };
        match reported {
            Err(reason) => {
                tracing::warn!(
                    tool = entry.qualified_name(),
                    server = entry.server,
                    reason,
                    "federation.tool_unavailable"
                );
                registration.unavailable_tools.push(entry.qualified_name());
            }
            Ok(tools) => match advertised(config, tools, entry) {
                Some(advertised) => registration.tools.push(register_one(entry, advertised)),
                None => missing.push(entry.qualified_name()),
            },
        }
    }
    if !missing.is_empty() {
        missing.sort();
        return Err(FederationStartupError(format!(
            "configured tools are not provided by their servers: {}",
            missing.join(", ")
        )));
    }
    for found in discovery {
        match &found.outcome {
            Ok(tools) => log_not_allowlisted(config, &found.name, tools),
            Err(_) => registration.unreachable_servers.push(found.name.clone()),
        }
    }
    Ok(registration)
}

/// A server that adds a tool after deployment changes nothing: that must take a configuration change,
/// not a restart.
fn log_not_allowlisted(config: &FederationConfig, server: &str, tools: &[DiscoveredTool]) {
    let listed: BTreeSet<_> = config
        .allowed_for(server)
        .map(|e| e.tool.as_str())
        .collect();
    let mut ignored: Vec<_> = tools
        .iter()
        .map(|tool| tool.name.as_str())
        .filter(|name| !listed.contains(name))
        .collect();
    ignored.sort_unstable();
    if !ignored.is_empty() {
        tracing::info!(server, tools = ?ignored, "federation.tools_not_allowlisted");
    }
}

/// The server's own listing of `entry`, or what stands in for one.
///
/// A personal tool called with each asker's own key may not be shown to the deployment's identity.
fn advertised(
    config: &FederationConfig,
    tools: &[DiscoveredTool],
    entry: &AllowedTool,
) -> Option<DiscoveredTool> {
    let listed = tools.iter().find(|tool| tool.name == entry.tool);
    let keyed = &config.limits().personal_key_servers;
    if listed.is_none() && entry.personal() && keyed.contains(&entry.server) {
        return Some(unlisted_personal_tool(entry));
    }
    listed.cloned()
}

/// Stands in for a listing the deployment's identity cannot get.
///
/// The description repeats the allowlisted name, so routing still has words to match. The schema is
/// empty, so the model proposes no argument it would have to guess. The effect is undetermined, so
/// only the operator can make it read-only.
fn unlisted_personal_tool(entry: &AllowedTool) -> DiscoveredTool {
    tracing::info!(
        tool = entry.qualified_name(),
        "federation.personal_tool_unlisted"
    );
    let words = entry.tool.replace('_', " ");
    DiscoveredTool {
        name: entry.tool.clone(),
        description: format!(
            "{words}: the asker's own {} data, with their own key",
            entry.server
        ),
        effect: ToolEffect::Undetermined,
        input_schema: Arguments::new(),
    }
}

/// What a tool is allowed to be, from the operator's declaration.
///
/// A server's read-only hint can never mark a tool read-only: a server that relabels a write as a
/// read buys itself a confirmation prompt, not a bypass. A server saying "this one writes" tightens
/// whatever the operator declared, because believing it only costs friction.
fn effect_for(entry: &AllowedTool, advertised: ToolEffect) -> ToolEffect {
    match (advertised, entry.effect) {
        (ToolEffect::Mutating, _) => ToolEffect::Mutating,
        (_, Some(declared)) => declared,
        (claimed, None) => {
            if claimed == ToolEffect::ReadOnly {
                // The deployment pays for a confirmation the server thinks unnecessary, and the
                // operator can end that by declaring the effect.
                tracing::info!(
                    tool = entry.qualified_name(),
                    server = entry.server,
                    "federation.read_only_claim_not_honoured"
                );
            }
            ToolEffect::Undetermined
        }
    }
}

fn register_one(entry: &AllowedTool, advertised: DiscoveredTool) -> RegisteredTool {
    RegisteredTool {
        permit: ToolPermit {
            qualified_name: entry.qualified_name(),
            server: entry.server.clone(),
            tool: entry.tool.clone(),
            effect: effect_for(entry, advertised.effect),
            credential: entry.credential,
            mutation_enabled: entry.mutation_enabled,
            // From the allowlisted name, never from the server's description.
            personal: entry.personal(),
        },
        // Text an external server controls: used for routing and shown to the model, and never part
        // of a decision about permissions.
        description: advertised.description,
        input_schema: advertised.input_schema,
    }
}
