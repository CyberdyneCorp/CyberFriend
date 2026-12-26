//! Language models behind any OpenAI-compatible endpoint.
//!
//! The base URL is configuration, so the same binary runs against OpenAI, a LiteLLM proxy or a
//! self-hosted gateway without a code change.
pub mod asks_extraction;
pub mod chat;
mod completion;
pub mod embeddings;
pub mod endpoint;
pub mod transcription;
