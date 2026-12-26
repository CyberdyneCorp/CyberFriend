//! The admin console's process: the API, the interface, and nothing else.
//!
//! It holds **database credentials** and, when sign-in is configured, the OIDC client secret and the
//! key its sessions are encrypted under. It has no Discord token, no model key and no platform
//! access: that is why configuration is stored instead of the console writing environment variables.
//! With Langfuse configured it also holds that key pair, used here only and never sent to a browser.
//!
//! **It never loads `Settings`,** which requires the Discord token and the model key. What the
//! environment says each editable setting is, is read from the variables through the same parsers.
use std::{
    collections::HashMap,
    fmt,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::Router;
use cyberfriend_adapters::{
    http::{HttpClient, ReqwestClient},
    mcp_client::session::RemoteSessions,
    oidc_client::IssuerHttp,
    tracing::{
        LangfuseProject,
        langfuse::warn_unless_supported,
        langfuse_usage::{LangfuseUsageSource, UnconfiguredUsageSource},
    },
};
use cyberfriend_core::{
    app::{
        accounts::AccountLinking,
        clock::system_clock,
        configuration::{
            ConfigurationEditor, ConfigurationSnapshot, REFRESH_INTERVAL, RuntimeConfiguration,
            SETTINGS, StartingSettings,
        },
        privacy::RetentionFacts,
        usage::UsageService,
    },
    ports::{configuration::SettingValue, usage::UsageSource},
    pynumber, pytext,
};
use cyberfriend_postgres::{
    accounts_postgres::PostgresAccountStore,
    admin_postgres::{PostgresChangeRecord, PostgresOperatorTokens},
    admin_session_postgres::{PostgresLoginStore, PostgresSessionStore},
    config_postgres::PostgresConfigurationStore,
    feature_requests_postgres::PostgresFeatureRequestTriage,
    usage_postgres::PostgresUsageDirectory,
    user_session_postgres::PostgresUserSessionStore,
};
use sqlx::PgPool;
use tokio::{net::TcpListener, signal::unix::SignalKind};

use crate::{
    admin::{
        handlers::{
            federation::SessionProbe,
            queries::{PostgresChannelDirectory, PostgresCorpusStatus, PostgresOptOutDirectory},
            services::AdminServices,
        },
        oidc::{
            config::{SignInSettings, sign_in_settings},
            provider::{OidcProvider, TIMEOUT},
            service::SignIn,
        },
        server::{Console, build_app},
        user::{routes::UserArea, service::UserSignIn},
    },
    composition::{build_feature_requests, build_opt_out, build_privacy, lazy_pool},
    config::{FromVariable, MIN_EMAIL_KEY_CHARS},
    mcp::auth::PostgresTokenStore,
};

pub type Environ = HashMap<String, String>;

pub const DEFAULT_PORT: u16 = 8083;
pub const CONSOLE_DIR_VAR: &str = "ADMIN_CONSOLE_DIR";
pub const PORT_VAR: &str = "ADMIN_PORT";
pub const DATABASE_URL_VAR: &str = "DATABASE_URL";

/// The trace store the usage view reads. All three, or usage is unavailable.
pub const LANGFUSE_VARS: [&str; 3] = [
    "LANGFUSE_HOST",
    "LANGFUSE_PUBLIC_KEY",
    "LANGFUSE_SECRET_KEY",
];
pub const LANGFUSE_ENVIRONMENT_VAR: &str = "LANGFUSE_ENVIRONMENT";
/// What the usage screen states as the retention period is the variable the ingest sweep enforces.
pub const TRACE_RETENTION_VAR: &str = "TRACE_RETENTION_DAYS";
pub const DEFAULT_TRACE_RETENTION_DAYS: i64 = 90;
const DEFAULT_MEMORY_RETENTION_DAYS: i64 = 30;

/// Credentials this service must not be given: with the bot's token, a console can impersonate the
/// bot everywhere it is installed. Reported at startup rather than enforced, because refusing to
/// start over an exported variable would be an outage caused by a warning.
pub const FORBIDDEN_CREDENTIALS: [&str; 3] = ["DISCORD_TOKEN", "LLM_API_KEY", "SERPAPI_KEY"];

pub const USER_AREA_VAR: &str = "ACCOUNT_PROVISIONING_ENABLED";
pub const EMAIL_KEY_VAR: &str = "PROVISIONING_EMAIL_KEY";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MisconfiguredConsole {
    #[error("{DATABASE_URL_VAR} is required; the console holds database credentials and no others")]
    MissingDatabase,
    #[error(
        "{USER_AREA_VAR} needs {EMAIL_KEY_VAR}, the bot's key, of at least {MIN_EMAIL_KEY_CHARS} \
         characters"
    )]
    MissingEmailKey,
}

