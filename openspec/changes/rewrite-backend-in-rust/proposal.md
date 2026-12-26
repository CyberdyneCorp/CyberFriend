# Rewrite the backend in Rust

## Why

CyberFriend runs five Python processes from one image (`migrate`, `ingest`, `bot`, `mcp`, `admin`). The rest of the platform has moved to Rust: Pyloros replaces CyberdyneAuth, and CyberPythia's server (`mnemosyne-server`) replaced its Python backend. Keeping CyberFriend in Python means a second toolchain and a second set of libraries for the same OAuth, MCP and PostgreSQL work.

## What Changes

- Replace `src/chatmemory` (75k lines) with a Rust workspace in `cyberfriend-server/`, one binary with one subcommand per process.
- Port the test suite with it: every Python test has a Rust test of the same name, or an entry with a reason in `parity/not-ported/`. A script checks this in CI.
- Take over the existing PostgreSQL schema (revision 0037) in place. No dump, no re-index, no re-embedding.
- Support Pyloros as the identity provider for console sign-in, account provisioning and federation credentials, through the settings that exist today. CyberdyneAuth keeps working.
- Keep unchanged: commands and replies in Discord, the admin REST API, the MCP tools, environment variable names, stored credentials and tokens, the process split, and the Svelte console.
- **BREAKING** (operators): container commands change from `python -m chatmemory.entrypoints.<name>` to `cyberfriend <name>`.

Non-goals: new features, changes to answers or prompts, a console rewrite, merging the processes, or removing the Python code before cutover.

## Capabilities

### New Capabilities

- `server-runtime`: the binary and its process roles, adoption of an existing database, continuity of stored data and credentials, identity-provider compatibility, and test parity.

### Modified Capabilities

None. Behavior in the existing specs and open changes stays as written, and the Rust server has to meet it.

## Impact

- Code: `cyberfriend-server/` is added next to `src/`. `src/`, `migrations/` and `tests/` stay until the end of the rollback period, because the parity checks need them.
- Database: additive migrations only, so the Python release can start again for a rollback.
- Deployment: Dockerfile, both compose files, CI, the justfile and `docs/`.
- Security: authentication, sessions, sealed keys, egress rules and retrieval scoping are all reimplemented, and need a separate security review before cutover.
