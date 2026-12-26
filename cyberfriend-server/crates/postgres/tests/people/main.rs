//! The stores about people, operators and settings, against a real database.
#![allow(clippy::unwrap_used)]

mod integration;
mod seeds;
// It also holds what only the corpus tests need.
#[allow(dead_code)]
#[path = "../integration/support.rs"]
mod support;
