"""How a typed question is understood. Time is read at `CLOCKS`, follow-ups after `BEFORE`.

A rewritten text is recorded only where it is not the plain one, to keep the file small.
"""

from datetime import UTC, date, datetime
from zoneinfo import ZoneInfo

from chatmemory.app import (
    alert_intent,
    people,
    periods,
    routing,
    routing_crypto,
    timespan,
    wallet_activity,
)
from chatmemory.app.asks import resolution
from chatmemory.domain import currency
from chatmemory.domain.identity import PersonRef
from chatmemory.domain.search import PersonCandidate

SAO_PAULO = ZoneInfo("America/Sao_Paulo")
CLOCKS = {
    # An ordinary Thursday afternoon.
    "": (datetime(2026, 9, 24, 18, 0, tzinfo=UTC), SAO_PAULO),
    # The last evening of a month, already the next month in UTC.
    "_month_end": (datetime(2026, 10, 1, 1, 0, tzinfo=UTC), SAO_PAULO),
    # The new year, after a leap day's year.
    "_new_year": (datetime(2029, 1, 1, 12, 0, tzinfo=UTC), SAO_PAULO),
    # The day after a midnight that the clock change skipped.
    "_skipped_midnight": (datetime(2018, 11, 5, 12, 0, tzinfo=UTC), SAO_PAULO),
    # The day after a day of 25 hours.
    "_long_day": (datetime(2026, 11, 2, 17, 0, tzinfo=UTC), ZoneInfo("America/New_York")),
}
NOW = CLOCKS[""][0]
TODAY = date(2026, 9, 24)

ADDRESS = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0"
BEFORE = {
    "_after_address": (f"liquidity pools of {ADDRESS}", "obrigado"),
    "_after_activity": ("what is BTC at?", "o que minha carteira fez essa semana?"),
    "_after_price": (f"saldo de {ADDRESS}?", "a", "b", "c", "how much is 100 USD in BRL?"),
}
ISO_CODES = frozenset(currency.CURRENCIES)
PEOPLE = [
    PersonCandidate(PersonRef("discord", ref), name)
    for ref, name in enumerate(
        ("João Silva", "Joao Silveira", "Leo", "leo", "Leonardo Moreira", "Ana", "Ana Maria", "Bea")
    )
]


def instant(at):
    return at and at.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def span(found):
    return found and [instant(found.start), instant(found.end), found.label]


def period(found):
    return found and [found.days_back, found.days_wide]


def cut(text, now, tz):
    found = timespan.cut_span(text, now, tz)
    if found is None:
        return "refused"
    return found.span and [found.folded, found.typed, span(found.span)]


def changed(function, plain):
    def rewritten(text):
        found = function(text)
        return None if found == plain(text) else found

    return rewritten


def collapsed(text):
    return " ".join(text.split())


def lowered(text):
    return collapsed(text.lower())


def signals(text):
    return sorted(s.value for s in routing.signals_in(text))


def obligation(text):
    found = routing.obligation_question(text)
    return found and [found.intent.value, period(found.period)]


def decision(found):
    return found and [found.topic, span(found.span), found.language.value]


def fact(text):
    found = routing.fact_intent(text)
    return found and [
        found.action.value,
        found.kind and found.kind.value,
        found.value,
        [[kind.value, value] for kind, value in found.sets],
        list(found.not_kept),
        found.all_wallets,
    ]


def market(found):
    return found and [found.kind.value, found.advisory]


def follow_up(text, previous):
    found = routing.market_follow_up(text, previous, ISO_CODES)
    return found and [*market(found.question), found.subject, found.text_for(text)]


def wallet(text):
    found = routing.wallet_question(text)
    return found and [found.address]


def defi(text, previous=()):
    found = routing.defi_question(text, previous)
    return found and [found.kind.value, found.address, found.carried]


def portfolio(text, previous=()):
    found = routing.portfolio_question(text, previous)
    return found and [list(found.addresses), found.mine, found.carried]


def activity(text, previous=()):
    found = wallet_activity.activity_question(text, previous)
    return found and [found.address, found.carried]


