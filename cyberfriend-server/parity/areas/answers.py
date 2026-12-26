"""How a typed message is routed at the front door, and every reply written in code.

The replies need no typed text: they are rendered once from fixed inputs, under the empty text.
"""

import asyncio
import runpy
from datetime import UTC, datetime
from decimal import Decimal
from pathlib import Path

from chatmemory.app import (
    alert_requests,
    alerts,
    ask,
    catchup,
    currency,
    fact_replies,
    feature_request_news,
    localise,
    said_by,
    self_description,
    suggestion_intent,
)
from chatmemory.app.alert_intent import alert_intent
from chatmemory.app.facts import FactOutcome, FactResult
from chatmemory.app.language import Language, detect
from chatmemory.app.routing import FactAction, fact_intent
from chatmemory.domain.currency import CURRENCIES
from chatmemory.domain.identity import ChannelRef, PersonRef
from chatmemory.ports.alerts import (
    AlertKind,
    AlertLanguage,
    AlertRefusal,
    AlertState,
    HealthCandidate,
    HealthObservation,
    LpCandidate,
    LpObservation,
    LpProtocol,
    LpTarget,
    PositionAlert,
    PriceDirection,
    PriceObservation,
    PriceTarget,
    TargetsRead,
)
from chatmemory.ports.answers import Answer
from chatmemory.ports.facts import (
    FactKind,
    FactRejection,
    InvalidFact,
    PersonalFact,
    PersonalFacts,
    StoredFact,
)
from chatmemory.ports.feature_requests import RequestStatus, StatusNews
from chatmemory.ports.privacy import HeldKey

_intents = runpy.run_path(str(Path(__file__).with_name("intents.py")))
period, span = _intents["period"], _intents["span"]
# The clocks and follow-ups themselves are compared by the intents area: one other of each here.
LONG_DAY = _intents["CLOCKS"]["_long_day"]
SAO_PAULO = _intents["CLOCKS"][""]
EARLIER = _intents["BEFORE"]["_after_address"]

UTC_NOW = datetime(2026, 9, 24, 18, 0, tzinfo=UTC)
PERSON = PersonRef("discord", 1)
PLACES = {"dm": True, "channel": False}

# --- typed text -------------------------------------------------------------


def catch_up(text):
    found = catchup.catch_up_request(text)
    if found is None:
        return None
    channel = "name" if found.named_a_channel else "unnamed"
    if found.channel_id is not None:
        channel = str(found.channel_id)
    return [channel, period(found.period), found.period_named]


def said(text, now, tz):
    found = said_by.said_by_request(text, now, tz)
    if found is None:
        return None
    slot = found.person
    return [
        slot.kind.value,
        str(slot.user_id) if slot.user_id is not None else slot.name,
        found.topic,
        span(found.span),
        said_by.span_words(found.span, tz, found.language),
        found.language.value,
    ]


def suggestion(text):
    found = suggestion_intent.suggestion_intent(text)
    return found and [found.form.name, found.language.value, found.text, found.remainder]


def claiming(text, previous=()):
    return suggestion_intent.route_claiming(text, previous, now=UTC_NOW, tz=UTC)


def typed_command(text):
    found = self_description.typed_command(text)
    return found and found.name


def outcome(kind, value):
    try:
        return FactResult(FactOutcome.STORED, kind, fact=PersonalFact(kind, value))
    except InvalidFact as refused:
        return FactResult(FactOutcome.REJECTED, refused.kind, rejection=refused.reason)


def fact_replies_to(text):
    """What a message that states facts is answered, in both places."""
    found = fact_intent(text)
    if found is None or found.action not in (FactAction.SET, FactAction.SET_MANY):
        return None
    language = detect(text)
    if found.action is FactAction.SET_MANY:
        results = [outcome(kind, value) for kind, value in found.sets]
        return [
            fact_replies.facts_set_reply(results, found.not_kept, direct, language)
            for direct in PLACES.values()
        ]
    result = outcome(found.kind, found.value)
    return [
        fact_replies.fact_set_reply(result, direct, language) for direct in PLACES.values()
    ]


# --- facts --------------------------------------------------------------------

