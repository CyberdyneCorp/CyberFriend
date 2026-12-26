//! The tools that reach the internet: what may leave, and under whose clearance. One file per
//! Python test file; the chain tools are in `tests/chain`, beside the fake node they read.
#![allow(clippy::unwrap_used)]

mod definitions;
mod egress_soundness;
mod governed;
mod market_egress;
mod market_tools;
#[allow(dead_code, reason = "shared with `tests/chain`, which uses the rest")]
#[path = "../chain/support.rs"]
mod support;
mod tool_calling;
mod web_tools;
mod web_tools_egress;
