#!/usr/bin/env python3
"""Record what the Python release's chain arithmetic, ABI decoding and figures answer.

Rust replays them in `crates/adapters/tests/chain/python_answers.rs`. The inputs are drawn with a
fixed seed, so the output is stable. Run with the Python release installed.

One list per function; a case is its arguments and then the answer. Numbers are strings, bytes are
hex, and null is a call that raised.

    parity/export_chain_fixtures.py     writes crates/adapters/tests/fixtures/chain.json
"""

import json
import random
from collections.abc import Callable
from decimal import Decimal
from pathlib import Path

from chatmemory.adapters.chain import abi, liquidity_math
from chatmemory.adapters.chain.positions_render import amount, fee_tier
from chatmemory.adapters.chain.watch import health_reading
from chatmemory.adapters.market.quotes import figure, money
from chatmemory.adapters.web.results import clean, clip, link

OUTPUT = Path(__file__).resolve().parents[1] / "crates/adapters/tests/fixtures/chain.json"
RANDOM = random.Random(20260901)
MAX_TICK = 887_272
UINT256 = 1 << 256

FORMATS = ("f", ",f", ".0f", ".2f", ",.2f", ",.4f", ".4g", ".6g", ".2e", ".2%")
FRAGMENTS = (
    "https://", "http://", "HTTPS://", "ftp://", "example.test", "/a b", "/path?q=1#x", "//",
    " ", "\n", "&amp;", "&lt;b&gt;", "&#39;", "&#x1F600;", "&nbsp;", "&notit;", "&copy", "&#0;",
    "&#x110000;", "&bogus;", "<b>", "</b>", "<br/>", "<", ">", "&", "é", "🙂", "word", "[::1]",
    "user@host", ":443", "ℂ", "\u00a0", "\x85",
)


def uint(bits: int) -> int:
    """An integer of any size up to `bits`, small ones as likely as large ones."""
    return RANDOM.getrandbits(RANDOM.randint(1, bits))


def tick() -> int:
    return RANDOM.randint(-MAX_TICK, MAX_TICK)


def number() -> Decimal:
    digits = RANDOM.randint(1, RANDOM.choice((3, 12, 28, 45)))
    whole = RANDOM.randint(-(10**digits), 10**digits)
    if RANDOM.random() < 0.3:
        whole *= 10 ** RANDOM.randint(1, 6)
    return Decimal(whole).scaleb(RANDOM.randint(-digits - 6, 6))


def price() -> Decimal:
    """Within the 28 digits past which Python's `quantize` raises."""
    return Decimal(uint(60)).scaleb(-RANDOM.randint(0, 12))


def decimals() -> int:
    return RANDOM.choice((0, 2, 6, 8, 18, 18, 24))


def range_and_price() -> tuple[int, int, int]:
    """A square-root price below, in or above a range."""
    lower, upper = sorted(RANDOM.sample(range(-MAX_TICK, MAX_TICK), 2))
    at = RANDOM.randint(max(lower - 5000, -MAX_TICK), min(upper + 5000, MAX_TICK))
    root = liquidity_math.sqrt_price_at_tick(at) * 2**96
    return int(root), lower, upper


def hexed(data: bytes) -> str:
    return data.hex()


def words(*values: int) -> bytes:
    return b"".join((v % UINT256).to_bytes(32, "big") for v in values)


def returned() -> bytes:
    """What Multicall3 answers, now and then cut short."""
    elements = []
    for _ in range(RANDOM.randint(0, 5)):
        data = RANDOM.randbytes(RANDOM.choice((0, 4, 32, 40, 96)))
        padding = bytes(-len(data) % 32)
        elements.append(words(RANDOM.randint(0, 1), 64, len(data)) + data + padding)
    offsets, position = [], 32 * len(elements)
    for element in elements:
        offsets.append(position)
        position += len(element)
    whole = words(32, len(elements), *offsets) + b"".join(elements)
    return cut(whole)


def cut(data: bytes) -> bytes:
    return data[: RANDOM.randint(0, len(data))] if RANDOM.random() < 0.3 else data


def address_array() -> bytes:
    values = [uint(256) for _ in range(RANDOM.randint(0, 5))]
    return cut(words(32, len(values), *values))


def text_answer() -> bytes:
    text = RANDOM.choice((b"USDC", b"USD\xe2\x82\xae0", b"", b"bad \xff\xc3", b"A" * 40))
    if len(text) <= 32 and RANDOM.random() < 0.4:
        return text.ljust(32, b"\0")
    return cut(words(32, len(text)) + text + bytes(-len(text) % 32))


def account() -> bytes:
    health = RANDOM.choice((UINT256 - 1, uint(64), uint(200)))
    return words(uint(80), RANDOM.choice((0, uint(80))), uint(80), 8250, 7800, health)


