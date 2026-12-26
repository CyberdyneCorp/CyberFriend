//! Discord permission resolution.
//!
//! Permissions are computed, never stored (see [`permissions`](super::permissions)), and reading a
//! channel requires both `view_channel` and `read_message_history`.
//!
//! Caching the results is only sound while something drops the entries that a permission change made
//! wrong. So the source of those changes is an object, [`PermissionCaches`], that a cache is handed
//! together with the guild ([`GuildSource::live`]). A resolver over a plain guild does not cache, and
//! caches nobody attached to a connection serve nothing.
//!
//! Indexing scope is read on every resolution rather than captured when the resolver is built. A
//! resolver holding the startup set would keep showing a channel an operator removed. Cached results
//! carry the scope they were computed under and are not served once it has moved.
use std::{
    collections::{BTreeSet, HashMap},
    hash::Hash,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        clock::{Clock, system_clock},
        scope::ScopeProvider,
    },
    domain::{
        audience::{Audience, DeliveryMode},
        identity::{ChannelRef, Channels, PersonRef, Viewer},
    },
    ports::acl::{AclResolver, AudienceResolver},
};

pub use super::model::PLATFORM;
use super::{
    cache::Guild,
    model::{Channel, Member},
    permissions::permissions_for,
};
use crate::web::limits::{Monotonic, monotonic};

/// The guild as it is now, or `None` while the gateway has not described it.
///
/// A provider rather than a guild because resolvers are built before the client connects. `None` is
/// an empty guild everywhere, so resolution fails closed during startup.
pub type GuildProvider = Arc<dyn Fn() -> Option<Arc<Guild>> + Send + Sync>;

const AUDIENCE_TTL: Duration = Duration::from_secs(60);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// --- invalidation ----------------------------------------------------------------

/// A permission cache that can be dropped when an event makes it wrong.
pub trait CacheInvalidator: Send + Sync {
    /// Drops one person's entries, or every entry for `None`.
    fn invalidate(&self, person: Option<&PersonRef>);
}

/// The invalidation source a permission cache has to be handed to work.
///
/// A group nobody bound to a source of events ([`attach`](Self::attach)) is not [`live`](Self::live),
/// which every cache checks before it serves an entry. Forgetting to wire invalidation then costs
/// latency, which is visible, instead of stale permissions, which are not.
#[derive(Default)]
pub struct PermissionCaches {
    caches: Mutex<Vec<Weak<dyn CacheInvalidator>>>,
    source: Mutex<Option<String>>,
}

impl PermissionCaches {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Whether permission events actually reach the registered caches.
    pub fn live(&self) -> bool {
        lock(&self.source).is_some()
    }

    pub fn register(&self, cache: Weak<dyn CacheInvalidator>) {
        lock(&self.caches).push(cache);
    }

    /// Records that `source` now dispatches permission events to this group.
    pub fn attach(&self, source: &str) {
        *lock(&self.source) = Some(source.to_owned());
        let caches = lock(&self.caches).len();
        tracing::info!(source, caches, "acl.invalidation_attached");
    }

    /// One person's membership or roles changed.
    pub fn member_changed(&self, person: Option<&PersonRef>) {
        for cache in lock(&self.caches).iter().filter_map(Weak::upgrade) {
            cache.invalidate(person);
        }
    }

    /// A role or a channel's overwrites changed. Which people that moves is unknown without redoing
    /// the work the caches exist to avoid, so every entry goes.
    pub fn permissions_changed(&self) {
        self.member_changed(None);
    }
}

/// The guild, with the invalidation source for caches over it, if there is one.
#[derive(Clone)]
pub struct GuildSource {
    guild: GuildProvider,
    caches: Option<Arc<PermissionCaches>>,
}

impl GuildSource {
    /// A guild nothing is cached over.
    pub fn plain(guild: GuildProvider) -> Self {
        Self {
            guild,
            caches: None,
        }
    }

    /// A guild whose permission changes reach `caches`.
    pub fn live(guild: GuildProvider, caches: Arc<PermissionCaches>) -> Self {
        Self {
            guild,
            caches: Some(caches),
        }
    }

    pub fn guild(&self) -> Option<Arc<Guild>> {
        (self.guild)()
    }

    pub fn caches(&self) -> Option<&Arc<PermissionCaches>> {
        self.caches.as_ref()
    }
}

// --- entries ------------------------------------------------------------------------

struct Entry<V> {
    at: Duration,
    scope: Option<BTreeSet<i64>>,
    value: V,
}

