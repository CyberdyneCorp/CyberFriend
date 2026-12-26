//! Settings an operator may change without a redeploy, and what beats what.
//!
//! Precedence is database, then environment, then default, and every resolved value carries which of
//! the three it came from. A setting edited in the console but overridden by an environment variable
//! looks exactly like a setting that never saved, and an operator who cannot tell those apart edits
//! the same box again instead of looking at the deployment.
//!
//! Three rules are worth reading before changing anything:
//!
//! - **A failed refresh keeps the current configuration.** It does not fall back to the environment:
//!   an operator who has just removed a channel from indexing scope, or revoked a tool, would have
//!   that narrowing silently undone by a database blip. The dangerous direction is widening, so the
//!   safe default is to change nothing.
//! - **A value that cannot be parsed keeps its previous value and is reported.** A running process
//!   must not be taken down by one bad row, and at startup "previous" is the environment.
//! - **Credentials are not settings.** They are read from the environment and are not resolvable
//!   here at all, so a row someone inserts under one of those names is ignored and reported rather
//!   than obeyed. They are also needed *to reach* the database, which makes storing them there
//!   circular.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use indexmap::IndexMap;

use crate::{
    ports::configuration::{
        ConfigurationStore, ResolvedValue, SettingSource, SettingValue, StoredSetting,
    },
    pynumber, pytext,
};

/// How often a long-running process re-reads stored configuration.
///
/// The upper bound on how long a revoked tool stays callable or a de-scoped channel stays indexed,
/// so it is short enough that an operator watching the console sees their change take hold.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// The process environment, by variable name.
pub type Environment = HashMap<String, String>;

// --- failures ---------------------------------------------------------------

/// A change that will not be stored. The message is shown to the operator.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigurationRefused {
    /// An attempt to store a credential.
    #[error("{0}")]
    Secret(String),
    /// A key that is not a setting this system has.
    #[error("{0}")]
    Unknown(String),
    /// A value that does not parse as the setting's type.
    #[error("{0}")]
    Malformed(String),
}

/// A required credential is absent from the environment.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("required credentials are absent from the environment: {0}")]
pub struct MissingSecret(pub String);

// --- parsing ----------------------------------------------------------------

/// How a setting's text is read, and the only wording a refusal may use.
///
/// Stored values are text, because that is what a form submits and what an audit row can hold
/// verbatim. They read as the environment's do, so that `INDEXED_CHANNEL_IDS="100 200"` and a stored
/// "100 200" mean the same thing.
///
/// Reading says whether the text was usable and never why. A refusal travels into the append-only
/// audit table and into the operator's browser, and the likeliest bad value on this surface is a
/// credential pasted into the wrong box: a parser's own message would repeat it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    ChannelIds,
    Words,
    Flag,
    PositiveInt,
    PositiveFloat,
    Probability,
}

impl ValueType {
    /// What a refusal says the setting accepts, in place of what was sent.
    pub fn expects(self) -> &'static str {
        match self {
            Self::ChannelIds => "channel ids, separated by spaces or commas",
            Self::Words => "entries separated by spaces or commas",
            Self::Flag => "true or false",
            Self::PositiveInt => "a whole number greater than 0",
            Self::PositiveFloat => "a number greater than 0",
            Self::Probability => "a number between 0 and 1",
        }
    }

    /// The value `raw` writes, or `None` when it is not one of this type.
    pub fn read(self, raw: &str) -> Option<SettingValue> {
        match self {
            Self::ChannelIds => {
                let ids: Option<_> = words(raw).iter().map(|part| pynumber::int(part)).collect();
                ids.map(SettingValue::ChannelIds)
            }
            Self::Words => Some(SettingValue::Words(words(raw))),
            Self::Flag => flag(raw).map(SettingValue::Flag),
            Self::PositiveInt => pynumber::int(raw)
                .filter(|number| *number > 0)
                .map(SettingValue::Integer),
            Self::PositiveFloat => pynumber::float(raw)
                .filter(|number| number.is_nan() || *number > 0.0)
                .map(SettingValue::Number),
            // Refused rather than clamped: a threshold of 2.0 reports nothing, and "no obligations"
            // is indistinguishable from "nobody asked me anything".
            Self::Probability => pynumber::float(raw)
                .filter(|number| (0.0..=1.0).contains(number))
                .map(SettingValue::Number),
        }
    }
}