def account_figures(raw: bytes) -> list[str | None]:
    read = health_reading(raw)
    health = read.health_factor
    return [str(read.collateral_usd), str(read.debt_usd), None if health is None else str(health)]


def openable(url: str) -> str:
    """`link`, but "" where Python raises: a bracket that holds no IPv6 address."""
    try:
        return link(url)
    except ValueError:
        return ""


def markup() -> str:
    return "".join(RANDOM.choices(FRAGMENTS, k=RANDOM.randint(1, 7)))


def arithmetic(a: Decimal, b: Decimal) -> list[str]:
    return [str(a + b), str(a - b), str(a * b), str(a / b) if b else ""]


def formats(value: Decimal) -> list[str]:
    return [str(value), *(f"{value:{spec}}" for spec in FORMATS)]


def optional_hex(results: list[bytes | None]) -> list[str | None]:
    return [None if r is None else hexed(r) for r in results]


def calls() -> list[tuple[str, str]]:
    def one() -> tuple[str, str]:
        return "0x" + RANDOM.randbytes(20).hex(), "0x" + RANDOM.randbytes(RANDOM.randint(0, 70)).hex()

    return [one() for _ in range(RANDOM.randint(0, 4))]


Case = tuple[int, Callable[[], tuple], Callable[..., object]]
CASES: dict[str, Case] = {
    "sqrt_price_at_tick": (60, lambda: (tick(),), liquidity_math.sqrt_price_at_tick),
    "sqrt_price_from_x96": (40, lambda: (uint(160),), liquidity_math.sqrt_price_from_x96),
    "amounts": (
        80,
        lambda: (uint(128), *range_and_price()),
        lambda *a: [str(held) for held in liquidity_math.amounts(*a)],
    ),
    "price_at_tick": (
        60, lambda: (tick(), decimals(), decimals()), liquidity_math.price_at_tick,
    ),
    "price_from_sqrt": (
        40, lambda: (uint(160), decimals(), decimals()), liquidity_math.price_from_sqrt,
    ),
    "fees_owed": (80, lambda: (uint(256), uint(256), uint(128)), liquidity_math.fees_owed),
    "whole": (60, lambda: (uint(256), decimals()), liquidity_math.whole),
    "apy_from_ray": (40, lambda: (uint(93),), liquidity_math.apy_from_ray),
    "account": (60, lambda: (account(),), account_figures),
    "uint": (20, lambda: (uint(256),), abi.uint),
    "int": (20, lambda: (tick(),), abi.uint),
    "int24": (40, lambda: (uint(256),), lambda word: abi.signed(word, 24)),
    "as_address": (20, lambda: (uint(256),), abi.as_address),
    "aggregate3": (30, lambda: (calls(),), abi.aggregate3),
    "words": (
        20, lambda: (RANDOM.randbytes(RANDOM.randint(0, 100)),),
        lambda data: [str(word) for word in abi.words(data)],
    ),
    "decode_aggregate3": (
        60, lambda: (returned(),), lambda data: optional_hex(abi.decode_aggregate3(data)),
    ),
    "decode_address_array": (40, lambda: (address_array(),), abi.decode_address_array),
    "decode_string": (40, lambda: (text_answer(),), abi.decode_string),
    "arithmetic": (150, lambda: (number(), number()), arithmetic),
    "formats": (200, lambda: (number(),), formats),
    "amount": (100, lambda: (abs(number()),), amount),
    "figure": (60, lambda: (abs(number()),), figure),
    "money": (60, lambda: (price(),), money),
    "fee_tier": (20, lambda: (RANDOM.choice((100, 500, 3000, 10_000, uint(24))),), fee_tier),
    "clean": (150, lambda: (markup(),), clean),
    "link": (150, lambda: (markup(),), openable),
    "clip": (40, lambda: (markup(), RANDOM.randint(0, 30)), lambda t, n: list(clip(t, n))),
}


def plain(value: object) -> object:
    if isinstance(value, bytes):
        return hexed(value)
    if isinstance(value, Decimal) or (isinstance(value, int) and not isinstance(value, bool)):
        return str(value)
    return value


def record(draw: Callable[[], tuple], call: Callable[..., object]) -> list[object]:
    arguments = draw()
    try:
        answer = call(*arguments)
    except (ValueError, IndexError):
        answer = None
    return [*map(plain, arguments), plain(answer)]


def main() -> None:
    blocks = []
    for name, (count, draw, call) in CASES.items():
        lines = [json.dumps(record(draw, call), ensure_ascii=False) for _ in range(count)]
        blocks.append(f'"{name}": [\n' + ",\n".join(lines) + "\n]")
    OUTPUT.write_text("{\n" + ",\n".join(blocks) + "\n}\n")
    print(f"{sum(count for count, *_ in CASES.values())} cases of {len(CASES)} functions")


if __name__ == "__main__":
    main()
