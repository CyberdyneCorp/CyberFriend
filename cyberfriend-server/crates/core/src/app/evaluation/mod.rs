//! Measurement instruments for retrieval quality.
//!
//! Nothing in here runs in the bot or the ingest process. It exists so that "does retrieval find
//! the *right* messages" has an answer that is a number, computed by code that is itself tested.
pub mod scoring;
