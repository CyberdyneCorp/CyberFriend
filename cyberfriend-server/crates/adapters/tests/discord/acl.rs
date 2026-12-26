//! Permission resolution: one person's access, and an audience's collective access.
//!
//! The two questions look alike, and answering the audience question with the viewer
//! implementation is the defect this suite exists to catch.
use std::sync::Arc;

use chrono::TimeDelta;
use cyberfriend_adapters::discord::{
    acl::{DiscordAclResolver, DiscordAudienceResolver, GuildSource},
    cache::Guild,
    model::{Member, OverwriteKind, Role},
    permissions::Permissions,
};
use cyberfriend_core::{
    domain::{
        audience::Audience,
        identity::{Channels, PersonRef},
    },
    ports::acl::{AclResolver as _, AudienceResolver as _},
};

use crate::{
    support::{
        GUILD, Held, at, bot, ch, closed, guild, member, only_for, open_to, overwritten, person,
        public, role, scope,
    },
    wire,
};

const GENERAL: i64 = 100;
const INFRA: i64 = 200;
const LEADERSHIP: i64 = 300;
const INDEXED: [i64; 3] = [GENERAL, INFRA, LEADERSHIP];

/// Everyone reads #general. Infra reads #infra. Only leads read #leadership.
fn the_guild() -> Guild {
    let members = vec![
        member(1, &["lead", "infra"]),
        member(2, &["infra"]),
        member(3, &[]),
        bot(99, &["lead"]),
    ];
    let channels = vec![
        public(GENERAL),
        only_for(INFRA, &["infra", "lead"]),
        only_for(LEADERSHIP, &["lead"]),
    ];
    guild(members, channels)
}

fn channels(channel_ids: &[i64]) -> Channels {
    channel_ids.iter().map(|id| ch(*id)).collect()
}

async fn visible_to(user_id: i64, guild: Guild, indexed: &[i64]) -> Channels {
    let source = GuildSource::plain(Held::new(guild).provider());
    let resolver = DiscordAclResolver::new(source, scope(indexed));
    resolver
        .resolve_viewer(&person(user_id))
        .await
        .unwrap()
        .visible_channels
}

fn audiences(guild: Guild, indexed: &[i64]) -> Arc<DiscordAudienceResolver> {
    let source = GuildSource::plain(Held::new(guild).provider());
    DiscordAudienceResolver::new(source, scope(indexed))
}

async fn audience_of(channel_id: i64, guild: Guild, indexed: &[i64]) -> Audience {
    audiences(guild, indexed)
        .resolve_for_channel(&ch(channel_id))
        .await
        .unwrap()
}

// --- viewer visibility ---------------------------------------------------------

#[tokio::test]
async fn viewer_sees_only_permitted_channels() {
    assert_eq!(
        visible_to(2, the_guild(), &INDEXED).await,
        channels(&[GENERAL, INFRA])
    );
}

/// Fail closed: an unresolvable person gets an empty set, not a default.
#[tokio::test]
async fn non_member_sees_nothing() {
    assert_eq!(visible_to(404, the_guild(), &INDEXED).await, channels(&[]));
}

/// The easiest case to get wrong: visible, but cannot read back.
#[tokio::test]
async fn view_without_history_is_denied() {
    let (view, poster) = (Permissions::VIEW_CHANNEL, role("poster"));
    let infra = overwritten(
        closed(INFRA),
        OverwriteKind::Role,
        poster,
        view,
        Permissions::NONE,
    );
    let guild = guild(vec![member(1, &["poster"])], vec![infra]);
    assert_eq!(visible_to(1, guild, &[INFRA]).await, channels(&[]));
}

#[tokio::test]
async fn unindexed_channels_are_never_visible() {
    assert_eq!(
        visible_to(1, the_guild(), &[GENERAL]).await,
        channels(&[GENERAL])
    );
}

// --- audience containment ----------------------------------------------------------

