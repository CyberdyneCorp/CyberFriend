"""What is particular to one model on the Chat Completions API."""

from __future__ import annotations

from typing import Literal

from openai import Omit, omit

REASONS_BY_DEFAULT = frozenset({"gpt-6-luna"})
"""Models that reason unless told not to.

While they do, they refuse a `temperature`, and Chat Completions refuses them
function tools. Every request here sends the first and some send the second.
"""


def reasoning_effort(model: str) -> Literal["none"] | Omit:
    """Reasoning switched off for a model that needs it, and otherwise not mentioned:
    a self-hosted endpoint may refuse a parameter it does not know."""
    return "none" if model in REASONS_BY_DEFAULT else omit