def window(text):
    found = wallet_activity.activity_window(text, NOW)
    return found.named and [instant(found.start), instant(found.end), found.clamped]


def crypto(text, previous=()):
    found = routing_crypto.crypto_route(text, previous)
    return found and [
        found.route.value, list(found.addresses), found.mine, found.carried, found.asked
    ]


def decimal(value):
    return None if value is None else f"{value:f}"


def alert(text, previous=()):
    found = alert_intent.alert_intent(text, previous)
    return found and [
        found.kind.value,
        decimal(found.threshold),
        found.chain,
        found.address,
        None if found.token_id is None else str(found.token_id),
        decimal(found.edge_percent),
        found.asset,
        found.direction and found.direction.value,
        decimal(found.level),
        found.earlier_address,
    ]


def phrases(text):
    folded = timespan.fold(text)
    return [folded[start:end] for start, end in timespan.span_phrases(folded, TODAY)]


def after(name, function):
    """`function` once per entry of BEFORE."""
    return {
        f"{name}{suffix}": lambda text, previous=previous: function(text, previous)
        for suffix, previous in BEFORE.items()
    }


def at(name, function):
    """`function` once per entry of CLOCKS."""
    return {
        f"{name}{suffix}": lambda text, clock=clock: function(text, *clock)
        for suffix, clock in CLOCKS.items()
    }


FUNCTIONS = {
    # timespan
    "fold": changed(timespan.fold, lowered),
    "cut_topic": changed(timespan.cut_topic, collapsed),
    "names_unresolved_time": lambda text: timespan.names_unresolved_time(timespan.fold(text)),
    "span_phrases": phrases,
    **at("parse_span", lambda *asked: span(timespan.parse_span(*asked))),
    **at("cut_span", cut),
    # routing
    "signals_in": signals,
    "several_lookups": lambda text: not routing.single_lookup(text),
    "obligation_question": obligation,
    "named_period": lambda text: period(routing.named_period(text)),
    "self_description_question": routing.self_description_question,
    "time_question": routing.time_question,
    "explicit_web_search": routing.explicit_web_search,
    "mcp_change_request": routing.mcp_change_request,
    "indexing_request": routing.indexing_request,
    "fact_intent": fact,
    "states_own_contact": routing.states_own_contact,
    "asks_for_advice": routing.asks_for_advice,
    "market_question": lambda text: market(routing.market_question(text)),
    "market_question_with_codes": lambda text: market(routing.market_question(text, ISO_CODES)),
    **after("market_follow_up", follow_up),
    "and_now": lambda text: follow_up("and now?", (text,)),
    **at("decision_question", lambda *asked: decision(routing.decision_question(*asked))),
    "wallet_question": wallet,
    "wallet_reference": routing.wallet_reference,
    "defi_question": defi,
    **after("defi_question", defi),
    "portfolio_question": portfolio,
    **after("portfolio_question", portfolio),
    "and_in_total": lambda text: portfolio("e no total?", (text,)),
    "asker_typed_address": lambda text: routing.asker_typed_address((text, "ok")),
    "recent_chain_address": lambda text: routing.recent_chain_address((text, "ok")),
    # chain routes, alerts, periods and names
    "portuguese_period": lambda text: period(periods.portuguese_period(text)),
    "activity_question": activity,
    **after("activity_question", activity),
    "activity_period": lambda text: period(wallet_activity.activity_period(text)),
    "activity_window": window,
    "and_yesterday": lambda text: activity("e ontem?", (text,)),
    "crypto_route": crypto,
    **after("crypto_route", crypto),
    "that_wallet": lambda text: crypto("essa carteira", (text, "ok")),
    "alert_intent": alert,
    **after("alert_intent", alert),
    "parse_amount": lambda text: decimal(
        alert_intent.parse_amount(text)
        if text and all(c.isdecimal() or c in ".," for c in text) and text[0].isdecimal()
        else None
    ),
    "normalise_name": changed(resolution.normalise_name, lowered),
    "people_matching": lambda text: [
        person.ref.platform_user_id for person in people.matching(text, PEOPLE, 3)
    ],
}
