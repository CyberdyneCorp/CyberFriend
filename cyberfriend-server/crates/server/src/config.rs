//! Configuration loaded from the environment, with `.env` behind it.
//!
//! Every setting is provider-agnostic: the LLM base URL is configurable so the same image runs
//! against OpenAI, a LiteLLM proxy or a self-hosted gateway.
//!
//! A value that cannot be used refuses to start. The refusal names every setting that is wrong and
//! never repeats a value, because it ends up in a deployment log.
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    path::Path,
};

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use cyberfriend_core::pytext;

pub mod dotenv;

pub const ENV_FILE: &str = ".env";

/// `PROVISIONING_EMAIL_KEY` is an HMAC key: shorter is guessable.
pub const MIN_EMAIL_KEY_CHARS: usize = 32;

const FEDERATION_AUTH_PREFIX: &str = "FEDERATION_AUTH_";

/// Every `FEDERATION_AUTH_*` variable, from the same sources as [`Settings`].
///
/// Per-server credentials are named after the server (`FEDERATION_AUTH_<NAME>_CLIENT_ID`), so they
/// cannot be fields. The process environment wins over the file, as it does for every setting.
pub fn federation_auth_environment(
    env_file: &Path,
) -> Result<HashMap<String, String>, ConfigError> {
    let variables = sources(env_file, process_environment())?;
    let wanted = variables.filter(|(name, _)| name.starts_with(FEDERATION_AUTH_PREFIX));
    Ok(wanted.collect())
}

/// The process environment. A variable that is not UTF-8 reads as absent.
pub fn process_environment() -> HashMap<String, String> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// The variables of `env_file`, then those of the process: where a name repeats, the last counts.
fn sources(
    env_file: &Path,
    process: HashMap<String, String>,
) -> Result<impl Iterator<Item = (String, String)>, ConfigError> {
    let file = dotenv::read(env_file, &process).map_err(ConfigError::EnvFile)?;
    Ok(file.into_iter().chain(process))
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("the environment file cannot be read: {0}")]
    EnvFile(#[source] std::io::Error),
    #[error("{}", invalid_settings(.0))]
    Invalid(Vec<Problem>),
}

fn invalid_settings(problems: &[Problem]) -> String {
    let lines: Vec<String> = problems.iter().map(ToString::to_string).collect();
    format!("{} invalid settings\n{}", problems.len(), lines.join("\n"))
}

/// One reason not to start. Holds no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{setting}: {reason}")]
pub struct Problem {
    pub setting: &'static str,
    pub reason: &'static str,
}

/// A value that must not reach a log line, an error or a debug print.
#[derive(Clone)]
pub struct SecretStr(String);

impl SecretStr {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretStr(**********)")
    }
}

/// How one setting is read: what it is when absent, and which values are refused.
struct Rule<T> {
    default: Option<T>,
    check: fn(T) -> Result<T, &'static str>,
}

fn required<T>() -> Rule<T> {
    Rule {
        default: None,
        check: Ok,
    }
}

fn or<T>(default: impl Into<T>) -> Rule<T> {
    Rule {
        default: Some(default.into()),
        check: Ok,
    }
}

impl<T> Rule<T> {
    fn check(self, check: fn(T) -> Result<T, &'static str>) -> Self {
        Self { check, ..self }
    }
}

