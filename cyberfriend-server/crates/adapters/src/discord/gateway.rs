//! The live gateway: Discord events in, corpus mutations out.
//!
//! [`GatewayEventHandler`] holds what an event means; [`IngestListener`] feeds it from a connection.
//! Four rules earn their place here:
//!
//! - **Every delete event is handled, not just the ones for cached messages.** Deletions of older
//!   messages, exactly the ones long enough in the corpus to be retrievable, arrive only as
//!   [`Event::AnyMessageDeleted`].
//! - **A delete is never gated on indexing scope.** Tombstoning a message we never stored is a no-op;
//!   failing to tombstone one we did store leaves deleted content retrievable.
//! - **An acknowledging reaction is an ingest event.** The addressee ticking the message they were
//!   asked on is the one closing signal that leaves no message behind.
//! - **The resolved-viewer cache is invalidated from here.** [`attach_permission_listeners`] gives the
//!   same wiring to a connection that is not the ingest one.
use std::{
    collections::BTreeSet,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use cyberfriend_core::{
    app::{
        asks::state::AskStateService,
        clock::{Clock, system_clock},
        ingest::IngestService,
        scope::ScopeProvider,
    },
    domain::{
        identity::{ChannelRef, PersonRef, Viewer},
        messages::Message,
    },
    ports::acl::AclResolver,
};
use tokio::{sync::mpsc, task::JoinHandle};

use super::{
    acl::{
        CacheInvalidator, DiscordAclResolver, GuildSource, PLATFORM, PermissionCache,
        PermissionCaches,
    },
    client::{Client, Connection},
    events::{Emoji, Event, Listener, Reaction},
    model::ChatMessage,
    source::{CorrectionSink, DiscordChatSource, to_message, withholds_personal_fact},
};
use crate::web::limits::{Monotonic, monotonic};

const VIEWER_TTL: Duration = Duration::from_secs(30);

/// Where live messages are handed over for persistence.
pub trait LiveFeed: Send + Sync {
    fn publish(&self, message: Message);
}

impl LiveFeed for DiscordChatSource {
    fn publish(&self, message: Message) {
        Self::publish(self, message);
    }
}

/// The corrections the gateway applies directly, bypassing the feed.
pub trait IngestSink: CorrectionSink {
    fn is_indexed(&self, channel: &ChannelRef) -> bool;
}

impl IngestSink for IngestService {
    fn is_indexed(&self, channel: &ChannelRef) -> bool {
        Self::is_indexed(self, channel)
    }
}

/// Where a reaction that could close an ask is recorded. Whether it closes anything is a property of
/// the ask, settled in SQL and not here.
#[async_trait]
pub trait AskAcknowledgements: Send + Sync {
    async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<bool>;

    /// Withdraws a reaction that may have closed an ask.
    async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
    ) -> anyhow::Result<bool>;
}

#[async_trait]
impl AskAcknowledgements for AskStateService {
    async fn record_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
        at: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        Self::record_reaction(self, source_message_id, person, emoji, at).await
    }

    async fn remove_reaction(
        &self,
        source_message_id: i64,
        person: &PersonRef,
        emoji: &str,
    ) -> anyhow::Result<bool> {
        Self::remove_reaction(self, source_message_id, person, emoji).await
    }
}

/// The reaction as a plain character, or `None` for a custom emoji. Its uploader chose the name, so a
/// guild with any image called `white_check_mark` could otherwise close people's obligations with it.
pub fn reaction_emoji(emoji: &Emoji) -> Option<&str> {
    emoji.name.as_deref().filter(|_| emoji.id.is_none())
}

fn person(user_id: i64) -> PersonRef {
    PersonRef::new(PLATFORM, user_id)
}

// --- resolved-permission caching -----------------------------------------------------------

