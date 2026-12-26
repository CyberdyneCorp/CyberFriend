//! What only the real services can prove: that a request is one they answer, and that what they send
//! has the shape the parsers expect.
//!
//! Not part of `cargo test`, because these reach the network, and spend money where a key is set:
//!
//!     cargo test -p cyberfriend-server --test live -- --nocapture
//!
//! A test whose key or network is missing says so and passes. The golden set is different: it is
//! asked for with `RUN_RETRIEVAL_GOLDENS=1`, and then a missing key fails it.
#![allow(clippy::unwrap_used)]
#![allow(clippy::print_stdout)] // The reports are what these are run for.

#[allow(dead_code)] // Shared, and used only in part here.
#[path = "../../../postgres/tests/integration/support.rs"]
mod database;
mod evaluation;
#[path = "../support/golden_sweep.rs"]
mod golden_sweep;
#[path = "../support/goldens.rs"]
mod goldens;
mod integration;
mod support;
