//! The bot process as it is composed, over fakes for its edges and a Discord on this machine.
#![allow(clippy::unwrap_used)]

mod accounts;
mod assembly_seam;
mod confirmation_flow;
mod external_routing;
mod feature_request_news;
#[allow(dead_code)] // Shared, and used only in part here.
#[path = "../composition/ingesting.rs"]
mod ingesting;
mod integration;
mod live_scope;
mod media_capture;
mod notifications_wiring;
mod position_alerts_wiring;
mod privacy_view;
mod processes;
mod running;
mod scheduled_tasks;
mod scope_and_market_wiring;
#[allow(dead_code)]
#[path = "../composition/support.rs"]
mod support;
#[path = "../../../adapters/tests/support/discord_wire.rs"]
mod wire;
