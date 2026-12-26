//! Calling other teams' MCP servers. One file per Python test file, and `wire` for the transport.
#![allow(clippy::unwrap_used)]

mod authorization;
mod confirmation_flow;
mod egress_soundness;
mod federation_client;
mod federation_personal_keys;
mod federation_registry;
mod federation_routing;
mod federation_service_auth;
mod invoker;
mod mutating_tools;
mod servers;
mod support;
mod tool_calling;
mod tool_effect_injection;
mod wire;