SAVED = ("0xa11ce5d0c4f27b9e6308d1f5a2e4b7c96d0875e0", "0xdd8a0000000000000000000000000000000063d6")
SAMPLES = [
    (FactKind.FULL_NAME, "Leonardo Moreira"),
    (FactKind.PREFERRED_NAME, "Leo"),
    (FactKind.PREFERRED_LANGUAGE, "portuguese"),
    (FactKind.PREFERRED_CURRENCY, "BRL"),
    (FactKind.EMAIL, "leo_a@example.com"),
    (FactKind.PHONE, "+55 11 91234-5678"),
    (FactKind.HOME_ADDRESS, "Rua das Flores, 123"),
    (FactKind.BIRTH_DATE, "1990-07-17"),
    (FactKind.ETH_WALLET, SAVED[0]),
    (FactKind.ETH_WALLET, SAVED[1]),
    (FactKind.BTC_WALLET, "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq"),
]
KEY = HeldKey("cyberwealth", "9f3a", UTC_NOW)


def held(samples):
    return PersonalFacts(tuple(StoredFact(PersonalFact(*sample), UTC_NOW) for sample in samples))


def fact_texts(language):
    yield "rememberable", fact_replies.rememberable(language)
    yield "unsupported", fact_replies.unsupported(language)
    for key in ("about_someone_else", "others_refused", "unavailable", "email_note"):
        yield key, fact_replies.text(key, language)
    yield "forget_which", fact_replies.forget_which_reply(SAVED, language)
    yield "forgotten/everything", fact_replies.fact_forgotten_reply(None, language)
    yield "forgotten/wallets", fact_replies.fact_forgotten_reply(
        FactKind.ETH_WALLET, language, all_wallets=True
    )
    yield "key/forgotten", fact_replies.key_forgotten_reply(language)
    for kind in FactKind:
        yield f"label/{kind}", fact_replies.label(kind, language)
        yield f"possessive/{kind}", fact_replies.possessive(kind, language)
        yield f"forgotten/{kind}", fact_replies.fact_forgotten_reply(kind, language)
        yield f"forgotten/{kind}/one", fact_replies.fact_forgotten_reply(
            kind, language, one_value=True
        )
        missed = FactResult(FactOutcome.NOT_STORED, kind)
        yield f"set/{kind}/not_stored", fact_replies.fact_set_reply(missed, True, language)
        for reason in FactRejection:
            refused = FactResult(FactOutcome.REJECTED, kind, rejection=reason)
            yield f"set/{kind}/{reason}", fact_replies.fact_set_reply(refused, True, language)
    for place, direct in PLACES.items():
        yield from place_texts(language, place, direct)


def place_texts(language, place, direct):
    everything, nothing = held(SAMPLES if direct else SAMPLES[:4]), held(())
    stored = [outcome(kind, value) for kind, value in SAMPLES]
    refused = [
        FactResult(FactOutcome.REJECTED, kind, rejection=FactRejection.MALFORMED)
        for kind in FactKind
    ]
    kept_out = ("age", "where you're from")
    replies = {
        "stored": fact_replies.facts_set_reply(stored, kept_out, direct, language),
        "refused": fact_replies.facts_set_reply(refused, (), direct, language),
        "only_age": fact_replies.facts_set_reply(stored[:1], ("age",), direct, language),
        "not_stored": fact_replies.facts_set_reply(
            [*stored, FactResult(FactOutcome.NOT_STORED, FactKind.EMAIL)], (), direct, language
        ),
    }
    for name, reply in replies.items():
        yield f"set_many/{name}/{place}", reply
    for index, result in enumerate(stored):
        yield f"set/{index}/{place}", fact_replies.fact_set_reply(result, direct, language)
    for name, facts in (("everything", everything), ("nothing", nothing)):
        for key_name, key in (("key", KEY), ("no_key", None)):
            yield f"shown/{name}/{key_name}/{place}", fact_replies.facts_shown_reply(
                facts, direct, language, None, key
            )
        for kind in FactKind:
            yield f"shown/{name}/{kind}/{place}", fact_replies.facts_shown_reply(
                facts, direct, language, kind
            )
    preferred = held(SAMPLES[1:2])
    yield f"shown/preferred_name/{place}", fact_replies.facts_shown_reply(
        preferred, direct, language, FactKind.FULL_NAME
    )
    for key_name, key in (("key", KEY), ("no_key", None)):
        yield f"key/{key_name}/{place}", fact_replies.key_shown_reply(key, direct, language)


# --- the assistant itself, money and fixed replies -------------------------------