/// How a [`CachingAclResolver`] may serve what it holds.
pub struct ViewerCaching {
    /// What makes the cache honest. Entries are served only while the group is bound to a source of
    /// events. `None` leaves the time to live alone, which is right for a test and not for a process.
    pub invalidation: Option<Arc<PermissionCaches>>,
    /// Indexing scope, whose change no gateway event announces. An entry is not served once it moved.
    pub scope: Option<Arc<dyn ScopeProvider>>,
    /// Only a backstop for events missed while the gateway was away.
    pub ttl: Duration,
    pub clock: Monotonic,
}

impl Default for ViewerCaching {
    fn default() -> Self {
        Self {
            invalidation: None,
            scope: None,
            ttl: VIEWER_TTL,
            clock: monotonic(),
        }
    }
}

/// A short-lived cache in front of an [`AclResolver`]. Resolution walks every indexed channel's
/// overwrites for the member, and a person asks several questions in a row.
///
/// On any doubt the entry is dropped, so a stale *grant* cannot survive an event we saw.
pub struct CachingAclResolver {
    inner: Arc<dyn AclResolver>,
    invalidation: Option<Arc<PermissionCaches>>,
    scope: Option<Arc<dyn ScopeProvider>>,
    cache: PermissionCache<PersonRef, Viewer>,
}

impl CachingAclResolver {
    /// The cache every process uses: dropped by `caches`, and tied to the resolver's own scope.
    pub fn new(inner: DiscordAclResolver, caches: Arc<PermissionCaches>) -> Arc<Self> {
        let caching = ViewerCaching {
            invalidation: Some(caches),
            scope: Some(inner.scope().clone()),
            ..ViewerCaching::default()
        };
        Self::with(Arc::new(inner), caching)
    }

    pub fn with(inner: Arc<dyn AclResolver>, caching: ViewerCaching) -> Arc<Self> {
        let resolver = Arc::new(Self {
            inner,
            invalidation: caching.invalidation,
            scope: caching.scope,
            cache: PermissionCache::new(caching.ttl, caching.clock),
        });
        match &resolver.invalidation {
            Some(caches) => {
                let weak: Weak<Self> = Arc::downgrade(&resolver);
                caches.register(weak);
            }
            None => tracing::warn!(
                hint = "only a TTL bounds staleness; pass invalidation=PermissionCaches()",
                "acl.cache_without_invalidation"
            ),
        }
        resolver
    }

    /// Whether entries may be served: only while revocations can reach us.
    pub fn caching(&self) -> bool {
        self.invalidation
            .as_ref()
            .is_none_or(|caches| caches.live())
    }

    pub fn size(&self) -> usize {
        self.cache.len()
    }
}

#[async_trait]
impl AclResolver for CachingAclResolver {
    async fn resolve_viewer(&self, person: &PersonRef) -> anyhow::Result<Viewer> {
        // Read before resolving, so an entry is tagged with a scope no newer than the one it was
        // computed under: a change landing in between makes it look stale, never fresh.
        let indexed: Option<BTreeSet<i64>> = self.scope.as_ref().map(|scope| scope.current());
        let cached = self
            .caching()
            .then(|| self.cache.get(person, indexed.as_ref()));
        if let Some(viewer) = cached.flatten() {
            return Ok(viewer);
        }
        let generation = self.cache.generation();
        let viewer = self.inner.resolve_viewer(person).await?;
        if self.caching() {
            self.cache
                .put(person.clone(), indexed, viewer.clone(), generation);
        }
        Ok(viewer)
    }
}

impl CacheInvalidator for CachingAclResolver {
    fn invalidate(&self, person: Option<&PersonRef>) {
        match person {
            Some(person) => self.cache.drop_one(person),
            None => self.cache.clear(),
        }
    }
}

// --- binding invalidation to a connection -----------------------------------------------------

