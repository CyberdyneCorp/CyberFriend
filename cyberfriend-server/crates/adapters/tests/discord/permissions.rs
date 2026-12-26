//! Permissions against discord.py's own answers. See `parity/export_discord_fixtures.py`.
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::discord::{
    cache::Guild,
    model::{Channel, Member, Overwrite, OverwriteKind, Role, User},
    permissions::{Permissions, permissions_for},
};
use serde::Deserialize;

use crate::support::{GUILD, at, closed};

const OWNER: i64 = 900;
const SELF: i64 = 901;

#[derive(Debug, Deserialize)]
struct Case {
    /// Each with its permissions.
    roles: Vec<(i64, u64)>,
    overwrites: Vec<(i64, u8, u64, u64)>,
    member: i64,
    /// Roles the member has, of which the guild may know nothing.
    held: Vec<i64>,
    timed_out: Option<String>,
    permissions: u64,
}

impl Case {
    fn guild(&self) -> Guild {
        let role = |(id, permissions): &(i64, u64)| {
            let permissions = Permissions(*permissions);
            (
                *id,
                Role {
                    id: *id,
                    name: id.to_string(),
                    permissions,
                    position: 0,
                },
            )
        };
        Guild {
            id: GUILD,
            owner_id: Some(OWNER),
            roles: self.roles.iter().map(role).collect(),
            ..Guild::default()
        }
    }

    fn channel(&self) -> Channel {
        let overwrite = |(id, kind, allow, deny): &(i64, u8, u64, u64)| Overwrite {
            id: *id,
            kind: if *kind == 0 {
                OverwriteKind::Role
            } else {
                OverwriteKind::Member
            },
            allow: Permissions(*allow),
            deny: Permissions(*deny),
        };
        Channel {
            overwrites: self.overwrites.iter().map(overwrite).collect(),
            ..closed(100)
        }
    }

    fn member(&self, now: DateTime<Utc>) -> Member {
        let until = |when: &String| match when.as_str() {
            "past" => now - TimeDelta::days(1),
            _ => now + TimeDelta::days(1),
        };
        Member {
            user: User {
                id: self.member,
                ..User::default()
            },
            roles: self.held.iter().copied().collect(),
            timed_out_until: self.timed_out.as_ref().map(until),
            ..Member::default()
        }
    }
}

#[test]
fn permissions_are_what_discord_py_computes() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../fixtures/discord_permissions.json")).unwrap();
    assert_eq!(cases.len(), 3000);
    let now = at(12, 0);
    let mut readable = 0;
    for case in &cases {
        let (guild, channel) = (case.guild(), case.channel());
        let held = permissions_for(&guild, &channel, &case.member(now), Some(SELF), now);
        assert_eq!(held.0, case.permissions, "{case:?}");
        readable += usize::from(held.can_read());
    }
    // Neither answer is rare, or the comparison would say little.
    assert!((500..2500).contains(&readable), "{readable}");
}

/// The order of the overwrites as Discord sends them changes nothing.
#[test]
fn the_order_of_overwrites_does_not_matter() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../fixtures/discord_permissions.json")).unwrap();
    for case in cases.iter().take(1000) {
        let (guild, mut channel) = (case.guild(), case.channel());
        channel.overwrites.reverse();
        let member = case.member(at(12, 0));
        let held = permissions_for(&guild, &channel, &member, Some(SELF), at(12, 0));
        assert_eq!(held.0, case.permissions, "{case:?}");
    }
}
