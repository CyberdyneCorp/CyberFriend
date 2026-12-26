//! The composition root: the one place where the object graph is assembled.
//!
//! Every other module takes its collaborators as arguments. This one knows the settings and the
//! concrete adapters, so "which model answers" and "which database holds the corpus" are decided
//! once.
//!
//! It fails the process rather than a request: a model that cannot serve an enabled stage, and
//! embeddings of another width than the schema's, are found before anything is served. Federation is
//! the one part that may be missing instead; see [`federation`].
//!
//! What it does not decide is who may read what. The viewer comes from each question's audience, and
//! nothing here takes a wider one.
//!
//! Loops belong to the entrypoints: this module only builds objects.
mod alerts;
mod allowlist;
mod answers;
pub mod bounds;
mod edges;
mod federation;
mod memory;
mod models;
mod notifications;
mod obligations;
mod people;
mod privacy;
mod scope;
mod surface;
mod tools;
mod traces;

pub use alerts::*;
pub use allowlist::*;
pub use answers::*;
pub use edges::*;
pub use federation::*;
pub use memory::*;
pub use models::*;
pub use notifications::*;
pub use obligations::*;
pub use people::*;
pub use privacy::*;
pub use scope::*;
pub use surface::*;
pub use tools::*;
pub use traces::*;
