"""Reconciliation: repairing what the gateway never told us.

A deletion that happens while the process is down is not replayed on
reconnect -- the event is simply lost. Absence from a re-read of live history
is the only evidence it happened, which is what these tests exercise.
"""

from __future__ import annotations

from collections.abc import AsyncIterator, Mapping, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta

import pytest

from chatmemory.adapters.discord.source import (
    DiscordChatSource,
    DiscordHistoryReader,
    HistoryPage,
    Reconciler,
    reconcile_window,
)
from chatmemory.domain.identity import ChannelRef, PersonRef
from chatmemory.domain.messages import Message

CH = ChannelRef("discord", 100)
NOW = datetime(2026, 9, 13, 12, 0, tzinfo=UTC)
SINCE = NOW - timedelta(hours=24)
AUTHOR = PersonRef("discord", 7)


def msg(mid: int, content: str = "hi", edited: datetime | None = None) -> Message:
    """Message `mid`, posted `100 - mid` minutes ago.

    Higher id means newer, as snowflake ids do: the backfill cursor walks ids
    and would page the wrong way if the two orders disagreed.
    """
    return Message(
        platform_message_id=mid,
        channel=CH,
        author=AUTHOR,
        content=content,
        created_at=NOW - timedelta(minutes=100 - mid),
        edited_at=edited,
    )


class FakeHistory:
    """What the platform currently says the channel contains."""

    def __init__(self, messages: Sequence[Message]) -> None:
        self.messages = sorted(messages, key=lambda m: -m.platform_message_id)

    async def history_page(
        self, channel: ChannelRef, before_message_id: int | None, limit: int
    ) -> HistoryPage:
        candidates = [
            m
            for m in self.messages
            if before_message_id is None or m.platform_message_id < before_message_id
        ]
        page = candidates[:limit]
        return HistoryPage(
            messages=page,
            oldest_id=page[-1].platform_message_id if page else None,
            oldest_at=page[-1].created_at if page else None,
            is_last=len(page) < limit,
        )

    async def message(self, channel: ChannelRef, message_id: int) -> Message | None:
        return next((m for m in self.messages if m.platform_message_id == message_id), None)


class FakeLedger:
    def __init__(
        self,
        revisions: Mapping[int, datetime],
        threads: Mapping[int, Mapping[int, datetime]] | None = None,
    ) -> None:
        self.revisions = dict(revisions)
        self.threads = dict(threads or {})
        self.asked_since: datetime | None = None

    async def stored_revisions(
        self, channel: ChannelRef, since: datetime
    ) -> Mapping[int, datetime]:
        self.asked_since = since
        return dict(self.revisions)

    async def stored_thread_revisions(
        self, channel: ChannelRef, since: datetime
    ) -> Mapping[int, Mapping[int, datetime]]:
        return self.threads


class FakeSink:
    def __init__(self) -> None:
        self.edited: list[Message] = []
        self.deleted: list[int] = []

    async def handle_edit(self, message: Message) -> None:
        self.edited.append(message)

    async def handle_delete(
        self, platform_message_id: int, at: datetime | None = None
    ) -> None:
        self.deleted.append(platform_message_id)


def build(
    live: Sequence[Message], stored: Mapping[int, datetime], page_size: int = 100
) -> tuple[Reconciler, FakeSink, FakeLedger]:
    sink, ledger = FakeSink(), FakeLedger(stored)
    reconciler = Reconciler(
        source=FakeHistory(live),
        ledger=ledger,
        sink=sink,
        page_size=page_size,
        now=lambda: NOW,
    )
    return reconciler, sink, ledger


async def test_message_deleted_while_offline_is_tombstoned() -> None:
    live = [msg(1), msg(3)]
    stored = {m: msg(m).revision for m in (1, 2, 3)}
    reconciler, sink, ledger = build(live, stored)

    report = await reconciler.reconcile(CH, SINCE)

    assert sink.deleted == [2]
    assert report.deleted == 1


async def test_message_edited_while_offline_is_reapplied() -> None:
    edited_at = NOW - timedelta(minutes=5)
    live = [msg(1, content="after", edited=edited_at)]
    reconciler, sink, ledger = build(live, {1: msg(1).revision})

    await reconciler.reconcile(CH, SINCE)

    assert [m.content for m in sink.edited] == ["after"]


async def test_message_posted_while_offline_is_captured() -> None:
    """The same comparison catches a message we never saw at all."""
    reconciler, sink, ledger = build([msg(1), msg(2)], {1: msg(1).revision})

    await reconciler.reconcile(CH, SINCE)

    assert [m.platform_message_id for m in sink.edited] == [2]
    assert sink.deleted == []


