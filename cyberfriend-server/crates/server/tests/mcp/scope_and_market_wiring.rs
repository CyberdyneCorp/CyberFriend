//! The part of the Python file about this process. See also the file of this name in
//! `integration`.
use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use cyberfriend_core::testing::{acl_resolver::FakeAcl, scope::FakeScope};
use cyberfriend_server::{
    config::Settings,
    entrypoints::mcp::{Gateway, Permissions, Service},
};

use crate::{
    acl_cache_invalidation::{Connected, seen},
    support::{GENERAL, LEADERSHIP, alice, get},
};

pub struct NoGateway;

#[async_trait]
impl Gateway for NoGateway {
    async fn run(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// The permissions of a test, noting which channels they were handed.
pub async fn built_on(environment: &HashMap<String, String>) -> (Service, Vec<i64>) {
    let settings = Settings::from_variables(environment.clone()).unwrap();
    let mut handed = Vec::new();
    let service = Service::build(&settings, environment, |scope| {
        handed = scope.current().into_iter().collect();
        Ok(Permissions {
            resolver: Arc::new(FakeAcl::default()),
            liveness: Arc::default(),
            gateway: Arc::new(NoGateway),
        })
    });
    let service = service.await.unwrap();
    (service, handed)
}

pub fn environment(database_url: &str) -> HashMap<String, String> {
    let variables = [
        ("DISCORD_TOKEN", "not-a-token"),
        ("DISCORD_GUILD_ID", "7000"),
        ("LLM_API_KEY", "not-a-key"),
        ("INDEXED_CHANNEL_IDS", "100"),
        ("DATABASE_URL", database_url),
    ];
    variables
        .map(|(name, value)| (name.into(), value.into()))
        .into()
}

/// Without a database the environment's channels stay in force, the process starts, and it says
/// that the scope could not be read.
#[tokio::test]
async fn mcp_main_builds_refreshes_and_passes_a_live_scope() {
    let environment = environment("postgresql://nobody@127.0.0.1:1/nothing");
    let (service, handed) = built_on(&environment).await;
    assert_eq!(handed, [100]);
    let health = get(&service.app, "/health", &[]).await.json();
    let scope = &health["indexing_scope"];
    assert_eq!(scope["last_refresh_applied"], false, "{health}");
}

/// What was resolved for the old scope must not be served for the new one.
#[tokio::test]
async fn the_mcp_resolver_follows_the_scope_and_drops_stale_cache() {
    let scope = Arc::new(FakeScope::default());
    let connected = Connected::over(scope.clone()).await;
    for id in [GENERAL, LEADERSHIP] {
        scope.become_only([id]);
        assert_eq!(connected.visible_to(&alice()).await, seen([id]));
    }
}
