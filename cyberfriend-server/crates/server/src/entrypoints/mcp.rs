//! The MCP server: the only service given a public domain.
//!
//! Every tool needs a bearer token, and the token decides whose view the caller gets, so a leaked
//! one exposes one person's view rather than the whole corpus.
//!
//! It also holds a connection to Discord, because what a person may read is resolved per call from
//! what that connection says now, not from anything stored with the corpus. The connection handles
//! no messages, so it cannot capture them a second time beside `ingest`. It does handle changes of
//! permissions: without that, a revoked role would keep reading. While it is down, every answer is
//! "nothing".
//!
//! Which channels are indexed is read live too, as in the other processes.
use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::Router;
use cyberfriend_adapters::discord::{
    client::{Client, Connection, permission_intents},
    gateway::{GatewayLiveness, build_acl},
};
use cyberfriend_core::{
    app::{
        configuration::Environment,
        scope::{LiveScope, ScopeProvider},
    },
    ports::acl::AclResolver,
};
use cyberfriend_postgres::postgres::HybridSearch;
use sqlx::PgPool;
use tokio::net::TcpListener;

use crate::{
    composition::{build_embeddings, build_live_scope, connect},
    config::{Settings, process_environment},
    health::{HealthReport, HealthState, ReadinessCheck},
    mcp::{
        auth::{Authenticator, PostgresTokenStore},
        server::{Served, build_app},
    },
};

pub const GATEWAY_RETRY: Duration = Duration::from_secs(5);
pub const GATEWAY_RETRY_MAX: Duration = Duration::from_secs(300);

/// The connection that keeps permissions current.
#[async_trait]
pub trait Gateway: Send + Sync {
    /// Connects, and returns once the connection is over.
    async fn run(&self) -> anyhow::Result<()>;
}

#[async_trait]
impl Gateway for Arc<Client> {
    async fn run(&self) -> anyhow::Result<()> {
        Ok(Client::run(self).await?)
    }
}

/// Who may read what, the connection this is learned from, and whether it is current. Handed over
/// together because they are correct only together.
pub struct Permissions {
    pub resolver: Arc<dyn AclResolver>,
    pub liveness: Arc<GatewayLiveness>,
    pub gateway: Arc<dyn Gateway>,
}

/// Permissions as Discord has them. The connection must be open to the members of the server and
/// needs no messages: see [`permission_intents`].
pub fn discord_permissions(
    connection: Connection,
    guild_id: i64,
    scope: Arc<dyn ScopeProvider>,
) -> anyhow::Result<Permissions> {
    let graph = build_acl(connection, guild_id, scope)?;
    Ok(Permissions {
        resolver: graph.resolver,
        liveness: graph.liveness,
        gateway: Arc::new(graph.client),
    })
}

/// The hosts the operator listed in `MCP_ALLOWED_HOSTS`, if any. How this one service is published
/// is no property of the corpus, so it is no setting.
pub fn allowed_hosts(listed: &str) -> Vec<String> {
    let listed = listed.replace(',', " ");
    listed.split_whitespace().map(str::to_owned).collect()
}

/// Ready means that the corpus is reachable and that permissions can be resolved.
///
/// Without the database there are no answers. Without the permissions there are answers that are
/// silently empty, which is worse because it looks like a quiet server.
pub fn build_readiness(
    pool: PgPool,
    liveness: Arc<GatewayLiveness>,
    state: HealthState,
) -> ReadinessCheck {
    Arc::new(move || {
        let (pool, liveness, state) = (pool.clone(), liveness.clone(), state.clone());
        Box::pin(async move {
            let answered = sqlx::query("SELECT 1").execute(&pool).await;
            if let Err(error) = &answered {
                tracing::warn!(%error, "mcp.database_unreachable");
            }
            let is_live = liveness.live();
            state.update(|report| report.gateway_connected = is_live);
            state.detail("database_reachable", answered.is_ok().into());
            answered.is_ok() && is_live
        })
    })
}

