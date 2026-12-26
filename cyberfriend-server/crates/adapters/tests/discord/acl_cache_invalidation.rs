//! A revocation lands on the next query, in both processes that answer one.
//!
//! These tests do not check that a cache eventually expires. They revoke access, let Discord report
//! it, and query again with the clock untouched. Before that, the same change arrives in a way that
//! Discord does not report as a change, and the stale answer shows that a cache really was serving.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use async_trait::async_trait;
use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource, PermissionCaches},
    client::{Client, Connection, permission_intents},
    gateway::{
        AclGraph, CachingAclResolver, GatewayEventHandler, GatewayLiveness, IngestListener,
        attach_permission_listeners, build_acl,
    },
};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService},
        limits::RateLimiter,
    },
    domain::{audience::Audience, identity::Channels},
    ports::{
        acl::{AclResolver as _, AudienceResolver as _},
        answers::{Answer, AnswerService, Question},
    },
    testing::Shared,
};
use serde_json::{Value, json};

use crate::{
    gateway::{FakeFeed, FakeSink, RecordingCache},
    support::{GUILD, Held, attached, ch, guild, member, offline, only_for, person, public, scope},
    wire,
};

const GENERAL: i64 = 100;
const INFRA: i64 = 200;
const INFRA_ROLE: i64 = 11;

/// The guild as Discord sends it. `members` are given as whether each has the infra role.
fn payload(members: &[(i64, bool)]) -> Value {
    let open = |role| wire::role_overwrite(role, wire::READ, 0);
    let channels = [
        wire::text_channel(GENERAL, "general", &[open(GUILD)]),
        wire::text_channel(INFRA, "infra", &[open(INFRA_ROLE)]),
    ];
    let members: Vec<_> = members
        .iter()
        .map(|(id, infra)| a_member(*id, *infra))
        .collect();
    wire::guild(
        GUILD,
        0,
        &[wire::role(INFRA_ROLE, "infra", 0, 1)],
        &channels,
        &members,
    )
}

fn a_member(id: i64, infra: bool) -> Value {
    let roles: &[i64] = if infra { &[INFRA_ROLE] } else { &[] };
    wire::member(id, "somebody", roles)
}

fn in_guild(mut data: Value) -> Value {
    data["guild_id"] = json!(GUILD.to_string());
    data
}

/// Members as an answer to our own request for them, which is no news of a change.
fn quietly(client: &Arc<Client>, id: i64, infra: bool) {
    let chunk = json!({"members": [a_member(id, infra)], "chunk_index": 0, "chunk_count": 1});
    client.dispatch("GUILD_MEMBERS_CHUNK", in_guild(chunk));
}

// --- the process that only answers what somebody may read ------------------------------------

fn permission_process() -> AclGraph {
    let connection = Connection {
        rest_url: "http://127.0.0.1:9".to_owned(),
        ..Connection::new(wire::TOKEN, permission_intents())
    };
    let graph = build_acl(connection, GUILD, scope(&[GENERAL, INFRA])).unwrap();
    // The guild is refused until the gateway is connected.
    graph.liveness.mark_live();
    graph
}

async fn visible_to(graph: &AclGraph, user_id: i64) -> Channels {
    graph
        .resolver
        .resolve_viewer(&person(user_id))
        .await
        .unwrap()
        .visible_channels
}

#[tokio::test]
async fn mcp_revocation_lands_on_the_next_query() {
    let graph = permission_process();
    graph.client.dispatch("GUILD_CREATE", payload(&[(1, true)]));
    assert!(
        graph.caches.live(),
        "the connection must be an invalidation source"
    );
    assert!(visible_to(&graph, 1).await.contains(&ch(INFRA)));

    quietly(&graph.client, 1, false);
    let stale = visible_to(&graph, 1).await;
    assert!(
        stale.contains(&ch(INFRA)),
        "expected a cache to be under test"
    );

    graph
        .client
        .dispatch("GUILD_MEMBER_UPDATE", in_guild(a_member(1, false)));
    assert_eq!(visible_to(&graph, 1).await, [ch(GENERAL)].into());
}

