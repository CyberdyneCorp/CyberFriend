//! Console credentials and the change record, against a real database.
//!
//! The unit tests assert the shape. These assert that the shape survives contact with the schema,
//! including what cannot be tested in memory at all: that the database itself refuses to rewrite the
//! change record.
use cyberfriend_core::admin::{
    audit::{ChangeKind, ChangeRecordStore, applied, escalation, refused},
    auth::{Operator, OperatorTokens, generate_admin_token},
};
use cyberfriend_postgres::admin_postgres::{
    PostgresChangeRecord, PostgresOperatorTokens, grant_console_access, withdraw_console_access,
};

use crate::{seeds::refusal, support::TestDatabase};

fn operator(name: &str) -> Operator {
    Operator::new(name).unwrap()
}

async fn holder(tokens: &PostgresOperatorTokens, token: &str) -> Option<String> {
    let operator = tokens.operator_for_token(token).await.unwrap();
    operator.map(|operator| operator.name().to_owned())
}

/// Ana lengthened the retention from 30 days to 90.
async fn with_a_longer_retention(db: &TestDatabase) -> PostgresChangeRecord {
    let record = PostgresChangeRecord::new(db.pool());
    let change = applied(&operator("ana"), "retention_days", Some("30"), Some("90"));
    record.record(&change.unwrap(), None).await.unwrap();
    record
}

// --- credentials --------------------------------------------------------

#[tokio::test]
async fn a_credential_resolves_to_the_operator_it_was_issued_to() {
    let db = TestDatabase::new().await;
    let tokens = PostgresOperatorTokens::new(db.pool());
    let issued = tokens.issue(&operator("ana"), "laptop").await.unwrap();
    let holder = holder(&tokens, &issued.token).await;
    assert_eq!(holder.as_deref(), Some("ana"));
}

#[tokio::test]
async fn the_plaintext_credential_is_never_stored() {
    let db = TestDatabase::new().await;
    let tokens = PostgresOperatorTokens::new(db.pool());
    let issued = tokens.issue(&operator("ana"), "laptop").await.unwrap();
    let hashes: Vec<String> = db.values("SELECT token_hash FROM admin_token").await;
    assert_eq!(hashes, [&*issued.token_hash]);
    let row: String = db.value("SELECT t::text FROM admin_token t").await;
    assert!(!row.contains(&issued.token));
}

#[tokio::test]
async fn an_unknown_and_a_revoked_credential_are_both_simply_nothing() {
    let db = TestDatabase::new().await;
    let tokens = PostgresOperatorTokens::new(db.pool());
    let ana = operator("ana");
    let revoked = tokens.issue(&ana, "").await.unwrap();
    tokens.revoke(&ana).await.unwrap();
    assert_eq!(holder(&tokens, &revoked.token).await, None);
    assert_eq!(holder(&tokens, &generate_admin_token()).await, None);
}

/// The property that decides whether revocation happens when it should.
#[tokio::test]
async fn revoking_one_operator_leaves_every_other_credential_working() {
    let db = TestDatabase::new().await;
    let tokens = PostgresOperatorTokens::new(db.pool());
    let mut issued = Vec::new();
    for (name, label) in [
        ("ana", "laptop"),
        ("ben", "laptop"),
        ("cass", "phone"),
        ("cass", "desktop"),
    ] {
        let token = tokens.issue(&operator(name), label).await.unwrap().token;
        issued.push((name, token));
    }
    assert_eq!(tokens.revoke(&operator("ana")).await.unwrap(), 1);
    for (name, token) in issued {
        let expected = (name != "ana").then_some(name);
        assert_eq!(holder(&tokens, &token).await.as_deref(), expected);
    }
}

/// "Was this ever valid, and when did it stop" has to stay answerable.
#[tokio::test]
async fn revocation_keeps_the_withdrawn_credential_on_record() {
    let db = TestDatabase::new().await;
    let tokens = PostgresOperatorTokens::new(db.pool());
    let ana = operator("ana");
    tokens.issue(&ana, "").await.unwrap();
    tokens.revoke(&ana).await.unwrap();
    assert_eq!(db.count("admin_token").await, 1);
    let withdrawn = "admin_token WHERE operator = 'ana' AND revoked_at IS NOT NULL";
    assert_eq!(db.count(withdrawn).await, 1);
    assert!(tokens.active_tokens().await.unwrap().is_empty());
}

// --- the change record --------------------------------------------------

#[tokio::test]
async fn a_change_round_trips_with_both_values() {
    let db = TestDatabase::new().await;
    let record = PostgresChangeRecord::new(db.pool());
    let change = applied(&operator("ana"), "retention_days", Some("30"), Some("90"));
    let written = record.record(&change.unwrap(), None).await.unwrap();
    let read = record.recent(1).await.unwrap().remove(0);
    assert_eq!(read, written);
    assert_eq!((&*read.operator, &*read.setting), ("ana", "retention_days"));
    assert_eq!(read.before.as_deref(), Some("30"));
    assert_eq!(read.after.as_deref(), Some("90"));
}

