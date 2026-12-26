//! The process on a real database.
use std::time::Duration;

use axum::http::StatusCode;
use cyberfriend_core::app::tokens::{TokenDirectory, TokenStore};
use cyberfriend_server::{
    config::Settings,
    entrypoints::mcp::{Service, discord_permissions},
    mcp::auth::PostgresTokenStore,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{
    acl_cache_invalidation::{connection, demote_alice, discord},
    database::TestDatabase,
    scope_and_market_wiring::{built_on, environment},
    support::{Client, GENERAL, GUILD, LEADERSHIP, alice, get, listed},
    wire::{self, DiscordWire},
};

fn url_of(db: &TestDatabase) -> String {
    let url = std::env::var("TEST_DATABASE_URL").unwrap();
    let name = db
        .pool()
        .connect_options()
        .get_database()
        .unwrap()
        .to_owned();
    let mut url = url::Url::parse(&url).unwrap();
    url.set_path(&name);
    url.into()
}

/// Stored configuration counts from the first request on: the environment would serve a channel
/// that an operator removed.
#[tokio::test]
async fn permissions_are_built_on_the_stored_scope() {
    let db = TestDatabase::new().await;
    db.run(
        "INSERT INTO app_setting (key, value, updated_by) \
         VALUES ('indexed_channel_ids', '200 300', 'operator')",
    )
    .await;
    let (service, handed) = built_on(&environment(&url_of(&db))).await;
    assert_eq!(handed, [200, 300]);

    // The database answers, but nothing is known about permissions yet.
    let ready = get(&service.app, "/ready", &[]).await;
    assert_eq!(ready.status, StatusCode::SERVICE_UNAVAILABLE);
    let ready = ready.json();
    assert_eq!(ready["database_reachable"], true, "{ready}");
    assert_eq!(ready["gateway_connected"], false, "{ready}");
}

/// The credential of Discord is in the process, so nothing it answers may show it.
#[tokio::test]
async fn no_answer_shows_a_credential_of_the_process() {
    let db = TestDatabase::new().await;
    let (service, _) = built_on(&environment(&url_of(&db))).await;
    let answers = [
        get(&service.app, "/health", &[]).await,
        get(&service.app, "/ready", &[]).await,
        get(&service.app, "/mcp", &[]).await,
        Client::new(&service.app, "cfm_x")
            .post("ping", ().into())
            .await,
    ];
    for answer in answers {
        let shown = format!("{answer:?}");
        assert!(!shown.contains("not-a-"), "{shown}");
        assert!(!shown.contains("postgres"), "{shown}");
    }
}

/// The process as it runs: over HTTP, on its database, connected to a Discord on this machine.
#[tokio::test]
async fn a_lost_role_and_a_revoked_token_are_in_force_on_the_next_request() {
    let db = TestDatabase::new().await;
    db.channel(GENERAL).await;
    db.channel(LEADERSHIP).await;
    let discord = DiscordWire::start(&[discord()]).await;
    let mut environment = environment(&url_of(&db));
    environment.insert("DISCORD_TOKEN".into(), wire::TOKEN.into());
    environment.insert("INDEXED_CHANNEL_IDS".into(), "100 300".into());
    let settings = Settings::from_variables(environment.clone()).unwrap();
    let service = Service::build(&settings, &environment, |scope| {
        discord_permissions(connection(&discord), GUILD, scope)
    });
    let service = service.await.unwrap();
    let app = service.app.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let running = tokio::spawn(service.serve(listener));

    let tokens = PostgresTokenStore::new(db.pool());
    let issued = tokens.issue(&alice(), "").await.unwrap();
    let http = reqwest::Client::new();
    let ask = async || {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "list_channels"}});
        let request = http.post(format!("{url}/mcp")).bearer_auth(&issued.token);
        let request = request
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        request.body(call.to_string()).send().await.unwrap()
    };
    let ready = async || get(&app, "/ready", &[]).await.status == StatusCode::OK;
    let connected = tokio::time::timeout(Duration::from_secs(5), async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    connected.await.expect("the process is ready");

    let channels = async || {
        let body: Value = serde_json::from_slice(&ask().await.bytes().await.unwrap()).unwrap();
        listed(&body["result"]["structuredContent"]["channels"])
    };
    let until = async |expected: &[String]| {
        let soon = tokio::time::timeout(Duration::from_secs(5), async {
            while channels().await != expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        soon.await.expect("the change is in force");
    };

    until(&[GENERAL.to_string(), LEADERSHIP.to_string()]).await;
    demote_alice(&discord);
    until(&[GENERAL.to_string()]).await;
    tokens.revoke(&alice()).await.unwrap();
    assert_eq!(ask().await.status().as_u16(), 401);

    let health = format!("{:?}", get(&app, "/health", &[]).await);
    assert!(!health.contains(wire::TOKEN), "{health}");
    running.abort();
}