EVERY_COMMAND = self_description._EVERY_COMMAND
TOOLS = ("wikipedia:search", "serpapi:google", "coingecko:price", "yahoo-finance:quote",
         "alphavantage:quote", "frankfurter:rates", "chain:balances", "defi:positions",
         "cyberwealth:portfolio", "github:issues")
REAL_SERVERS = (
    *self_description.MARKET_DESCRIPTIONS,
    *self_description.WEB_SERVERS,
    *sorted(self_description.CRYPTO_SERVERS),
    *self_description.LOOKUP_DESCRIPTIONS,
)
CAPABILITIES = {
    "default": {},
    "bare": {"commands": (), "obligations": False},
    "everything": {
        "external_tools": tuple(f"{server}:tool" for server in REAL_SERVERS),
        "commands": EVERY_COMMAND,
        "personal_facts": True,
        "voice_questions": True,
        "trace_retention_days": 30,
    },
    "unknown_servers": {"external_tools": TOOLS, "trace_retention_days": 1},
    **{
        f"only/{server}": {"external_tools": (f"{server}:tool",), "personal_facts": True}
        for server in REAL_SERVERS
    },
    **{f"command/{c.name}": {"commands": (c,)} for c in EVERY_COMMAND},
}
AMOUNTS = ("0", "0.004", "0.005", "0.015", "0.5", "1", "2.5", "999.995", "1234.565", "61234.5",
           "-3.455", "1234567890.125", "0.00000123")
RATES = ("5.4321", "0.92", "149.5", "1387.25005", "0.00005")


def fixed_texts(language):
    pointer = ask.INDEXING_POINTER_PT if language is Language.PORTUGUESE else ask.INDEXING_POINTER
    yield "indexing_pointer", pointer
    for index, fixed in enumerate((*localise.PORTUGUESE, *localise.PREFIXES_PORTUGUESE)):
        yield f"localised/{index}", localise.localised(Answer(fixed), language).text
        yield f"localised/{index}/more", localise.localised(Answer(f"{fixed} x"), language).text
    for command in EVERY_COMMAND:
        yield f"command/{command.name}", self_description.typed_command_reply(command, language)
    for name, settings in CAPABILITIES.items():
        described = self_description.Capabilities(**settings)
        for place, direct in PLACES.items():
            yield f"describe/{name}/{place}", described.describe(language, direct_message=direct)
    for code in CURRENCIES:
        yield f"currency/{code}", currency.currency_name(code, language)
        for amount in AMOUNTS:
            yield f"money/{code}/{amount}", currency.money(Decimal(amount), code, language)
        for rate in RATES:
            conversion = currency.Conversion(code, Decimal(rate), language)
            yield f"rate/{code}/{rate}", currency.rate_note(conversion)
            shown = [currency.beside(conversion, Decimal(amount)) for amount in AMOUNTS]
            yield f"beside/{code}/{rate}", " | ".join(shown)
    for length in (1, 299, 300, 301, 500):
        quoted = "aé \n" + "x" * length
        yield f"proposal/{length}", suggestion_intent.proposal_text(quoted, language)


def news_texts():
    for status in RequestStatus:
        for code in (None, "pt", "en", "es"):
            for length in (3, 200, 201):
                news = StatusNews(7, PERSON, status, "new", code, "a  b\n" + "é" * length)
                yield f"news/{status}/{code}/{length}", feature_request_news.status_message(news)


def catch_up_notes():
    channel = ChannelRef("discord", 100)
    for days_back, days_wide in ((0, None), (1, 1), (7, None), (14, 7)):
        bounds = catchup.Period(days_back, days_wide).bounds(UTC_NOW)
        for named in (True, False):
            yield f"note/{days_back}/{named}", catchup.period_note(channel, bounds, named)


# --- alerts -------------------------------------------------------------------------

V3 = LpTarget(LpProtocol.UNISWAP_V3, 4558452, "0xpool", "WETH", "USDC", 18, 6, 500)
V4 = LpTarget(LpProtocol.UNISWAP_V4, 210171, "0xpoolid", "ETH", "USDC", 18, 6, 0x800000)
FIGURES = ("0", "0.5", "0.000012345678", "0.99999999", "1", "1.05", "3.45", "3.55", "12.25",
           "999.995", "2674.741636", "100000", "1234567.891", "-0.25", "-1234.5")
FEES = (0, 1, 100, 500, 3000, 10000, 12345, 100000, 0x800000)


