//! Ports of the unit tests of extraction and of the rules around the archive. One file per Python
//! test file.
#![allow(clippy::unwrap_used)]

mod accounts;
mod ask_closing;
mod asks_candidates;
mod asks_corrections;
mod asks_evaluation;
mod asks_extraction;
mod asks_obligations;
mod asks_prompt;
mod asks_resolution;
mod asks_state;
mod backfill_extraction;
mod channel_listing;
mod chat_indexing;
mod decision_extraction;
mod decisions_backfill;
mod erasure;
mod facts;
mod feature_requests;
mod ingest;
mod live_scope;
mod logs;
mod notifications;
mod obligations_wiring;
mod optout;
mod privacy_view;
mod python_answers;
mod runtime_configuration;
mod tracing_notice;
mod usage;
mod voice_questions;
