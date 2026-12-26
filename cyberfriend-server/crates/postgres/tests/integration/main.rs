//! The stores against PostgreSQL. Needs `TEST_DATABASE_URL`; each test has its own database.
#![allow(clippy::unwrap_used)]

mod asks_acl;
mod author_search;
mod catchup_retrieval;
mod chat_indexing;
mod citation_links;
mod decisions_backfill;
mod decisions_search;
mod decisions_store;
mod deletion_ordering;
mod documents_acl;
mod erasure;
mod ingest;
mod live_scope;
mod media_store;
mod memory_store;
mod retention;
mod retention_migration;
mod retrieval_acl;
mod support;
mod trace_index;
mod trace_retention;
mod trace_withdrawal_by_asker;
mod voice_ledger;
mod window_rebuild;
mod window_store;
