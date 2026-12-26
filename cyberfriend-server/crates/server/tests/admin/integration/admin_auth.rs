//! Console credentials end to end: the guard over the live store, and the operator CLI run as a real
//! process. The stores themselves are tested in `crates/postgres`.
use std::{process::Command, sync::Arc};

use cyberfriend_core::admin::{
    audit::{ChangeKind, ChangeRecordStore},
    auth::{OperatorTokens, generate_admin_token},
};
use cyberfriend_postgres::admin_postgres::{
    PostgresChangeRecord, PostgresOperatorTokens, withdraw_console_access,
};
use serde_json::json;

use super::{credential, database_url};
use crate::{
    admin_auth::whoami_console, browser::Browser, console::operator, database::TestDatabase,
};

const WHOAMI: &str = "/api/whoami";

fn console(database: &TestDatabase) -> Browser {
    let tokens = Arc::new(PostgresOperatorTokens::new(database.pool()));
    Browser::new(whoami_console(tokens))
}

#[tokio::test]
async fn the_console_acts_as_the_operator_the_credential_names() {
    let database = TestDatabase::new().await;
    let ana = credential(&database, "ana").await;
    let browser = console(&database);
    let call = browser.post("/api/whoami?operator=ben").bearer(&ana);
    let call = call.header(("X-Operator", "ben"));
    let answer = call.json(&json!({"operator": "ben"})).send().await;
    assert_eq!(answer.json(), json!({"operator": "ana"}));
}

#[tokio::test]
async fn a_withdrawn_credential_stops_working_and_the_others_do_not() {
    let database = TestDatabase::new().await;
    let ana = credential(&database, "ana").await;
    let ben = credential(&database, "ben").await;
    let withdrawn = withdraw_console_access(&database, &operator("ana")).await;
    assert_eq!(withdrawn.unwrap(), 1);
    let browser = console(&database);
    let refusal = browser.get(WHOAMI).bearer(&ana).send().await;
    let allowed = browser.get(WHOAMI).bearer(&ben).send().await;
    let unknown = browser
        .get(WHOAMI)
        .bearer(&generate_admin_token())
        .send()
        .await;
    assert_eq!(refusal.status, 401);
    assert_eq!(allowed.json(), json!({"operator": "ben"}));
    // The same answer, byte for byte, as for a credential that never existed.
    assert_eq!(refusal.status, unknown.status);
    assert_eq!(refusal.text, unknown.text);
    assert_eq!(refusal.headers, unknown.headers);
}

// --- the operator CLI, as a real process -------------------------------

/// What `cyberfriend admin issue-token` prints.
async fn cli(database: &TestDatabase, arguments: &[&str]) -> String {
    let url = database_url(database).await;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cyberfriend"));
    command
        .args(["admin", "issue-token"])
        .args(arguments)
        // Away from any `.env` of the checkout.
        .current_dir(std::env::temp_dir())
        .env("DATABASE_URL", url)
        .env("DISCORD_TOKEN", "unused-by-the-console")
        .env("DISCORD_GUILD_ID", "1")
        .env("LLM_API_KEY", "unused-by-the-console");
    let output = tokio::task::spawn_blocking(move || command.output().unwrap()).await;
    let output = output.unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    String::from_utf8(output.stdout).unwrap()
}

/// Issues a credential through the CLI, which prints the name and then the token.
async fn issue(database: &TestDatabase, arguments: &[&str]) -> String {
    let printed = cli(database, &[&["issue"], arguments].concat()).await;
    let lines: Vec<_> = printed.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], arguments[0]);
    lines[1].to_owned()
}

#[tokio::test]
async fn the_cli_issues_a_credential_that_authenticates_the_console() {
    let database = TestDatabase::new().await;
    let token = issue(&database, &["ana", "--label", "laptop"]).await;
    let answer = console(&database).get(WHOAMI).bearer(&token).send().await;
    assert_eq!(answer.json(), json!({"operator": "ana"}));
}

#[tokio::test]
async fn the_cli_revokes_one_operator_and_records_both_acts() {
    let database = TestDatabase::new().await;
    let ana = issue(&database, &["ana", "--label", "laptop"]).await;
    let ben = issue(&database, &["ben"]).await;
    let revoked = cli(&database, &["revoke", "ana"]).await;
    assert_eq!(revoked, "revoked 1 credential(s) for ana\n");
    let tokens = PostgresOperatorTokens::new(database.pool());
    assert_eq!(tokens.operator_for_token(&ana).await.unwrap(), None);
    let holder = tokens.operator_for_token(&ben).await.unwrap();
    assert_eq!(holder, Some(operator("ben")));
    let record = PostgresChangeRecord::new(database.pool());
    let entries = record.recent(100).await.unwrap();
    let entries: Vec<_> = entries
        .iter()
        .map(|e| (e.setting.as_str(), e.kind))
        .collect();
    let expected = [
        ("console_access:ana", ChangeKind::Applied),
        ("console_access:ben", ChangeKind::Escalation),
        ("console_access:ana", ChangeKind::Escalation),
    ];
    assert_eq!(entries, expected);
}

#[tokio::test]
async fn the_cli_lists_hashes_and_reads_the_record_back() {
    let database = TestDatabase::new().await;
    let issued = issue(&database, &["ana", "--label", "laptop"]).await;
    let listed = cli(&database, &["list"]).await;
    assert!(
        listed.contains("ana") && listed.contains("laptop"),
        "{listed}"
    );
    assert!(!listed.contains(&issued));
    let logged = cli(&database, &["log", "--limit", "5"]).await;
    assert!(logged.contains("console_access:ana"), "{logged}");
    assert!(logged.contains("cli:shell"), "{logged}");
    assert!(!logged.contains(&issued));
}