/// A variable without the spaces around it; empty when it is not set.
fn variable<'a>(environ: &'a Environ, name: &str) -> &'a str {
    environ.get(name).map_or("", |value| pytext::strip(value))
}

// --- the environment -------------------------------------------------------

/// What the environment says each editable setting is, without `Settings`.
///
/// A value that cannot be read falls back to the default and is reported: a console that will not
/// start because of one bad variable is unavailable at the least useful moment.
pub fn environment_baseline(environ: &Environ) -> ConfigurationSnapshot {
    let mut settings = StartingSettings::default();
    let mut accepted = Environ::new();
    for spec in SETTINGS {
        let name = spec.env_var();
        let raw = variable(environ, &name);
        if raw.is_empty() {
            continue;
        }
        if let Some(value) = spec.value_type.read(raw) {
            set(&mut settings, spec.key, value);
            accepted.insert(name, raw.to_owned());
        } else {
            // Not the value: it may be a key pasted into the wrong line of a deployment.
            let detail = format!("expected {}", spec.expects());
            tracing::warn!(
                setting = spec.key,
                detail,
                "admin.environment_value_rejected"
            );
        }
    }
    ConfigurationSnapshot::of_environment(&settings, &accepted)
}

fn set(settings: &mut StartingSettings, key: &str, value: SettingValue) {
    use SettingValue::{ChannelIds, Flag, Integer, Number, Words};
    let known = settings;
    match (key, value) {
        ("indexed_channel_ids", ChannelIds(ids)) => known.indexed_channel_ids = ids,
        ("ask_extraction_enabled", Flag(on)) => known.ask_extraction_enabled = on,
        ("ask_min_confidence", Number(n)) => known.ask_min_confidence = n,
        ("ask_stale_after_days", Integer(n)) => known.ask_stale_after_days = n,
        ("ask_extraction_window_messages", Integer(n)) => known.ask_extraction_window_messages = n,
        ("federation_servers", Words(words)) => known.federation_servers = words,
        ("federation_tool_allowlist", Words(words)) => known.federation_tool_allowlist = words,
        ("federation_credential_holders", Words(words)) => {
            known.federation_credential_holders = words;
        }
        ("federation_max_tools_per_run", Integer(n)) => known.federation_max_tools_per_run = n,
        ("web_tools_enabled", Flag(on)) => known.web_tools_enabled = on,
        ("web_max_calls_per_run", Integer(n)) => known.web_max_calls_per_run = n,
        ("web_timeout_seconds", Number(n)) => known.web_timeout_seconds = n,
        ("window_max_messages", Integer(n)) => known.window_max_messages = n,
        ("window_max_tokens", Integer(n)) => known.window_max_tokens = n,
        ("window_gap_seconds", Integer(n)) => known.window_gap_seconds = n,
        // `the_baseline_reads_every_editable_setting` fails when a new setting lands here.
        (key, _) => tracing::error!(setting = key, "admin.environment_setting_unknown"),
    }
}

pub fn console_dir(environ: &Environ) -> Option<PathBuf> {
    let raw = variable(environ, CONSOLE_DIR_VAR);
    (!raw.is_empty()).then(|| PathBuf::from(raw))
}

