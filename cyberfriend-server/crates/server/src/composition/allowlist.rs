//! What an operator may write about external servers and tools, and how it is read.
use std::collections::{BTreeSet, HashMap};

use cyberfriend_adapters::mcp_client::config::{
    AllowedTool, ConfigurationError, DEFAULT_TIMEOUT, ServerConfig,
};
use cyberfriend_core::{
    app::authorization::{CredentialScope, ToolEffect},
    domain::identity::PersonRef,
    pynumber,
    pytext::{is_space, strip},
};

use crate::config::Settings;

/// Declares a tool read-only: two letters, because it grants nothing.
pub const READ_ONLY_SUFFIX: &str = "ro";

/// Declares a tool state-changing AND enables it. Spelled out, deliberately.
///
/// Letting the agent change something outside CyberFriend costs a phrase nobody types by accident,
/// and a second statement of who may spend it (`FEDERATION_CREDENTIAL_HOLDERS`). Neither means
/// anything without the other. A misspelling is a startup error.
pub const MUTATION_SUFFIX: &str = "enable-mutation";

fn malformed<T>(reason: String) -> Result<T, ConfigurationError> {
    Err(ConfigurationError(reason))
}

/// Text in quotes, as the Python release printed it in messages.
pub fn quoted(text: &str) -> String {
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

/// Reads one `name=target` entry.
pub fn parse_server(spec: &str) -> Result<ServerConfig, ConfigurationError> {
    let Some((name, target)) = spec.split_once('=') else {
        let spec = quoted(spec);
        return malformed(format!(
            "federation server {spec} must be written name=target"
        ));
    };
    ServerConfig::new(strip(name), strip(target), DEFAULT_TIMEOUT)
}

/// Reads one `server:tool` entry and whatever the operator declared about it.
///
/// Without a suffix the effect is undetermined, which counts as mutating and is not enabled, so the
/// quiet outcome of a typo is a tool that is refused, never one that writes unasked. `:ro` is the
/// only thing in the system that may mark a tool read-only: a server's own advertisement never
/// reaches here.
pub fn parse_allowed_tool(spec: &str) -> Result<AllowedTool, ConfigurationError> {
    let (server, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let (tool, suffix) = rest.split_once(':').unwrap_or((rest, ""));
    if server.is_empty() || tool.is_empty() {
        let spec = quoted(spec);
        return malformed(format!(
            "federation tool {spec} must be written \
             server:tool[:{READ_ONLY_SUFFIX}|:{MUTATION_SUFFIX}]"
        ));
    }
    // A closed set: what one entry can say about a tool is one of these sentences.
    let (effect, credential, mutation_enabled) = match suffix {
        "" => (None, CredentialScope::NarrowReadOnly, false),
        READ_ONLY_SUFFIX => (
            Some(ToolEffect::ReadOnly),
            CredentialScope::NarrowReadOnly,
            false,
        ),
        // Per requester or not at all: the bot's own identity is never the authority of a write.
        MUTATION_SUFFIX => (
            Some(ToolEffect::Mutating),
            CredentialScope::PerRequester,
            true,
        ),
        unknown => {
            return malformed(format!(
                "federation tool {}: {} is not a known declaration; the only suffixes are \
                 '{MUTATION_SUFFIX}', '{READ_ONLY_SUFFIX}'",
                quoted(spec),
                quoted(unknown)
            ));
        }
    };
    let entry = AllowedTool {
        server: server.to_owned(),
        tool: tool.to_owned(),
        credential,
        effect,
        mutation_enabled,
    };
    entry.validate()?;
    Ok(entry)
}

/// Reads one `server=platform:user_id` entry.
///
/// Written per person rather than as "anyone in the server": the people who may change something
/// through the agent are exactly the ones somebody wrote down.
pub fn parse_credential_holder(spec: &str) -> Result<(String, PersonRef), ConfigurationError> {
    let parts = spec
        .split_once('=')
        .and_then(|(server, who)| Some((strip(server), who.split_once(':')?)))
        .filter(|(server, (platform, _))| !server.is_empty() && !strip(platform).is_empty());
    let Some((server, (platform, user_id))) = parts else {
        let spec = quoted(spec);
        return malformed(format!(
            "federation credential holder {spec} must be written server=platform:user_id"
        ));
    };
    match whole_number(strip(user_id)) {
        Some(id) if !user_id.contains('-') => {
            Ok((server.to_owned(), PersonRef::new(strip(platform), id)))
        }
        _ => malformed(format!(
            "federation credential holder {}: {} is not an account id",
            quoted(spec),
            quoted(user_id)
        )),
    }
}

/// A number written in digits, with a minus sign or none.
///
/// `None` also for one that does not fit 64 bits: no platform has such an id.
pub fn whole_number(text: &str) -> Option<i64> {
    let is_plain = !text.contains(|c| c == '+' || c == '_' || is_space(c));
    is_plain.then(|| pynumber::int(text)).flatten()
}

/// Who holds their own credential on each server.
pub type CredentialHolders = HashMap<String, BTreeSet<PersonRef>>;

/// Who holds their own credential on each federated server.
///
/// Empty is the default and the safe one: with nobody named, a per-requester tool is refused rather
/// than falling back to the bot's own identity, which would hand every member whatever it holds.
pub fn build_credential_holders(
    settings: &Settings,
) -> Result<CredentialHolders, ConfigurationError> {
    let mut holders = CredentialHolders::new();
    for spec in &settings.federation_credential_holders {
        let (server, person) = parse_credential_holder(spec)?;
        holders.entry(server).or_default().insert(person);
    }
    Ok(holders)
}
