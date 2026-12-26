from chatmemory.app.asks import model as asks
from chatmemory.app.decisions import model as decisions
from chatmemory.ports.facts import FactKind, InvalidFact, normalise_fact


def _facts(text: str) -> dict[str, str]:
    """Kind to stored form, for the kinds that change the text while accepting it."""
    found = {}
    for kind in FactKind:
        try:
            stored = normalise_fact(kind, text)
        except InvalidFact:
            continue
        if stored != text:
            found[kind.value] = stored
    return found or None


def _refusals(text: str) -> str:
    """One letter of the reason per kind, in the order of the enum; "." for accepted."""
    letters = ""
    for kind in FactKind:
        try:
            normalise_fact(kind, text)
            letters += "."
        except InvalidFact as exc:
            letters += exc.reason.value[0]
    return letters


FUNCTIONS = {
    "facts": _facts,
    "group_slug": lambda text: asks.to_group(text).slug,
    "refusals": _refusals,
    "search_terms": decisions.search_terms,
    "topic_slug": decisions.topic_slug,
}
