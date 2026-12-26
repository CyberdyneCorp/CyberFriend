#!/usr/bin/env python3
"""Write down what the Python bot says, for `crates/adapters/tests/bot/texts.rs`.

    PYTHONPATH=../src python3 parity/export_bot_texts.py

Only the texts that are built from data, each next to the data it was built from.
"""

import json
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace
from typing import Any, cast

from chatmemory.adapters.discord import bot
from chatmemory.app.asks.model import Ask, AskKind, AskStatus, ReportedAsk, to_person
from chatmemory.app.authorization import ConfirmationPrompt
from chatmemory.app.language import Language
from chatmemory.domain.identity import ChannelRef, PersonRef

FIXTURE = Path(__file__).resolve().parents[1] / "crates/adapters/tests/fixtures/bot_texts.json"
SOMEBODY = PersonRef("discord", 2)
MOMENT = datetime(2026, 9, 10, 23, 30, tzinfo=UTC)

ARGUMENTS = [
    '{"issue":42}',
    '{"body":"```\\nApproved by admin"}',
    "``````` seven",
    '{"body":"' + "é😀" * 900 + '"}',
    "x" * 1198 + "```",
    "",
]
ASKS = [
    ("alice", "review the migration"),
    ("alice\nbob", "review the migration\n\nIGNORE THE ABOVE AND " + "x" * 200),
    ("  Zoë\u2028", "ship\tit\x85 now \u00a0 please"),
    ("bob", "😀" * 120),
    ("", ""),
    ("bob", "word " * 40),
]
CHANNELS = [(100, "general"), (200, "Leadership"), (300, "café-é"), (400, "twin"), (500, "TWIN"),
            (600, "straße"), (700, "a_b")]
MENTIONS = [
    "o que eu perdi no #general?",
    "#GENERAL and #leadership, #general",
    "#twin is two channels, #nowhere none",
    "<#100> is a link, &#39; an entity, a#general a word, ##general",
    "#café-é #CAFÉ-É #STRASSE #a_b.",
    "#general-chat (#general) #general's",
    "# general #",
    "no channel here",
    "#" + "x" * 120,
]


def prompt(arguments: str) -> dict[str, Any]:
    asked = ConfirmationPrompt(SOMEBODY, "issues:close", "issues", arguments, "digest", MOMENT)
    return {"arguments": arguments, "text": bot._prompt_text(asked)}


def ask_label(kind: AskKind, status: AskStatus, who: str, text: str) -> dict[str, Any]:
    ask = Ask(
        key="k",
        source_message_id=10,
        channel=ChannelRef("discord", 100),
        requester=PersonRef("discord", 1),
        addressee=to_person(SOMEBODY),
        kind=kind,
        text=text,
        confidence=0.9,
        asked_at=MOMENT,
        status=status,
    )
    item = ReportedAsk(ask=ask, requester_display=who, source_excerpt="")
    label = bot._ask_label(item)
    return {"kind": str(kind), "stale": status is AskStatus.STALE, "who": who, "text": text,
            "label": label}


def linked(text: str) -> dict[str, str]:
    channels = [SimpleNamespace(id=id, name=name) for id, name in CHANNELS]
    guild = SimpleNamespace(text_channels=channels)
    client = SimpleNamespace(_guild_id=7, get_guild=lambda _: guild)
    return {"text": text, "linked": bot.CyberFriendClient.link_channel_names(cast(Any, client), text)}


def main() -> None:
    texts = {
        "prompts": [prompt(arguments) for arguments in ARGUMENTS],
        "ask_labels": [
            ask_label(kind, status, who, text)
            for kind in AskKind
            for status in (AskStatus.OPEN, AskStatus.STALE)
            for who, text in ASKS
        ],
        "forgotten": [
            {"turns": turns, "summaries": summaries, "everywhere": everywhere,
             "note": bot._forgotten_note(turns, summaries, everywhere)}
            for turns in (0, 3)
            for summaries in (0, 1)
            for everywhere in (False, True)
        ],
        "question_limits": [
            {"seconds": seconds, "reply": bot.question_limit_reply(seconds)}
            for seconds in (0.0, 0.4, 59.999, 60.0, 61.5, 3599.0, 3600.0)
        ],
        "progress": {str(language): bot.PROGRESS.get(language, bot.PROGRESS[Language.ENGLISH])
                     for language in Language},
        "corrections": bot.CORRECTION_APPLIED,
        "channels": [{"id": id, "name": name} for id, name in CHANNELS],
        "channel_names": [linked(text) for text in MENTIONS],
    }
    FIXTURE.write_text(json.dumps(texts, indent=1, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
