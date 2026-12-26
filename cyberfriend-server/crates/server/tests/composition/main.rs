//! The object graph, the ingest process and the backfill command.
#![allow(clippy::unwrap_used)]

mod architecture;
mod assembly_seam;
mod audit_regressions;
mod audit_round3;
mod backfill_extraction;
mod capabilities_complete;
mod catchup_wiring;
mod composition;
mod config;
mod cyberdyneauth_provisioner;
mod cyberwealth_key_fact;
mod decisions_backfill;
mod erasure;
mod evaluation;
mod facts_behaviour;
mod federation_personal_keys;
mod federation_service_auth;
mod federation_wiring;
mod gateway_ingest;
#[allow(dead_code)] // Shared, and used only in part here.
#[path = "../support/golden_sweep.rs"]
mod golden_sweep;
#[allow(dead_code)]
#[path = "../support/goldens.rs"]
mod goldens;
mod ingesting;
mod integration;
mod langfuse_model_prices;
mod live_scope;
mod loop_invocation;
mod memory_integration;
mod mutating_tools;
mod obligations_wiring;
mod position_alerts_wiring;
mod processes;
mod reasoning_chat;
mod reconcile_wiring;
mod said_by_wiring;
mod scheduled_tasks;
mod scope_and_market_wiring;
/// The adapters' own test servers.
#[allow(dead_code)]
#[path = "../../../adapters/tests/federation/servers.rs"]
mod servers;
mod support;
mod trace_retention;
mod tracing_wiring;
mod transcription_adapter;
mod transport_and_clock_seam;
mod wallet_wiring;
#[path = "../../../adapters/tests/support/discord_wire.rs"]
mod wire;

use integration::database;
