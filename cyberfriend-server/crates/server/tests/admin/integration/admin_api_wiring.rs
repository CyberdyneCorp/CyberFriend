//! What `build` reaches, asked of the running application: the tests of `unit/admin_api_wiring` that
//! need rows to tell the real adapters from anything else.
use cyberfriend_core::domain::identity::PersonRef;
use serde_json::{Value, json};

use super::{Console, build, credential, variables};
use crate::{
    browser::Browser,
    database::TestDatabase,
    oidc::{Clock, FakeOidc, Shape},
    signing::{LOGIN, sign_in_environ, start},
};
use cyberfriend_server::{admin::oidc::config::ISSUER_VAR, entrypoints::admin::Environ};

/// Each screen shows a row that only its own table holds.
#[tokio::test]
async fn the_service_is_built_from_the_postgres_adapters() {
    let console = Console::new().await;
    let person = console
        .database
        .person(&PersonRef::new("discord", 42), "Sam")
        .await;
    console
        .database
        .run(format!(
            "INSERT INTO channel (id, platform, name, is_indexed)
             VALUES (300, 'discord', 'only-in-the-database', TRUE);
             INSERT INTO mcp_token (token_hash, platform, platform_user_id, label)
             VALUES ('hash', 'discord', 43, 'only-in-the-database');
             INSERT INTO app_setting (key, value, updated_by)
             VALUES ('ask_stale_after_days', '41', 'ben');
             INSERT INTO person_opt_out (person_id) VALUES ({person})"
        ))
        .await;
    console.process.services.configuration.refresh().await;
    for (path, shown) in [
        ("/api/channels", "only-in-the-database"),
        ("/api/tokens", "only-in-the-database"),
        ("/api/settings", "\"updated_by\":\"ben\""),
        ("/api/optouts", "discord:42"),
        ("/api/audit", "console_access:ana"),
    ] {
        let answer = console.get(path).send().await;
        assert!(answer.text.contains(shown), "{path}: {}", answer.text);
    }
}

impl Console {
    /// Opts person 42 out; what the answer says was removed.
    async fn opt_out(&self) -> Value {
        let body = json!({"platform": "discord", "platform_user_id": 42});
        let answer = self.post("/api/optouts").json(&body).send().await;
        assert_eq!(answer.status, 200, "{}", answer.text);
        answer.json()["removed"].clone()
    }
}

/// An opt-out that leaves the file somebody attached searchable has withdrawn the index entry and
/// kept the content.
#[tokio::test]
async fn the_opt_out_service_covers_documents() {
    let console = Console::new().await;
    let person = console
        .database
        .person(&PersonRef::new("discord", 42), "Sam")
        .await;
    console
        .database
        .run(format!(
            "INSERT INTO channel (id, platform, name, is_indexed)
             VALUES (100, 'discord', 'general', TRUE);
             INSERT INTO message (id, channel_id, author_person_id, content, created_at)
             VALUES (9001, 100, {person}, 'see attached', now());
             INSERT INTO document (id, identity_key, content_hash, origin, media_type)
             VALUES (1, 'key', 'hash', 'attachment', 'application/pdf');
             INSERT INTO document_entry
                 (document_id, channel_id, message_id, uploader_person_id, entered_at)
             VALUES (1, 100, 9001, {person}, now());
             INSERT INTO document_chunk (document_id, ordinal, text, channel_ids)
             VALUES (1, 0, 'what the file said', '{{100}}')"
        ))
        .await;
    let removed = console.opt_out().await;
    assert_eq!(removed["documents"], 1, "{removed}");
    let left = console
        .database
        .count("document_chunk WHERE deleted_at IS NULL");
    assert_eq!(left.await, 0);
}

/// Exported runs keep the person's questions and the messages they quoted.
#[tokio::test]
async fn the_opt_out_service_withdraws_traces() {
    let console = Console::new().await;
    console
        .database
        .person(&PersonRef::new("discord", 42), "Sam")
        .await;
    let exported = "INSERT INTO trace_export (trace_id, asker_platform_user_id) VALUES ('t', 42)";
    console.database.run(exported).await;
    let removed = console.opt_out().await;
    assert_eq!(removed["traces_scheduled"], 1, "{removed}");
    let marked = console
        .database
        .count("trace_export WHERE deletion_requested_at IS NOT NULL");
    assert_eq!(marked.await, 1);
}