def alert(language, kind, **changes):
    return PositionAlert(
        id=7, person=PERSON, kind=kind, chain="arbitrum", address=SAVED[0], language=language,
        state=AlertState.UNKNOWN, state_since=UTC_NOW, created_at=UTC_NOW, next_check_at=UTC_NOW,
        **changes,
    )


def firings(language):
    reading = LpObservation(
        True, 10, -197404, -197920, -197070, Decimal("2674.7416"), Decimal("2540.2318"),
        Decimal("2765.5820"), "ETH", "USDC",
    )
    for name, target in (("v3", V3), ("v4", V4)):
        ranged = alert(language, AlertKind.LP_RANGE, lp=target)
        for kind in (alerts.FiringKind.NEAR_EDGE, alerts.FiringKind.OUT_OF_RANGE,
                     alerts.FiringKind.BACK_IN_RANGE, alerts.FiringKind.CLOSED):
            yield f"{name}/{kind}", alerts.Firing(kind, ranged, reading)
    limited = alert(language, AlertKind.AAVE_HEALTH, threshold=Decimal("1.30"))
    for factor in ("1.2", "0.98765432", None):
        health = HealthObservation(
            None if factor is None else Decimal(factor), Decimal("12345.678"), Decimal("0.5")
        )
        for kind in (alerts.FiringKind.HEALTH_BELOW, alerts.FiringKind.HEALTH_RECOVERED):
            yield f"{factor}/{kind}", alerts.Firing(kind, limited, health)
    for direction in PriceDirection:
        for level in ("100000", "2500.5"):
            priced = alert(
                language, AlertKind.PRICE, price=PriceTarget("BTC", direction, Decimal(level))
            )
            quote = PriceObservation("BTC", Decimal("100123.456"), UTC_NOW, "Chainlink")
            yield f"{direction}/{level}", alerts.Firing(alerts.FiringKind.PRICE_CROSSED, priced,
                                                       quote)


def alert_texts(language):
    yield "unavailable", alert_requests.alerts_unavailable(language)
    for value in FIGURES:
        figure = Decimal(value)
        yield f"number/{value}", alerts.number(figure, language)
        yield f"dollars/{value}", alerts.dollars(figure, language)
        yield f"level/{value}", alerts.level(figure, language)
        yield f"percent/{value}", alerts.percent(figure, language)
    for fee in FEES:
        yield f"fee/{fee}", alerts.fee_tier(fee, language)
    reader = Language.PORTUGUESE if language is AlertLanguage.PORTUGUESE else Language.ENGLISH
    in_reais = currency.Conversion("BRL", Decimal("5.4321"), reader)
    for name, firing in firings(language):
        yield f"fired/{name}", alerts.render_alert(firing)
        yield f"fired/{name}/converted", alerts.render_alert(firing, 90.0, in_reais)


class Store:
    """`AlertStore` with the rules the Postgres one enforces."""

    def __init__(self, cap, known):
        self.rows, self.cap, self.known = [], cap, known

    async def create(self, new, first_check_at):
        if not self.known:
            return AlertRefusal.UNKNOWN_PERSON
        if len(self.rows) >= self.cap:
            return AlertRefusal.AT_CAP
        if any(alert_requests._watch(row) == alert_requests._watch(new) for row in self.rows):
            return AlertRefusal.DUPLICATE
        row = PositionAlert(
            id=len(self.rows) + 1, person=new.person, kind=new.kind, chain=new.chain,
            address=new.address, language=new.language, state=new.state, state_since=UTC_NOW,
            created_at=UTC_NOW, next_check_at=first_check_at, address_source=new.address_source,
            lp=new.lp, threshold=new.threshold, price=new.price, edge_percent=new.edge_percent,
            last_value=new.last_value,
        )
        self.rows.append(row)
        return row

    async def for_person(self, person):
        return list(self.rows)


class Chain:
    def __init__(self, found):
        self.found = found

    async def read(self, address, kind, chain):
        return self.found


class Prices:
    def __init__(self, up):
        self.up = up

    async def latest(self):
        if not self.up:
            raise OSError("down")
        return {"BTC": PriceObservation("BTC", Decimal("98000.5"), UTC_NOW, "Chainlink")}


def candidate(chain, target, state, price="2674.99"):
    return LpCandidate(chain, target, state, -197404, Decimal(price), Decimal("2156.02"),
                       Decimal("3149.50"), "WETH", "USDC")


