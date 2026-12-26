//! The permission predicate in the corpus statements.
use cyberfriend_postgres::sql::SESSION_SETUP;

use super::statements::{CRATE, text};

const CONTENT_STATEMENTS: [&str; 6] = [
    "sql::AUTHOR_SEARCH",
    "sql::LEXICAL_SEARCH",
    "sql::LIST_CHANNELS",
    "sql::PEOPLE_VISIBLE",
    "sql::THREAD_CONTEXT",
    "sql::VECTOR_SEARCH",
];

/// The column differs by statement; what must hold is that the viewer's set constrains the rows.
#[test]
fn content_statements_bind_the_viewers_channels() {
    for name in CONTENT_STATEMENTS {
        assert!(text(name).contains("ANY(:channel_ids)"), "{name}");
    }
}

#[test]
fn content_statements_exclude_tombstones() {
    for name in CONTENT_STATEMENTS {
        // Channels are not tombstoned; they carry is_indexed.
        if name != "sql::LIST_CHANNELS" {
            assert!(text(name).contains("deleted_at IS NULL"), "{name}");
        }
    }
}

/// The predicate must be in the WHERE clause of the ranked query, not applied to its output.
#[test]
fn the_filter_is_in_the_same_statement_as_the_ranking() {
    for name in CONTENT_STATEMENTS {
        let statement = text(name);
        if let Some(ranking) = statement.find("ORDER BY") {
            let filter = statement.find("ANY(:channel_ids)").unwrap();
            assert!(filter < ranking, "{name}");
        }
    }
}

/// The person filter narrows the viewer's rows; it never replaces them.
#[test]
fn author_search_puts_author_and_span_beside_the_viewer() {
    let statement = text("sql::AUTHOR_SEARCH");
    let filter = statement.find("ANY(:channel_ids)").unwrap();
    let ranking = statement.find("ORDER BY").unwrap();
    for predicate in ["ANY(:author_ids)", "m.created_at >= ", "m.created_at < "] {
        let position = statement.find(predicate).unwrap();
        assert!(filter < position && position < ranking, "{predicate}");
    }
}

/// pgvector defaults it off, which guarantees under-return with a filter.
#[test]
fn iterative_scan_is_configured() {
    assert!(SESSION_SETUP.contains("hnsw.iterative_scan"));
    assert!(SESSION_SETUP.contains("relaxed_order"));
}

/// Deduplication must use one identity domain: a hash of parsed text never matches one over raw
/// text, so every sync would reprocess everything while appearing to work.
#[test]
fn upsert_keys_on_id_and_revision_not_content_hash() {
    let statement = text("sql::UPSERT_MESSAGE");
    assert!(statement.contains("ON CONFLICT (id)"));
    assert!(statement.contains("edited_at IS DISTINCT FROM"));
    let hash = regex::Regex::new(r"(?i)\bhash\b").unwrap();
    assert!(!hash.is_match(statement));
}

#[test]
fn reingest_does_not_resurrect_a_tombstone() {
    assert!(text("sql::UPSERT_MESSAGE").contains("deleted_at = message.deleted_at"));
}

#[test]
fn every_content_statement_is_audited() {
    let statements = CRATE.statements.iter();
    let scoped = statements.filter(|(name, s)| name.starts_with("sql::") && s.is_scoped());
    let scoped: Vec<_> = scoped.map(|(name, _)| name.as_str()).collect();
    assert_eq!(scoped, CONTENT_STATEMENTS);
}