/// Declares [`Settings`] and how it is read. The variable is the field's name, in any case.
macro_rules! settings {
    ($($(#[$doc:meta])* $name:ident: $type:ty = $rule:expr;)*) => {
        #[derive(Clone, Debug)]
        pub struct Settings {
            $($(#[$doc])* pub $name: $type,)*
        }

        impl Settings {
            /// `None` if anything was refused; `reader` then holds every reason.
            fn read(reader: &mut Reader) -> Option<Self> {
                $(let $name: Option<$type> = reader.read(stringify!($name), $rule);)*
                Some(Self { $($name: $name?,)* })
            }
        }
    };
}

settings! {
    // --- Discord ---
    discord_token: SecretStr = required();
    discord_guild_id: i64 = required();
    /// Channels to index. Empty means none: indexing is opt-in, because the corpus is a permanent
    /// record of what people said.
    indexed_channel_ids: BTreeSet<i64> = or([]);

    // --- Storage ---
    database_url: SecretStr = required();

    // --- Embeddings ---
    llm_base_url: String = or("https://api.openai.com/v1");
    llm_api_key: SecretStr = required();
    embedding_model: String = or("text-embedding-3-small");
    /// Recorded here and in the schema: changing it is a reindex, not a swap.
    embedding_dimensions: i64 = or(1536).check(positive);

    // --- Reasoning ---
    /// The answering model: it judges evidence, plans and writes, so it has to honour a response
    /// schema. Checked against the stages the bot enables before the process serves anyone.
    chat_model: String = or("gpt-4o");
    /// The cheap model on the same provider. Extraction and per-candidate scoring run over traffic
    /// rather than over questions.
    extraction_model: String = or("gpt-4o-mini");
    /// What the endpoint behind `LLM_BASE_URL` does, beyond what is known about the model name. A
    /// self-hosted stack has to declare this: an unrecognised name counts as chat and nothing else.
    chat_model_capabilities: BTreeSet<String> = or([]);

    // --- Asks ---
    /// Extraction costs in proportion to server traffic, so an operator can stop paying for it
    /// without another image.
    ask_extraction_enabled: bool = or(true);
    /// Below this an extraction is recorded but never shown. Raising it trades recall for precision.
    ask_min_confidence: f64 = or(0.6).check(probability);
    /// The cosine a stored decision must reach to be listed for "what did we decide about Y?".
    /// Below it the question goes to ordinary retrieval, never to "nothing was decided".
    decision_min_similarity: f64 = or(0.4).check(probability);
    /// When an unanswered ask becomes stale. Stale, never closed.
    ask_stale_after_days: i64 = or(21).check(positive);
    /// Messages buffered per channel before a batch goes to extraction: enough preceding
    /// conversation to tell a follow-up from an opener.
    ask_extraction_window_messages: i64 = or(20).check(positive);

    // --- Notifications ---
    /// The assistant messaging somebody who did not ask it anything.
    notifications_enabled: bool = or(true);
    /// How long an obligation waits for the others that will share its message.
    notification_batch_window_seconds: i64 = or(300).check(positive);
    /// At most one message per person per interval. Reaching it makes notifications wait, never
    /// drops them.
    notification_min_interval_seconds: i64 = or(3600).check(positive);
    /// Nothing is queued for an older obligation. Without this the first sweep over imported
    /// history would message everybody about everything they were ever asked.
    notification_max_age_hours: i64 = or(24).check(positive);
    /// A notification not sent by now is settled unsent rather than delivered late.
    notification_expire_hours: i64 = or(72).check(positive);
    /// Obligations named in one message. The rest are counted.
    notification_max_items: i64 = or(10).check(positive);

    // --- Conversation memory ---
    /// How many of a person's latest turns in one place are put before the model verbatim.
    memory_recent_turns: i64 = or(6).check(positive);
    /// Beyond this many turns the older ones are summarised. Must exceed `memory_recent_turns`, or
    /// there is nothing older to summarise.
    memory_summarise_after_turns: i64 = or(12).check(positive);
    /// Older turns and summaries are deleted: what a person asked is personal data in its own right.
    memory_retention_days: i64 = or(30).check(positive);

    // --- Federation ---
    /// External MCP servers as `name=target`. Empty means no federation, so a deployment does not
    /// get an outbound channel by accident. In the operator's order, which startup logs keep.
    federation_servers: Vec<String> = or([]);
    /// The tools an operator made available, as `server:tool`, with `:ro` for a read-only one or
    /// `:enable-mutation` for one that changes state and may be called. Discovery confers nothing:
    /// a tool not listed stays unavailable, one without a suffix is refused, and a server's own
    /// claim to be read-only is never honoured.
    federation_tool_allowlist: Vec<String> = or([]);
    /// Who may spend a state-changing tool, as `server=platform:user_id`. A second variable, so
    /// that no single mistyped setting lets the agent change something. Empty means no one.
    federation_credential_holders: Vec<String> = or([]);
    /// How many federated tools one run is shown. A tool never offered is refused when called, so
    /// this bounds what a steered run can name.
    federation_max_tools_per_run: i64 = or(5);

    // --- Web and market tools ---
    /// Wikipedia, and Google with a SerpApi key. Off by default: this gives the agent an outbound
    /// connection while it holds private channel content and reads text anyone can write.
    web_tools_enabled: bool = or(false);
    /// Without it Google is not registered at all: the model would plan around a tool that fails.
    serpapi_key: Option<SecretStr> = or(None);
    /// Outbound calls one question may cause, across all providers.
    web_max_calls_per_run: i64 = or(3);
    web_timeout_seconds: f64 = or(10.0);
    /// BTC/ETH prices, currency conversion, and the S&P 500 with a SerpApi key. Off by default like
    /// every outbound connection a chat message can cause.
    market_tools_enabled: bool = or(false);
    /// CoinGecko's demo key. Without it BTC and ETH come from the Chainlink feeds through
    /// `infura_key`; with it CoinGecko is asked first and Chainlink when it fails.
    coingecko_api_key: Option<SecretStr> = or(None);
    /// Market lookups one question may cause, across all providers.
    market_max_calls_per_run: i64 = or(3).check(positive);
    market_timeout_seconds: f64 = or(8.0).check(positive);

    // --- Wallets ---
    /// Wallet balances, Uniswap liquidity and Aave positions for an address the asker typed. Off by
    /// default: which addresses are asked about is itself a signal, and it leaves for a third party.
    wallet_tools_enabled: bool = or(false);
    /// Without it the wallet tool is not registered at all, as with `serpapi_key`.
    infura_key: Option<SecretStr> = or(None);
    /// Wallet lookups one question may cause. Each reads every chain.
    wallet_max_calls_per_run: i64 = or(2);
    wallet_timeout_seconds: f64 = or(8.0);
    /// Per chain. A wallet with a hundred position NFTs takes several multicalls.
    positions_timeout_seconds: f64 = or(25.0);

    // --- Scheduled tasks ---
    /// Questions asked on a person's behalf, hourly to daily. Off by default: it sends messages
    /// nobody just asked for, and `people x tasks x 24` full runs is the daily ceiling.
    scheduled_tasks_enabled: bool = or(false);
    /// How many a person may keep. With the hour floor, this is what bounds the cost.
    scheduled_tasks_per_person: i64 = or(5);
    /// How often due tasks are looked for: well under the hour floor, so a task runs near its time.
    scheduled_sweep_seconds: f64 = or(300.0);

    // --- Position alerts ---
    /// Direct messages when a watched Uniswap position leaves its range or an Aave health factor
    /// falls below a limit. Off by default: every sweep sends the watched addresses to Infura with
    /// nobody asking. Needs `infura_key`.
    alerts_enabled: bool = or(false);
    /// How often alerts are checked. Every alert is read each sweep, in one multicall per chain.
    alert_sweep_seconds: f64 = or(300.0).check(at_least_a_minute);

    // --- Tracing ---
    /// Export each run (question, answer and retrieved evidence) for study. Off by default: the
    /// destination then holds private-channel text with no viewer scoping, and access to it has to
    /// be restricted the way access to the database is.
    tracing_enabled: bool = or(false);
    /// Empty means tracing is not configured, whatever `tracing_enabled` says.
    langfuse_host: String = or("");
    langfuse_public_key: Option<SecretStr> = or(None);
    langfuse_secret_key: Option<SecretStr> = or(None);
    /// The environment traces are exported to, and the only one a trace search reads. Distinct per
    /// deployment in a shared project, or one deployment deletes the other's traces.
    langfuse_environment: String = or("production");
    /// How long a trace is kept before ingest deletes it. Self-hosted Langfuse has no retention.
    trace_retention_days: i64 = or(90).check(positive);
    /// What an export may cost before it is abandoned. A person waits for it.
    tracing_timeout_seconds: f64 = or(5.0);

    // --- Privacy ---
    /// 32 bytes, base64: the key people's own connected-app keys are sealed under. Unset, a key
    /// sent in a DM is refused and never stored. Changing it makes every stored key unreadable.
    personal_secrets_key: Option<SecretStr> = or(None);
    /// How long a database backup is kept where backups run. Only stated in `/privacy`, never
    /// enforced here. Unset means no backups are kept, so set it the day they are turned on.
    backup_retention_days: Option<i64> = or(None).check(positive_or_unset);

    // --- Voice questions ---
    /// A voice message sent to the bot in a DM, answered as if it were typed. Off by default: what
    /// leaves is a recording of somebody's voice.
    voice_questions_enabled: bool = or(false);
    /// The longest voice question. Checked against the declared duration before download, and
    /// against the audio's own packets after it. A file that declares none is charged this much.
    voice_max_seconds: i64 = or(120).check(positive);
    /// The largest download, enforced on the bytes as they arrive.
    voice_max_bytes: i64 = or(10_000_000).check(positive);
    /// Per person and calendar month (UTC).
    voice_person_monthly_minutes: i64 = or(60).check(positive);
    /// For everybody, per calendar month (UTC): the hard ceiling on the transcription bill.
    media_audio_monthly_minutes: i64 = or(1500).check(positive);
    /// The OpenAI-compatible endpoint audio is sent to. Its own setting, because where people's
    /// voices go is a separate decision from where their text goes.
    media_base_url: String = or("https://api.openai.com/v1").check(http_endpoint);
    /// Required once `voice_questions_enabled` is on.
    media_api_key: Option<SecretStr> = or(None);
    media_audio_model: String = or("gpt-4o-mini-transcribe");
    /// What one download, and separately one transcription, may take.
    media_timeout_seconds: f64 = or(30.0).check(positive);

    // --- Channel media ---
    /// From when voice notes and images posted in indexed channels are recorded: metadata and a
    /// signed URL, never the bytes. Unset records nothing. A moment rather than a switch, so the
    /// operator names when members were told. A value without a zone is UTC.
    media_enabled_at: Option<DateTime<Utc>> = or(None);
    /// Days before `media_enabled_at` whose media is recorded too. Applies only to messages ingest
    /// writes from now on: imported history is never read again.
    media_backfill_days: i64 = or(0).check(not_negative);

    // --- Accounts ---
    /// `/account`: a person asks for an account in a DM. Needs `provisioning_email_key` and
    /// `admin_public_url`; without the provisioning client the command stays hidden.
    account_provisioning_enabled: bool = or(false);
    /// The key of `HMAC-SHA256(key, lowercased email)`, the only form an email is stored in.
    /// Changing it orphans every stored consent and link code.
    provisioning_email_key: Option<SecretStr> = or(None).check(long_enough_email_key);
    /// The admin console's public URL. Link codes are sent as `{this}/link?code=...`.
    admin_public_url: Option<String> = or(None).check(public_url);
    /// The issuer the provisioning client belongs to, CyberdyneAuth or Pyloros. Its discovery
    /// document names the token endpoint. Required with the client below.
    account_provisioning_issuer: Option<String> = or(None).check(issuer_url);
    /// The `client_credentials` client scoped `users:provision`: only that, and never the console's
    /// sign-in client. Unset, nothing can reach the provisioning endpoint.
    account_provisioning_client_id: Option<String> = or(None);
    account_provisioning_client_secret: Option<SecretStr> = or(None);

    // --- Time ---
    /// The zone whose calendar "ontem" or "last week" means. Cut at UTC midnight, "yesterday" asked
    /// at 22:00 in São Paulo would be the day before the one meant.
    answer_timezone: Tz = or(Tz::America__Sao_Paulo);

    // --- Windowing ---
    window_max_messages: i64 = or(10);
    window_max_tokens: i64 = or(512);
    window_gap_seconds: i64 = or(900);

    // --- Serving ---
    health_port: u16 = or(8080u16);
    mcp_port: u16 = or(8081u16);
}

impl Settings {
    /// From the process environment, and `.env` in the working directory behind it.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_variables(sources(Path::new(ENV_FILE), process_environment())?)
    }

    /// From these variables alone. Where a name repeats, the last one counts.
    pub fn from_variables(
        variables: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, ConfigError> {
        let mut reader = Reader::new(variables);
        let Some(settings) = Self::read(&mut reader) else {
            return Err(ConfigError::Invalid(reader.problems));
        };
        match settings.contradiction() {
            Some(problem) => Err(ConfigError::Invalid(vec![problem])),
            None => Ok(settings),
        }
    }

    /// The oldest message whose media is recorded, or `None` when none is.
    pub fn media_capture_since(&self) -> Option<DateTime<Utc>> {
        let backfill = TimeDelta::try_days(self.media_backfill_days)?;
        self.media_enabled_at?.checked_sub_signed(backfill)
    }

    /// Settings that are fine alone and not together. Found here rather than when somebody's first
    /// voice message, tenth question or `/account` runs into it.
    fn contradiction(&self) -> Option<Problem> {
        let has_client = self.account_provisioning_client_id.is_some();
        let lacks_link = self.provisioning_email_key.is_none() || self.admin_public_url.is_none();
        let rules = [
            (
                self.memory_summarise_after_turns <= self.memory_recent_turns,
                "memory_summarise_after_turns",
                "must exceed memory_recent_turns",
            ),
            (
                self.voice_questions_enabled && self.media_api_key.is_none(),
                "voice_questions_enabled",
                "needs media_api_key",
            ),
            (
                has_client != self.account_provisioning_client_secret.is_some(),
                "account_provisioning_client_id",
                "is set together with account_provisioning_client_secret",
            ),
            (
                has_client && self.account_provisioning_issuer.is_none(),
                "account_provisioning_client_id",
                "needs account_provisioning_issuer",
            ),
            (
                self.account_provisioning_enabled && lacks_link,
                "account_provisioning_enabled",
                "needs provisioning_email_key and admin_public_url",
            ),
        ];
        let broken = rules.into_iter().find(|(broken, ..)| *broken);
        broken.map(|(_, setting, reason)| Problem { setting, reason })
    }
}

// --- reading -----------------------------------------------------------

struct Reader {
    variables: HashMap<String, String>,
    problems: Vec<Problem>,
}

impl Reader {
    /// A blank variable is an absent one. A platform that renders every variable its compose file
    /// mentions writes a blank for each one nobody filled in, and declaring a setting there must not
    /// make it mandatory. A blank required setting is then reported as missing, which it is.
    fn new(variables: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut variables: HashMap<String, String> = variables
            .into_iter()
            .map(|(name, value)| (name.to_lowercase(), value))
            .collect();
        variables.retain(|_, value| !pytext::strip(value).is_empty());
        Self {
            variables,
            problems: Vec::new(),
        }
    }

    fn read<T: FromVariable>(&mut self, setting: &'static str, rule: Rule<T>) -> Option<T> {
        let value = match self.variables.get(setting) {
            Some(raw) => T::from_variable(raw).and_then(rule.check),
            None => rule.default.ok_or("Field required"),
        };
        value
            .map_err(|reason| self.problems.push(Problem { setting, reason }))
            .ok()
    }
}

/// Reads a setting from its text. The accepted forms are those the Python release accepted.
pub(crate) trait FromVariable: Sized {
    fn from_variable(raw: &str) -> Result<Self, &'static str>;
}

impl<T: FromVariable> FromVariable for Option<T> {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        T::from_variable(raw).map(Some)
    }
}

impl FromVariable for String {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        Ok(raw.to_owned())
    }
}

impl FromVariable for SecretStr {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        Ok(Self::new(raw))
    }
}

impl FromVariable for bool {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        match raw.to_ascii_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            _ => Err("must be a boolean"),
        }
    }
}