/// #general is read by everyone, so only #general is safe to cite there.
#[tokio::test]
async fn public_channel_audience_excludes_restricted_sources() {
    let audience = audience_of(GENERAL, the_guild(), &INDEXED).await;
    assert_eq!(audience.readable_channels, channels(&[GENERAL]));
    assert!(!audience.permits(&ch(LEADERSHIP)));
}

/// Everyone who reads #leadership also reads #infra and #general.
#[tokio::test]
async fn restricted_channel_audience_may_cite_what_all_of_them_read() {
    let audience = audience_of(LEADERSHIP, the_guild(), &INDEXED).await;
    assert_eq!(audience.readable_channels, channels(&INDEXED));
}

/// The distinction this whole module exists for. Member 1 can read everything. Asking in #general must
/// not widen what may be cited there: the audience is the room, not the asker.
#[tokio::test]
async fn audience_is_not_the_askers_visibility() {
    let viewer = visible_to(1, the_guild(), &INDEXED).await;
    let audience = audience_of(GENERAL, the_guild(), &INDEXED)
        .await
        .readable_channels;

    assert!(viewer.contains(&ch(LEADERSHIP)));
    assert!(!audience.contains(&ch(LEADERSHIP)));
    assert!(audience.is_subset(&viewer) && audience.len() < viewer.len());
}

/// Every *role* that reads #general also reads #infra, but member 7 is denied #infra individually
/// while still reading #general. Only member-level evaluation sees that containment fails.
#[tokio::test]
async fn member_overwrite_breaks_role_subset_reasoning() {
    let (staff, none) = (only_for(INFRA, &["staff"]), Permissions::NONE);
    let infra = overwritten(staff, OverwriteKind::Member, 7, none, Permissions::ALL);
    let guild = guild(
        vec![member(6, &["staff"]), member(7, &["staff"])],
        vec![only_for(GENERAL, &["staff"]), infra],
    );
    let audience = audience_of(GENERAL, guild, &[GENERAL, INFRA]).await;
    assert!(audience.permits(&ch(GENERAL)));
    assert!(!audience.permits(&ch(INFRA)));
}

/// The mirror case: an individually-granted member still counts as a receiver.
#[tokio::test]
async fn member_allow_overwrite_is_honoured() {
    let infra = open_to(closed(INFRA), OverwriteKind::Member, 8);
    let guild = guild(
        vec![member(8, &[]), member(9, &[])],
        vec![public(GENERAL), infra],
    );
    let audience = audience_of(INFRA, guild, &[GENERAL, INFRA]).await;
    assert_eq!(audience.members, [person(8)].into());
    assert!(audience.permits(&ch(INFRA)));
}

#[tokio::test]
async fn bots_are_not_part_of_an_audience() {
    let audience = audience_of(LEADERSHIP, the_guild(), &INDEXED).await;
    assert!(!audience.members.contains(&person(99)));
}

/// Containment over an empty audience is vacuously true: every source would look permitted. Missing
/// the members intent must therefore produce an empty audience, not a permissive one.
#[tokio::test]
async fn empty_member_cache_fails_closed() {
    let resolver = audiences(guild(Vec::new(), vec![public(GENERAL)]), &[GENERAL]);
    assert!(!resolver.members_available());
    let audience = resolver.resolve_for_channel(&ch(GENERAL)).await.unwrap();
    assert_eq!(audience.readable_channels, channels(&[]));
}

#[tokio::test]
async fn unknown_destination_yields_empty_audience() {
    let audience = audience_of(999, the_guild(), &INDEXED).await;
    assert_eq!(audience.readable_channels, channels(&[]));
}

#[tokio::test]
async fn private_audience_matches_that_persons_visibility() {
    let audience = audiences(the_guild(), &INDEXED)
        .resolve_private(&person(2))
        .await
        .unwrap();
    assert_eq!(
        audience.readable_channels,
        visible_to(2, the_guild(), &INDEXED).await
    );
    assert!(audience.is_private());
}