struct Entries<K, V> {
    held: HashMap<K, Entry<V>>,
    /// Counts the invalidations, so that a result computed before one is not stored after it.
    generation: u64,
}

/// Cached results, each with the scope it was computed under.
///
/// The time to live is a backstop for events missed while the gateway was away, not the mechanism:
/// invalidation is.
pub(super) struct PermissionCache<K, V> {
    entries: Mutex<Entries<K, V>>,
    ttl: Duration,
    clock: Monotonic,
}

impl<K: Eq + Hash, V: Clone> PermissionCache<K, V> {
    pub fn new(ttl: Duration, clock: Monotonic) -> Self {
        Self {
            entries: Mutex::new(Entries {
                held: HashMap::new(),
                generation: 0,
            }),
            ttl,
            clock,
        }
    }

    pub fn get(&self, key: &K, scope: Option<&BTreeSet<i64>>) -> Option<V> {
        let entries = lock(&self.entries);
        let entry = entries.held.get(key)?;
        let fresh = (self.clock)().saturating_sub(entry.at) < self.ttl;
        (fresh && entry.scope.as_ref() == scope).then(|| entry.value.clone())
    }

    /// To be read before resolving, and given to [`put`](Self::put).
    pub fn generation(&self) -> u64 {
        lock(&self.entries).generation
    }

    pub fn put(&self, key: K, scope: Option<BTreeSet<i64>>, value: V, generation: u64) {
        let at = (self.clock)();
        let mut entries = lock(&self.entries);
        if entries.generation == generation {
            entries.held.insert(key, Entry { at, scope, value });
        }
    }

    pub fn drop_one(&self, key: &K) {
        let mut entries = lock(&self.entries);
        entries.held.remove(key);
        entries.generation += 1;
    }

    pub fn clear(&self) {
        let mut entries = lock(&self.entries);
        entries.held.clear();
        entries.generation += 1;
    }

    pub fn len(&self) -> usize {
        lock(&self.entries).held.len()
    }
}

// --- resolving -------------------------------------------------------------------------

fn can_read(guild: &Guild, channel: &Channel, member: &Member, now: DateTime<Utc>) -> bool {
    permissions_for(guild, channel, member, None, now).can_read()
}

fn in_scope<'a>(guild: &'a Guild, indexed: &BTreeSet<i64>) -> Vec<&'a Channel> {
    if indexed.is_empty() {
        return Vec::new();
    }
    let mut channels = guild.text_channels();
    channels.retain(|channel| indexed.contains(&channel.id));
    channels
}

fn channel_ref(channel: &Channel) -> ChannelRef {
    ChannelRef::new(PLATFORM, channel.id)
}

/// Resolves a single person's readable channels.
#[derive(Clone)]
pub struct DiscordAclResolver {
    source: GuildSource,
    scope: Arc<dyn ScopeProvider>,
    now: Clock,
}

impl DiscordAclResolver {
    pub fn new(source: GuildSource, scope: Arc<dyn ScopeProvider>) -> Self {
        Self {
            source,
            scope,
            now: system_clock(),
        }
    }

    /// The time a member's timeout is measured against.
    #[must_use]
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    /// What a cache in front of this resolver checks its entries against.
    pub fn scope(&self) -> &Arc<dyn ScopeProvider> {
        &self.scope
    }

    fn visible(&self, person: &PersonRef) -> Channels {
        let Some(guild) = self.source.guild().filter(|_| person.platform == PLATFORM) else {
            return Channels::new();
        };
        let Some(member) = guild.members.get(&person.platform_user_id) else {
            // Not a member, or the member cache is cold. Either way, fail closed: a permissive
            // default here is the exfiltration bug.
            tracing::info!(user_id = person.platform_user_id, "acl.member_unresolved");
            return Channels::new();
        };
        let now = (self.now)();
        let channels = in_scope(&guild, &self.scope.current());
        let readable = channels
            .into_iter()
            .filter(|c| can_read(&guild, c, member, now));
        readable.map(channel_ref).collect()
    }
}

#[async_trait]
impl AclResolver for DiscordAclResolver {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        Ok(Viewer {
            person: person.clone(),
            visible_channels: self.visible(person),
        })
    }
}

/// Resolves what everyone receiving an answer may collectively read.
///
/// This is a containment question, not a visibility one: a source is permitted only when every
/// member who can read the destination can also read the source. It is computed member by member
/// rather than by comparing role sets, because member overwrites make that comparison wrong in
/// exactly the cases that matter.
///
/// It is expensive, every member crossed with every indexed channel, so the result is cached per
/// destination, but only over a live [`GuildSource`]: an audience computed before someone joined the
/// destination keeps permitting sources that person cannot read.
pub struct DiscordAudienceResolver {
    source: GuildSource,
    scope: Arc<dyn ScopeProvider>,
    now: Clock,
    cache: PermissionCache<i64, Audience>,
}

