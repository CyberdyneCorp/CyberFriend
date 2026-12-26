//! The bot against a Discord on this machine: what people write, use and press, and what each of
//! them reads. One file per Python test file; `commands`, `answering` and `texts` hold what those
//! take for granted.
#![allow(clippy::unwrap_used)]

mod accounts;
mod answer_language;
mod answering;
mod ask_closing;
mod channel_listing;
mod chat_indexing;
mod commands;
mod commands_in_dm;
mod confirmation_flow_discord;
mod conversation_memory;
#[path = "../discord/support.rs"]
#[allow(dead_code)]
mod discord;
mod facts_behaviour;
mod formatting_discord;
mod personal_keys;
mod position_alerts_wiring;
mod support;
mod texts;
#[path = "../support/discord_wire.rs"]
mod wire;