/// The parts between whitespace or commas, in the operator's order.
fn words(raw: &str) -> Vec<String> {
    let spaced = raw.replace(',', " ");
    pytext::split(&spaced).map(str::to_owned).collect()
}

fn flag(raw: &str) -> Option<bool> {
    match pytext::strip(raw).to_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

// --- the settings -----------------------------------------------------------

/// One editable setting: its name, how to read its text, and why it exists.
///
/// `key` is the environment variable's name in lowercase, not a separate vocabulary. One name for
/// one setting is what lets a value be explained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingSpec {
    pub key: &'static str,
    pub value_type: ValueType,
    pub summary: &'static str,
}

impl SettingSpec {
    pub fn env_var(&self) -> String {
        self.key.to_uppercase()
    }

    pub fn expects(&self) -> &'static str {
        self.value_type.expects()
    }
}

/// A setting whose value has the Rust type `T`.
pub struct Setting<T: 'static> {
    pub spec: SettingSpec,
    read: fn(&SettingValue) -> Option<T>,
}

macro_rules! settings {
    ($($name:ident: $type:ty = $value_type:ident($variant:ident), $key:literal, $summary:literal;)*) => {
        $(pub static $name: Setting<$type> = Setting {
            spec: SettingSpec {
                key: $key,
                value_type: ValueType::$value_type,
                summary: $summary,
            },
            read: |value| match value {
                SettingValue::$variant(value) => Some(value.clone()),
                _ => None,
            },
        };)*

        // Deliberately absent: `embedding_model` and `embedding_dimensions`. Changing either
        // invalidates every stored vector, so it is a reindex rather than a setting.
        /// Every setting an operator may edit.
        pub static SETTINGS: [&SettingSpec; [$($key),*].len()] = [$(&$name.spec),*];
    };
}

settings! {
    INDEXED_CHANNEL_IDS: BTreeSet<i64> = ChannelIds(ChannelIds), "indexed_channel_ids",
        "channels whose messages are archived; removing one stops ingestion";
    ASK_EXTRACTION_ENABLED: bool = Flag(Flag), "ask_extraction_enabled",
        "whether obligations are extracted from traffic";
    ASK_MIN_CONFIDENCE: f64 = Probability(Number), "ask_min_confidence",
        "presentation threshold for an extracted ask";
    ASK_STALE_AFTER_DAYS: i64 = PositiveInt(Integer), "ask_stale_after_days",
        "when an unanswered ask becomes stale";
    ASK_EXTRACTION_WINDOW_MESSAGES: i64 = PositiveInt(Integer), "ask_extraction_window_messages",
        "messages per extraction batch";
    FEDERATION_SERVERS: Vec<String> = Words(Words), "federation_servers",
        "external MCP servers, as name=target";
    FEDERATION_TOOL_ALLOWLIST: Vec<String> = Words(Words), "federation_tool_allowlist",
        "tools an operator has made available; removing one revokes it";
    FEDERATION_CREDENTIAL_HOLDERS: Vec<String> = Words(Words), "federation_credential_holders",
        "who may spend a state-changing tool";
    FEDERATION_MAX_TOOLS_PER_RUN: i64 = PositiveInt(Integer), "federation_max_tools_per_run",
        "federated tools offered to one run";
    WEB_TOOLS_ENABLED: bool = Flag(Flag), "web_tools_enabled",
        "whether the agent may reach the public web";
    WEB_MAX_CALLS_PER_RUN: i64 = PositiveInt(Integer), "web_max_calls_per_run",
        "outbound calls one question may cause";
    WEB_TIMEOUT_SECONDS: f64 = PositiveFloat(Number), "web_timeout_seconds",
        "how long one outbound call may take";
    WINDOW_MAX_MESSAGES: i64 = PositiveInt(Integer), "window_max_messages",
        "messages per retrieval window";
    WINDOW_MAX_TOKENS: i64 = PositiveInt(Integer), "window_max_tokens",
        "tokens per retrieval window";
    WINDOW_GAP_SECONDS: i64 = PositiveInt(Integer), "window_gap_seconds",
        "silence that ends a retrieval window";
}