impl DiscordAudienceResolver {
    pub fn new(source: GuildSource, scope: Arc<dyn ScopeProvider>) -> Arc<Self> {
        Self::with_ttl(source, scope, AUDIENCE_TTL, monotonic())
    }

    pub fn with_ttl(
        source: GuildSource,
        scope: Arc<dyn ScopeProvider>,
        ttl: Duration,
        clock: Monotonic,
    ) -> Arc<Self> {
        let resolver = Arc::new(Self {
            source,
            scope,
            now: system_clock(),
            cache: PermissionCache::new(ttl, clock),
        });
        if let Some(caches) = resolver.source.caches() {
            let weak: Weak<Self> = Arc::downgrade(&resolver);
            caches.register(weak);
        }
        resolver
    }

    /// Whether the list of members can be relied on.
    ///
    /// Without the members intent it is empty, and until the last of them has arrived it lacks some.
    /// Containment over an audience that lacks a reader permits what that reader may not see, so
    /// callers must fail closed.
    pub fn members_available(&self) -> bool {
        self.source
            .guild()
            .is_some_and(|guild| Self::knows_members(&guild))
    }

    fn knows_members(guild: &Guild) -> bool {
        guild.members_complete && !guild.members.is_empty()
    }

    /// Whether entries may be served: only while revocations can reach us.
    pub fn caching(&self) -> bool {
        self.source.caches().is_some_and(|caches| caches.live())
    }

    pub fn size(&self) -> usize {
        self.cache.len()
    }

    fn compute(&self, destination: &ChannelRef, indexed: &BTreeSet<i64>) -> Audience {
        let Some(guild) = self
            .source
            .guild()
            .filter(|guild| Self::knows_members(guild))
        else {
            // Vacuous containment would permit everything. Refuse instead.
            tracing::warn!(channel = %destination, "audience.members_unavailable");
            return Audience::empty();
        };
        let dest = guild.channels.get(&destination.platform_channel_id);
        let Some(dest) = dest.filter(|channel| channel.is_text()) else {
            return Audience::empty();
        };
        let now = (self.now)();
        let humans = guild.members.values().filter(|member| !member.user.bot);
        let receivers: Vec<_> = humans.filter(|m| can_read(&guild, dest, m, now)).collect();
        if receivers.is_empty() {
            return Audience::empty();
        }
        let every =
            |channel: &&Channel| receivers.iter().all(|m| can_read(&guild, channel, m, now));
        let readable = in_scope(&guild, indexed).into_iter().filter(every);
        Audience {
            mode: DeliveryMode::PublicChannel,
            readable_channels: readable.map(channel_ref).collect(),
            members: receivers
                .iter()
                .map(|m| PersonRef::new(PLATFORM, m.user.id))
                .collect(),
            destination: Some(destination.clone()),
        }
    }
}

impl CacheInvalidator for DiscordAudienceResolver {
    /// Drops every cached audience, whoever changed. One person's change moves the audience of every
    /// channel they can read, and finding out which costs exactly what the cache avoids.
    fn invalidate(&self, _person: Option<&PersonRef>) {
        self.cache.clear();
    }
}

#[async_trait]
impl AudienceResolver for DiscordAudienceResolver {
    async fn resolve_for_channel(&self, destination: &ChannelRef) -> anyhow::Result<Audience> {
        if destination.platform != PLATFORM {
            return Ok(Audience::empty());
        }
        let key = destination.platform_channel_id;
        let indexed = self.scope.current();
        let cached = self.caching().then(|| self.cache.get(&key, Some(&indexed)));
        if let Some(audience) = cached.flatten() {
            return Ok(audience);
        }
        let generation = self.cache.generation();
        let audience = self.compute(destination, &indexed);
        if self.caching() {
            self.cache
                .put(key, Some(indexed), audience.clone(), generation);
        }
        Ok(audience)
    }

    /// An audience of one: the person's own visibility, by definition.
    async fn resolve_private(&self, person: &PersonRef) -> anyhow::Result<Audience> {
        let resolver = DiscordAclResolver::new(self.source.clone(), self.scope.clone())
            .with_clock(self.now.clone());
        Ok(Audience::private(person.clone(), resolver.visible(person)))
    }
}
