//! A stored change of the indexing scope reaches the permission resolvers without a restart.
//!
//! Nothing is rebuilt between the change and the assertion, because rebuilding is the restart this
//! removes.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource},
    gateway::CachingAclResolver,
};
use cyberfriend_core::{
    app::{
        configuration::{Environment, StartingSettings},
        scope::LiveScope,
    },
    domain::identity::Channels,
    ports::acl::{AclResolver, AudienceResolver as _},
    testing::configuration_store::FakeConfigurationStore,
};

use crate::support::{Held, attached, ch, guild, member, person, public};

const ENV_CHANNEL: i64 = 100;
const ADDED: i64 = 300;
const ALICE: i64 = 1;

struct Setup {
    scope: Arc<LiveScope>,
    store: Arc<FakeConfigurationStore>,
    guild: Held,
}

impl Setup {
    fn new() -> Self {
        let store = Arc::new(FakeConfigurationStore::default());
        let settings = StartingSettings {
            indexed_channel_ids: BTreeSet::from([ENV_CHANNEL]),
            ..StartingSettings::default()
        };
        let environ = [("INDEXED_CHANNEL_IDS".to_owned(), ENV_CHANNEL.to_string())];
        let scope = LiveScope::from_settings(store.clone(), &settings, &Environment::from(environ));
        let channels = vec![public(ENV_CHANNEL), public(ADDED)];
        let guild = Held::new(guild(vec![member(ALICE, &[])], channels));
        Self {
            scope: Arc::new(scope),
            store,
            guild,
        }
    }

    async fn only_the_added_channel(&self) {
        self.store.hold_scope(&[ADDED]);
        self.scope.refresh().await;
    }
}

async fn seen(resolver: &dyn AclResolver) -> Channels {
    resolver
        .resolve_viewer(&person(ALICE))
        .await
        .unwrap()
        .visible_channels
}

/// Retrieval is bounded by this resolver, so this is retrieval's scope.
#[tokio::test]
async fn the_acl_resolver_uses_the_current_scope() {
    let setup = Setup::new();
    let source = GuildSource::plain(setup.guild.provider());
    let resolver = DiscordAclResolver::new(source, setup.scope.clone());
    assert_eq!(seen(&resolver).await, [ch(ENV_CHANNEL)].into());
    setup.only_the_added_channel().await;
    assert_eq!(seen(&resolver).await, [ch(ADDED)].into());
}

/// No gateway event announces a scope change, so the cache must notice itself. The entry is
/// far younger than its time to live: only the scope can refresh it.
#[tokio::test]
async fn a_cached_viewer_is_not_served_across_a_scope_change() {
    let (setup, caches) = (Setup::new(), attached());
    let source = GuildSource::live(setup.guild.provider(), caches.clone());
    let resolver = DiscordAclResolver::new(source, setup.scope.clone());
    let cached = CachingAclResolver::new(resolver, caches);
    assert_eq!(seen(&*cached).await, [ch(ENV_CHANNEL)].into());
    assert_eq!(cached.size(), 1);
    setup.only_the_added_channel().await;
    assert_eq!(seen(&*cached).await, [ch(ADDED)].into());
}

#[tokio::test]
async fn a_cached_audience_is_not_served_across_a_scope_change() {
    let (setup, caches) = (Setup::new(), attached());
    let source = GuildSource::live(setup.guild.provider(), caches);
    let audiences = DiscordAudienceResolver::new(source, setup.scope.clone());
    let channel = ch(ENV_CHANNEL);
    let before = audiences.resolve_for_channel(&channel).await.unwrap();
    assert_eq!(before.readable_channels, [ch(ENV_CHANNEL)].into());
    assert_eq!(audiences.size(), 1);

    setup.only_the_added_channel().await;

    let after = audiences.resolve_for_channel(&channel).await.unwrap();
    assert_eq!(after.readable_channels, [ch(ADDED)].into());
    let private = audiences.resolve_private(&person(ALICE)).await.unwrap();
    assert_eq!(private.readable_channels, [ch(ADDED)].into());
}
