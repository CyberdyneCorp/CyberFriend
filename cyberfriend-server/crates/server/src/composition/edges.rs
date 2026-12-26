//! Everything the object graph reaches the outside world through.
use std::{sync::Arc, time::Duration};

use cyberfriend_adapters::{
    accounts::cyberdyneauth,
    documents::http::BoundedHttpFetcher,
    http::{HttpClient, ReqwestClient},
    mcp_client::{
        personal_auth::{KeyedSessionFactory, KeyedSessions},
        session::{RemoteSessions, SessionFactory},
    },
    oidc_client::IssuerHttp,
    web::provider::USER_AGENT,
};
use cyberfriend_core::{
    app::{
        clock::{Clock, system_clock},
        configuration::Environment,
        documents::ports::ContentFetcher,
        reasoning::ports::{ChatModel, ToolCapableChat},
    },
    ports::{accounts::AccountProvisioner, sources::EmbeddingClient},
};
use cyberfriend_postgres::connect::connect_options;
use sqlx::{PgPool, postgres::PgPoolOptions};

use super::models::{build_chat_model, build_summary_model, embeddings_over};
use crate::config::{ENV_FILE, Settings, federation_auth_environment};

/// As many as the Python release could open.
const MAX_CONNECTIONS: u32 = 15;

/// How long to wait for a connection. sqlx retries a refused one until then, so this is also how long
/// a database outage takes to become an error.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// The limit of a request whose adapter sets none.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Production builds these from the settings in [`Edges::production`]. An end-to-end test hands fakes
/// here and nowhere else, so everything between the edges is the graph production runs.
#[derive(Clone)]
pub struct Edges {
    pub chat: Arc<dyn ToolCapableChat>,
    pub summary_chat: Arc<dyn ChatModel>,
    pub embeddings: Arc<dyn EmbeddingClient>,
    pub pool: PgPool,
    /// What the web, market and wallet tools, transcription and the tracer send through.
    pub http: Arc<dyn HttpClient>,
    /// What every service reads "now" from.
    pub clock: Clock,
    /// Downloads a voice message.
    pub voice_fetcher: Arc<dyn ContentFetcher>,
    /// Opens a remote MCP server that has no service credential.
    pub sessions: Arc<dyn SessionFactory>,
    /// Opens a remote MCP server with one person's own key.
    pub keyed_sessions: Arc<dyn KeyedSessionFactory>,
    /// The `FEDERATION_AUTH_*` variables. The issuers they name are reached directly, so a test names
    /// a local one.
    pub federation_auth: Environment,
    /// What the CyberdyneAuth adapter reaches its issuer through.
    pub issuer: IssuerHttp,
    /// Where `/account` requests an account, in place of the CyberdyneAuth adapter.
    pub account_provisioner: Option<Arc<dyn AccountProvisioner>>,
}

impl Edges {
    /// The chat handle first: its capability check costs nothing, so a deployment that cannot serve
    /// fails before a pool is opened or an embedding call is spent.
    pub fn production(settings: &Settings) -> anyhow::Result<Self> {
        let http = outbound_http()?;
        Ok(Self {
            chat: Arc::new(build_chat_model(settings, &http)?),
            summary_chat: Arc::new(build_summary_model(settings, &http)?),
            embeddings: Arc::new(embeddings_over(settings, &http)?),
            pool: connect(settings)?,
            clock: system_clock(),
            // Only Discord's CDN is allowed, and a redirect could leave it.
            voice_fetcher: Arc::new(BoundedHttpFetcher::without_redirects()?),
            sessions: Arc::new(RemoteSessions),
            keyed_sessions: Arc::new(KeyedSessions),
            federation_auth: federation_auth_environment(ENV_FILE.as_ref())?,
            issuer: IssuerHttp::new(reqwest::Client::builder(), cyberdyneauth::TIMEOUT)?,
            account_provisioner: None,
            http,
        })
    }
}

/// The client of every provider. It names itself: some of them refuse a request that does not.
pub fn outbound_http() -> anyhow::Result<Arc<dyn HttpClient>> {
    Ok(Arc::new(ReqwestClient::new(
        REQUEST_TIMEOUT,
        Some(USER_AGENT),
    )?))
}

/// The process's database pool, from its settings. See [`lazy_pool`].
pub fn connect(settings: &Settings) -> anyhow::Result<PgPool> {
    lazy_pool(settings.database_url.expose())
}

/// A pool that connects on first use, so wiring a process does no I/O, and that checks a connection
/// before handing it out.
pub fn lazy_pool(database_url: &str) -> anyhow::Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .connect_lazy_with(connect_options(database_url)?))
}