#[tokio::test]
async fn a_refusal_is_recorded_alongside_what_was_applied() {
    let db = TestDatabase::new().await;
    let record = with_a_longer_retention(&db).await;
    let attempted = Some("github:merge_pr");
    let ben = operator("ben");
    let refusal = refused(
        &ben,
        "allowed_tools",
        "no server offers it",
        None,
        attempted,
    );
    record.record(&refusal.unwrap(), None).await.unwrap();
    let entries = record.recent(100).await.unwrap();
    let kinds: Vec<_> = entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [ChangeKind::Refused, ChangeKind::Applied]);
}

#[tokio::test]
async fn an_escalation_is_distinguishable_from_an_ordinary_edit() {
    let db = TestDatabase::new().await;
    let record = with_a_longer_retention(&db).await;
    let widened = escalation(
        &operator("ana"),
        "allowed_tools",
        Some(""),
        Some("github:merge_pr"),
        Some("modifies state"),
    );
    record.record(&widened.unwrap(), None).await.unwrap();
    let entries = record.recent(100).await.unwrap();
    let escalations = entries.iter().filter(|e| e.kind == ChangeKind::Escalation);
    let after: Vec<_> = escalations.map(|e| e.after.as_deref()).collect();
    assert_eq!(after, [Some("github:merge_pr")]);
}

/// The port binds callers that went through it. This binds a psql prompt, which is what makes the
/// record worth reading after the incident it is read for.
#[tokio::test]
async fn the_database_refuses_to_rewrite_the_record() {
    let db = TestDatabase::new().await;
    let record = with_a_longer_retention(&db).await;
    for statement in [
        "UPDATE config_audit SET operator = 'someone_else'",
        "UPDATE config_audit SET after_value = 'never happened'",
        "DELETE FROM config_audit",
    ] {
        let message = refusal(&db, statement).await;
        assert!(message.contains("append-only"), "{statement}: {message}");
        let entries = record.recent(100).await.unwrap();
        assert_eq!(entries.len(), 1, "{statement}");
        let survivor = (&*entries[0].operator, entries[0].after.as_deref());
        assert_eq!(survivor, ("ana", Some("90")), "{statement}");
    }
}

// --- grant and withdrawal are recorded, atomically ----------------------

#[tokio::test]
async fn granting_console_access_records_it_as_an_escalation() {
    let db = TestDatabase::new().await;
    let granted = grant_console_access(&db, &operator("ana"), "laptop").await;
    let issued = granted.unwrap();
    let tokens = PostgresOperatorTokens::new(db.pool());
    let holder = holder(&tokens, &issued.token).await;
    assert_eq!(holder.as_deref(), Some("ana"));

    let record = PostgresChangeRecord::new(db.pool());
    let entries = record.recent(100).await.unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.kind, ChangeKind::Escalation);
    assert_eq!(entry.setting, "console_access:ana");
    assert_eq!(entry.before.as_deref(), Some("0 live credential(s)"));
    assert_eq!(entry.after.as_deref(), Some("1 live credential(s)"));
    // Attributed to the shell, because the first credential is necessarily issued by somebody who
    // holds none.
    assert_eq!(entry.operator, "cli:shell");
    assert!(!format!("{entry:?}").contains(&issued.token));
}

#[tokio::test]
async fn withdrawing_console_access_is_recorded_as_a_narrowing() {
    let db = TestDatabase::new().await;
    let ana = operator("ana");
    for label in ["laptop", "desktop"] {
        grant_console_access(&db, &ana, label).await.unwrap();
    }
    assert_eq!(withdraw_console_access(&db, &ana).await.unwrap(), 2);
    let record = PostgresChangeRecord::new(db.pool());
    let latest = record.recent(100).await.unwrap().remove(0);
    assert_eq!(latest.kind, ChangeKind::Applied);
    assert_eq!(latest.before.as_deref(), Some("2 live credential(s)"));
    assert_eq!(latest.after.as_deref(), Some("0 live credential(s)"));
}

/// The credential and the record of who granted it are one transaction. Issued in one and recorded
/// in another, a crash between them leaves a working console credential that nothing accounts for.
#[tokio::test]
async fn a_grant_that_cannot_be_recorded_issues_no_credential() {
    let db = TestDatabase::new().await;
    db.run("ALTER TABLE config_audit ADD CONSTRAINT tmp_block CHECK (false)")
        .await;
    let granted = grant_console_access(&db, &operator("ana"), "laptop").await;
    let error = granted.unwrap_err();
    assert!(error.to_string().contains("tmp_block"), "{error}");
    assert_eq!(db.count("admin_token").await, 0);
}