fn spec_of(key: &str) -> Option<&'static SettingSpec> {
    SETTINGS.into_iter().find(|spec| spec.key == key)
}

/// The settings a console may offer, in the order it should list them.
pub fn editable_keys() -> Vec<&'static str> {
    let mut keys: Vec<_> = SETTINGS.iter().map(|spec| spec.key).collect();
    keys.sort_unstable();
    keys
}

/// A credential: environment-only, never stored, never displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecretSpec {
    pub key: &'static str,
    pub summary: &'static str,
    pub required: bool,
}

impl SecretSpec {
    pub fn env_var(&self) -> String {
        self.key.to_uppercase()
    }
}

pub const SECRETS: [SecretSpec; 5] = [
    SecretSpec {
        key: "discord_token",
        summary: "the bot's platform token",
        required: true,
    },
    SecretSpec {
        key: "llm_api_key",
        summary: "the model API key",
        required: true,
    },
    SecretSpec {
        key: "database_url",
        summary: "the database URL",
        required: true,
    },
    // Optional, and still a credential: absent means Google is not registered at all, which is a
    // configuration decision, not a secret that may be kept somewhere more convenient.
    SecretSpec {
        key: "serpapi_key",
        summary: "the web search API key",
        required: false,
    },
    SecretSpec {
        key: "account_provisioning_client_secret",
        summary: "the CyberdyneAuth provisioning client's secret",
        required: false,
    },
];

fn secret_of(key: &str) -> Option<SecretSpec> {
    SECRETS.into_iter().find(|secret| secret.key == key)
}

fn is_set(environ: &Environment, variable: &str) -> bool {
    let value = environ.get(variable);
    value.is_some_and(|value| !pytext::strip(value).is_empty())
}

/// Fails loudly, naming the setting, when a required credential is absent.
///
/// A process that starts without its model key fails later, once, inside whichever job first needed
/// it, which reads as an outage rather than as a missing variable.
pub fn check_required_secrets(environ: &Environment) -> Result<(), MissingSecret> {
    let missing = SECRETS
        .iter()
        .filter(|secret| secret.required && !is_set(environ, &secret.env_var()));
    let named: Vec<_> = missing
        .map(|s| format!("{} ({}: {})", s.key, s.env_var(), s.summary))
        .collect();
    if named.is_empty() {
        Ok(())
    } else {
        Err(MissingSecret(named.join(", ")))
    }
}

// --- resolved configuration -------------------------------------------------

/// The editable settings as the process was started with them.
///
/// `Default` is what they are when nobody said anything.
#[derive(Clone, Debug, PartialEq)]
pub struct StartingSettings {
    pub indexed_channel_ids: BTreeSet<i64>,
    pub ask_extraction_enabled: bool,
    pub ask_min_confidence: f64,
    pub ask_stale_after_days: i64,
    pub ask_extraction_window_messages: i64,
    pub federation_servers: Vec<String>,
    pub federation_tool_allowlist: Vec<String>,
    pub federation_credential_holders: Vec<String>,
    pub federation_max_tools_per_run: i64,
    pub web_tools_enabled: bool,
    pub web_max_calls_per_run: i64,
    pub web_timeout_seconds: f64,
    pub window_max_messages: i64,
    pub window_max_tokens: i64,
    pub window_gap_seconds: i64,
}

impl Default for StartingSettings {
    fn default() -> Self {
        Self {
            indexed_channel_ids: BTreeSet::new(),
            ask_extraction_enabled: true,
            ask_min_confidence: 0.6,
            ask_stale_after_days: 21,
            ask_extraction_window_messages: 20,
            federation_servers: Vec::new(),
            federation_tool_allowlist: Vec::new(),
            federation_credential_holders: Vec::new(),
            federation_max_tools_per_run: 5,
            web_tools_enabled: false,
            web_max_calls_per_run: 3,
            web_timeout_seconds: 10.0,
            window_max_messages: 10,
            window_max_tokens: 512,
            window_gap_seconds: 900,
        }
    }
}