impl FromVariable for i64 {
    /// `1_000` and `10.0` are integers too.
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        let text = raw.trim();
        let whole = match text.split_once('.') {
            Some((whole, zeros)) if zeros.bytes().all(|b| b == b'0') && !zeros.is_empty() => whole,
            Some(_) => return Err(NOT_AN_INTEGER),
            None => text,
        };
        integer(whole).ok_or(NOT_AN_INTEGER)
    }
}

impl FromVariable for u16 {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        i64::from_variable(raw)?
            .try_into()
            .map_err(|_| "must be a port number")
    }
}

impl FromVariable for f64 {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        let number = without_separators(raw.trim()).and_then(|text| text.parse().ok());
        number.ok_or("must be a number")
    }
}

impl FromVariable for BTreeSet<i64> {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        let ids = entries(raw).map(|entry| integer(entry).ok_or("must be a list of integers"));
        ids.collect()
    }
}

impl FromVariable for BTreeSet<String> {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        Ok(entries(raw).map(str::to_owned).collect())
    }
}

impl FromVariable for Vec<String> {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        Ok(entries(raw).map(str::to_owned).collect())
    }
}

impl FromVariable for Tz {
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        raw.parse().map_err(|_| "is not a known IANA zone")
    }
}

impl FromVariable for DateTime<Utc> {
    /// ISO 8601, a date alone, or a Unix timestamp. Without a zone it is UTC.
    fn from_variable(raw: &str) -> Result<Self, &'static str> {
        let invalid = "must be a date and time";
        // Digits beyond the microsecond are dropped, not refused.
        let config = speedate::DateTimeConfig {
            time_config: speedate::TimeConfig {
                microseconds_precision_overflow_behavior:
                    speedate::MicrosecondsPrecisionOverflowBehavior::Truncate,
                ..Default::default()
            },
            ..Default::default()
        };
        let (seconds, micros) = match speedate::DateTime::parse_str_with_config(raw, &config) {
            Ok(moment) => (moment.timestamp_tz(), moment.time.microsecond),
            Err(_) => {
                let date = speedate::Date::parse_str(raw).map_err(|_| invalid)?;
                (date.timestamp(), 0)
            }
        };
        DateTime::from_timestamp(seconds, micros * 1000).ok_or(invalid)
    }
}

