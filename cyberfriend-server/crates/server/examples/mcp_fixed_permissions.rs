//! The MCP server with permissions from a file instead of Discord, for `parity/compare_mcp.py`.
//!
//! `VISIBLE_CHANNELS_FILE` holds the channels per Discord user id, and is read at every call.
use std::{collections::HashMap, env, net::Ipv4Addr, sync::Arc};

use anyhow::Context;
use async_trait::async_trait;
use cyberfriend_adapters::{
    http::ReqwestClient,
    llm::{embeddings::OpenAICompatibleEmbeddings, endpoint::Endpoint},
};
use cyberfriend_core::{
    domain::identity::{ChannelRef, PersonRef, Viewer},
    ports::acl::AclResolver,
};
use cyberfriend_postgres::{connect::connect_options, postgres::HybridSearch};
use cyberfriend_server::{
    entrypoints::mcp::allowed_hosts,
    logging,
    mcp::{
        auth::{Authenticator, PLATFORM, PostgresTokenStore},
        server::{Served, build_app},
    },
};
use sqlx::postgres::PgPoolOptions;

struct Listed(String);

#[async_trait]
impl AclResolver for Listed {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        let listed: HashMap<String, Vec<i64>> =
            serde_json::from_str(&std::fs::read_to_string(&self.0)?)?;
        let channels = listed.get(&person.platform_user_id.to_string());
        let channels = channels.into_iter().flatten();
        Ok(Viewer {
            person: person.clone(),
            visible_channels: channels.map(|id| ChannelRef::new(PLATFORM, *id)).collect(),
        })
    }
}

fn variable(name: &'static str) -> anyhow::Result<String> {
    env::var(name).context(name)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    logging::configure(tracing::Level::INFO)?;
    let options = connect_options(&variable("DATABASE_URL")?)?;
    let pool = PgPoolOptions::new().connect_lazy_with(options);
    let http = Arc::new(ReqwestClient::new(
        std::time::Duration::from_secs(10),
        None,
    )?);
    let endpoint = Endpoint::new(http, &variable("LLM_BASE_URL")?, "k");
    let model = "text-embedding-3-small";
    let embeddings = OpenAICompatibleEmbeddings::new(endpoint, model, 1536);
    let search = Arc::new(HybridSearch::new(pool.clone(), Arc::new(embeddings)));
    let authenticator = Authenticator::new(
        Arc::new(PostgresTokenStore::new(pool)),
        Arc::new(Listed(variable("VISIBLE_CHANNELS_FILE")?)),
    );
    let guild_id = variable("DISCORD_GUILD_ID")?.parse()?;
    let app = build_app(Served {
        allowed_hosts: allowed_hosts(&variable("MCP_ALLOWED_HOSTS")?),
        ..Served::new(search, authenticator, guild_id)
    });
    let address = (Ipv4Addr::LOCALHOST, variable("MCP_PORT")?.parse()?);
    let listener = tokio::net::TcpListener::bind(address).await?;
    Ok(axum::serve(listener, app).await?)
}