impl StartingSettings {
    /// Every value, in the order of [`SETTINGS`].
    fn values(&self) -> [SettingValue; SETTINGS.len()] {
        use SettingValue::{ChannelIds, Flag, Integer, Number, Words};
        [
            ChannelIds(self.indexed_channel_ids.clone()),
            Flag(self.ask_extraction_enabled),
            Number(self.ask_min_confidence),
            Integer(self.ask_stale_after_days),
            Integer(self.ask_extraction_window_messages),
            Words(self.federation_servers.clone()),
            Words(self.federation_tool_allowlist.clone()),
            Words(self.federation_credential_holders.clone()),
            Integer(self.federation_max_tools_per_run),
            Flag(self.web_tools_enabled),
            Integer(self.web_max_calls_per_run),
            Number(self.web_timeout_seconds),
            Integer(self.window_max_messages),
            Integer(self.window_max_tokens),
            Integer(self.window_gap_seconds),
        ]
    }
}

/// One setting as an operator should see it: the value and its provenance.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingView {
    pub key: &'static str,
    pub summary: &'static str,
    pub resolved: ResolvedValue,
}

/// Every setting in force at one instant, with where each came from.
///
/// Immutable, and replaced wholesale on refresh. A consumer that read a value keeps reading a
/// consistent world for the rest of its pass instead of seeing half of a change.
///
/// Holds a value of the right type for every setting: it is only made from [`StartingSettings`] and
/// from text its spec has read.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigurationSnapshot {
    values: IndexMap<&'static str, ResolvedValue>,
}

impl ConfigurationSnapshot {
    /// The baseline: what the process was started with, and whether it was chosen.
    ///
    /// `Default` means nobody said anything; `Environment` means somebody did. The distinction is
    /// drawn from the variable being present, and from the value differing from its default: the
    /// second catches a value set in a `.env` file, which the environment does not show.
    pub fn of_environment(settings: &StartingSettings, environ: &Environment) -> Self {
        let values = settings.values().into_iter();
        let defaults = StartingSettings::default().values();
        let resolved = SETTINGS.iter().zip(values.zip(defaults));
        let values = resolved.map(|(spec, (value, default))| {
            let is_chosen = is_set(environ, &spec.env_var()) || value != default;
            let source = if is_chosen {
                SettingSource::Environment
            } else {
                SettingSource::Default
            };
            (spec.key, ResolvedValue::new(value, source))
        });
        Self {
            values: values.collect(),
        }
    }

    /// The value in force.
    pub fn get<T>(&self, setting: &Setting<T>) -> T {
        (setting.read)(&self.resolved(&setting.spec).value).expect("a value of the setting's type")
    }

    pub fn source<T>(&self, setting: &Setting<T>) -> SettingSource {
        self.resolved(&setting.spec).source
    }

    /// The value in force with where it came from.
    pub fn resolved(&self, spec: &SettingSpec) -> &ResolvedValue {
        &self.values[spec.key]
    }

    /// Every setting, for a surface that has to show why a value is what it is.
    pub fn explain(&self) -> Vec<SettingView> {
        let mut specs = SETTINGS;
        specs.sort_by_key(|spec| spec.key);
        let view = |spec: &'static SettingSpec| SettingView {
            key: spec.key,
            summary: spec.summary,
            resolved: self.resolved(spec).clone(),
        };
        specs.into_iter().map(view).collect()
    }
}

/// A stored row that was not applied, and why. Reported, never an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigurationProblem {
    pub key: String,
    pub kind: &'static str,
    pub detail: String,
}

/// What one refresh did, for a health surface and for tests.
///
/// `applied` is false when stored configuration could not be read at all: nothing changed, and that
/// is not the same as nothing being stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub applied: bool,
    pub changed: Vec<&'static str>,
    pub problems: Vec<ConfigurationProblem>,
}

/// Told about a new snapshot. A failure is logged and stops nobody else from hearing.
pub type ConfigurationObserver =
    Box<dyn Fn(&ConfigurationSnapshot) -> anyhow::Result<()> + Send + Sync>;

