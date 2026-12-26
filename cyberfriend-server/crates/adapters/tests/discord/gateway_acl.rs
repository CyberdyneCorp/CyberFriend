//! Caching resolved permissions without letting a revocation go stale.
//!
//! Permissions are resolved at query time precisely so that revoking a role takes effect on the next
//! question with no reindexing. A cache in front of that is only acceptable while it cannot outlive
//! the revocation it would hide, which is what the invalidation and the short time to live are for.
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_adapters::discord::{
    acl::{CacheInvalidator, DiscordAclResolver, GuildSource},
    cache::Guild,
    gateway::{CachingAclResolver, GatewayEventHandler, ViewerCaching},
};
use cyberfriend_core::{
    domain::identity::{Channels, PersonRef, Viewer},
    ports::acl::AclResolver,
};

use crate::{
    gateway::{FakeFeed, FakeSink},
    support::{Held, Ticker, ch, guild, member, only_for, person, public, scope},
};

const GENERAL: i64 = 100;
const INFRA: i64 = 200;

/// Counts how often the resolver behind the cache is consulted.
struct CountingResolver {
    inner: DiscordAclResolver,
    calls: AtomicUsize,
}

#[async_trait]
impl AclResolver for CountingResolver {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.resolve_viewer(person).await
    }
}

struct Setup {
    cache: Arc<CachingAclResolver>,
    inner: Arc<CountingResolver>,
    guild: Held,
    clock: Ticker,
}

fn build(guild: Guild) -> Setup {
    let (guild, clock) = (Held::new(guild), Ticker::default());
    let resolver = DiscordAclResolver::new(
        GuildSource::plain(guild.provider()),
        scope(&[GENERAL, INFRA]),
    );
    let inner = Arc::new(CountingResolver {
        inner: resolver,
        calls: AtomicUsize::new(0),
    });
    let caching = ViewerCaching {
        ttl: Duration::from_secs(30),
        clock: clock.clock(),
        ..ViewerCaching::default()
    };
    let cache = CachingAclResolver::with(inner.clone(), caching);
    Setup {
        cache,
        inner,
        guild,
        clock,
    }
}

fn guild_with(roles: &[&str]) -> Guild {
    guild(
        vec![member(1, roles)],
        vec![public(GENERAL), only_for(INFRA, &["infra"])],
    )
}

impl Setup {
    async fn visible_to(&self, user_id: i64) -> Channels {
        self.cache
            .resolve_viewer(&person(user_id))
            .await
            .unwrap()
            .visible_channels
    }

    fn calls(&self) -> usize {
        self.inner.calls.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn repeat_questions_reuse_the_resolved_set() {
    let setup = build(guild_with(&["infra"]));
    assert_eq!(setup.visible_to(1).await, setup.visible_to(1).await);
    assert_eq!(setup.calls(), 1);
}

/// The time to live bounds staleness even when no event tells us anything changed.
#[tokio::test]
async fn the_entry_expires_with_its_ttl() {
    let setup = build(guild_with(&["infra"]));
    setup.visible_to(1).await;
    setup.clock.set(31);
    setup.visible_to(1).await;
    assert_eq!(setup.calls(), 2);
}

#[tokio::test]
async fn each_person_is_cached_separately() {
    let setup = build(guild_with(&["infra"]));
    setup.guild.put(member(2, &[]));
    assert_eq!(setup.visible_to(1).await, [ch(GENERAL), ch(INFRA)].into());
    assert_eq!(setup.visible_to(2).await, [ch(GENERAL)].into());
}

/// The invariant query-time resolution exists to provide. No reindexing, no corpus rewrite, no stored
/// permissions to expire: the channel simply stops being in the viewer's set.
#[tokio::test]
async fn revoking_a_role_removes_the_channel_from_the_next_query() {
    let setup = build(guild_with(&["infra"]));
    let (sink, feed) = (Arc::new(FakeSink::default()), Arc::new(FakeFeed::default()));
    let handler =
        GatewayEventHandler::new(sink.clone(), feed.clone()).with_caches(vec![setup.cache.clone()]);
    assert!(setup.visible_to(1).await.contains(&ch(INFRA)));

    // The role is taken away, and Discord tells us so.
    setup.guild.put(member(1, &[]));
    handler.on_member_changed(Some(&person(1)));

    assert_eq!(setup.visible_to(1).await, [ch(GENERAL)].into());
    // Nothing was reindexed, rewritten or re-embedded.
    assert!(sink.edited.get().is_empty() && sink.deleted.get().is_empty());
    assert!(feed.published.get().is_empty());
}

/// One channel's overwrites can change what an unknown number of people read.
#[tokio::test]
async fn a_channel_permission_change_clears_every_viewer() {
    let setup = build(guild_with(&["infra"]));
    let handler = GatewayEventHandler::new(Arc::<FakeSink>::default(), Arc::<FakeFeed>::default())
        .with_caches(vec![setup.cache.clone()]);

    setup.visible_to(1).await;
    handler.on_permissions_changed();
    setup.visible_to(1).await;

    assert_eq!(setup.calls(), 2);
    assert_eq!(setup.cache.size(), 1);
}

#[tokio::test]
async fn a_person_who_was_never_resolved_is_not_an_error() {
    let setup = build(guild_with(&[]));
    setup.cache.invalidate(Some(&person(404)));
    assert_eq!(setup.cache.size(), 0);
}
