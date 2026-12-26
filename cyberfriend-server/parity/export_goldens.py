"""Writes the retrieval golden set of the Python release: the seeded server and its questions.

    python3 parity/export_goldens.py

The Rust tests read it as data. Each question keeps its `why`, which says what the question is for.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

# In front of this directory, whose `tests.py` would otherwise be found instead.
sys.path.insert(0, str(Path(__file__).parents[2]))

from tests.evaluation import corpus  # noqa: E402
from tests.evaluation.questions import QUESTIONS  # noqa: E402

TARGET = Path(__file__).parent.parent / "crates/server/tests/fixtures/goldens.json"

CHANNELS = (
    (corpus.GENERAL, "general", None),
    (corpus.ENGINEERING, "engineering", "eng"),
    (corpus.LEADERSHIP, "leadership", "lead"),
    (corpus.DESIGN, "design", "design"),
)


def goldens() -> dict[str, object]:
    return {
        "guild": corpus.GUILD,
        "indexed": sorted(corpus.INDEXED),
        # `role` is the one that may read the channel; without one everybody may.
        "channels": [
            {"id": channel, "name": name, "role": role} for channel, name, role in CHANNELS
        ],
        "viewers": [
            {
                "id": viewer,
                "name": corpus.DISPLAY[viewer],
                "roles": sorted(corpus.ROLES[viewer]),
                "reads": sorted(corpus.VIEWER_CHANNELS[viewer]),
            }
            for viewer in corpus.VIEWERS
        ],
        "conversations": [
            {
                "key": conversation.key,
                "channel": conversation.channel_id,
                "messages": [
                    {
                        "id": message.platform_message_id,
                        "author": message.author.platform_user_id,
                        "at": message.created_at.isoformat(),
                        "text": message.content,
                    }
                    for message in conversation.messages()
                ],
            }
            for conversation in corpus.CONVERSATIONS
        ],
        "questions": [
            {
                "id": question.id,
                "text": question.text,
                "asked_by": question.asked_by,
                "leg": question.leg.value,
                "why": question.why,
                "expected": sorted(question.judgement.expected),
                "forbidden": sorted(question.judgement.forbidden),
            }
            for question in QUESTIONS
        ],
    }


if __name__ == "__main__":
    TARGET.write_text(json.dumps(goldens(), indent=1, ensure_ascii=False) + "\n")
