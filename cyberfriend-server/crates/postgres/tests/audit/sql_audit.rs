//! Every statement either binds the viewer's readable channels or says in writing why it may run
//! without them. Writing down why is the review: "returns other people's conversations to whoever
//! asks" is hard to write by accident.
use std::collections::BTreeMap;

use super::statements::{Audit, CRATE, Statement, VIEWER};

fn is_blank(reason: Option<&String>) -> bool {
    reason.is_none_or(|reason| reason.trim().is_empty())
}

/// Statements that neither bind the viewer nor carry a written reason.
fn unaudited(statements: &BTreeMap<String, Statement>) -> Vec<&str> {
    let missing = statements
        .iter()
        .filter(|(_, statement)| !statement.is_scoped() && is_blank(statement.no_viewer.as_ref()));
    missing.map(|(name, _)| name.as_str()).collect()
}

fn scoped() -> impl Iterator<Item = (&'static String, &'static Statement)> {
    CRATE.statements.iter().filter(|(_, s)| s.is_scoped())
}

/// What the audit makes of a module of its own.
fn audit(source: &str) -> Audit {
    let mut audit = Audit::default();
    audit.read("sql", source);
    audit
}

/// A reader that finds nothing would make every test below pass.
#[test]
fn the_modules_were_actually_scanned() {
    assert!(CRATE.statements.len() > 50);
    for module in [
        "sql",
        "accounts_sql",
        "admin_sql",
        "alerts_sql",
        "asks_sql",
        "config_sql",
        "decisions_sql",
        "documents_sql",
        "erasure_sql",
        "facts_sql",
        "feature_requests_sql",
        "media_sql",
        "memory_sql",
        "notify_sql",
        "personal_keys_sql",
        "privacy_sql",
        "retention_sql",
        "schedules_sql",
        "tracing_notice_sql",
        "usage_sql",
        "trace_postgres",
    ] {
        let prefix = format!("{module}::");
        assert!(
            CRATE
                .statements
                .keys()
                .any(|name| name.starts_with(&prefix)),
            "{module}"
        );
    }
}

/// Every query runs a documented constant, so no statement escapes the tests below.
#[test]
fn no_sql_is_written_where_the_audit_cannot_name_it() {
    assert_eq!(CRATE.problems, Vec::<String>::new());
}

#[test]
fn every_statement_binds_the_viewer_or_says_why_it_does_not() {
    assert_eq!(
        unaudited(&CRATE.statements),
        Vec::<&str>::new(),
        "these neither bind `channel_ids` nor document `No viewer:`"
    );
}

#[test]
fn the_audit_fails_on_an_unregistered_content_statement() {
    let added = audit(
        r#"
        /// The latest messages.
        ///
        /// Binds: limit.
        pub const RECENT_MESSAGES: &str =
            "SELECT content FROM message ORDER BY created_at LIMIT $1";
        "#,
    );
    assert_eq!(unaudited(&added.statements), ["sql::RECENT_MESSAGES"]);
}

#[test]
fn a_blank_reason_does_not_count_as_a_registration() {
    for reason in [
        "",
        "No viewer:",
        "No viewer:   ",
        "No viewer: .",
        "No viewer",
    ] {
        let source = format!("/// {reason}\nconst ALL: &str = \"SELECT content FROM message\";");
        assert_eq!(
            unaudited(&audit(&source).statements),
            ["sql::ALL"],
            "{reason:?}"
        );
    }
}

/// A statement in a form the audit cannot name is a failure, not a gap.
#[test]
fn a_statement_outside_a_documented_constant_is_reported() {
    let cases = [
        r#"fn f() { sqlx::query("SELECT content FROM message"); }"#,
        r#"fn f() { sqlx::query_as::<_, Row>("-- all\nselect content from message"); }"#,
        r#"fn f() { let sql = "SELECT content FROM message"; }"#,
        r#"fn f(pool: &PgPool) { pool.fetch_all("SELECT content FROM message"); }"#,
        r#"fn f() { run!("SELECT content FROM message"); }"#,
        r#"fn f(sql: &'static str) { query_scalar(sql); }"#,
        r#"fn f(table: &str) { sqlx::raw_sql(AssertSqlSafe(format!("TABLE {table}"))); }"#,
        r#"fn f() { let mut sql = QueryBuilder::new(START); }"#,
        r#"static ALL: &str = "SELECT content FROM message";"#,
        r#"const ALL: [&str; 1] = ["SELECT content FROM message"];"#,
        r#"impl Store { fn f() { const ALL: &str = concat!("SELECT ", other!()); } }"#,
        // The names of the parameters have to fit the statement.
        r#"const ONE: &str = "SELECT content FROM message WHERE id = $1";"#,
        "/// Binds: id, channel_ids.\nconst ONE: &str = \"SELECT content FROM message WHERE id = $1\";",
    ];
    for source in cases {
        assert!(!audit(source).problems.is_empty(), "{source}");
    }
}

#[test]
fn a_statement_made_of_shared_fragments_is_read_whole() {
    let found = audit(
        r#"
        macro_rules! readable {
            () => {
                "channel_id = ANY($1)"
            };
        }
        /// Binds: channel_ids.
        const TEXTS: &str = concat!("SELECT content FROM message WHERE ", readable!());
        "#,
    );
    assert_eq!(found.problems, Vec::<String>::new());
    assert_eq!(
        found.statements["sql::TEXTS"].text,
        "SELECT content FROM message WHERE channel_id = ANY(:channel_ids)"
    );
}

/// A reason stands beside its statement, so it cannot outlive it; it can only be left behind on
/// something that is not a statement, or after the statement was given a viewer.
#[test]
fn no_stale_registrations() {
    let sources = [
        "/// No viewer: write; stores a message.\nstruct Message;",
        "/// No viewer: write; stores a message.\nconst LIMIT: usize = 1;",
        "/// Keeps tombstones: channels have none.\nfn list() {}",
    ];
    for source in sources {
        assert_eq!(audit(source).problems.len(), 1, "{source}");
    }
}

#[test]
fn a_statement_is_never_both_scoped_and_registered() {
    let contradictions: Vec<_> = scoped().filter(|(_, s)| s.no_viewer.is_some()).collect();
    assert!(contradictions.is_empty(), "{contradictions:?}");
}

/// Filtering after ranking silently under-returns on an approximate scan, worst for the people in
/// the fewest channels.
#[test]
fn the_filter_is_in_the_same_statement_as_the_ranking() {
    for (name, statement) in scoped() {
        let Some(ranking) = statement.text.find("ORDER BY") else {
            continue;
        };
        assert!(
            statement.text.find(VIEWER).unwrap() < ranking,
            "{name} binds the viewer's channels after its ranking"
        );
    }
}

#[test]
fn viewer_scoped_statements_exclude_tombstones() {
    for (name, statement) in scoped() {
        assert!(
            statement.text.contains("deleted_at IS NULL")
                || !is_blank(statement.keeps_tombstones.as_ref()),
            "{name} can return withdrawn content"
        );
    }
}

/// An exemption says something only about a viewer-scoped statement without the predicate.
#[test]
fn no_stale_tombstone_exemptions() {
    for (name, statement) in &CRATE.statements {
        if statement.keeps_tombstones.is_some() {
            assert!(statement.is_scoped(), "{name} has no viewer");
            assert!(
                !statement.text.contains("deleted_at IS NULL"),
                "{name} excludes tombstones"
            );
        }
    }
}
