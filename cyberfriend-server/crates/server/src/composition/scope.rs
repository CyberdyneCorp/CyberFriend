//! Which channels exist to be read at all, as opposed to which of them a viewer may read.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        channel_listing::ChannelListingService,
        configuration::{Environment, StartingSettings},
        scope::{LiveScope, ScopeProvider},
    },
    ports::acl::AclResolver,
};
use cyberfriend_postgres::{config_postgres::PostgresConfigurationStore, postgres::PostgresStore};
use sqlx::PgPool;

use crate::config::Settings;

/// The editable settings as this process was started with them.
pub fn starting_settings(settings: &Settings) -> StartingSettings {
    StartingSettings {
        indexed_channel_ids: settings.indexed_channel_ids.clone(),
        ask_extraction_enabled: settings.ask_extraction_enabled,
        ask_min_confidence: settings.ask_min_confidence,
        ask_stale_after_days: settings.ask_stale_after_days,
        ask_extraction_window_messages: settings.ask_extraction_window_messages,
        federation_servers: settings.federation_servers.clone(),
        federation_tool_allowlist: settings.federation_tool_allowlist.clone(),
        federation_credential_holders: settings.federation_credential_holders.clone(),
        federation_max_tools_per_run: settings.federation_max_tools_per_run,
        web_tools_enabled: settings.web_tools_enabled,
        web_max_calls_per_run: settings.web_max_calls_per_run,
        web_timeout_seconds: settings.web_timeout_seconds,
        window_max_messages: settings.window_max_messages,
        window_max_tokens: settings.window_max_tokens,
        window_gap_seconds: settings.window_gap_seconds,
    }
}

/// Indexing scope as stored configuration says it is now. Every process builds it here, so they agree
/// about which channels exist.
///
/// Not yet refreshed: await `refresh()` before serving, then run the loop. Until then a channel an
/// operator removed would still be shown.
pub fn build_live_scope(
    settings: &Settings,
    pool: &PgPool,
    environ: &Environment,
) -> Arc<LiveScope> {
    let store = Arc::new(PostgresConfigurationStore::new(pool.clone()));
    Arc::new(LiveScope::from_settings(
        store,
        &starting_settings(settings),
        environ,
    ))
}

/// `/channels`. `acl` must be the resolver the ask path uses: a second permission check could
/// disagree with what the person can actually search.
pub fn build_channel_listing(
    scope: Arc<dyn ScopeProvider>,
    acl: Arc<dyn AclResolver>,
) -> ChannelListingService {
    ChannelListingService::new(scope, acl)
}

/// The store capture writes through. It records channel media once that is enabled.
pub fn build_corpus_store(settings: &Settings, pool: &PgPool) -> PostgresStore {
    PostgresStore::new(pool.clone(), settings.media_capture_since())
}
