//! What a member may do in a channel, computed as discord.py 2.7 computes it.
//!
//! Discord does not send permissions, only the roles and overwrites they follow from, in a
//! documented order: the everyone role, the member's roles, then the channel's overwrites for
//! everyone, for the roles together, and for the member. `tests/fixtures/discord_permissions.json`
//! holds several thousand random cases with discord.py's own answers.
//!
//! A category does not enter into it. Discord copies its overwrites to a channel that is in sync.
use std::ops::{BitOr, BitOrAssign};

use chrono::{DateTime, Utc};

use super::{
    cache::Guild,
    model::{Channel, Member, Overwrite, OverwriteKind},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions(pub u64);

impl Permissions {
    pub const NONE: Self = Self(0);
    pub const ADMINISTRATOR: Self = Self(1 << 3);
    pub const VIEW_CHANNEL: Self = Self(1 << 10);
    pub const SEND_MESSAGES: Self = Self(1 << 11);
    pub const READ_MESSAGE_HISTORY: Self = Self(1 << 16);
    /// Every permission discord.py 2.7 knows.
    pub const ALL: Self = Self(0x001f_7fff_ffff_ffff);

    /// Speech (tts), embeds, files and mentioning everyone: meaningless without sending.
    const NEEDS_SENDING: Self = Self(1 << 12 | 1 << 14 | 1 << 15 | 1 << 17);
    const CHANNEL: Self = Self(0x001e_64fd_b3f7_ff51);
    const VOICE: Self = Self(0x0001_2480_03f0_0300);
    /// What an application installed by its user has in a guild it is not a member of.
    const USER_INSTALLED: Self =
        Self(1 << 10 | 1 << 11 | 1 << 12 | 1 << 14 | 1 << 15 | 1 << 18 | 1 << 38 | 1 << 46);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    #[must_use]
    fn overwritten(self, allow: Self, deny: Self) -> Self {
        self.without(deny) | allow
    }

    /// Reading takes both: a channel can be opened to a role for posting but not for reading back.
    pub fn can_read(self) -> bool {
        self.contains(Self::VIEW_CHANNEL | Self::READ_MESSAGE_HISTORY)
    }
}

impl BitOr for Permissions {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Permissions {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// The permissions of `member` in a text channel of `guild`. `self_id` is our own account.
pub fn permissions_for(
    guild: &Guild,
    channel: &Channel,
    member: &Member,
    self_id: Option<i64>,
    now: DateTime<Utc>,
) -> Permissions {
    let resolved = resolve(guild, channel, member, self_id, now);
    implied(resolved).without(Permissions::VOICE)
}

fn resolve(
    guild: &Guild,
    channel: &Channel,
    member: &Member,
    self_id: Option<i64>,
    now: DateTime<Utc>,
) -> Permissions {
    let id = member.user.id;
    if guild.owner_id == Some(id) {
        return Permissions::ALL;
    }
    // Without the everyone role the guild has not been loaded, and nobody is granted anything.
    let Some(everyone) = guild.roles.get(&guild.id) else {
        return if self_id == Some(id) {
            Permissions::USER_INSTALLED
        } else {
            Permissions::NONE
        };
    };
    let mut held = everyone.permissions;
    for role in member.roles.iter().filter_map(|id| guild.roles.get(id)) {
        held |= role.permissions;
    }
    if held.contains(Permissions::ADMINISTRATOR) {
        return Permissions::ALL;
    }
    held = overwrite(held, guild.id, &channel.overwrites, member);
    if member.is_timed_out(now) {
        let kept = Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY;
        held = held.without(Permissions::ALL.without(kept));
    }
    held
}

fn overwrite(
    mut held: Permissions,
    guild_id: i64,
    overwrites: &[Overwrite],
    member: &Member,
) -> Permissions {
    let everyone = overwrites
        .iter()
        .rposition(|o| o.kind != OverwriteKind::Member && o.id == guild_id);
    if let Some(o) = everyone.map(|at| &overwrites[at]) {
        held = held.overwritten(o.allow, o.deny);
    }
    let rest = || {
        overwrites
            .iter()
            .enumerate()
            .filter(move |(at, _)| Some(*at) != everyone)
            .map(|(_, o)| o)
    };
    let (mut allow, mut deny) = (Permissions::NONE, Permissions::NONE);
    for o in rest().filter(|o| o.kind == OverwriteKind::Role && member.roles.contains(&o.id)) {
        allow |= o.allow;
        deny |= o.deny;
    }
    held = held.overwritten(allow, deny);
    match rest().find(|o| o.kind == OverwriteKind::Member && o.id == member.user.id) {
        Some(o) => held.overwritten(o.allow, o.deny),
        None => held,
    }
}

/// What the lack of one permission takes away with it.
fn implied(mut held: Permissions) -> Permissions {
    if !held.contains(Permissions::SEND_MESSAGES) {
        held = held.without(Permissions::NEEDS_SENDING);
    }
    if !held.contains(Permissions::VIEW_CHANNEL) {
        held = held.without(Permissions::CHANNEL);
    }
    held
}