/// The settings in force, re-read from the database on a bounded cadence.
///
/// Holds one snapshot and swaps it; consumers either read `current` each time they act, or register
/// with `on_change` and narrow what they are doing. A consumer that captured a value at construction
/// will still be indexing a channel an operator removed an hour ago.
pub struct RuntimeConfiguration {
    store: Arc<dyn ConfigurationStore>,
    /// Kept separately from the current snapshot: every refresh rebuilds on top of this, so clearing
    /// a stored setting hands it back to the environment instead of leaving the last stored value
    /// in force.
    environment: ConfigurationSnapshot,
    current: Mutex<Arc<ConfigurationSnapshot>>,
    /// Held while a snapshot is swapped in and announced, so observers hear of snapshots in the
    /// order they came into force.
    observers: Mutex<Vec<ConfigurationObserver>>,
}

impl RuntimeConfiguration {
    pub fn new(store: Arc<dyn ConfigurationStore>, environment: ConfigurationSnapshot) -> Self {
        Self {
            store,
            current: Mutex::new(Arc::new(environment.clone())),
            environment,
            observers: Mutex::default(),
        }
    }

    pub fn from_settings(
        store: Arc<dyn ConfigurationStore>,
        settings: &StartingSettings,
        environ: &Environment,
    ) -> Self {
        Self::new(
            store,
            ConfigurationSnapshot::of_environment(settings, environ),
        )
    }

    pub fn current(&self) -> Arc<ConfigurationSnapshot> {
        lock(&self.current).clone()
    }

    /// Registers something that has to act on a change rather than poll for it.
    ///
    /// An observer must not refresh or register observers itself.
    pub fn on_change(&self, observer: ConfigurationObserver) {
        lock(&self.observers).push(observer);
    }

    /// Re-reads stored configuration. Infallible.
    ///
    /// It runs in a loop that must outlive every failure it can meet: a loop that dies on an
    /// unreachable database leaves a process running with configuration frozen at boot and no
    /// indication that it is.
    pub async fn refresh(&self) -> RefreshReport {
        match self.store.load().await {
            Ok(stored) => self.apply(&stored),
            Err(error) => {
                // Explicitly not a fallback to the environment, which would undo a narrowing an
                // operator has already made.
                tracing::error!(
                    %error,
                    kept = self.current().values.len(),
                    detail = "keeping the configuration already in force",
                    "config.refresh_failed"
                );
                RefreshReport::default()
            }
        }
    }

    /// Refreshes on a cadence, for as long as the process runs.
    ///
    /// Refreshes before its first sleep: the moment a process starts is when it knows least about
    /// what an operator has configured since the last deploy.
    pub async fn run_forever(&self, interval: Duration) {
        loop {
            self.refresh().await;
            tokio::time::sleep(interval).await;
        }
    }

    fn apply(&self, stored: &[StoredSetting]) -> RefreshReport {
        let observers = lock(&self.observers);
        let previous = self.current();
        let (snapshot, problems) = self.resolve(stored, &previous);
        let moved =
            |spec: &&&SettingSpec| snapshot.resolved(spec).value != previous.resolved(spec).value;
        let mut changed: Vec<_> = SETTINGS.iter().filter(moved).map(|spec| spec.key).collect();
        changed.sort_unstable();
        let snapshot = Arc::new(snapshot);
        *lock(&self.current) = snapshot.clone();

        for ConfigurationProblem { key, kind, detail } in &problems {
            tracing::warn!(setting = key, detail, "config.{kind}");
        }
        if !changed.is_empty() {
            tracing::info!(settings = ?changed, "config.changed");
            for observer in observers.iter() {
                // One consumer that cannot cope with a change must not stop the others from seeing
                // it, nor end the refresh loop.
                if let Err(error) = observer(&snapshot) {
                    tracing::error!(?error, "config.observer_failed");
                }
            }
        }
        RefreshReport {
            applied: true,
            changed,
            problems,
        }
    }

    fn resolve(
        &self,
        stored: &[StoredSetting],
        previous: &ConfigurationSnapshot,
    ) -> (ConfigurationSnapshot, Vec<ConfigurationProblem>) {
        let mut snapshot = self.environment.clone();
        let mut problems = Vec::new();
        for setting in stored {
            match read_stored(setting, previous) {
                Ok((key, resolved)) => {
                    snapshot.values.insert(key, resolved);
                }
                Err(ignored) => {
                    snapshot.values.extend(ignored.kept);
                    problems.push(ignored.problem);
                }
            }
        }
        (snapshot, problems)
    }
}

