# Design

## Context

Measured on 2026-12-25: 74.7k lines of Python source, 87k lines of tests, 36 Alembic revisions (head `0037`), 455 spec requirements. The suite passes on `main`: 5,914 passed, 51 skipped (live endpoints and opted-in goldens).

CyberPythia's rewrite (`openspec/changes/rewrite-backend-in-rust` in that repository) is the model: a workspace beside the Python code, schema adoption, and parity checks against the running Python release. CyberFriend is about five times its size, and differs in one way that matters: most behavior is text handling (intent routing, facts, dates, replies in two languages) rather than CRUD.

## Decisions

### D1. Four crates along the existing layers

- `cyberfriend-core`: `domain/`, `ports/`, `app/`. No I/O.
- `cyberfriend-postgres`: `adapters/store/`, migrations.
- `cyberfriend-adapters`: Discord, chain, market, web, MCP client, LLM, documents, tracing, accounts, OIDC client.
- `cyberfriend-server`: admin API, MCP server, configuration, composition, the binary.

Python enforces "no platform SDK in the core" with a lint; here the crate graph enforces it. Two Python edges point the wrong way (`app -> admin`, `adapters/store -> admin`); the shared types move to `core`.

### D2. The stack Pyloros and CyberPythia use

axum 0.8, tokio, sqlx 0.9, reqwest with rustls, jsonwebtoken 12, rmcp, tracing. Added here: `twilight` for Discord, `tiktoken-rs`, `chrono-tz`, `rust_decimal`.

`twilight` rather than `serenity`: its HTTP client and gateway accept another base URL, so the end-to-end tests can put a fake Discord behind the production process, as `tests/e2e/harness/discord_wire.py` does today.

Only its gateway is used. REST calls go through a small client on `reqwest`: `twilight-http` logs request paths, which contain interaction tokens, does not retry on server errors, and hides the status of answers that are not JSON.

### D3. Processes stay separate

One binary, five subcommands. Unlike Mnemosyne they are not merged: `admin` and `mcp` are public and must not hold the Discord token, and `ingest` must have exactly one replica.

### D4. Schema adoption

The baseline migration is generated from the schema revision `0037` produces, not from models. `cyberfriend migrate`, under an advisory lock:

- `alembic_version` is `0037`: record the baseline as applied, then run newer migrations.
- No tables: run everything.
- Anything else: stop, naming the found and required revisions.

`alembic_version` stays, and new migrations only add, so rollback needs only the previous image.

### D5. SQL is carried over, not rewritten

Retrieval scoping lives in SQL and is the main security property. Statements are copied with parameters renumbered, and are checked at run time by the ported ACL tests against PostgreSQL. No ORM or query builder.

### D6. Pyloros

Pyloros keeps CyberdyneAuth's paths, scopes and claims, so it is selected by setting the issuer. Checked against its source:

| CyberFriend needs | Pyloros |
| --- | --- |
| Discovery, JWKS, RS256, `type: access` | Same |
| `roles` as `<client_id>:<role>` in the access token | Same |
| `POST /api/v1/users/provision`, scope `users:provision`, 202 | Same |
| `client_credentials`, `client_secret_basic` | Same |
| `refresh_expires_in` in the token response | Not sent. Already optional here; the 30-day default applies |

A contract test runs the sign-in, provisioning and service-token flows against a real Pyloros process when `PYLOROS_BIN` is set.

### D7. CyberPythia

Mnemosyne is reached like any federated MCP server (`FEDERATION_SERVERS`, with a `FEDERATION_AUTH_<NAME>_*` credential). Its Rust server is stateless: JSON responses, no `mcp-session-id`, 405 on `GET /mcp`. The MCP client is tested against that shape as well as a session-based one.

### D8. Parity

1. **Test names.** `parity/tests.py` compares Python test names with Rust ones and fails on a missing one that `parity/not-ported/` does not explain.
2. **Fixtures.** `parity/export_fixtures.py` runs Python text functions over a corpus and saves the answers; Rust replays them. The corpus is every string literal in the Python tests, which covers the phrases each function was written for.
3. **Black box.** The admin API and MCP server are compared request by request over one copied database.

Known traps:

| Python | Risk in Rust |
| --- | --- |
| `len` and slices count characters | Byte slicing panics or cuts elsewhere |
| `re` lookaround and backreferences | `regex` has neither; `fancy-regex` only where needed |
| `casefold`, NFKD folding | `to_lowercase` differs for `ß` and some others |
| `Decimal` context and rounding | Money strings change in the last digit |
| `round()` rounds half to even | Off by one in rendered figures |
| `json.dumps` spacing and ASCII escaping | Hashes and prompts change |
| Dataclass equality, frozen sets | Ordering must not leak into output |

### D9. Documents

Parsing stays in a child process with resource limits: the binary runs itself with a hidden `parse-document` subcommand and a cleared environment. PDF text will not be identical to `pypdf`; the requirement is that the content tests pass, and stored documents are not parsed again.

### D10. What history says about a deletion

A message missing from the history Discord returns is a candidate for deletion, not a deletion. Tombstones are permanent, and history leaves messages out for reasons other than deletion: threads, a permission we lost, a page limit, a race. So each candidate is asked for by id, and only the answer "unknown message" deletes it. Any other error ends the pass for that place without deleting anything. The cost is one request per deleted message.

The frequent pass covers 24 hours. A second one covers everything stored, at each start and then daily, because the gateway never sends a missed deletion again.

### D11. Complexity

The limit is 15 per function (`parity/strict/`), measured without the logging macros, which clippy counts by their expansion. One function is above it: `Bot::run_command` (18), a flat `match` with one arm per slash command. Splitting it would hide the list of commands and make nothing easier to read.

## Risks / Trade-offs

- [A behavior difference is missed] -> three parity layers, then a rehearsal on a copy of production. Accepted differences go to `docs/compatibility.md`.
- [Both releases run at once and ingest twice] -> Python is stopped first; `ingest` also takes a PostgreSQL advisory lock.
- [`chrono` and `chrono-tz` are unmaintained since 2026-09-14 (RUSTSEC-2026-0543, RUSTSEC-2026-0555)] -> no known vulnerability, so the port keeps them. The time zone rules are compiled in and no longer updated: if a zone people use changes its rules, local times are wrong until the library is replaced (`jiff` is the candidate). Replace it in a change of its own after the cutover.
- [Python keeps changing during the port] -> the test-name check fails when a new Python test has no Rust counterpart.
- [Security code is reimplemented] -> separate review of auth, sessions, sealing, egress and scoping before cutover.

## Migration Plan

1. Rehearse on a copy of the production database.
2. Dump, and prove that the dump restores.
3. Stop the Python containers, deploy the new image with the same variables.
4. Check readiness, a question in a channel and in a DM, console sign-in and an MCP call.
5. After a week, delete the Python code.

**Rollback:** deploy the previous image. Steps 2 to 5 change production and each needs the owner's approval.
