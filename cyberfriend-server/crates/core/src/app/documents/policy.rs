//! The limits and allowlists that make parsing untrusted uploads survivable.
//!
//! Every value here bounds something an uploader controls: how many bytes they can make us read,
//! how much text those can expand into, how long we will spend, and which formats we look at.
//! The defaults are deliberately small.
use std::{collections::BTreeSet, time::Duration};

use anyhow::Context;
use unicode_normalization::UnicodeNormalization;

use super::model::DocumentFormat;
use crate::pytext;

pub const MIB: usize = 1024 * 1024;

/// OAuth scopes that read more than what has been shared with the team. A credential holding any
/// of these turns "post a link" into "make the bot read a private document aloud", which needs no
/// access from the attacker at all.
pub const OVERBROAD_SCOPES: [&str; 9] = [
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/drive.readonly",
    "https://www.googleapis.com/auth/drive.metadata",
    "drive",
    "drive.readonly",
    "notion.workspace",
    "workspace.read_all",
    "admin",
    "domain_wide_delegation",
];

/// A configured credential reads wider than the team can.
///
/// A configuration error, meant to stop a deployment: every other control here is irrelevant if
/// the bot can read what nobody in the channel could.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CredentialScopeError {
    #[error("{name}: credential scopes read more than the team can: {scopes:?}")]
    Overbroad { name: String, scopes: Vec<String> },
    #[error(
        "{name}: no shared containers configured; the credential's reach is therefore unbounded \
         relative to the team's"
    )]
    Unbounded { name: String },
}

/// Hard bounds on one parse. All are enforced, not just size.
///
/// Size alone does not bound extraction: a few hundred kilobytes of zip can decompress into
/// gigabytes, and a small malformed PDF can loop a parser forever.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsingLimits {
    pub max_input_bytes: usize,
    pub max_extracted_bytes: usize,
    /// Enforced by killing the parser rather than waiting for it.
    pub max_seconds: f64,
    pub max_memory_bytes: usize,
    pub max_nesting_depth: usize,
    pub max_archive_entries: usize,
    /// Ratio of extracted to input bytes past which a file is an archive bomb rather than an
    /// unusually compressible document.
    pub max_expansion_ratio: f64,
}

impl Default for ParsingLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 16 * MIB,
            max_extracted_bytes: 8 * MIB,
            max_seconds: 20.0,
            max_memory_bytes: 512 * MIB,
            max_nesting_depth: 20,
            max_archive_entries: 512,
            max_expansion_ratio: 200.0,
        }
    }
}

impl ParsingLimits {
    pub fn timeout(&self) -> Duration {
        seconds(self.max_seconds)
    }
}

/// A configured number of seconds. One that is negative or not a number allows no time at all.
fn seconds(value: f64) -> Duration {
    if value.is_nan() || value <= 0.0 {
        return Duration::ZERO;
    }
    Duration::try_from_secs_f64(value).unwrap_or(Duration::MAX)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkingLimits {
    pub max_tokens: usize,
    pub overlap_tokens: usize,
    pub min_tokens: usize,
}

impl Default for ChunkingLimits {
    fn default() -> Self {
        Self {
            max_tokens: 400,
            overlap_tokens: 60,
            min_tokens: 24,
        }
    }
}

/// One external system we are willing to follow links into.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalSource {
    pub name: String,
    /// Matched against a link's host exactly, or as a suffix on a dot boundary, so
    /// `drive.google.com` never matches `drive.google.com.evil.test`.
    pub hosts: BTreeSet<String>,
    pub scopes: BTreeSet<String>,
    /// The escalation control: a fetched document must report membership of one of these. One the
    /// credential can read but that lives outside them is discarded as if it did not exist.
    pub shared_containers: BTreeSet<String>,
}