pub fn port(environ: &Environ) -> u16 {
    let raw = variable(environ, PORT_VAR);
    let is_number = !raw.contains(['+', '-', '_']);
    let port = pynumber::int(raw).filter(|_| is_number);
    port.and_then(|port| port.try_into().ok())
        .unwrap_or(DEFAULT_PORT)
}

pub fn database_url(environ: &Environ) -> Result<&str, MisconfiguredConsole> {
    match variable(environ, DATABASE_URL_VAR) {
        "" => Err(MisconfiguredConsole::MissingDatabase),
        url => Ok(url),
    }
}

/// A variable read as `Settings` reads it, or `default` when it is unset or unreadable.
fn setting<T: FromVariable>(environ: &Environ, name: &str, default: T) -> T {
    let raw = variable(environ, name);
    if raw.is_empty() {
        return default;
    }
    T::from_variable(raw).unwrap_or_else(|_| {
        let setting = name.to_lowercase();
        tracing::warn!(setting, "admin.environment_value_rejected");
        default
    })
}

/// What `/me/privacy` states about keeping data, from the variables that enforce it.
pub fn retention_facts(environ: &Environ) -> RetentionFacts {
    let has_host = !variable(environ, "LANGFUSE_HOST").is_empty();
    let backup: Option<i64> = setting(environ, "BACKUP_RETENTION_DAYS", None);
    RetentionFacts {
        tracing: setting(environ, "TRACING_ENABLED", false) && has_host,
        trace_retention_days: setting(environ, TRACE_RETENTION_VAR, DEFAULT_TRACE_RETENTION_DAYS),
        memory_retention_days: setting(
            environ,
            "MEMORY_RETENTION_DAYS",
            DEFAULT_MEMORY_RETENTION_DAYS,
        ),
        backup_retention_days: backup.filter(|days| *days > 0),
    }
}

/// The trace retention the usage screen states. An unreadable value states none, rather than a
/// default the sweep is not enforcing: the bot and ingest refuse to start on it.
pub fn trace_retention_days(environ: &Environ) -> Option<i64> {
    let raw = variable(environ, TRACE_RETENTION_VAR);
    if raw.is_empty() {
        return Some(DEFAULT_TRACE_RETENTION_DAYS);
    }
    let days = i64::from_variable(raw).ok().filter(|days| *days > 0);
    if days.is_none() {
        let variable = TRACE_RETENTION_VAR;
        tracing::warn!(variable, "admin.trace_retention_unreadable");
    }
    days
}

pub fn warn_about_credentials(environ: &Environ) {
    let mut held = FORBIDDEN_CREDENTIALS.to_vec();
    held.retain(|name| !variable(environ, name).is_empty());
    if !held.is_empty() {
        tracing::error!(
            credentials = ?held,
            hint = "the console needs only DATABASE_URL; remove these from its environment",
            "admin.holds_credentials_it_should_not"
        );
    }
}

fn user_area_enabled(environ: &Environ) -> bool {
    let raw = variable(environ, USER_AREA_VAR).to_lowercase();
    matches!(raw.as_str(), "1" | "true" | "yes" | "on")
}

fn email_key(environ: &Environ) -> Result<&[u8], MisconfiguredConsole> {
    let key = variable(environ, EMAIL_KEY_VAR);
    if pytext::len(key) < MIN_EMAIL_KEY_CHARS {
        return Err(MisconfiguredConsole::MissingEmailKey);
    }
    Ok(key.as_bytes())
}

// --- wiring ----------------------------------------------------------------

/// The console's only ways out: to the issuer and to Langfuse's read APIs.
pub struct Outbound {
    pub issuer: IssuerHttp,
    pub langfuse: Arc<dyn HttpClient>,
}

impl Outbound {
    pub fn network() -> anyhow::Result<Self> {
        Ok(Self {
            issuer: IssuerHttp::new(reqwest::Client::builder(), TIMEOUT)?,
            langfuse: Arc::new(ReqwestClient::new(TIMEOUT, None)?),
        })
    }
}

