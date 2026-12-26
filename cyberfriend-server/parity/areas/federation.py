"""The rules that decide which words may leave. Where a rule compares two texts, the second is made
from the first: its own words in reverse order with one word added that it does not contain."""

from chatmemory.adapters.mcp_client import routing
from chatmemory.app import authorization, egress, personal_keys
from chatmemory.app.egress import ProvenancedQuery, QueryOrigin

FOREIGN = "zzforeign"


def reordered(text: str) -> str:
    return " ".join(reversed(text.split()))


def smuggling(text: str) -> str:
    return f"{reordered(text)} {FOREIGN}"


def refusal(text: str, question: str, provider: str = "web") -> str | None:
    query = ProvenancedQuery(text, QueryOrigin.MODEL_REFORMULATION, question)
    return egress.refusal_for(query, egress.closed_vocabulary_for(provider))


def changed(answer: str, text: str) -> str | None:
    """None for an unchanged text, to keep the file small."""
    return None if answer == text else answer


def first_half(text: str) -> str:
    return text[: len(text) // 2]


FUNCTIONS = {
    "argument_digest": lambda text: authorization.argument_digest({text: [text, None]})[:12],
    "clears_crypto": lambda text: refusal(text, "", egress.MARKET_CRYPTO_PROVIDER) is None,
    "clears_from_first_half": lambda text: refusal(text, first_half(text)) is None,
    "clears_fx": lambda text: refusal(text, "", egress.MARKET_FX_PROVIDER) is None,
    "clears_smuggling": lambda text: refusal(smuggling(text), text) is None,
    "find_key": personal_keys.find_key,
    "keep_every_word": lambda text: changed(
        egress.keep_asker_words(smuggling(text), text), reordered(text)
    ),
    "keep_from_first_half": lambda text: changed(
        egress.keep_asker_words(text, first_half(text)), first_half(text)
    ),
    "mentions_key": personal_keys.mentions_key,
    "neutralise_marker": lambda text: changed(authorization.neutralise_marker(text), text),
    "refused_reordered": lambda text: refusal(reordered(text), text),
    "routing_terms": lambda text: sorted(routing._terms(text)),
}