READS = {
    "nothing": TargetsRead(),
    "down": TargetsRead(unreachable=("ethereum", "base")),
    "found": TargetsRead(
        lp=(
            candidate("base", V3, AlertState.IN_RANGE),
            candidate("arbitrum", V4, AlertState.OUT_OF_RANGE, "3200"),
        ),
        health=(
            HealthCandidate("base", Decimal("1.43")),
            HealthCandidate("ethereum", Decimal("1.1")),
            HealthCandidate("arbitrum", None),
        ),
        unreachable=("ethereum",),
        incomplete=("base",),
    ),
}
SETTINGS = {
    # Wallets saved, asked in a direct message, alerts allowed, known to the store.
    "one": (SAVED[:1], True, 10, True),
    "none": ((), True, 10, True),
    "several": (SAVED, True, 10, True),
    "channel_at_two": (SAVED[:1], False, 2, True),
    "channel_at_one": (SAVED[:1], False, 1, True),
    "stranger": (SAVED[:1], True, 10, False),
}
REQUESTS = (
    "alert me if my health factor drops below 1.3",
    "me avisa se o health factor cair abaixo de 0,5",
    "me avisa se meu health factor cair",
    "alert me if my health factor on base drops below 1.3",
    "alert me when my LP goes out of range",
    "alert me when my LP position #4558452 goes out of range",
    "alert me when my LP position #99 on base goes out of range",
    "alert me when my LP is within 5% of the edge",
    "alert me when my LP is within 30% of the edge",
    "alert me when my LP is within 90% of the edge",
    "alert me when BTC goes above 100k",
    "alert me when BTC drops below 99000",
    "alert me when BTC hits 70000.5",
    "alert me when ETH goes above 4000",
    "alert me if BTC price drops below",
)


async def conversation(language, settings, found, request, priced=True):
    """Asked, confirmed, asked again, and the first proposal confirmed a second time."""
    wallets, direct, cap, known = settings
    intent = alert_intent(request)
    if intent is None:
        return ["not an alert"]
    flow = alert_requests.AlertRequests(
        alerts.AlertService(Store(cap, known)), Chain(found), cap=cap,
        prices=Prices(found.lp != ()) if priced else None, clock=lambda: UTC_NOW,
    )

    async def ask_again():
        return await flow.propose(
            PERSON, intent, saved_wallets=wallets, language=language, direct=direct
        )

    first = await ask_again()
    if first.proposal is None:
        return [first.text]
    confirmed = await flow.confirm(first.proposal)
    again = await ask_again()
    return [first.text, confirmed, again.text, await flow.confirm(first.proposal)]


async def conversations(language):
    texts = {}
    for name, settings in SETTINGS.items():
        for read, found in READS.items():
            for request in REQUESTS:
                key = f"{name}/{read}/{request}"
                texts[key] = "\n===\n".join(await conversation(language, settings, found, request))
    unpriced = await conversation(language, SETTINGS["one"], READS["found"], REQUESTS[10], False)
    texts["unpriced"] = "\n".join(unpriced)
    return texts


def renderings(text):
    if text:
        return None
    found = {**dict(news_texts()), **dict(catch_up_notes())}
    for language in Language:
        for name, reply in (*fact_texts(language), *fixed_texts(language)):
            found[f"{language}/{name}"] = reply
    for language in AlertLanguage:
        for name, reply in alert_texts(language):
            found[f"alert/{language}/{name}"] = reply
        for name, reply in asyncio.run(conversations(language)).items():
            found[f"alert/{language}/{name}"] = reply
    return found


FUNCTIONS = {
    "catch_up_period": lambda text: period(catchup.catch_up_period(text)),
    "catch_up_request": catch_up,
    "said_by_request": lambda text: said(text, *SAO_PAULO),
    "said_by_request_long_day": lambda text: said(text, *LONG_DAY),
    "suggestion_intent": suggestion,
    "route_claiming": claiming,
    "route_claiming_after_address": lambda text: claiming(text, EARLIER),
    "typed_command": typed_command,
    "alert_language": lambda text: (
        None if alert_requests.alert_language(text, None) is AlertLanguage.ENGLISH else "pt"
    ),
    "alert_language_saved": lambda text: (
        None if alert_requests.alert_language("ok", text) is AlertLanguage.ENGLISH else "pt"
    ),
    "fact_replies": fact_replies_to,
    "renderings": renderings,
}