/// Makes `client` the event source that keeps `caches` honest. `name` is what the log calls it.
///
/// Every process that answers questions has to call this, because a permission cache only serves
/// entries while its group is attached.
///
/// Membership and role changes move one known person. Channel updates carry permission overwrites, and
/// deleting a role revokes what it granted: both move an unknown set of people, so they invalidate
/// everything. Creation events are absent on purpose: a role nobody holds and a channel nobody is in
/// cannot widen anybody's view.
pub fn attach_permission_listeners(client: &Client, caches: Arc<PermissionCaches>, name: &str) {
    let group = caches.clone();
    client.listen(Arc::new(move |event: &Event| match event {
        Event::MemberJoined(id) | Event::MemberLeft(id) | Event::MemberUpdated(id) => {
            group.member_changed(Some(&person(*id)));
        }
        Event::RoleUpdated | Event::RoleDeleted | Event::ChannelUpdated => {
            group.permissions_changed();
        }
        _ => {}
    }));
    caches.attach(name);
}

// --- event handling ------------------------------------------------------------------------------

/// Translates gateway events into corpus mutations.
pub struct GatewayEventHandler {
    sink: Arc<dyn IngestSink>,
    feed: Arc<dyn LiveFeed>,
    caches: Vec<Arc<dyn CacheInvalidator>>,
    now: Clock,
    asks: OnceLock<Arc<dyn AskAcknowledgements>>,
}