/// A channel edit moves an unknown set of people, so everything goes.
#[tokio::test]
async fn mcp_overwrite_change_lands_on_the_next_query() {
    let graph = permission_process();
    graph.client.dispatch("GUILD_CREATE", payload(&[(1, true)]));
    assert!(visible_to(&graph, 1).await.contains(&ch(INFRA)));

    let overwrites = [
        wire::role_overwrite(INFRA_ROLE, wire::READ, 0),
        wire::member_overwrite(1, 0, wire::READ),
    ];
    let edited = in_guild(wire::text_channel(INFRA, "infra", &overwrites));
    graph.client.dispatch("CHANNEL_UPDATE", edited);
    assert!(!visible_to(&graph, 1).await.contains(&ch(INFRA)));
}

// --- the process that answers in channels ---------------------------------------------------------

/// Captures the audience each question was bounded by.
#[derive(Default)]
struct RecordingAnswers(Shared<Vec<Audience>>);

#[async_trait]
impl AnswerService for RecordingAnswers {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.0.lock().push(question.audience.clone());
        Ok(Answer::new("ok"))
    }
}

struct AnsweringProcess {
    client: Arc<Client>,
    caches: Arc<PermissionCaches>,
    asks: AskService,
    answers: Arc<RecordingAnswers>,
}

/// The connection, the resolvers over its guild, and the questions they bound.
fn answering_process(members: &[(i64, bool)]) -> AnsweringProcess {
    let (client, caches) = (offline(), PermissionCaches::new());
    client.dispatch("GUILD_CREATE", payload(members));
    attach_permission_listeners(&client, caches.clone(), "CyberFriendClient");
    let held = client.clone();
    let source = GuildSource::live(Arc::new(move || held.guild(GUILD)), caches.clone());
    let indexed = scope(&[GENERAL, INFRA]);
    let viewers = DiscordAclResolver::new(source.clone(), indexed.clone());
    let answers = Arc::new(RecordingAnswers::default());
    let asks = AskService::new(
        CachingAclResolver::new(viewers, caches.clone()),
        DiscordAudienceResolver::new(source, indexed),
        answers.clone(),
        Arc::new(RateLimiter::new(100, std::time::Duration::from_secs(60))),
    );
    AnsweringProcess {
        client,
        caches,
        asks,
        answers,
    }
}

impl AnsweringProcess {
    /// Asks publicly in #general; what the answer was allowed to draw on.
    async fn audience_in_general(&self) -> Channels {
        let request = AskRequest {
            asker: person(1),
            text: "what happened?".to_owned(),
            destination: Some(ch(GENERAL)),
            location_id: GENERAL,
        };
        self.asks
            .ask(&request, AskOptions::default())
            .await
            .unwrap();
        self.answers.0.lock().pop().unwrap().readable_channels
    }
}

/// A public answer may only cite channels *every* reader of the destination can read, so someone
/// joining who cannot read #infra has to drop #infra out of #general's audience at once.
#[tokio::test]
async fn bot_added_member_narrows_the_audience_on_the_next_query() {
    let bot = answering_process(&[(1, true), (2, true)]);
    assert!(
        bot.caches.live(),
        "the client must be an invalidation source"
    );
    assert!(bot.audience_in_general().await.contains(&ch(INFRA)));

    quietly(&bot.client, 3, false);
    let stale = bot.audience_in_general().await;
    assert!(
        stale.contains(&ch(INFRA)),
        "expected a cache to be under test"
    );

    bot.client
        .dispatch("GUILD_MEMBER_ADD", in_guild(a_member(4, false)));
    assert_eq!(bot.audience_in_general().await, [ch(GENERAL)].into());
}

#[tokio::test]
async fn bot_role_change_lands_on_the_next_query() {
    let bot = answering_process(&[(1, true), (2, true)]);
    assert!(bot.audience_in_general().await.contains(&ch(INFRA)));
    bot.client
        .dispatch("GUILD_MEMBER_UPDATE", in_guild(a_member(2, false)));
    assert_eq!(bot.audience_in_general().await, [ch(GENERAL)].into());
}

