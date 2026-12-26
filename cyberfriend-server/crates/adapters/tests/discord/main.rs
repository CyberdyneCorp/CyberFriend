//! Ports of the unit tests of the connection to Discord. One file per Python test file; what
//! discord.py used to do for us is in `connection`, `interactions`, `limits` and `permissions`.
#![allow(clippy::unwrap_used)]

mod account_link_notices;
mod accounts;
mod acl;
mod acl_cache_invalidation;
mod alert_discord;
mod asker_context;
mod capabilities_complete;
mod channel_listing;
mod connection;
mod discord_names;
mod erasure;
mod external_routing;
mod facts_forget_and_destination;
mod feature_requests;
mod formatting;
mod formatting_discord;
mod gateway;
mod gateway_acl;
mod interactions;
mod live_scope;
mod media_capture;
mod notice;
mod notifications_message;
mod permissions;
mod personal_keys;
mod privacy_view;
mod provenance_rendering;
mod source;
mod source_reconcile;
mod support;
mod tracing_notice;
mod voice_questions;
#[path = "../support/discord_wire.rs"]
mod wire;
