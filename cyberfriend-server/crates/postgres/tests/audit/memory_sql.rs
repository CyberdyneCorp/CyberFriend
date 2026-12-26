//! The memory statements.
//!
//! Memory needs two more predicates than the viewer's channels: whose conversation, and which
//! location. Without the viewer's identity a statement would return another person's turns that
//! happen to draw on readable channels.
use super::statements::{CRATE, VIEWER};

fn statements() -> impl Iterator<Item = (&'static str, &'static str)> {
    CRATE.statements.iter().filter_map(|(name, statement)| {
        let name = name.strip_prefix("memory_sql::")?;
        Some((name, statement.text.as_str()))
    })
}

fn is_read(text: &str) -> bool {
    text.trim_start().starts_with("SELECT") && !text.contains("pg_advisory")
}

fn reads() -> impl Iterator<Item = (&'static str, &'static str)> {
    statements().filter(|(_, text)| is_read(text))
}

#[test]
fn reads_were_found() {
    let names: Vec<_> = reads().map(|(name, _)| name).collect();
    assert_eq!(names, ["RECALL_SUMMARIES", "RECALL_TURNS"]);
}

#[test]
fn every_read_binds_viewer_identity_location_and_channels() {
    for (name, text) in reads() {
        for predicate in [
            VIEWER,
            "platform = :platform ",
            "platform_user_id = :platform_user_id",
            "location_direct = :location_direct",
            "location_platform = :location_platform",
            "location_id = :location_id",
        ] {
            assert!(text.contains(predicate), "{name} does not bind {predicate}");
        }
    }
}

#[test]
fn every_read_checks_containment_before_ranking() {
    for (name, text) in reads() {
        assert!(text.contains("<@ CAST(:channel_ids AS bigint[])"), "{name}");
        assert!(text.find(VIEWER) < text.find("ORDER BY"), "{name}");
    }
}

/// Only a viewer-scoped read may hand back a question, answer or summary.
#[test]
fn nothing_else_returns_remembered_text() {
    for (name, text) in statements().filter(|(_, text)| !is_read(text)) {
        let returning = text.rfind("RETURNING").map_or("", |start| &text[start..]);
        for column in ["question", "answer", "text"] {
            assert!(!returning.contains(column), "{name}");
        }
    }
}

/// A read keyed on a bare person id would let a caller name whose memory.
#[test]
fn no_statement_takes_a_person_id_for_a_read() {
    for (name, text) in reads() {
        assert!(!text.contains(":person_id"), "{name}");
    }
}
