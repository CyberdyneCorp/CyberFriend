//! Audits the SQL of the crate itself: a statement that returns content without binding the
//! viewer's channel set is easier to catch by reading the SQL than by building the database state
//! that would expose it.
#![allow(clippy::unwrap_used)]

mod asks_sql;
mod citation_links;
mod decisions_sql;
mod memory_sql;
mod sql_audit;
mod sql_predicates;
mod statements;
