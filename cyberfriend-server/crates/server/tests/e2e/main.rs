//! The production processes end to end: fakes at the edges, a real database, and a person at Discord.
//!
//! `TEST_DATABASE_URL` names a database that may be created in. Nothing here reaches the network:
//! Discord is a server on this machine, and a request to a host no scenario scripted fails the turn.
#![allow(clippy::unwrap_used)]

mod harness;

#[allow(dead_code)] // Shared, and used only in part here, as is everything below.
#[path = "../../../adapters/tests/chain/activity_rows.rs"]
mod activity_rows;
#[allow(dead_code)]
#[path = "../admin/browser.rs"]
mod browser;
/// The nodes and price feeds of the chain tests.
#[allow(dead_code)]
#[path = "../../../adapters/tests/chain/support.rs"]
mod chain;
/// Settings, and the log of a test.
#[allow(dead_code)]
#[path = "../composition/support.rs"]
mod composing;
#[allow(dead_code)]
#[path = "../../../postgres/tests/integration/support.rs"]
mod database;
#[path = "../../../adapters/tests/support/discord_wire.rs"]
mod discord_wire;
#[path = "../support/oidc.rs"]
mod oidc;

mod account_consent;
mod account_link;
mod alert_kinds;
mod alert_requests;
mod ask_extraction;
mod capabilities;
mod channel_media;
mod channel_names_and_digest;
mod commands;
mod console_sign_in;
mod corpus_and_privacy;
mod decision_answers;
mod decision_backfill;
mod decision_extraction;
mod defi_follow_up;
mod e2e_budget;
mod facts_and_wallet_follow_up;
mod harness_canary;
mod personal_keys;
mod portfolio;
mod portuguese_fixed_replies;
mod position_alerts;
mod preferred_currency;
mod privacy;
mod privacy_erase;
mod progress_note;
mod richer_facts;
mod said_by;
mod suggestions;
mod trace_features;
mod trace_withdrawal;
mod tracing_notice;
mod usage_api;
mod voice_questions;
mod wallet_activity;