impl ExternalSource {
    pub fn matches(&self, url: &str) -> bool {
        let Some(host) = http_host(url) else {
            return false;
        };
        self.hosts.iter().any(|allowed| {
            host.strip_suffix(allowed.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    /// Whether a fetched document lives somewhere the team already reaches.
    ///
    /// Fails closed: with no declared shared containers, nothing is in scope.
    pub fn permits_container(&self, containers: &BTreeSet<String>) -> bool {
        !containers.is_disjoint(&self.shared_containers)
    }
}

/// The host of an http(s) URL, split off as `urllib.parse.urlsplit` does.
///
/// Not the WHATWG rules of the `url` crate: those read `\` as `/`, so the two disagree about which
/// host `https://a\@b` names. A URL whose host is ambiguous or bracketed has none here.
fn http_host(url: &str) -> Option<String> {
    let url: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let (scheme, rest) = url.split_once(':')?;
    if !["http", "https"].contains(&scheme.to_ascii_lowercase().as_str()) {
        return None;
    }
    let authority = rest.strip_prefix("//")?.split(['/', '?', '#']).next()?;
    if authority.contains(['[', ']']) || hides_a_delimiter(authority) {
        return None;
    }
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_lowercase())
}

/// Whether compatibility normalisation, which a resolver may apply, would produce a character that
/// ends the host.
fn hides_a_delimiter(authority: &str) -> bool {
    !authority.is_ascii()
        && authority
            .chars()
            .filter(|c| !matches!(c, '@' | ':'))
            .nfkc()
            .any(|c| matches!(c, '/' | '?' | '#' | '@' | ':'))
}

/// Whether, and where, we follow links out of Discord.
///
/// Disabled by default. Fetching external documents adds a second system's contents to the archive
/// and a credential that can reach them, and neither should appear because someone forgot to opt
/// out.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalPolicy {
    pub enabled: bool,
    pub sources: Vec<ExternalSource>,
    pub max_fetch_bytes: usize,
    pub max_fetch_seconds: f64,
    pub max_attempts: i64,
}

impl Default for ExternalPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            sources: Vec::new(),
            max_fetch_bytes: 16 * MIB,
            max_fetch_seconds: 15.0,
            max_attempts: 3,
        }
    }
}

impl ExternalPolicy {
    /// The configured source a URL belongs to. `None` means "do not fetch", and nothing fetches an
    /// unmatched URL: arbitrary URLs are not reachable from this path at all.
    pub fn source_for(&self, url: &str) -> Option<&ExternalSource> {
        self.sources
            .iter()
            .find(|source| self.enabled && source.matches(url))
    }

    /// Rejects a credential scoped wider than the team's own access.
    ///
    /// Called when the ingestion service is built, so an over-scoped deployment fails to start
    /// instead of failing quietly when it reads something it should not have.
    pub fn verify_credentials(&self) -> Result<(), CredentialScopeError> {
        for source in &self.sources {
            let name = source.name.clone();
            let scopes: Vec<_> = source
                .scopes
                .iter()
                .filter(|scope| OVERBROAD_SCOPES.contains(&scope.as_str()))
                .cloned()
                .collect();
            if !scopes.is_empty() {
                return Err(CredentialScopeError::Overbroad { name, scopes });
            }
            if source.shared_containers.is_empty() {
                return Err(CredentialScopeError::Unbounded { name });
            }
        }
        Ok(())
    }

    pub fn timeout(&self) -> Duration {
        seconds(self.max_fetch_seconds)
    }
}

/// Everything ingestion is allowed to do with an untrusted file.
#[derive(Clone, Debug, PartialEq)]
pub struct DocumentPolicy {
    pub allowed_formats: BTreeSet<DocumentFormat>,
    pub limits: ParsingLimits,
    pub chunking: ChunkingLimits,
    pub external: ExternalPolicy,
    pub max_attachment_attempts: i64,
}

impl Default for DocumentPolicy {
    fn default() -> Self {
        Self {
            allowed_formats: DocumentFormat::ALL.into(),
            limits: ParsingLimits::default(),
            chunking: ChunkingLimits::default(),
            external: ExternalPolicy::default(),
            max_attachment_attempts: 3,
        }
    }
}

impl DocumentPolicy {
    pub fn allows(&self, format: DocumentFormat) -> bool {
        self.allowed_formats.contains(&format)
    }

