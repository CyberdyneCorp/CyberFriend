# Porting guide

For whoever ports a module from `src/chatmemory` (Python) to this workspace. The change is described in `openspec/changes/rewrite-backend-in-rust`; delete this file with the Python code.

## Rules

- **Same behavior.** Port what the Python code does, including replies, prompts, SQL and log event names, character for character. If it looks wrong, port it anyway and report it. Do not add features.
- **Tests are part of the module.** `tests/unit/test_foo.py::test_bar` becomes `bar` in a file `foo.rs` below `crates/*/tests/`. A parametrized test becomes one function that loops over all the cases and names the failing one. Never drop a case, weaken an assertion or add `#[ignore]`.
- A test that only makes sense in Python (it inspects source with `ast`, or tests an Alembic downgrade) gets an entry with a specific reason in `parity/not-ported/<area>.toml`. First look for a Rust test of the same guarantee; security guarantees must keep one.
- **Not ported yet is written down.** Never leave `todo!()`, a stub that returns a default, or a swallowed error. Finish the module or say what is missing.

## Where things go

- Every Python module has a declared Rust file with the same path, holding `//! Not ported yet`. `loop.py` is `agent_loop.rs`. Names stay the same unless Rust forbids it.
- `core` does no I/O. `postgres` holds the stores, `adapters` everything else that talks to the outside, `server` the processes.
- Tests go in `crates/<crate>/tests/<area>/<python file>.rs` with a `main.rs` per area. Tests that need PostgreSQL go below a directory named `integration`, and fail without `TEST_DATABASE_URL`.
- Each test `main.rs` starts with `#![allow(clippy::unwrap_used)]`.
- In-memory ports used by more than one test area go in `core::testing`, behind the `testing` feature.

## Conventions

| Python | Rust |
| --- | --- |
| `Protocol` with `async def` | `#[async_trait]` trait, `Send + Sync`, methods return `anyhow::Result<T>`; held as `Arc<dyn Trait>` |
| Exception that a caller catches | `thiserror` enum, returned directly or found with `downcast_ref` |
| Frozen dataclass | struct with public fields; `new` for the required ones, struct update for the rest |
| `StrEnum` | enum with `as_str`, and `parse` where it is read back |
| `frozenset` | `BTreeSet`; `Channels` for channels |
| Ordered `dict` | `IndexMap` |
| `datetime`, `timedelta` | `DateTime<Utc>`, `TimeDelta`; the clock is always injected (`app::clock`) |
| `Decimal` | `rust_decimal::Decimal`; check the rounding mode. Integers of 256 bits need a wider type |
| `structlog` event | `tracing` with the same event name as message and the same fields |
| `re` | `regex`; `fancy-regex` only for lookaround and backreferences |
| `re.match` / `fullmatch` / `$` | anchor with `\A` and `\z`; Python's `$` also matches before a final newline |

Use `core::pytext` for `len`, slices, `split`, `strip`, `casefold` and rounding. Never slice a string by bytes that did not come from a match. `str.title`, `%`-formats, `f"{x:,.2f}"` and `json.dumps` need the same output as in Python.

Comments: keep the ones that explain a reason, shortened. Code has to be readable without knowing the Python version. Functions stay at or below a cognitive complexity of 15. No `unwrap` outside tests; `expect` only for what cannot fail. No `unsafe`.

## Checking

Text functions (anything that reads what a person typed) are compared with Python over a corpus: list them in `parity/areas/<area>.py`, run `parity/export_fixtures.py <area>`, and replay the file as `crates/core/tests/foundation/python_answers.rs` does. A difference is a bug in the port.

    cargo fmt && cargo clippy --all-targets -- -D warnings
    CLIPPY_CONF_DIR=parity/strict cargo clippy -p <crate>    # complexity 15; ignore what only log macros cause
    cargo test -p <crate> --test <area>
    python3 parity/tests.py unit/foo      # names still missing