#[tokio::test]
async fn the_console_authenticates_with_the_postgres_operator_tokens() {
    let console = Console::new().await;
    assert_eq!(console.get("/api/status").send().await.status, 200);
    let revoked = "UPDATE admin_token SET revoked_at = now()";
    console.database.run(revoked).await;
    assert_eq!(console.get("/api/status").send().await.status, 401);
}

// --- the issuer decides what a token may do ----------------------------

fn sign_in(issuer: &str) -> Environ {
    let variables = sign_in_environ(issuer).into_iter();
    variables
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// An empty body: past the role check the handler refuses it with 400, so the status alone says on
/// which side of the check the request landed.
async fn opt_out_as_a_token(database: &TestDatabase, extra: Environ) -> (u16, Value) {
    let mut environ = variables(database).await;
    environ.extend(extra);
    let browser = Browser::new(build(&environ).app);
    let token = credential(database, "ana").await;
    let call = browser.post("/api/optouts").bearer(&token);
    call.json(&json!({})).send().await.both()
}

#[tokio::test]
async fn configuring_sign_in_makes_every_token_operator_only() {
    let database = TestDatabase::new().await;
    let answer = opt_out_as_a_token(&database, sign_in("https://auth.test")).await;
    assert_eq!(answer, (403, json!({"error": "requires admin"})));
}

/// The documented rollback: the other four stay set, and the console starts with sign-in off and
/// tokens admin again, rather than refusing to start when an urgent change is needed.
#[tokio::test]
async fn unsetting_only_the_issuer_is_the_break_glass_rollback() {
    let database = TestDatabase::new().await;
    let mut rolled_back = sign_in("https://auth.test");
    rolled_back.remove(ISSUER_VAR);
    let (status, _) = opt_out_as_a_token(&database, rolled_back.clone()).await;
    assert_eq!(status, 400); // past the admin check
    let mut environ = variables(&database).await;
    environ.extend(rolled_back);
    let process = build(&environ);
    assert!(process.sign_in.is_none());
    let login = Browser::new(process.app).get(LOGIN).send().await;
    assert_eq!(login.status, 404);
}

/// Unset or blank is not an issuer: lowering tokens then would lock everyone out.
#[tokio::test]
async fn without_an_issuer_a_token_stays_admin() {
    let database = TestDatabase::new().await;
    for issuer in [None, Some(""), Some("   ")] {
        let issuer = issuer.map(|issuer| (ISSUER_VAR.to_owned(), issuer.to_owned()));
        let answer = opt_out_as_a_token(&database, issuer.into_iter().collect()).await;
        assert_eq!(answer.0, 400);
    }
}

/// The whole round trip over the real tables, with either issuer.
#[tokio::test]
async fn sign_in_is_wired_to_postgres_and_the_injected_transport() {
    for shape in [Shape::CyberdyneAuth, Shape::Pyloros] {
        let database = TestDatabase::new().await;
        let fake = FakeOidc::start(shape, Clock::new()).await;
        fake.add(
            "ana-sub",
            "ana@cyberdyne.test",
            Some(&["cyberfriend:admin"]),
        );
        let mut environ = variables(&database).await;
        environ.extend(sign_in(&fake.url));
        let browser = Browser::new(build(&environ).app);
        let url = start(&browser, LOGIN).await;
        assert!(url.starts_with(&fake.url), "{url}");
        assert_eq!(database.count("admin_login").await, 1, "{shape:?}");
        let (code, state) = fake.authorize(&url, "ana-sub");
        let callback = format!("/auth/callback?code={code}&state={state}");
        assert_eq!(browser.get(&callback).send().await.status, 302);
        let live = database.count("admin_session WHERE sub = 'ana-sub' AND revoked_at IS NULL");
        assert_eq!(live.await, 1, "{shape:?}");
        let session = browser.get("/api/session").send().await;
        assert_eq!(session.json()["via"], "oidc", "{shape:?}");
        // Neither token was stored as it is.
        let sealed = "SELECT position('eyJ'::bytea IN access_token_enc) FROM admin_session";
        assert_eq!(database.value::<i32>(sealed).await, 0);
    }
}
