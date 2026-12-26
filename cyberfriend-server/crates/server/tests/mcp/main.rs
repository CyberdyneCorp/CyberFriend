//! CyberFriend as an MCP server.
//!
//! The tests below `integration` need a PostgreSQL server in `TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used)]

mod acl_cache_invalidation;
mod audit_round3;
mod integration;
mod mcp_arguments;
mod mcp_auth;
mod mcp_entrypoint;
mod mcp_server_app;
mod mcp_tokens_stay_secret;
mod mcp_tools;
mod scope_and_market_wiring;
mod support;
mod token_migration;

#[allow(dead_code)]
#[path = "../../../postgres/tests/integration/support.rs"]
mod database;

#[path = "../../../adapters/tests/support/discord_wire.rs"]
mod wire;
