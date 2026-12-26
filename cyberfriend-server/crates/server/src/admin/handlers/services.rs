//! What the console is wired to. One value without defaults, so nothing can be half-wired.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::mcp_client::{config::ServerConfig, registry::ServerDiscovery};
use cyberfriend_core::{
    admin::audit::{ChangeRecordStore, ConfigurationChange, UnrecordableChange},
    app::{
        configuration::{ConfigurationEditor, RuntimeConfiguration},
        optout::OptOutService,
        tokens::TokenDirectory,
        usage::UsageService,
    },
    ports::feature_requests::FeatureRequestTriage,
};

use super::queries::{ChannelDirectory, CorpusStatus, OptOutDirectory};

/// Asks one federated server what it offers, without joining it to anything.
#[async_trait]
pub trait ServerProbe: Send + Sync {
    async fn probe(&self, server: &ServerConfig) -> ServerDiscovery;
}

/// The console's dependencies, as ports.
///
/// Note what is absent: no Discord client, no model client, no search backend. The console has no
/// route to the corpus' content or to the credentials the agent runs on, because it is handed
/// neither. The one exception, `usage`, holds the Langfuse keys and returns only a person's own
/// questions, to an admin signed in as a person.
#[derive(Clone)]
pub struct AdminServices {
    pub configuration: Arc<RuntimeConfiguration>,
    /// The only supported way to change a stored setting. Validates first.
    pub editor: ConfigurationEditor,
    /// Who changed what. The console can read it and add to it.
    pub changes: Arc<dyn ChangeRecordStore>,
    pub status: Arc<dyn CorpusStatus>,
    pub channels: Arc<dyn ChannelDirectory>,
    pub optout_directory: Arc<dyn OptOutDirectory>,
    /// Recording a withdrawal, and the purge that goes with it.
    pub optouts: Arc<OptOutService>,
    /// MCP credentials: the agent's readers, not console operators.
    ///
    /// A directory, not a store: the console reviews and revokes them and cannot mint one. A minted
    /// credential reads everything the Discord account it names can see, so a console able to mint
    /// would be a route to the corpus around every other guarantee here.
    pub mcp_tokens: Arc<dyn TokenDirectory>,
    /// Asked of a server before it is stored.
    pub probe: Arc<dyn ServerProbe>,
    /// What people suggested, in their own words given to the team. Never corpus content.
    pub feature_requests: Arc<dyn FeatureRequestTriage>,
    /// Usage and cost, read live from the trace store with exclusions applied.
    pub usage: Arc<UsageService>,
}

impl AdminServices {
    /// Adds one entry to the change record.
    pub async fn record(
        &self,
        change: Result<ConfigurationChange, UnrecordableChange>,
    ) -> anyhow::Result<()> {
        self.changes.record(&change?, None).await.map(drop)
    }
}
