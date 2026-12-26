#!/usr/bin/env python3
"""Write down what discord.py answers, for `crates/adapters/tests/discord/permissions.rs`.

    PYTHON parity/export_discord_fixtures.py

`discord_permissions.json`: random members of random guilds, and the permissions discord.py gives them
in a channel. `discord_markdown.json`: what its `escape_markdown` makes of random text.
"""

import json
import random
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace

import discord
from discord.utils import escape_markdown

FIXTURES = Path(__file__).resolve().parents[1] / "crates/adapters/tests/fixtures"
GUILD, OWNER, SELF, MEMBER = 7, 900, 901, 1
ROLES = [10, 11, 12, 13]
# The bits that take others away with them, or that somebody would grant.
WEIGHTY = [3, 10, 11, 16, 12, 14, 15, 17, 20, 38]


def bits(rng: random.Random, chance: float) -> int:
    value = 0
    for bit in WEIGHTY:
        value |= (rng.random() < chance and bit != 3) << bit
    if rng.random() < 0.5:
        value |= rng.getrandbits(53) & rng.getrandbits(53) & ~(1 << 3)
    return value


def overwrites(rng: random.Random) -> list[dict]:
    targets = [(GUILD, 0), (MEMBER, 1), (SELF, 1), (999, 1), (MEMBER, 0), *((r, 0) for r in ROLES)]
    chosen = rng.sample(targets, rng.randint(0, 6))
    return [
        {"id": str(i), "type": kind, "allow": str(bits(rng, 0.3)), "deny": str(bits(rng, 0.3))}
        for i, kind in chosen
    ]


def case(rng: random.Random) -> dict:
    roles = [i for i in ROLES if rng.random() < 0.8]
    permissions = {i: bits(rng, 0.25) for i in roles}
    if roles and rng.random() < 0.1:
        permissions[rng.choice(roles)] |= 1 << 3
    if rng.random() < 0.97:
        permissions[GUILD] = bits(rng, 0.4) | (rng.random() < 0.02) << 3
    member = rng.choices([MEMBER, OWNER, SELF], [94, 3, 3])[0]
    held = [i for i in ROLES if rng.random() < 0.4]  # some of them no role of the guild
    return {
        "roles": {str(i): str(p) for i, p in permissions.items()},
        "overwrites": overwrites(rng),
        "member": member,
        "held": held,
        "timed_out": rng.choices([None, "past", "future"], [80, 8, 12])[0],
    }


def answer(case: dict) -> int:
    state = SimpleNamespace(
        self_id=SELF,
        member_cache_flags=discord.MemberCacheFlags.all(),
        shard_count=None,
        _get_guild=lambda _: None,
        cache_guild_expressions=False,
        user=SimpleNamespace(id=SELF),
        store_user=lambda data, **_: discord.User(state=state, data=data),
    )
    roles = [
        {"id": i, "name": i, "permissions": p, "position": n, "color": 0, "colors": {},
         "hoist": False, "managed": False, "mentionable": False}
        for n, (i, p) in enumerate(case["roles"].items())
    ]
    guild = discord.Guild(
        state=state, data={"id": str(GUILD), "owner_id": str(OWNER), "roles": roles}
    )
    channel = discord.TextChannel(
        state=state, guild=guild,
        data={"id": "100", "type": 0, "name": "general", "position": 0,
              "permission_overwrites": case["overwrites"]},
    )
    until = {None: None, "past": -1, "future": 1}[case["timed_out"]]
    until = until and (datetime.now(UTC) + timedelta(days=until)).isoformat()
    member = discord.Member(
        state=state, guild=guild,
        data={"user": {"id": str(case["member"]), "username": "m", "discriminator": "0",
                       "avatar": None},
              "roles": [str(i) for i in case["held"]], "joined_at": None, "premium_since": None,
              "communication_disabled_until": until, "flags": 0},
    )
    return channel.permissions_for(member).value


def row(case: dict) -> list:
    """Roles, overwrites, the member, the ids of their roles, their timeout, what they may do."""
    return [
        [[int(i), int(p)] for i, p in case["roles"].items()],
        [[int(o["id"]), o["type"], int(o["allow"]), int(o["deny"])] for o in case["overwrites"]],
        case["member"], case["held"], case["timed_out"], answer(case),
    ]


def markdown(rng: random.Random) -> str:
    pieces = ["*", "_", "~", "|", "`", "\\", ">", "> ", ">>> ", "#", "# ", "-", "- ", "1. ", " ", "\n",
              "a", "word", "https://a.example/b_c_d", "http://x.example/*y*", "<", "[a](b)", "(", ")",
              "é", "@everyone", "https://", "``` ", "-# ", ":", "_x_", "+", "=", "."]
    return "".join(rng.choices(pieces, k=rng.randint(1, 12)))


def main() -> None:
    rng = random.Random(20260913)
    lines = ",\n".join(json.dumps(row(case(rng)), separators=(",", ":")) for _ in range(3000))
    (FIXTURES / "discord_permissions.json").write_text(f"[\n{lines}\n]\n")
    texts = sorted({markdown(rng) for _ in range(1500)})
    pairs = ",\n".join(
        json.dumps([text, escape_markdown(text)], ensure_ascii=False) for text in texts
    )
    (FIXTURES / "discord_markdown.json").write_text(f"[\n{pairs}\n]\n")


if __name__ == "__main__":
    main()