    /// Builds a policy from the environment, read through `variable`.
    ///
    /// Kept here rather than with the general settings because these values are a parsing threat
    /// model, and because the external switch has to default to off whatever else is configured.
    pub fn from_env(variable: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let env = Environment(variable);
        let defaults = Self::default();
        Ok(Self {
            allowed_formats: env.formats()?,
            limits: ParsingLimits {
                max_input_bytes: env
                    .number("DOCUMENT_MAX_INPUT_BYTES", defaults.limits.max_input_bytes)?,
                max_extracted_bytes: env.number(
                    "DOCUMENT_MAX_EXTRACTED_BYTES",
                    defaults.limits.max_extracted_bytes,
                )?,
                max_seconds: env
                    .number("DOCUMENT_MAX_PARSE_SECONDS", defaults.limits.max_seconds)?,
                max_memory_bytes: env.number(
                    "DOCUMENT_MAX_MEMORY_BYTES",
                    defaults.limits.max_memory_bytes,
                )?,
                ..defaults.limits
            },
            chunking: ChunkingLimits {
                max_tokens: env
                    .number("DOCUMENT_CHUNK_MAX_TOKENS", defaults.chunking.max_tokens)?,
                overlap_tokens: env.number(
                    "DOCUMENT_CHUNK_OVERLAP_TOKENS",
                    defaults.chunking.overlap_tokens,
                )?,
                ..defaults.chunking
            },
            external: ExternalPolicy {
                enabled: env.flag("EXTERNAL_DOCUMENTS_ENABLED"),
                sources: env.sources(),
                max_fetch_bytes: env.number(
                    "EXTERNAL_MAX_FETCH_BYTES",
                    defaults.external.max_fetch_bytes,
                )?,
                max_fetch_seconds: env.number(
                    "EXTERNAL_MAX_FETCH_SECONDS",
                    defaults.external.max_fetch_seconds,
                )?,
                ..defaults.external
            },
            max_attachment_attempts: defaults.max_attachment_attempts,
        })
    }
}

struct Environment<'a>(&'a dyn Fn(&str) -> Option<String>);

impl Environment<'_> {
    /// The trimmed value, or `None` when it is unset or blank.
    fn text(&self, name: &str) -> Option<String> {
        (self.0)(name)
            .map(|raw| pytext::strip(&raw).to_owned())
            .filter(|value| !value.is_empty())
    }

    fn number<T>(&self, name: &str, default: T) -> anyhow::Result<T>
    where
        T: std::str::FromStr<Err: std::error::Error + Send + Sync + 'static>,
    {
        self.text(name).map_or(Ok(default), |raw| {
            raw.parse()
                .with_context(|| format!("{name} is not a valid number: {raw:?}"))
        })
    }

    fn flag(&self, name: &str) -> bool {
        self.text(name)
            .is_some_and(|raw| ["1", "true", "yes", "on"].contains(&raw.to_lowercase().as_str()))
    }

    /// Words separated by commas or whitespace.
    fn set(&self, name: &str) -> BTreeSet<String> {
        let raw = self.text(name).unwrap_or_default().replace(',', " ");
        pytext::split(&raw).map(str::to_owned).collect()
    }

    fn formats(&self) -> anyhow::Result<BTreeSet<DocumentFormat>> {
        let names = self.set("DOCUMENT_ALLOWED_FORMATS");
        if names.is_empty() {
            return Ok(DocumentFormat::ALL.into());
        }
        names
            .iter()
            .map(|name| {
                DocumentFormat::parse(name)
                    .with_context(|| format!("DOCUMENT_ALLOWED_FORMATS: unknown format {name:?}"))
            })
            .collect()
    }

    fn sources(&self) -> Vec<ExternalSource> {
        self.set("EXTERNAL_DOCUMENT_SOURCES")
            .into_iter()
            .map(|name| {
                let setting = |suffix| format!("EXTERNAL_{}_{suffix}", name.to_uppercase());
                ExternalSource {
                    hosts: self.set(&setting("HOSTS")),
                    scopes: self.set(&setting("SCOPES")),
                    shared_containers: self.set(&setting("CONTAINERS")),
                    name,
                }
            })
            .collect()
    }
}
