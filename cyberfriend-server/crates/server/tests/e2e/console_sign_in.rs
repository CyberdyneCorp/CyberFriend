//! The admin process, signed in through a fake CyberdyneAuth, over a real database.
//!
//! An operator reads and cannot change anything, an admin's change is recorded against them with their
//! email, and signing out ends the session at once.
use serde_json::json;

use crate::{
    browser::{Browser, CSRF},
    database::TestDatabase,
    harness::{console::Console, web::FakeWeb},
};

const PUBLIC_URL: &str = "https://admin.test";
const COOKIE: &str = "__Host-cf_admin";
const SETTING: &str = "/api/settings/ask_min_confidence";

/// The console, where Ana is an admin and Ben an operator.
async fn console(database: &TestDatabase) -> Console {
    let web = std::sync::Arc::new(FakeWeb::empty());
    let console = Console::start(database, PUBLIC_URL, &[], web).await;
    console.issuer.add(
        "ana-sub",
        "ana@cyberdyne.test",
        Some(&["cyberfriend:admin"]),
    );
    console.issuer.add(
        "ben-sub",
        "ben@cyberdyne.test",
        Some(&["cyberfriend:operator"]),
    );
    console
}

async fn signed_in(console: &Console, sub: &str) -> Browser {
    let browser = console.browser();
    let landed = console.sign_in(&browser, "/auth/login", sub).await;
    assert_eq!(landed, format!("{PUBLIC_URL}/#/status"));
    browser
}

#[tokio::test]
async fn an_operator_signed_in_reads_and_changes_nothing() {
    let database = TestDatabase::new().await;
    let console = console(&database).await;
    let ben = signed_in(&console, "ben-sub").await;

    let session = ben.get("/api/session").send().await.json();
    let status = ben.get("/api/status").send().await;
    let change = ben
        .put(SETTING)
        .json(&json!({"value": "0.7"}))
        .header(CSRF)
        .send()
        .await;

    assert_eq!(session["roles"], json!(["operator"]));
    assert_eq!(session["via"], "oidc");
    assert_eq!(status.status, 200);
    assert_eq!(change.both(), (403, json!({"error": "requires admin"})));
}

#[tokio::test]
async fn an_admin_change_is_recorded_against_the_person() {
    let database = TestDatabase::new().await;
    let console = console(&database).await;
    let ana = signed_in(&console, "ana-sub").await;

    let change = ana
        .put(SETTING)
        .json(&json!({"value": "0.7"}))
        .header(CSRF)
        .send()
        .await;
    let audit = ana.get("/api/audit").send().await.json();

    assert_eq!(change.status, 200, "{}", change.text);
    assert_eq!(audit[0]["operator"], "oidc:ana-sub");
    assert_eq!(audit[0]["operator_display"], "ana@cyberdyne.test");
    let stored = sqlx::query_as("SELECT sub, email FROM admin_session");
    let stored: Vec<(String, String)> = stored.fetch_all(&*database).await.unwrap();
    assert_eq!(
        stored,
        [("ana-sub".to_owned(), "ana@cyberdyne.test".to_owned())]
    );
    let readable = "SELECT count(*) FROM admin_session \
                    WHERE position('eyJ'::bytea in access_token_enc) > 0";
    assert_eq!(database.value::<i64>(readable).await, 0);
}

#[tokio::test]
async fn signing_out_ends_the_session() {
    let database = TestDatabase::new().await;
    let console = console(&database).await;
    let ana = signed_in(&console, "ana-sub").await;
    assert_eq!(ana.get("/api/status").send().await.status, 200);
    let cookie = ana.cookie(COOKIE).unwrap();

    let out = ana.post("/auth/logout").header(CSRF).send().await;
    let after = ana.get("/api/status").send().await;

    assert_eq!(out.status, 200, "{}", out.text);
    let end_session = format!("{}/logout?", console.issuer.url);
    let url = out.json()["end_session_url"].as_str().unwrap().to_owned();
    assert!(url.starts_with(&end_session), "{url}");
    assert_eq!(after.status, 401);
    let revoked = console.issuer.with(|state| state.revoked.len());
    assert!(
        revoked > 0,
        "the refresh token was not revoked at the issuer"
    );
    let replay = console.browser();
    replay.set_cookie(COOKIE, &cookie);
    assert_eq!(replay.get("/api/status").send().await.status, 401);
}
