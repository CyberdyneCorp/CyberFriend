//! The composed processes over a real database: `TEST_DATABASE_URL` names one that may be created in.
mod ask_closing;
mod backfill_extraction;
/// The database of the store tests.
#[allow(dead_code)]
#[path = "../../../../postgres/tests/integration/support.rs"]
pub mod database;
mod decisions_backfill;
mod deletion_ordering;
mod erasure;
mod facts_live;
mod facts_store;
mod feature_request_triage;
mod live_scope;
mod memory_live;
mod obligations_pipeline;
mod pipeline_e2e;
mod replica;
mod richer_facts_store;
mod stack;
mod support;
mod trace_retention;
mod tracing;
