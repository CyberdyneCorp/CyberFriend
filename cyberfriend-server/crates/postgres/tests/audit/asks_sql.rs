//! The ask statements.
use super::statements::{CRATE, text};

const CONTENT_STATEMENTS: [&str; 4] = [
    "asks_sql::APPLY_CORRECTION",
    "asks_sql::ASK_EXISTS",
    "asks_sql::COUNT_OBLIGATIONS",
    "asks_sql::OBLIGATIONS",
];

#[test]
fn statements_bind_the_viewers_channels() {
    for name in CONTENT_STATEMENTS {
        assert!(text(name).contains("ANY(:channel_ids)"), "{name}");
    }
}

#[test]
fn statements_drop_asks_whose_source_was_deleted() {
    for name in CONTENT_STATEMENTS {
        assert!(text(name).contains("m.deleted_at IS NULL"), "{name}");
    }
}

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

/// Counting unreadable asks discloses them as surely as quoting them does.
#[test]
fn the_count_uses_the_same_predicate_as_the_read() {
    let predicate = |name| {
        let statement = text(name);
        let start = statement.find("FROM ask a").unwrap();
        let end = statement.find("ORDER BY").unwrap_or(statement.len());
        statement[start..end].trim()
    };
    let counted = predicate("asks_sql::COUNT_OBLIGATIONS");
    assert!(counted.contains("a.confidence >= :min_confidence"));
    assert_eq!(counted, predicate("asks_sql::OBLIGATIONS"));
}

#[test]
fn reads_exclude_corrected_asks() {
    assert!(text("asks_sql::OBLIGATIONS").contains("c.ask_key IS NULL"));
}

/// A predicate, not a step a caller performs, so it cannot be skipped.
#[test]
fn a_correction_requires_the_corrector_to_be_the_addressee() {
    let statement = text("asks_sql::APPLY_CORRECTION");
    assert!(statement.contains("a.addressee_person_id = :person_id"));
    assert!(statement.contains("a.addressee_kind = 'person'"));
}

#[test]
fn reextraction_never_resets_observed_state() {
    let statement = text("asks_sql::UPSERT_ASK");
    assert!(statement.contains("ON CONFLICT (ask_key) DO UPDATE"));
    let update = statement.split("DO UPDATE").nth(1).unwrap();
    for column in ["status", "closed_at", "closed_by"] {
        assert!(!update.contains(&format!("{column} =")), "{column}");
    }
}

/// A dismissed ask must not be deleted and recreated as a fresh obligation.
#[test]
fn pruning_keeps_corrected_asks() {
    assert!(text("asks_sql::PRUNE_ASKS").contains("NOT EXISTS (SELECT 1 FROM ask_correction"));
}

#[test]
fn ageing_marks_stale_and_never_answers() {
    let statement = text("asks_sql::MARK_STALE");
    assert!(statement.contains("status = 'stale'"));
    assert!(!statement.contains("answered"));
}

/// Both closing statements name a row that exists, not a judgement.
#[test]
fn state_transitions_are_driven_by_events() {
    assert!(text("asks_sql::CLOSE_ANSWERED_BY_REPLY").contains("FROM message r"));
    assert!(text("asks_sql::CLOSE_ANSWERED_BY_REACTION").contains("FROM ask_reaction x"));
}

#[test]
fn a_reply_only_closes_in_thread_or_as_a_direct_reply() {
    let statement = text("asks_sql::CLOSE_ANSWERED_BY_REPLY");
    assert!(statement.contains("r.reply_to_id = a.source_message_id"));
    assert!(statement.contains("r.thread_id = a.thread_id"));
}

#[test]
fn only_the_addressee_closes_an_ask() {
    for name in ["CLOSE_ANSWERED_BY_REPLY", "CLOSE_ANSWERED_BY_REACTION"] {
        let statement = text(&format!("asks_sql::{name}"));
        assert!(statement.contains("a.addressee_kind = 'person'"), "{name}");
    }
}

/// PostgreSQL cannot always infer the type of a NULL parameter.
#[test]
fn nullable_parameters_are_cast() {
    let statement = text("asks_sql::OBLIGATIONS");
    assert!(statement.contains("CAST(:since AS timestamptz)"));
    assert!(statement.contains("CAST(:until AS timestamptz)"));
    assert!(text("asks_sql::UPSERT_ASK").contains("CAST(:thread_id AS bigint)"));
}

#[test]
fn every_content_statement_is_audited() {
    let statements = CRATE.statements.iter();
    let scoped = statements.filter(|(name, s)| name.starts_with("asks_sql::") && s.is_scoped());
    let scoped: Vec<_> = scoped.map(|(name, _)| name.as_str()).collect();
    assert_eq!(scoped, CONTENT_STATEMENTS);
}