async def test_unchanged_history_is_left_alone() -> None:
    """The steady state must be free: reconciliation runs on every channel."""
    live = [msg(1), msg(2)]
    reconciler, sink, ledger = build(live, {m.platform_message_id: m.revision for m in live})

    report = await reconciler.reconcile(CH, SINCE)

    assert (sink.edited, sink.deleted) == ([], [])
    assert (report.updated, report.deleted) == (0, 0)


async def test_history_is_paged_backwards_until_the_lookback_boundary() -> None:
    live = [msg(i) for i in range(1, 8)]  # ids 1..7, oldest to newest
    reconciler, sink, ledger = build(live, {}, page_size=2)

    report = await reconciler.reconcile(CH, NOW - timedelta(minutes=96))

    # Only messages inside the lookback are examined; older ones are another
    # pass's problem, and re-reading a whole channel would not be affordable.
    assert report.scanned == 4
    assert sorted(m.platform_message_id for m in sink.edited) == [4, 5, 6, 7]


async def test_the_ledger_is_asked_for_the_same_window_that_was_scanned() -> None:
    """Absence *before* the lookback is not evidence of deletion.

    If the ledger returned messages older than the scanned history, every one
    of them would look deleted -- reconciliation would erase the archive it
    exists to protect.
    """
    reconciler, sink, ledger = build([msg(7)], {7: msg(7).revision})
    await reconciler.reconcile(CH, SINCE)
    assert ledger.asked_since == SINCE
    assert sink.deleted == []


def test_reconcile_window_looks_back_from_now() -> None:
    assert reconcile_window(timedelta(hours=6), NOW) == NOW - timedelta(hours=6)


# --- what looks deleted and is not --------------------------------------
#
# Withdrawing a message is not undone by finding it again, so each of these
# lost content that was still on Discord. They run the real source over a fake
# channel: the losses came from what the source leaves out of a page, which a
# fake source would not leave out.

THREAD = 555


@dataclass
class Author:
    id: int = 7
    bot: bool = False


@dataclass
class Place:
    id: int = CH.platform_channel_id
    parent_id: int | None = None


@dataclass
class Raw:
    id: int
    author: Author = field(default_factory=Author)
    channel: Place = field(default_factory=Place)
    content: str = "hi"
    edited_at: datetime | None = None
    mentions: list[Author] = field(default_factory=list)
    reference: None = None

    @property
    def created_at(self) -> datetime:
        return NOW - timedelta(minutes=5000 - self.id) / 10


class PlatformError(Exception):
    def __init__(self, status: int, code: int) -> None:
        self.status, self.code = status, code


class FakeChannel:
    """A channel or thread as discord.py offers it. `unlisted` ids exist, but
    history does not mention them."""

    def __init__(self, *messages: Raw, unlisted: tuple[int, ...] = ()) -> None:
        self.messages = {m.id: m for m in messages}
        self.unlisted = unlisted
        self.asked: list[int] = []
        self.failure: Exception = PlatformError(404, 10008)

    async def history(
        self, *, limit: int, before: object | None, oldest_first: bool
    ) -> AsyncIterator[Raw]:
        assert not oldest_first
        end = getattr(before, "id", None)
        listed = [i for i in self.messages if i not in self.unlisted]
        older = [i for i in listed if end is None or i < end]
        for message_id in sorted(older, reverse=True)[:limit]:
            yield self.messages[message_id]

    async def fetch_message(self, message_id: int, /) -> Raw:
        self.asked.append(message_id)
        if message_id not in self.messages:
            raise self.failure
        return self.messages[message_id]


def over_discord(
    places: Mapping[int, FakeChannel], ledger: FakeLedger, max_pages: int = 20
) -> tuple[Reconciler, FakeSink]:
    sink = FakeSink()
    source = DiscordChatSource(DiscordHistoryReader(places.get))  # type: ignore[arg-type]
    return Reconciler(source, ledger, sink, max_pages=max_pages, now=lambda: NOW), sink


def revisions(messages: Sequence[Raw]) -> dict[int, datetime]:
    return {m.id: m.created_at for m in messages}


async def test_a_bot_message_does_not_make_older_messages_look_deleted() -> None:
    """A page of 100 with a bot in it keeps 99, which read as the last page."""
    people = [Raw(i) for i in range(4000, 4250)]
    channel = FakeChannel(*people, Raw(4250, author=Author(9, bot=True)))
    reconciler, sink = over_discord({100: channel}, FakeLedger(revisions(people)))

    report = await reconciler.reconcile(CH, SINCE)

    assert (sink.deleted, sink.edited) == ([], [])
    assert report.scanned == 250
    assert channel.asked == [], "the whole span was read, so nothing was in doubt"


