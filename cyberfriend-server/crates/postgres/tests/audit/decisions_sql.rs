//! The decision read.
use super::statements::{CRATE, text};

const SEARCH: &str = "decisions_sql::SEARCH_DECISIONS";

#[test]
fn every_content_statement_is_audited() {
    let statements = CRATE.statements.iter();
    let scoped =
        statements.filter(|(name, s)| name.starts_with("decisions_sql::") && s.is_scoped());
    let scoped: Vec<_> = scoped.map(|(name, _)| name.as_str()).collect();
    assert_eq!(scoped, [SEARCH]);
}

#[test]
fn statements_bind_the_viewers_channels_before_ranking() {
    let statement = text(SEARCH);
    assert!(statement.contains("d.channel_id = ANY(:channel_ids)"));
    assert!(statement.find("ANY(:channel_ids)") < statement.find("ORDER BY"));
}

#[test]
fn statements_drop_decisions_whose_source_was_deleted() {
    assert!(text(SEARCH).contains("m.deleted_at IS NULL"));
}

/// The summary may restate any of them, so one missing is enough to withhold it.
#[test]
fn statements_require_every_evidence_message_alive_and_readable() {
    for predicate in [
        "unnest(d.evidence_message_ids)",
        "em.id IS NULL",
        "em.deleted_at IS NOT NULL",
        "NOT em.channel_id = ANY(:channel_ids)",
    ] {
        assert!(text(SEARCH).contains(predicate), "{predicate}");
    }
}

#[test]
fn the_ranking_is_the_documented_blend() {
    for part in [
        "0.7 * COALESCE(1 - (d.embedding <=> CAST(:embedding AS vector)), 0)",
        "0.3 * ts_rank(d.search_tsv, plainto_tsquery('simple', :terms))",
        "confidence >= :min_confidence",
        "similarity >= :min_similarity",
    ] {
        assert!(text(SEARCH).contains(part), "{part}");
    }
}

/// PostgreSQL cannot always infer the type of a NULL parameter.
#[test]
fn nullable_parameters_are_cast() {
    for parameter in [
        "CAST(:since AS timestamptz)",
        "CAST(:until AS timestamptz)",
        "CAST(:embedding AS vector)",
        "CAST(:has_topic AS boolean)",
    ] {
        assert!(text(SEARCH).contains(parameter), "{parameter}");
    }
}
