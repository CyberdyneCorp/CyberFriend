//! Decisions: what a group settled on, recorded where it was said.
//!
//! "What did we decide about the deploy?" is a question about a conclusion, and a conclusion is one
//! line in a long thread: similarity search over windows finds the thread and leaves the reader to
//! find the line. So decisions are extracted once, in the same model call that reads a message for
//! asks, and kept as rows that cite the message they came from.
//!
//! This module holds the vocabulary, the ports and the answer. Extraction is the ask pass's
//! ([`asks::extraction`](super::asks::extraction)); "what did we decide about Y?" is [`answering`].
pub mod answering;
pub mod backfill;
pub mod model;
pub mod ports;
pub mod render;
