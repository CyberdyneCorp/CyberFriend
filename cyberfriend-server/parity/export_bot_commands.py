#!/usr/bin/env python3
"""Write down the slash commands discord.py registers, for `crates/adapters/tests/bot/commands.rs`.

    PYTHONPATH=../src python3 parity/export_bot_commands.py

`bot_commands.json` holds the requests the Python release makes at startup, per combination of
switched-on features: the global commands, then the commands of the guild.
"""

import asyncio
import json
from pathlib import Path
from typing import Any, cast

from chatmemory.adapters.discord.bot import CyberFriendClient

FIXTURE = Path(__file__).resolve().parents[1] / "crates/adapters/tests/fixtures/bot_commands.json"
GUILD, APPLICATION = 7, 424242

FEATURES = [
    "indexing",
    "notifications",
    "channel_listing",
    "schedules",
    "alerts",
    "feature_requests",
    "privacy",
    "personal_keys",
    "accounts",
    "voice",
]
COMBINATIONS = [[], FEATURES, *([one] for one in FEATURES), [f for f in FEATURES if f != "accounts"]]


async def registered(features: list[str]) -> dict[str, Any]:
    client = CyberFriendClient(cast(Any, object()), GUILD)
    requests: dict[str, Any] = {}

    async def globally(application_id: int, payload: list[Any]) -> list[Any]:
        requests["global"] = payload
        return []

    async def in_guild(application_id: int, guild_id: int, payload: list[Any]) -> list[Any]:
        requests["guild"] = payload
        return []

    http = cast(Any, client.http)
    http.bulk_upsert_global_commands = globally
    http.bulk_upsert_guild_commands = in_guild
    client._connection.application_id = APPLICATION
    for feature in features:
        getattr(client, f"attach_{feature}")(cast(Any, object()))
    await client.setup_hook()
    return {"features": features, **requests}


async def main() -> None:
    cases = [await registered(features) for features in COMBINATIONS]
    FIXTURE.write_text(json.dumps(cases, ensure_ascii=False, indent=1) + "\n")


asyncio.run(main())