/// The assembled service, before anything starts serving. One value, so a test can assert what the
/// running process reaches without binding a port.
pub struct ConsoleProcess {
    pub app: Router,
    pub services: AdminServices,
    pub pool: PgPool,
    pub port: u16,
    pub sign_in: Option<Arc<SignIn>>,
    pub user_area: Option<Arc<UserArea>>,
}

/// Shows whether each half is on. The parts hold credentials.
impl fmt::Debug for ConsoleProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsoleProcess")
            .field("port", &self.port)
            .field("sign_in", &self.sign_in.is_some())
            .field("user_area", &self.user_area.is_some())
            .finish_non_exhaustive()
    }
}

/// Wires the console from the environment. Connects to nothing yet: the first database connection
/// happens on the first request, and the issuer's discovery on the first sign-in or the warm-up.
///
/// An issuer without the other sign-in settings is an error naming what is missing: it alone would
/// lower every token to operator with no way left to sign in as admin.
pub fn build(environ: &Environ, outbound: Outbound) -> anyhow::Result<ConsoleProcess> {
    warn_about_credentials(environ);
    let settings = sign_in_settings(environ)?;
    let pool = lazy_pool(database_url(environ)?)?;
    let store = Arc::new(PostgresConfigurationStore::new(pool.clone()));
    let baseline = environment_baseline(environ);
    let services = AdminServices {
        configuration: Arc::new(RuntimeConfiguration::new(store.clone(), baseline)),
        editor: ConfigurationEditor::new(store),
        changes: Arc::new(PostgresChangeRecord::new(pool.clone())),
        status: Arc::new(PostgresCorpusStatus(pool.clone())),
        channels: Arc::new(PostgresChannelDirectory(pool.clone())),
        optout_directory: Arc::new(PostgresOptOutDirectory(pool.clone())),
        optouts: Arc::new(build_opt_out(&pool)),
        mcp_tokens: Arc::new(PostgresTokenStore::new(pool.clone())),
        probe: Arc::new(SessionProbe::new(Arc::new(RemoteSessions))),
        feature_requests: Arc::new(PostgresFeatureRequestTriage::new(pool.clone())),
        usage: Arc::new(UsageService::new(
            usage_source(environ, outbound.langfuse),
            Arc::new(PostgresUsageDirectory::new(pool.clone())),
            trace_retention_days(environ),
        )),
    };
    let sign_in = settings.map(|settings| Arc::new(sign_in(settings, &pool, outbound.issuer)));
    let user_area = user_area(environ, sign_in.as_ref(), &pool)?;
    let tokens = Arc::new(PostgresOperatorTokens::new(pool.clone()));
    let app = build_app(Console {
        directory: console_dir(environ),
        sign_in: sign_in.clone(),
        user_area: user_area.clone(),
        ..Console::new(services.clone(), tokens)
    })?;
    Ok(ConsoleProcess {
        app,
        services,
        pool,
        port: port(environ),
        sign_in,
        user_area,
    })
}

fn sign_in(settings: SignInSettings, pool: &PgPool, issuer: IssuerHttp) -> SignIn {
    SignIn::new(
        settings.clone(),
        OidcProvider::new(settings, issuer),
        Arc::new(PostgresLoginStore::new(pool.clone())),
        Arc::new(PostgresSessionStore::new(pool.clone())),
        system_clock(),
    )
}