// --- a cache cannot outlive its invalidation source ----------------------------------------------

fn held() -> Held {
    let channels = vec![public(GENERAL), only_for(INFRA, &["infra"])];
    Held::new(guild(vec![member(1, &["infra"])], channels))
}

async fn permits_infra(resolver: &DiscordAudienceResolver) -> bool {
    resolver
        .resolve_for_channel(&ch(GENERAL))
        .await
        .unwrap()
        .permits(&ch(INFRA))
}

#[tokio::test]
async fn without_an_invalidation_source_the_audience_cache_is_off() {
    let guild = held();
    let source = GuildSource::plain(guild.provider());
    let resolver = DiscordAudienceResolver::new(source, scope(&[GENERAL, INFRA]));

    assert!(!resolver.caching());
    assert!(permits_infra(&resolver).await);
    guild.put(member(3, &[]));
    assert!(!permits_infra(&resolver).await);
    assert_eq!(resolver.size(), 0);
}

/// A cache built, and nothing ever invalidating it, degrades to passing through rather than to a
/// stale grant.
#[tokio::test]
async fn a_group_nobody_attached_disables_the_caches_it_holds() {
    let (guild, caches) = (held(), PermissionCaches::new());
    let source = GuildSource::live(guild.provider(), caches.clone());
    let resolver = DiscordAudienceResolver::new(source, scope(&[GENERAL, INFRA]));

    assert!(!caches.live() && !resolver.caching());
    assert!(permits_infra(&resolver).await);
    guild.put(member(3, &[]));
    assert!(!permits_infra(&resolver).await);
}

#[tokio::test]
async fn an_unattached_group_also_disables_the_viewer_cache() {
    let (guild, caches) = (held(), PermissionCaches::new());
    let source = GuildSource::plain(guild.provider());
    let viewers = DiscordAclResolver::new(source, scope(&[GENERAL, INFRA]));
    let resolver = CachingAclResolver::new(viewers, caches);
    let sees_infra = async || {
        let viewer = resolver.resolve_viewer(&person(1)).await.unwrap();
        viewer.visible_channels.contains(&ch(INFRA))
    };

    assert!(!resolver.caching());
    assert!(sees_infra().await);
    guild.put(member(1, &[]));
    assert!(!sees_infra().await);
}

#[tokio::test]
async fn the_audience_resolver_can_be_registered_as_an_invalidator() {
    let caches = attached();
    let source = GuildSource::live(held().provider(), caches);
    let resolver = DiscordAudienceResolver::new(source, scope(&[GENERAL, INFRA]));
    let handler = GatewayEventHandler::new(Arc::<FakeSink>::default(), Arc::<FakeFeed>::default())
        .with_caches(vec![resolver.clone()]);

    permits_infra(&resolver).await;
    assert_eq!(resolver.size(), 1);
    handler.on_member_changed(Some(&person(1)));
    assert_eq!(resolver.size(), 0);

    permits_infra(&resolver).await;
    handler.on_permissions_changed();
    assert_eq!(resolver.size(), 0);
}

/// A permission that changes while an answer to the old state is being computed must not be hidden
/// by it afterwards.
#[tokio::test]
async fn a_result_computed_before_a_revocation_is_not_cached_after_it() {
    let (guild, caches) = (held(), attached());
    let (provider, revoking) = (guild.provider(), caches.clone());
    // The change arrives just after the guild has been read.
    let source = GuildSource::live(
        Arc::new(move || {
            let before = provider();
            revoking.permissions_changed();
            before
        }),
        caches,
    );
    let resolver = DiscordAudienceResolver::new(source, scope(&[GENERAL, INFRA]));
    assert!(permits_infra(&resolver).await);
    assert_eq!(resolver.size(), 0);
}

// --- which events reach the caches -----------------------------------------------------------------