// --- what the Python suite leaves to discord.py -----------------------------------------

/// With some members still to come, one of them could be a reader who may not see a source.
#[tokio::test]
async fn an_audience_with_missing_members_fails_closed() {
    let guild = Guild {
        members_complete: false,
        ..the_guild()
    };
    let resolver = audiences(guild, &INDEXED);
    assert!(!resolver.members_available());
    let audience = resolver.resolve_for_channel(&ch(GENERAL)).await.unwrap();
    assert_eq!(audience, Audience::empty());
}

#[tokio::test]
async fn before_the_guild_arrives_nobody_sees_anything() {
    let source = GuildSource::plain(Arc::new(|| None));
    let viewers = DiscordAclResolver::new(source.clone(), scope(&INDEXED));
    let viewer = viewers.resolve_viewer(&person(1)).await.unwrap();
    assert_eq!(viewer.visible_channels, channels(&[]));

    let audiences = DiscordAudienceResolver::new(source, scope(&INDEXED));
    let audience = audiences.resolve_for_channel(&ch(GENERAL)).await.unwrap();
    assert_eq!(audience, Audience::empty());
}

/// The same number on another platform is somebody else.
#[tokio::test]
async fn a_person_or_channel_of_another_platform_resolves_to_nothing() {
    let source = GuildSource::plain(Held::new(the_guild()).provider());
    let stranger = PersonRef::new("slack", 1);
    let viewers = DiscordAclResolver::new(source.clone(), scope(&INDEXED));
    let viewer = viewers.resolve_viewer(&stranger).await.unwrap();
    assert_eq!(viewer.visible_channels, channels(&[]));

    let audiences = DiscordAudienceResolver::new(source, scope(&INDEXED));
    let elsewhere = cyberfriend_core::domain::identity::ChannelRef::new("slack", GENERAL);
    assert_eq!(
        audiences.resolve_for_channel(&elsewhere).await.unwrap(),
        Audience::empty()
    );
}

#[tokio::test]
async fn an_administrator_and_the_owner_read_everything() {
    let mut guild = the_guild();
    guild.members.insert(
        4,
        Member {
            roles: [77].into(),
            ..member(4, &[])
        },
    );
    guild
        .members
        .insert(wire::OWNER_ID, member(wire::OWNER_ID, &[]));
    let permissions = Permissions::ADMINISTRATOR;
    guild.roles.insert(
        77,
        Role {
            id: 77,
            name: "admin".to_owned(),
            permissions,
            position: 9,
        },
    );
    for user_id in [4, wire::OWNER_ID] {
        assert_eq!(
            visible_to(user_id, guild.clone(), &INDEXED).await,
            channels(&INDEXED)
        );
    }
}

/// Somebody timed out goes on reading, as in Discord's own client.
#[tokio::test]
async fn a_timed_out_member_still_reads_what_they_could() {
    let mut guild = the_guild();
    let timed_out = Member {
        timed_out_until: Some(at(12, 0)),
        ..member(2, &["infra"])
    };
    guild.members.insert(2, timed_out);
    let source = GuildSource::plain(Held::new(guild).provider());
    let resolver = DiscordAclResolver::new(source, scope(&INDEXED));
    for now in [at(12, 0) - TimeDelta::hours(1), at(13, 0)] {
        let resolver = resolver.clone().with_clock(Arc::new(move || now));
        let viewer = resolver.resolve_viewer(&person(2)).await.unwrap();
        assert_eq!(
            viewer.visible_channels,
            channels(&[GENERAL, INFRA]),
            "{now}"
        );
    }
}

#[tokio::test]
async fn a_guild_without_its_everyone_role_grants_nothing() {
    let mut guild = the_guild();
    guild.roles.remove(&GUILD);
    assert_eq!(visible_to(1, guild, &INDEXED).await, channels(&[]));
}