/// The web user area, or `None` when it is off. On with the same switch as `/account` in the bot,
/// and only where sign-in is configured, whose client it uses.
fn user_area(
    environ: &Environ,
    sign_in: Option<&Arc<SignIn>>,
    pool: &PgPool,
) -> Result<Option<Arc<UserArea>>, MisconfiguredConsole> {
    if !user_area_enabled(environ) {
        return Ok(None);
    }
    let Some(sign_in) = sign_in else {
        let hint = "set the ADMIN_OIDC_* variables";
        tracing::warn!(hint, "admin.user_area_without_sign_in");
        return Ok(None);
    };
    let accounts = Arc::new(PostgresAccountStore::new(pool.clone()));
    let linking = AccountLinking::new(accounts, email_key(environ)?);
    let sessions = Arc::new(PostgresUserSessionStore::new(pool.clone()));
    let sign_in = UserSignIn::new(sign_in.clone(), sessions, linking, system_clock());
    Ok(Some(Arc::new(UserArea {
        sign_in: Arc::new(sign_in),
        // Without a channel listing: which archived channels a person can read is Discord's to say,
        // and this process cannot ask. So none is named or counted here.
        privacy: build_privacy(pool, retention_facts(environ), system_clock()),
        suggestions: build_feature_requests(pool, system_clock()),
    })))
}

/// Langfuse's read APIs when all three variables are set; otherwise unavailable.
fn usage_source(environ: &Environ, http: Arc<dyn HttpClient>) -> Arc<dyn UsageSource> {
    let [host, public_key, secret_key] = LANGFUSE_VARS.map(|name| variable(environ, name));
    if host.is_empty() || public_key.is_empty() || secret_key.is_empty() {
        let reason = "LANGFUSE_HOST and keys are not all set";
        tracing::info!(reason, "admin.usage_unavailable");
        return Arc::new(UnconfiguredUsageSource);
    }
    let environment = match variable(environ, LANGFUSE_ENVIRONMENT_VAR) {
        "" => "production",
        name => name,
    };
    let project = LangfuseProject::new(http, host, public_key, secret_key);
    Arc::new(LangfuseUsageSource::new(
        project.with_environment(environment),
    ))
}

// --- running ---------------------------------------------------------------

/// Fetches discovery at startup, so a bad issuer shows in the log at once. Best effort: `cfa_`
/// tokens work without the issuer, and sessions do as soon as it answers.
pub async fn warm_up(sign_in: Option<&SignIn>) {
    if let Some(sign_in) = sign_in
        && let Err(error) = sign_in.provider().discovery().await
    {
        tracing::error!(%error, "admin.oidc.discovery_failed");
    }
}

fn log_starting(built: &ConsoleProcess, console: Option<&Path>) {
    let console = console.map(|path| path.display().to_string());
    let has_sign_in = built.sign_in.is_some();
    let (token_role, sign_in) = if has_sign_in {
        ("operator", "cyberdyneauth")
    } else {
        ("admin", "off")
    };
    let user_area = built.user_area.as_ref().map_or("off", |_| "on");
    tracing::info!(
        port = built.port,
        console = console.unwrap_or_else(|| "not configured".into()),
        settings = SETTINGS.len(),
        token_role,
        sign_in,
        user_area,
        "admin.starting"
    );
}

/// Warns when the trace store is a version whose answers were not tested.
async fn check_langfuse(environ: &Environ) -> anyhow::Result<()> {
    if let Some(host) = environ.get("LANGFUSE_HOST").filter(|host| !host.is_empty()) {
        let http = Outbound::network()?.langfuse;
        warn_unless_supported(http.as_ref(), host).await;
    }
    Ok(())
}

pub async fn run() -> anyhow::Result<()> {
    // A variable that is not text cannot be one of ours.
    let environ: Environ = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    let built = build(&environ, Outbound::network()?)?;
    log_starting(&built, console_dir(&environ).as_deref());
    warm_up(built.sign_in.as_deref()).await;
    check_langfuse(&environ).await?;

    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, built.port)).await?;
    let serving = axum::serve(listener, built.app).with_graceful_shutdown(asked_to_stop());
    tokio::select! {
        served = serving.into_future() => served?,
        // The same bounded refresh every process runs: the console must report the configuration in
        // force, not the one it started with. It never ends by itself.
        () = built.services.configuration.run_forever(REFRESH_INTERVAL) => {}
    }
    built.pool.close().await;
    Ok(())
}

async fn asked_to_stop() {
    let terminated = async {
        match tokio::signal::unix::signal(SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            // Then only an interrupt stops the process cleanly.
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        () = terminated => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
