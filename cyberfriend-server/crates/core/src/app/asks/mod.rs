//! Asks: who asked what of whom, and whether it is still outstanding.
//!
//! "What did people ask me today" and "what do I need to do today" are questions about *state*, not
//! about topical resemblance. Embedding them and hoping the right windows surface is how this
//! feature fails, so obligations are extracted once as conversation arrives and answered afterwards
//! by lookup.
//!
//! The pipeline, in order:
//!
//! - [`candidates`]: which messages are worth a model call at all
//! - [`extraction`]: the model call, against the strict schema in [`prompt`]
//! - [`resolution`]: who the ask fell to, if anybody
//! - [`state`]: open, answered or stale, from observed events only
//! - [`corrections`]: the addressee's own word, which outranks all of the above
//! - [`obligations`]: the viewer-scoped read path
//!
//! and the two ends that make the pipeline reachable from a running process:
//!
//! - [`worker`]: the standing pass the ingest service feeds and reports on
//! - [`answering`]: the front door that claims obligation questions before either retrieval path
//!   sees them
pub mod answering;
pub mod candidates;
pub mod corrections;
pub mod evaluation;
pub mod extraction;
pub mod model;
pub mod obligations;
pub mod ports;
pub mod prompt;
pub mod resolution;
pub mod state;
pub mod worker;