#[tokio::test]
async fn every_permission_event_reaches_the_registered_caches() {
    let (client, caches) = (offline(), PermissionCaches::new());
    client.dispatch("GUILD_CREATE", payload(&[(2, false), (3, false)]));
    let cache = Arc::new(RecordingCache::default());
    let registered: Arc<RecordingCache> = cache.clone();
    caches.register(Arc::downgrade(&registered) as _);
    attach_permission_listeners(&client, caches, "a test");

    let general = in_guild(wire::text_channel(GENERAL, "general", &[]));
    let infra = wire::role(INFRA_ROLE, "infra", 0, 1);
    for (kind, data) in [
        ("GUILD_MEMBER_ADD", a_member(1, false)),
        (
            "GUILD_MEMBER_REMOVE",
            json!({"user": wire::user(2, "gone")}),
        ),
        ("GUILD_MEMBER_UPDATE", a_member(3, true)),
        ("GUILD_ROLE_UPDATE", json!({"role": infra})),
        (
            "GUILD_ROLE_DELETE",
            json!({"role_id": INFRA_ROLE.to_string()}),
        ),
        ("CHANNEL_UPDATE", general),
    ] {
        client.dispatch(kind, in_guild(data));
    }

    let person = |id| Some(person(id));
    assert_eq!(
        cache.0.get(),
        [person(1), person(2), person(3), None, None, None]
    );
}

/// The ingesting process routes member events itself. Trading a stale cache for a lost gateway event
/// is not a fix.
#[tokio::test]
async fn binding_keeps_the_handler_the_client_already_defined() {
    let (client, caches) = (offline(), PermissionCaches::new());
    client.dispatch("GUILD_CREATE", payload(&[(4, false)]));
    let (seen, cache) = (
        Arc::new(RecordingCache::default()),
        Arc::new(RecordingCache::default()),
    );
    caches.register(Arc::downgrade(&cache) as _);
    let handler = GatewayEventHandler::new(Arc::<FakeSink>::default(), Arc::<FakeFeed>::default())
        .with_caches(vec![seen.clone()]);
    client.listen(Arc::new(IngestListener::new(
        Arc::new(handler),
        GUILD,
        |_| {},
    )));
    attach_permission_listeners(&client, caches, "a test");

    client.dispatch("GUILD_MEMBER_UPDATE", in_guild(a_member(4, true)));

    assert_eq!(seen.0.get(), [Some(person(4))]);
    assert_eq!(cache.0.get(), [Some(person(4))]);
}

// --- the gateway coming back ----------------------------------------------------------------------

/// A session that is resumed never says `Ready`. Without `Resumed` the first blip was permanent: the
/// server refused its guild for ever, and answered nothing for everybody while looking connected.
#[tokio::test]
async fn a_resumed_session_makes_the_permissions_authoritative_again() {
    let graph = permission_process();
    graph.client.dispatch("GUILD_CREATE", payload(&[(1, true)]));
    assert!(!visible_to(&graph, 1).await.is_empty());

    graph.liveness.mark_dead("disconnected");
    graph.caches.permissions_changed();
    assert!(
        visible_to(&graph, 1).await.is_empty(),
        "a dead gateway must not serve its cache"
    );

    graph.client.dispatch("RESUMED", json!({}));
    graph.caches.permissions_changed();
    assert!(graph.liveness.live());
    assert!(!visible_to(&graph, 1).await.is_empty());
}

/// Before the gateway connects there is nothing authoritative to read.
#[test]
fn the_liveness_flag_starts_dead() {
    assert!(!GatewayLiveness::default().live());
}

fn sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// [`CachingAclResolver::new`] cannot be called without one. [`CachingAclResolver::with`] can, for the
/// tests of the time to live, so nothing we ship may call it.
#[test]
fn no_module_builds_a_viewer_cache_without_an_invalidation_source() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        sources(&entry.unwrap().path().join("src"), &mut found);
    }
    assert!(
        found
            .iter()
            .any(|path| path.ends_with("discord/gateway.rs"))
    );
    let calls = |path: &&PathBuf| {
        let source = fs::read_to_string(path).unwrap();
        source.contains("CachingAclResolver::with(")
    };
    let offenders: Vec<_> = found.iter().filter(calls).collect();
    assert!(
        offenders.is_empty(),
        "nothing would invalidate the cache of {offenders:?}"
    );
}
