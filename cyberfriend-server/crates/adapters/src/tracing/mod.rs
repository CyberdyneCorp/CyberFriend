//! Langfuse, called over its HTTP API.
//!
//! No SDK: that would own a background thread, a queue and a flush policy, and the one property
//! this adapter must have (a slow or dead destination costs an operator a trace and never costs a
//! requester an answer) would belong to somebody else's scheduler. One request with a timeout is a
//! property you can read off the code.
pub mod langfuse;
pub mod langfuse_models;
pub mod langfuse_usage;
mod project;

pub use project::LangfuseProject;
