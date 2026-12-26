//! The console's own SQL audit: counts and timings, and nothing else.
//!
//! The console's statements run for an operator, who is not a viewer of the corpus, so "is this
//! scoped to the viewer's channels" has no answer here. The question is instead whether a statement
//! returns content at all: one that did would be a second way into private channels.
use std::{fs, path::Path};

use cyberfriend_postgres::retention_sql::OPTED_OUT_PEOPLE;
use cyberfriend_server::admin::handlers::queries::{CHANNEL_EVIDENCE, STATUS_COUNTS};

const HANDLERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/admin/handlers");

/// Every statement of the query module, with what it returns. Writing that down is the review.
const RETURNS: [(&str, &str, &str); 3] = [
    (
        "STATUS_COUNTS",
        STATUS_COUNTS,
        "counts and one max(created_at); no row of it is content, and the timestamp is what catches \
         a gateway that is connected and ingesting nothing",
    ),
    (
        "CHANNEL_EVIDENCE",
        CHANNEL_EVIDENCE,
        "one row per channel: its id, the platform's name for it, whether it is indexed, how many \
         messages are stored and when the last one arrived",
    ),
    (
        "OPTED_OUT_PEOPLE",
        OPTED_OUT_PEOPLE,
        "who has withdrawn and when. It also selects the reason an operator typed, which the \
         adapter drops",
    ),
];

/// Names that would make a statement a disclosure, looked for anywhere in it.
const CONTENT_COLUMNS: [&str; 7] = [
    "content", "text", "body", "excerpt", "question", "answer", "chunk",
];

const WRITES: [&str; 6] = [
    "insert ",
    "update ",
    "delete ",
    "truncate ",
    "drop ",
    "alter ",
];

fn queries() -> String {
    fs::read_to_string(Path::new(HANDLERS).join("queries.rs")).unwrap()
}

/// Each statement the module runs is one registered here, and it holds no other SQL.
#[test]
fn every_statement_is_registered() {
    let source = queries();
    let executed = source.split("sqlx::query").skip(1).map(|call| {
        let (_, argument) = call.split_once('(').unwrap();
        argument.split(')').next().unwrap().trim().to_owned()
    });
    let mut executed: Vec<_> = executed.collect();
    executed.sort();
    let mut registered = RETURNS.map(|(name, ..)| name);
    registered.sort_unstable();
    assert_eq!(executed, registered);
    let written = source.to_lowercase().matches("= \"\nselect").count();
    assert_eq!(
        written, 2,
        "OPTED_OUT_PEOPLE is borrowed; the other two are written here"
    );
}

#[test]
fn every_registration_says_something() {
    for (name, _, returns) in RETURNS {
        assert!(
            returns.split_whitespace().count() >= 8,
            "{name}: write what it returns"
        );
    }
}

#[test]
fn no_statement_selects_a_content_column() {
    for (name, sql, _) in RETURNS {
        let sql = sql.to_lowercase();
        let found: Vec<_> = CONTENT_COLUMNS
            .iter()
            .filter(|c| sql.contains(**c))
            .collect();
        assert!(found.is_empty(), "{name} names {found:?}");
    }
}

/// Opting somebody out is the one write to the corpus, and goes through the opt-out service.
#[test]
fn every_statement_is_read_only() {
    for (name, sql, _) in RETURNS {
        let sql = sql.to_lowercase();
        assert!(
            !WRITES.iter().any(|verb| sql.contains(verb)),
            "{name} writes"
        );
    }
}

/// A handler with its own SELECT would be outside every audit in the repository.
#[test]
fn only_the_query_module_speaks_sql() {
    let mut seen = 0;
    for file in fs::read_dir(HANDLERS).unwrap() {
        let path = file.unwrap().path();
        if path.ends_with("queries.rs") {
            continue;
        }
        seen += 1;
        let source = fs::read_to_string(&path).unwrap();
        assert!(
            !source.contains("sqlx"),
            "{} reaches the database",
            path.display()
        );
    }
    assert!(seen >= 10, "the scan found {seen} modules");
}

/// The adapters exist, and the process builds them. The wiring tests run what it built.
#[test]
fn the_query_module_is_reachable_from_the_running_process() {
    let process = include_str!("../../src/entrypoints/admin.rs");
    for adapter in [
        "PostgresCorpusStatus(pool",
        "PostgresChannelDirectory(pool",
        "PostgresOptOutDirectory(pool",
    ] {
        assert!(process.contains(adapter), "{adapter}");
    }
}
