# Tasks

## 1. Parity baseline

- [x] 1.1 Record the Python suite result and the test-name inventory; `parity/tests.py` reports missing Rust tests
- [x] 1.2 Write the fixture exporter for text functions; two runs give identical files
- [x] 1.3 Write the request-by-request comparison for the admin API and MCP server (`parity/compare_admin.py`, `parity/compare_mcp.py`)

## 2. Workspace

- [x] 2.1 Create `cyberfriend-server/` with four crates, pinned toolchain and lints; clippy and tests pass
- [x] 2.2 Port the settings with the same names, defaults and startup refusals; ported config tests pass
- [x] 2.3 Add Rust jobs to CI (format, clippy, tests with PostgreSQL, audit, parity check)

## 3. Core

- [x] 3.1 Domain and ports
- [x] 3.2 Text and intent: language, timespan, routing, facts, currency, alert and suggestion intent; fixtures match
- [x] 3.3 Retrieval, windowing, fusion, disclosure, egress, authorization, audit
- [x] 3.4 Reasoning: contract, gate, loop, stages, evidence, budgets, tracing
- [x] 3.5 Asks, decisions, documents, memory, notifications, schedules, alerts, privacy, erasure, retention, accounts, voice

## 4. PostgreSQL

- [x] 4.1 Baseline from a migrated `0037` database; its schema dump equals Alembic's
- [x] 4.2 Adoption, empty database, and refusal of other revisions; Python starts on an adopted database
- [x] 4.3 Port every store; ported integration tests pass, the ACL and deletion ones first

## 5. Adapters

- [x] 5.1 LLM, embeddings, transcription, tracing
- [x] 5.2 Web, market, chain
- [x] 5.3 MCP client with service and personal credentials; tested against a stateless and a session-based server
- [x] 5.4 Documents: fetcher, parsers, isolated worker
- [x] 5.5 OIDC client and account provisioning
- [x] 5.6 Discord: gateway, ACL, source, bot, views, privacy, accounts

## 6. Server

- [x] 6.1 Admin API, sessions, OIDC sign-in, user area; comparison reports no undocumented difference
- [x] 6.2 MCP server and token commands; comparison reports no undocumented difference
- [x] 6.3 Composition and the five subcommands, `issue-token` and `decisions-backfill`
- [x] 6.4 Pyloros contract test against a real process

## 7. End to end and packaging

- [x] 7.1 Port the end-to-end harness and scenarios; snapshots match
- [ ] 7.2 Dockerfile, compose files, justfile, CI, `docs/` and README
- [x] 7.3 `parity/tests.py` passes with every exception explained
- [x] 7.4 Cognitive complexity at or below 15, or listed with a reason (the list is in `design.md`)
- [ ] 7.5 Security review; every finding fixed or accepted by the owner

## 8. Cutover (each step needs the owner's approval)

- [ ] 8.1 Rehearse on a copy of production
- [ ] 8.2 Dump and restore elsewhere; row counts match
- [ ] 8.3 Deploy and verify
- [ ] 8.4 After a week, delete the Python code