const NOT_AN_INTEGER: &str = "must be an integer";

/// Entries separated by whitespace or commas.
fn entries(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(|c| c == ',' || pytext::is_space(c))
        .filter(|entry| !entry.is_empty())
}

fn integer(text: &str) -> Option<i64> {
    without_separators(text)?.parse().ok()
}

/// `text` without the underscores that group its digits, if they are where Python allows them.
fn without_separators(text: &str) -> Option<String> {
    let misplaced = text.starts_with('_')
        || text.ends_with('_')
        || text.contains("__")
        || text.contains("+_")
        || text.contains("-_");
    (!misplaced).then(|| text.replace('_', ""))
}

// --- rules -------------------------------------------------------------
//
// Refused at boot rather than clamped or ignored: a threshold of 2.0 or a budget of 0 reads to an
// operator as a feature that is on and finds nothing.

fn positive<T: PartialOrd + Default>(value: T) -> Result<T, &'static str> {
    if value <= T::default() {
        return Err("must be positive");
    }
    Ok(value)
}

/// Unset already means "no backups", and a zero would be a period somebody typed by mistake.
fn positive_or_unset(value: Option<i64>) -> Result<Option<i64>, &'static str> {
    if value.is_some_and(|days| days <= 0) {
        return Err("must be positive, or unset when no backups are kept");
    }
    Ok(value)
}