impl GatewayEventHandler {
    pub fn new(sink: Arc<dyn IngestSink>, feed: Arc<dyn LiveFeed>) -> Self {
        Self {
            sink,
            feed,
            caches: Vec::new(),
            now: system_clock(),
            asks: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn with_caches(mut self, caches: Vec<Arc<dyn CacheInvalidator>>) -> Self {
        self.caches = caches;
        self
    }

    #[must_use]
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    /// Routes acknowledging reactions to `asks`. Later than construction, because the ask pipeline is
    /// built from the database and this from the gateway. Without it an ask can never be closed by the
    /// one signal that leaves no message behind.
    pub fn acknowledge_asks_with(&self, asks: Arc<dyn AskAcknowledgements>) {
        if self.asks.set(asks).is_err() {
            tracing::warn!("gateway.asks_already_attached");
        }
    }

    pub fn on_message(&self, raw: &ChatMessage) {
        if raw.author.user.bot {
            return;
        }
        // Out of scope: never buffered, never stored. Indexing is opt-in because the corpus is a
        // permanent record of what people said.
        let message = to_message(raw).filter(|message| self.sink.is_indexed(&message.channel));
        if let Some(message) = message {
            self.feed.publish(message);
        }
    }

    pub async fn on_message_edit(&self, after: &ChatMessage) -> anyhow::Result<()> {
        if after.author.user.bot {
            return Ok(());
        }
        if withholds_personal_fact(after) {
            // Edited into "my email is ...": storing it would store the email, and skipping it would
            // leave the earlier text standing for a message that no longer says it. Retract it; not
            // gated on scope for the same reason deletes aren't.
            return self.on_message_delete(after.id).await;
        }
        match to_message(after) {
            Some(message) if self.sink.is_indexed(&message.channel) => {
                self.sink.handle_edit(&message).await
            }
            _ => Ok(()),
        }
    }

    /// Applied twice for a cached message, which changes nothing: the tombstone is keyed by its id.
    pub async fn on_message_delete(&self, message_id: i64) -> anyhow::Result<()> {
        self.sink.handle_delete(message_id, (self.now)()).await
    }

    pub async fn on_bulk_delete(&self, message_ids: &[i64]) -> anyhow::Result<()> {
        let at = (self.now)();
        let mut failed = Ok(());
        for message_id in message_ids {
            // One that fails must not keep the rest searchable.
            failed = failed.and(self.sink.handle_delete(*message_id, at).await);
        }
        tracing::info!(count = message_ids.len(), "gateway.bulk_delete");
        failed
    }

    /// Hands an acknowledging reaction over. Not gated on indexing scope, and not filtered by who
    /// reacted: the store keeps a reaction only for a message it holds, and only the addressee's
    /// counts.
    pub async fn on_reaction_add(&self, reaction: &Reaction) -> anyhow::Result<()> {
        if let (Some(asks), Some(emoji)) = (self.asks.get(), reaction_emoji(&reaction.emoji)) {
            let who = person(reaction.user_id);
            asks.record_reaction(reaction.message_id, &who, emoji, (self.now)())
                .await?;
        }
        Ok(())
    }

    /// Withdraws an acknowledgement, reopening whatever it closed: somebody has to be able to undo a
    /// mistake made in one keystroke.
    pub async fn on_reaction_remove(&self, reaction: &Reaction) -> anyhow::Result<()> {
        if let (Some(asks), Some(emoji)) = (self.asks.get(), reaction_emoji(&reaction.emoji)) {
            let who = person(reaction.user_id);
            asks.remove_reaction(reaction.message_id, &who, emoji)
                .await?;
        }
        Ok(())
    }

    /// Roles or membership changed: that person's resolved view is stale.
    pub fn on_member_changed(&self, person: Option<&PersonRef>) {
        for cache in &self.caches {
            cache.invalidate(person);
        }
    }

    /// A channel's or role's permissions changed: every view may be stale.
    pub fn on_permissions_changed(&self) {
        self.on_member_changed(None);
    }

    async fn correct(&self, event: &Event) -> anyhow::Result<()> {
        match event {
            // Of any message: one edited after a restart is not in the cache.
            Event::AnyMessageEdited { after, .. } => self.on_message_edit(after).await,
            Event::MessageDeleted(message) => self.on_message_delete(message.id).await,
            Event::AnyMessageDeleted { message_id, .. } => {
                self.on_message_delete(*message_id).await
            }
            Event::BulkDeleted { message_ids, .. } => self.on_bulk_delete(message_ids).await,
            Event::ReactionAdded(reaction) => self.on_reaction_add(reaction).await,
            Event::ReactionRemoved(reaction) => self.on_reaction_remove(reaction).await,
            _ => Ok(()),
        }
    }
}

// --- the ingest connection -------------------------------------------------------------------------

type ConnectionChange = Box<dyn Fn(bool) + Send + Sync>;

/// Feeds a [`GatewayEventHandler`] from a connection opened with
/// [`full_intents`](super::client::full_intents).
///
/// Exactly one replica may run: two containers on one bot token both receive every message, so the
/// corpus silently doubles.
///
/// Edits, deletions and reactions reach the database, so a task of their own applies them, one by one
/// and in the order they happened. One that fails is tried again for a few seconds. What is lost even
/// so, or with the queue when the process stops, the reconciliation at the next start repairs.
pub struct IngestListener {
    handler: Arc<GatewayEventHandler>,
    guild_id: i64,
    connection_changed: ConnectionChange,
    corrections: mpsc::UnboundedSender<Event>,
    worker: JoinHandle<()>,
}

impl IngestListener {
    /// `connection_changed` is told whether the gateway is connected.
    pub fn new(
        handler: Arc<GatewayEventHandler>,
        guild_id: i64,
        connection_changed: impl Fn(bool) + Send + Sync + 'static,
    ) -> Self {
        let (corrections, received) = mpsc::unbounded_channel();
        Self {
            worker: tokio::spawn(apply_corrections(handler.clone(), received)),
            handler,
            guild_id,
            connection_changed: Box::new(connection_changed),
            corrections,
        }
    }
}

/// Long enough for a database that restarts. Meanwhile later corrections wait, which keeps the order.
const CORRECTION_RETRIES: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(15),
];

async fn apply_corrections(
    handler: Arc<GatewayEventHandler>,
    mut received: mpsc::UnboundedReceiver<Event>,
) {
    while let Some(event) = received.recv().await {
        let mut waits = CORRECTION_RETRIES.into_iter();
        while let Err(error) = handler.correct(&event).await {
            let Some(wait) = waits.next() else {
                tracing::error!(?error, "gateway.event_failed");
                break;
            };
            tracing::warn!(?error, ?wait, "gateway.event_retried");
            tokio::time::sleep(wait).await;
        }
    }
}

impl Drop for IngestListener {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Listener for IngestListener {
    fn on_event(&self, event: &Event) {
        match event {
            Event::Ready { user, guilds } => {
                let guild_id = self.guild_id;
                tracing::info!(user, guild_id, guilds, "ingest.gateway_ready");
                (self.connection_changed)(true);
            }
            Event::Resumed => (self.connection_changed)(true),
            // Reported rather than fatal: the connection comes back on its own, and what was missed
            // in between is recovered by reconciliation.
            Event::Disconnected => (self.connection_changed)(false),
            Event::Message(message) => self.handler.on_message(message),
            Event::MemberLeft(id) | Event::MemberUpdated(id) => {
                self.handler.on_member_changed(Some(&person(*id)));
            }
            Event::ChannelUpdated | Event::RoleUpdated => self.handler.on_permissions_changed(),
            Event::AnyMessageEdited { .. }
            | Event::MessageDeleted(_)
            | Event::AnyMessageDeleted { .. }
            | Event::BulkDeleted { .. }
            | Event::ReactionAdded(_)
            | Event::ReactionRemoved(_) => {
                // Fails only once the worker is gone, with the listener itself.
                let _ = self.corrections.send(event.clone());
            }
            _ => {}
        }
    }
}

// --- a connection for permissions alone ------------------------------------------------------------

/// Whether the permission source is currently authoritative.
///
/// The guild stays in the cache after the connection dies, with the permissions of that moment. Reading
/// it then is not failing closed: a role revoked later would be served as still granted.
#[derive(Default)]
pub struct GatewayLiveness(AtomicBool);

impl GatewayLiveness {
    pub fn live(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn mark_live(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn mark_dead(&self, reason: &str) {
        if self.0.swap(false, Ordering::SeqCst) {
            tracing::error!(reason, "mcp.permissions_stale");
        }
    }
}

/// The permission path of a process that only answers "what may this person read".
///
/// The connection, the caches it invalidates and the resolver reading through them are built together
/// because they are only correct together. Nothing here listens to messages, which is what makes a
/// second connection on the same token safe.
pub struct AclGraph {
    pub client: Arc<Client>,
    pub caches: Arc<PermissionCaches>,
    pub resolver: Arc<CachingAclResolver>,
    pub liveness: Arc<GatewayLiveness>,
}

/// `connection` needs [`permission_intents`](super::client::permission_intents).
pub fn build_acl(
    connection: Connection,
    guild_id: i64,
    scope: Arc<dyn ScopeProvider>,
) -> anyhow::Result<AclGraph> {
    let client = Client::new(connection)?;
    let caches = PermissionCaches::new();
    let liveness = Arc::new(GatewayLiveness::default());
    let live = liveness.clone();
    client.listen(Arc::new(move |event: &Event| match event {
        // A session that is resumed never says `Ready`, so without `Resumed` the first blip would mark
        // the permissions stale for ever and every viewer would see nothing.
        Event::Ready { .. } | Event::Resumed => live.mark_live(),
        // The cost of treating a blip as stale is a few refused queries; the cost of not is serving a
        // revoked permission.
        Event::Disconnected => live.mark_dead("disconnected"),
        _ => {}
    }));
    attach_permission_listeners(&client, caches.clone(), "AclClient");

    let (live, held) = (liveness.clone(), client.clone());
    let guild = Arc::new(move || held.guild(guild_id).filter(|_| live.live()));
    let source = GuildSource::plain(guild);
    let resolver = CachingAclResolver::new(DiscordAclResolver::new(source, scope), caches.clone());
    Ok(AclGraph {
        client,
        caches,
        resolver,
        liveness,
    })
}
