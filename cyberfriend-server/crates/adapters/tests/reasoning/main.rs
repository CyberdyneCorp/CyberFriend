//! Tests of the model endpoints, the Langfuse adapters, and the answer engine over a real guarded
//! invoker. One file per Python test file.
#![allow(clippy::unwrap_used)]

mod asks_extraction;
mod embeddings;
mod endpoint;
mod extraction_requests;
#[allow(dead_code)]
#[path = "../federation/support.rs"]
mod federation;
mod fence_injection;
mod injection_corpus;
mod langfuse_model_prices;
mod langfuse_usage;
mod loop_invocation;
mod model_requests;
mod reasoning_chat;
mod run_tracing;
mod support;
mod tool_calling;
mod trace_features;
mod trace_retention;
mod trace_usage;
mod transcription_adapter;
