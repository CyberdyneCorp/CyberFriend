import math
from collections.abc import Callable
from datetime import UTC, date, datetime

from chatmemory.app import accounts, configuration, feature_requests, usage, voice
from chatmemory.app.asks import candidates, resolution, state
from chatmemory.app.asks.model import (
    UNATTRIBUTED,
    AddresseeSignal,
    AskCandidate,
    AskKind,
    ExtractedAsk,
    ask_key,
)
from chatmemory.app.language import Language
from chatmemory.domain.identity import ChannelRef, PersonRef
from chatmemory.domain.messages import Message

ALICE, BOB = PersonRef("discord", 1), PersonRef("discord", 2)
SETTINGS = (
    "indexed_channel_ids",
    "web_tools_enabled",
    "ask_min_confidence",
    "window_gap_seconds",
    "web_timeout_seconds",
)


def changed(function: Callable[[str], str]) -> Callable[[str], str | None]:
    """`function`, silent about the texts it returns as they are."""

    def call(text: str) -> str | None:
        found = function(text)
        return found if found != text else None

    return call


def said(text: str) -> Message:
    at = datetime(2026, 9, 10, tzinfo=UTC)
    return Message(1, ChannelRef("discord", 100), ALICE, text, at)


def signal(text: str) -> str | None:
    found = candidates.CandidateFilter().signal(said(text))
    return found.value if found else None


def hinted(text: str) -> str | None:
    """The key of a request whose addressee the model called `text`, if that names anybody."""
    candidate = AskCandidate(said("the report"), AddresseeSignal.MENTION)
    asked = ExtractedAsk(AskKind.REQUEST, "review", 0.9, addressee_hint=text)
    directory = resolution.StaticDirectory({"Bob": BOB})
    addressee = resolution.resolve_addressee(candidate, asked, directory)
    return ask_key(1, asked.kind, addressee) if addressee != UNATTRIBUTED else None


def settings(text: str) -> list:
    """Each setting that `text` is a value of, with the value.

    Without the integers no bigint holds: Python takes them, and Rust refuses them as malformed.
    """
    found = []
    for key in SETTINGS:
        try:
            value = configuration.SETTINGS[key].parse(text)
        except ValueError:
            continue
        if isinstance(value, frozenset):
            value = sorted(value)
        whole = value if isinstance(value, list) else [value]
        if any(isinstance(number, int) and number > usage.BIGINT_MAX for number in whole):
            continue
        if isinstance(value, float) and not math.isfinite(value):
            value = str(value)  # JSON has no infinity.
        found.append([key, value])
    return found


def words(text: str) -> list[str] | None:
    """A list setting, where it is not split as any text is."""
    found = list(configuration.SETTINGS["federation_tool_allowlist"].parse(text))
    return found if found != text.split() else None


def window(text: str) -> list[str] | None:
    try:
        found = usage.window_of(text, None, date(2026, 9, 26))
    except usage.BadWindow as exc:
        return [str(exc)] if "YYYY-MM-DD" not in str(exc) else None
    return [found.start.date().isoformat(), found.end.date().isoformat()]


def page(text: str) -> int | None:
    try:
        return usage.page_of(text)
    except usage.BadPage:
        return None


FUNCTIONS = {
    "account_name": accounts.account_name,
    "canonical_reaction": state.canonical_reaction,
    "contact_in": feature_requests.contact_in,
    "declared_type": changed(voice.declared_type),
    "email_hmac": lambda text: accounts.email_hmac(b"k" * 32, text).hex()[:12],
    "from_discord_cdn": voice.from_discord_cdn,
    "heard_excerpt": changed(voice.heard_excerpt),
    "hinted": hinted,
    "language_code": lambda text: feature_requests.language_code(text, Language.UNKNOWN),
    "mask_email": lambda text: accounts.mask_email(text) if "@" in text else None,
    "normalise_name": changed(resolution.normalise_name),
    "normalized_hash": lambda text: feature_requests.normalized_hash(text).hex()[:12],
    "page_of": page,
    "platform_id": usage.platform_id,
    "settings": settings,
    "signal": signal,
    "window_of": window,
    "words": words,
}
