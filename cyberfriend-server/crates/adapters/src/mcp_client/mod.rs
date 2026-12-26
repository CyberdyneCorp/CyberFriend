//! CyberFriend as an MCP *client*: reaching out to other teams' servers.
//!
//! Not to be confused with the inbound surface, where CyberFriend is the server. The two are named
//! apart because conflating "tools we offer" with "tools we use" is how an external server's tool
//! ends up trusted like our own.
//!
//! Read in dependency order:
//!
//! - [`config`]: what an operator allowed, validated at load
//! - [`session`]: the thin edge against one real server, over [`http`]
//! - [`registry`]: allowlist and discovery make the callable surface
//! - [`routing`]: which of those a single run may see
//! - [`client`]: connecting, calling, timing out, degrading
//! - [`personal_auth`], [`service_auth`]: whose credential a connection carries
//! - [`invoker`]: the guarded door: authorize, invoke, audit
pub mod client;
pub mod config;
mod http;
pub mod invoker;
pub mod personal_auth;
pub mod registry;
pub mod routing;
pub mod service_auth;
pub mod session;