type Resolved = (&'static str, ResolvedValue);

/// A stored row that does not count.
struct IgnoredRow {
    /// The value that stays in force instead of the environment's.
    kept: Option<Resolved>,
    problem: ConfigurationProblem,
}

fn read_stored(
    setting: &StoredSetting,
    previous: &ConfigurationSnapshot,
) -> Result<Resolved, Box<IgnoredRow>> {
    let ignored = |kept, kind, detail: String| {
        let problem = ConfigurationProblem {
            key: setting.key.clone(),
            kind,
            detail,
        };
        Err(Box::new(IgnoredRow { kept, problem }))
    };
    if secret_of(&setting.key).is_some() {
        // Reachable only by writing to the table directly (the editor refuses it), which is exactly
        // why it is checked again here.
        let detail = "credentials are read from the environment only";
        return ignored(None, "secret_ignored", detail.into());
    }
    let Some(spec) = spec_of(&setting.key) else {
        let detail = "no setting by that name; row ignored";
        return ignored(None, "unknown_setting", detail.into());
    };
    let Some(value) = spec.value_type.read(&setting.raw) else {
        // The previous value, not the environment's: a malformed edit must not revert an earlier
        // good one. The detail is logged, so it says what the setting accepts and not what it was
        // given.
        let kept = (spec.key, previous.resolved(spec).clone());
        let detail = format!("expected {}", spec.expects());
        return ignored(Some(kept), "value_rejected", detail);
    };
    let resolved = ResolvedValue {
        updated_by: Some(setting.updated_by.clone()),
        updated_at: Some(setting.updated_at),
        ..ResolvedValue::new(value, SettingSource::Database)
    };
    Ok((spec.key, resolved))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// --- editing ----------------------------------------------------------------

/// The only supported way to change stored configuration.
///
/// Validation happens here rather than at read time so that a bad value is refused while an operator
/// is looking at the screen, instead of being reported into a log an hour later by a process that
/// kept its old value.
///
/// A refusal is a [`ConfigurationRefused`]; any other error is the store's. `display` is shown beside
/// `operator` in the record: a signed-in person's email next to `oidc:<sub>`.
#[derive(Clone)]
pub struct ConfigurationEditor {
    store: Arc<dyn ConfigurationStore>,
}

impl ConfigurationEditor {
    pub fn new(store: Arc<dyn ConfigurationStore>) -> Self {
        Self { store }
    }

    /// Stores a setting, returning the parsed value.
    pub async fn set(
        &self,
        key: &str,
        raw: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<SettingValue> {
        let spec = self.require_editable(key, operator, display).await?;
        let Some(parsed) = spec.value_type.read(raw) else {
            let reason = format!("malformed value; expected {}", spec.expects());
            let store = &self.store;
            store
                .record_refusal(key, operator, &reason, display)
                .await?;
            return Err(ConfigurationRefused::Malformed(format!("{key}: {reason}")).into());
        };
        self.store.put(key, raw, operator, display).await?;
        tracing::info!(setting = key, operator, "config.set");
        Ok(parsed)
    }

    /// Removes a stored setting, handing it back to the environment.
    pub async fn clear(
        &self,
        key: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<()> {
        self.require_editable(key, operator, display).await?;
        self.store.clear(key, operator, display).await?;
        tracing::info!(setting = key, operator, "config.cleared");
        Ok(())
    }

    async fn require_editable(
        &self,
        key: &str,
        operator: &str,
        display: Option<&str>,
    ) -> anyhow::Result<&'static SettingSpec> {
        let refused = match (secret_of(key), spec_of(key)) {
            (Some(secret), _) => ConfigurationRefused::Secret(format!(
                "{key} is a credential ({}); credentials are read from the environment and cannot \
                 be stored",
                secret.summary
            )),
            (None, None) => ConfigurationRefused::Unknown(format!("{key} is not a setting")),
            (None, Some(spec)) => return Ok(spec),
        };
        let reason = refused.to_string();
        let store = &self.store;
        store
            .record_refusal(key, operator, &reason, display)
            .await?;
        Err(refused.into())
    }
}