async def test_a_page_with_only_bot_messages_is_not_the_end_of_history() -> None:
    people = [Raw(i) for i in range(4000, 4010)]
    bots = [Raw(i, author=Author(9, bot=True)) for i in range(4100, 4200)]
    reconciler, sink = over_discord(
        {100: FakeChannel(*people, *bots)}, FakeLedger(revisions(people))
    )

    report = await reconciler.reconcile(CH, SINCE)

    assert (sink.deleted, report.scanned) == ([], 10)


async def test_messages_beyond_the_last_page_read_are_left_alone() -> None:
    people = [Raw(i) for i in range(4000, 4300)]
    channel = FakeChannel(*people)
    reconciler, sink = over_discord({100: channel}, FakeLedger(revisions(people)), max_pages=2)

    report = await reconciler.reconcile(CH, SINCE)

    assert (sink.deleted, report.scanned, channel.asked) == ([], 200, [])


async def test_messages_in_a_thread_are_compared_with_the_thread() -> None:
    """The channel's history does not list them, though they are stored under
    the channel: every one used to be withdrawn by the next pass."""
    place = Place(THREAD, parent_id=CH.platform_channel_id)
    threaded = [Raw(i, channel=place) for i in range(4000, 4010)]
    places = {100: FakeChannel(Raw(3999)), THREAD: FakeChannel(*threaded)}
    stored = {**revisions(threaded), 4010: NOW}
    ledger = FakeLedger(revisions([Raw(3999)]), {THREAD: stored})
    reconciler, sink = over_discord(places, ledger)

    report = await reconciler.reconcile(CH, SINCE)

    assert sink.deleted == [4010], "only the one that is gone from the thread"
    assert (sink.edited, report.scanned) == ([], 11)


async def test_an_archived_thread_that_cannot_be_read_is_left_alone() -> None:
    ledger = FakeLedger({}, {THREAD: {4000: NOW}})
    reconciler, sink = over_discord({100: FakeChannel()}, ledger)

    await reconciler.reconcile(CH, SINCE)

    assert sink.deleted == []


async def test_a_message_history_omits_is_kept_when_the_platform_still_has_it() -> None:
    people = [Raw(i) for i in range(4000, 4003)]
    channel = FakeChannel(*people, unlisted=(4001,))
    reconciler, sink = over_discord({100: channel}, FakeLedger(revisions(people)))

    await reconciler.reconcile(CH, SINCE)

    assert (channel.asked, sink.deleted) == ([4001], [])


async def test_a_message_posted_during_the_pass_is_kept() -> None:
    """Live capture stores while the pass reads. What is stored is read first,
    so a message arriving in between is live and not yet stored, never the
    other way round."""
    channel = FakeChannel(Raw(4000))
    ledger = FakeLedger(revisions([Raw(4000)]))

    class Posting(FakeChannel):
        async def history(
            self, *, limit: int, before: object | None, oldest_first: bool
        ) -> AsyncIterator[Raw]:
            async for message in channel.history(
                limit=limit, before=before, oldest_first=oldest_first
            ):
                yield message
            ledger.revisions[4001] = NOW

    posting = Posting(Raw(4000), Raw(4001))
    reconciler, sink = over_discord({100: posting}, ledger)

    await reconciler.reconcile(CH, SINCE)

    assert (sink.deleted, posting.asked) == ([], [])


@pytest.mark.parametrize(("status", "code"), [(404, 10003), (403, 50001), (500, 0)])
async def test_only_unknown_message_is_an_answer(status: int, code: int) -> None:
    """An unreachable channel or a failing platform says nothing about the message."""
    channel = FakeChannel(Raw(4000))
    channel.failure = PlatformError(status, code)
    ledger = FakeLedger({3999: NOW, **revisions([Raw(4000)])})
    reconciler, sink = over_discord({100: channel}, ledger)

    with pytest.raises(PlatformError):
        await reconciler.reconcile(CH, SINCE)

    assert sink.deleted == []


async def test_a_message_edited_to_hold_a_personal_fact_is_withdrawn() -> None:
    """It still exists, but not as something we may keep."""
    channel = FakeChannel(Raw(4000, content="my email is leo@x.com"))
    reconciler, sink = over_discord({100: channel}, FakeLedger(revisions([Raw(4000)])))

    await reconciler.reconcile(CH, SINCE)

    assert sink.deleted == [4000]
