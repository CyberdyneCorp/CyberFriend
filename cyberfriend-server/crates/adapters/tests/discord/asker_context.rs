//! The asker's own profile, resolved from the cached guild.
//!
//! The profile is the asker's alone: a guild full of members with distinctive roles must yield a
//! prompt block naming only the asker's.
use std::sync::Arc;

use cyberfriend_adapters::discord::{
    cache::Guild,
    model::{Member, Role, User},
    permissions::Permissions,
    profile::DiscordProfileResolver,
};
use cyberfriend_core::{
    app::asker::render_asker_context,
    domain::{
        audience::Audience,
        identity::{PersonRef, Viewer},
    },
    ports::answers::{AskerProfile, AskerProfileResolver, Question},
};

use crate::support::{GUILD, ch, connected, person};
use crate::wire::{self, DiscordWire};

const ASKER: i64 = 1;
const COLLEAGUE: i64 = 2;
/// As many of the highest roles as a profile names.
const MAX_ROLES: i64 = 20;

fn member(id: i64, name: &str, global: Option<&str>, nick: Option<&str>, roles: &[i64]) -> Member {
    let global_name = global.map(str::to_owned);
    Member {
        user: User {
            id,
            name: name.to_owned(),
            global_name,
            ..User::default()
        },
        nick: nick.map(str::to_owned),
        roles: roles.iter().copied().collect(),
        ..Member::default()
    }
}

/// Roles are given lowest first, after the guild's own @everyone.
fn guild_of(roles: &[(i64, &str)], members: Vec<Member>) -> Guild {
    let all = [(GUILD, "@everyone")]
        .into_iter()
        .chain(roles.iter().copied());
    let role = |(position, (id, name)): (i64, (i64, &str))| {
        let role = Role {
            id,
            name: name.to_owned(),
            permissions: Permissions::NONE,
            position,
        };
        (id, role)
    };
    Guild {
        id: GUILD,
        members_complete: true,
        roles: (0..).zip(all).map(role).collect(),
        members: members
            .into_iter()
            .map(|member| (member.user.id, member))
            .collect(),
        ..Guild::default()
    }
}

fn guild() -> Guild {
    let roles = [
        (11, "infra"),
        (12, "oncall"),
        (13, "leadership-secret"),
        (14, "payroll-admin"),
    ];
    let ana = member(
        ASKER,
        "ana",
        Some("Ana Souza"),
        Some("ana-infra"),
        &[11, 12],
    );
    let joao = member(
        COLLEAGUE,
        "joao",
        Some("João"),
        Some("joão-lead"),
        &[13, 14],
    );
    guild_of(&roles, vec![ana, joao])
}

fn over(guild: Option<Guild>) -> DiscordProfileResolver {
    let guild = guild.map(Arc::new);
    DiscordProfileResolver::new(Arc::new(move || guild.clone()))
}

fn only_the_name(name: &str) -> AskerProfile {
    AskerProfile {
        person: person(ASKER),
        display_name: name.to_owned(),
        nickname: None,
        role_names: Vec::new(),
    }
}

#[tokio::test]
async fn resolves_the_askers_display_name_nickname_and_role_names() {
    let profile = over(Some(guild()))
        .resolve_profile(&person(ASKER))
        .await
        .unwrap();
    let expected = AskerProfile {
        nickname: Some("ana-infra".to_owned()),
        role_names: vec!["oncall".to_owned(), "infra".to_owned()],
        ..only_the_name("Ana Souza")
    };
    assert_eq!(profile, expected);
}

/// Over a connection, through the provider the bot gives every resolver.
#[tokio::test]
async fn resolver_satisfies_the_port_through_the_live_guild_the_bot_builds() {
    let ana = wire::member(ASKER, "ana", &[]);
    let guild = wire::guild(GUILD, wire::READ, &[], &[], &[ana]);
    let discord = DiscordWire::start(&[guild]).await;
    let client = connected(&discord).await;
    let provider = Arc::new(move || client.guild(GUILD));
    let resolver: Arc<dyn AskerProfileResolver> = Arc::new(DiscordProfileResolver::new(provider));
    let profile = resolver.resolve_profile(&person(ASKER)).await.unwrap();
    assert_eq!(profile.person, person(ASKER));
    assert_eq!(
        profile.role_names, [""; 0],
        "@everyone says nothing about anybody"
    );
}

#[tokio::test]
async fn display_name_falls_back_to_account_name() {
    let guild = guild_of(&[], vec![member(ASKER, "ana", None, None, &[])]);
    let profile = over(Some(guild)).resolve_profile(&person(ASKER)).await;
    assert_eq!(profile, Some(only_the_name("ana")));
}

#[tokio::test]
async fn role_list_is_bounded() {
    let names: Vec<_> = (0..MAX_ROLES + 10)
        .map(|i| (100 + i, format!("r{i}")))
        .collect();
    let roles: Vec<_> = names
        .iter()
        .map(|(id, name)| (*id, name.as_str()))
        .collect();
    let ids: Vec<_> = names.iter().map(|(id, _)| *id).collect();
    let guild = guild_of(&roles, vec![member(ASKER, "ana", None, None, &ids)]);
    let profile = over(Some(guild))
        .resolve_profile(&person(ASKER))
        .await
        .unwrap();
    assert_eq!(profile.role_names.len(), 20);
    assert_eq!(profile.role_names[0], "r29", "the highest are kept");
}

#[tokio::test]
async fn unresolvable_profile_is_none() {
    let cases = [
        ("a cold cache", None, person(ASKER)),
        (
            "not a member",
            Some(guild_of(&[], Vec::new())),
            person(ASKER),
        ),
        (
            "another platform",
            Some(guild()),
            PersonRef::new("slack", ASKER),
        ),
    ];
    for (name, guild, person) in cases {
        assert_eq!(over(guild).resolve_profile(&person).await, None, "{name}");
    }
}

#[tokio::test]
async fn prompt_block_carries_role_information_for_the_asker_and_nobody_else() {
    let asker_profile = over(Some(guild())).resolve_profile(&person(ASKER)).await;
    let viewer = Viewer {
        person: person(ASKER),
        visible_channels: [ch(100)].into(),
    };
    let question = Question {
        asker_profile,
        ..Question::new(
            "what did I say about the migration",
            viewer,
            Audience::empty(),
        )
    };
    let block = render_asker_context(&question);
    assert!(block.contains("infra"));
    for leaked in ["João", "joão-lead", "leadership-secret", "payroll-admin"] {
        assert!(!block.contains(leaked), "{leaked} is in {block}");
    }
}

/// A cache that hands back the wrong member is not trusted.
#[tokio::test]
async fn resolver_returns_only_the_person_asked_about() {
    let mut confused = guild();
    let colleague = confused.members[&COLLEAGUE].clone();
    confused.members.insert(ASKER, colleague);
    assert_eq!(
        over(Some(confused)).resolve_profile(&person(ASKER)).await,
        None
    );
}