/// Keeps the connection up. Never returns.
///
/// Giving up after a failure would leave the endpoint answering from permissions that stopped
/// changing, and crashing would turn a hiccup of Discord into an outage.
pub async fn keep_connected(gateway: &dyn Gateway, liveness: &GatewayLiveness) {
    let mut delay = GATEWAY_RETRY;
    loop {
        match gateway.run().await {
            Ok(()) => liveness.mark_dead("gateway returned"),
            Err(error) => {
                liveness.mark_dead("gateway failed");
                let retry_in = delay.as_secs_f64();
                let error = format!("{error:#}");
                tracing::error!(retry_in, error, "mcp.gateway_failed");
            }
        }
        tokio::time::sleep(delay).await;
        delay = GATEWAY_RETRY_MAX.min(delay * 2);
    }
}

/// Keeps the indexed channels current. Never returns; a refresh that fails keeps what was known.
async fn keep_scope_current(scope: &LiveScope, state: &HealthState) {
    loop {
        refresh_scope(scope, state).await;
        tokio::time::sleep(scope.interval()).await;
    }
}

async fn refresh_scope(scope: &LiveScope, state: &HealthState) {
    scope.refresh().await;
    state.detail("indexing_scope", scope.status());
}

/// Everything the process runs, built and not yet started.
pub struct Service {
    pub app: Router,
    gateway: Arc<dyn Gateway>,
    liveness: Arc<GatewayLiveness>,
    scope: Arc<LiveScope>,
    state: HealthState,
}

impl Service {
    /// `permissions` gets the indexed channels, already as stored configuration has them: with the
    /// environment's for a while, a channel an operator removed would be served.
    pub async fn build(
        settings: &Settings,
        environment: &Environment,
        permissions: impl FnOnce(Arc<dyn ScopeProvider>) -> anyhow::Result<Permissions>,
    ) -> anyhow::Result<Self> {
        let pool = connect(settings)?;
        let state = HealthState::new(HealthReport::default());
        let scope = build_live_scope(settings, &pool, environment);
        refresh_scope(&scope, &state).await;

        let permissions = permissions(scope.clone())?;
        let embeddings = Arc::new(build_embeddings(settings)?);
        let tokens = Arc::new(PostgresTokenStore::new(pool.clone()));
        let hosts = environment.get("MCP_ALLOWED_HOSTS");
        let app = build_app(Served {
            search: Arc::new(HybridSearch::new(pool.clone(), embeddings)),
            authenticator: Authenticator::new(tokens, permissions.resolver),
            guild_id: settings.discord_guild_id,
            state: state.clone(),
            readiness: build_readiness(pool, permissions.liveness.clone(), state.clone()),
            allowed_hosts: allowed_hosts(hosts.map_or("", String::as_str)),
        });
        Ok(Self {
            app,
            gateway: permissions.gateway,
            liveness: permissions.liveness,
            scope,
            state,
        })
    }

    /// Ends when any part does, so none is left running on what another stopped updating.
    pub async fn serve(self, listener: TcpListener) -> anyhow::Result<()> {
        tokio::select! {
            served = axum::serve(listener, self.app) => served?,
            () = keep_connected(self.gateway.as_ref(), &self.liveness) => {}
            () = keep_scope_current(&self.scope, &self.state) => {}
        }
        Ok(())
    }
}

pub async fn run() -> anyhow::Result<()> {
    let settings = Settings::from_env()?;
    let connection = Connection::new(settings.discord_token.expose(), permission_intents());
    let service = Service::build(&settings, &process_environment(), |scope| {
        discord_permissions(connection, settings.discord_guild_id, scope)
    })
    .await?;

    let indexed_channels = service.scope.current().len();
    tracing::info!(
        port = settings.mcp_port,
        guild_id = settings.discord_guild_id,
        indexed_channels,
        "mcp.starting"
    );
    if indexed_channels == 0 {
        // Every tool then answers emptily, which looks like "nobody has said anything".
        tracing::warn!(
            hint = "add a channel in the admin console or set INDEXED_CHANNEL_IDS",
            "mcp.no_indexed_channels"
        );
    }
    let address = (Ipv4Addr::UNSPECIFIED, settings.mcp_port);
    service.serve(TcpListener::bind(address).await?).await
}
