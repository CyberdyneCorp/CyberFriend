//! What outside tools may be called with, and the record of it. One file per Python test file.
#![allow(clippy::unwrap_used)]

mod audit_regressions;
mod authorization;
mod authorization_audit;
mod confirmation_flow;
mod egress;
mod egress_soundness;
mod market_egress;
mod personal_keys;
mod python_answers;

use cyberfriend_core::app::authorization::Arguments;
use serde_json::Value;

/// The arguments a model wrote, from `json!({...})`.
fn arguments(value: Value) -> Arguments {
    let Value::Object(arguments) = value else {
        panic!("not an object: {value}")
    };
    arguments
}

/// The public functions declared in the block of `source` that starts with `header`.
///
/// Some guarantees are the absence of a method, and this makes adding one a failing test.
fn public_functions(source: &str, header: &str) -> Vec<String> {
    let (_, block) = source.split_once(&format!("\n{header} {{\n")).unwrap();
    let (block, _) = block.split_once("\n}\n").unwrap();
    let in_trait = header.contains("trait ");
    let mut names: Vec<_> = block
        .lines()
        .filter_map(|line| {
            let line = line.strip_prefix("    ")?;
            let line = if in_trait {
                line
            } else {
                line.strip_prefix("pub ")?
            };
            let line = line.strip_prefix("async ").unwrap_or(line);
            let name = line.strip_prefix("fn ")?;
            Some(name[..name.find(['(', '<'])?].to_owned())
        })
        .collect();
    names.sort();
    names
}