fn not_negative(value: i64) -> Result<i64, &'static str> {
    if value < 0 {
        return Err("must be 0 or more");
    }
    Ok(value)
}

fn probability(value: f64) -> Result<f64, &'static str> {
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err("must be between 0 and 1")
    }
}

/// More often is a steady stream of requests on behalf of people who are not asking anything.
fn at_least_a_minute(seconds: f64) -> Result<f64, &'static str> {
    if seconds < 60.0 {
        return Err("must be at least 60 seconds");
    }
    Ok(seconds)
}

fn http_endpoint(url: String) -> Result<String, &'static str> {
    let scheme = url.to_lowercase();
    if !scheme.starts_with("https://") && !scheme.starts_with("http://") {
        return Err("must be an http(s) URL");
    }
    Ok(url.trim_end_matches('/').to_owned())
}

fn long_enough_email_key(key: Option<SecretStr>) -> Result<Option<SecretStr>, &'static str> {
    let short = |key: &SecretStr| pytext::len(key.expose()) < MIN_EMAIL_KEY_CHARS;
    if key.as_ref().is_some_and(short) {
        return Err("must be at least 32 characters");
    }
    Ok(key)
}

/// The link code appended to it is a bearer secret, so https, a host, no query and no fragment.
fn public_url(url: Option<String>) -> Result<Option<String>, &'static str> {
    https_base(url).ok_or("must be an https URL without query or fragment")
}

/// The client secret is sent to it: https and a host, nothing else.
fn issuer_url(url: Option<String>) -> Result<Option<String>, &'static str> {
    https_base(url).ok_or("must be an https URL")
}

/// The URL trimmed of spaces and trailing slashes, or `None` if it is not an https base.
fn https_base(url: Option<String>) -> Option<Option<String>> {
    let Some(url) = url else {
        return Some(None);
    };
    let url = url.trim();
    https_authority(url)?;
    Some(Some(url.trim_end_matches('/').to_owned()))
}

/// The host, port and user part of an https URL that has neither query nor fragment.
pub fn https_authority(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let authority = rest.split('/').next()?;
    let usable = scheme.eq_ignore_ascii_case("https")
        && !authority.is_empty()
        && authority.contains('[') == authority.contains(']')
        && query.is_empty()
        && fragment.is_empty();
    usable.then_some(authority)
}
