//! Commands that write, through the process that was assembled.
use std::time::Duration;

use cyberfriend_adapters::oidc_client::IssuerHttp;
use cyberfriend_core::app::{
    accounts::ConsentDraft, language::Language, privacy::RetentionFacts, scope::ScopeProvider,
};
use cyberfriend_server::composition::Edges;
use serde_json::{Value, json};
use tokio::{io::AsyncReadExt, net::TcpListener};

use super::{asked, edges_over, said, seeded};
use crate::{
    running::{DESIGN, Running, assembled, running},
    support::{GENERAL, LEAD, LEADERSHIP, STAFF, channel, person},
};

fn design() -> Value {
    json!([{"name": "channel", "type": 7, "value": DESIGN.to_string()}])
}

async fn channels_listed(bot: &Running) -> String {
    let reply = bot.reply_to(|bot| bot.command(LEAD, "channels", &json!([])));
    reply.await.text()
}

/// The scope that `/index` writes is the one answers are bounded by and the one `/channels` lists.
#[tokio::test]
async fn a_channel_indexed_through_the_built_bot_is_retrievable_at_once() {
    let db = seeded().await;
    db.channel(DESIGN).await;
    let bot = running(edges_over(&db), &[]).await;
    assert!(!bot.readable_by(LEAD).await.contains(&channel(DESIGN)));
    assert!(!channels_listed(&bot).await.contains("<#200>"));

    bot.command(LEAD, "index", &design());
    let in_design = |wire: &crate::wire::DiscordWire| {
        let sent = wire.sent().into_iter();
        sent.rev().find(|sent| sent.channel_id == DESIGN)
    };
    bot.wire.until("the notice in the channel", in_design).await;
    // The notice and the private reply, after the first list.
    bot.wire.nth(3).await;
    assert!(bot.readable_by(LEAD).await.contains(&channel(DESIGN)));
    assert!(channels_listed(&bot).await.contains("<#200>"));
    // The setting that changed, and who asked for it from Discord.
    assert_eq!(db.count("config_audit").await, 2);

    // What was said there leaves with it.
    said(&db, 20, DESIGN, "the logo is blue").await;
    let before = bot.wire.sent().len();
    bot.command(LEAD, "unindex", &design());
    bot.wire.nth(before + 1).await;
    let kept = format!("message WHERE channel_id = {DESIGN}");
    assert_eq!(db.count(&kept).await, 0);
    let windows = format!("conversation_window WHERE channel_id = {DESIGN} AND deleted_at IS NULL");
    assert_eq!(db.count(&windows).await, 0);
    let readable = bot.readable_by(LEAD).await;
    assert_eq!(readable, [channel(GENERAL), channel(LEADERSHIP)].into());
}

/// The environment still names a channel that an operator took out. Nobody is answered from it, not
/// even before the first refresh of the running process.
#[tokio::test]
async fn the_stored_scope_is_in_force_before_the_process_runs() {
    let db = seeded().await;
    db.run(
        "INSERT INTO app_setting (key, value, updated_by) \
         VALUES ('indexed_channel_ids', '100', 'ana')",
    )
    .await;
    let process = assembled(edges_over(&db), &[]).await;
    assert_eq!(process.scope.current(), [GENERAL].into());
    let bot = running(edges_over(&db), &[]).await;
    assert_eq!(bot.readable_by(LEAD).await, [channel(GENERAL)].into());
}

/// Somebody who does not manage the channel changes nothing.
#[tokio::test]
async fn a_member_cannot_index_a_channel() {
    let db = seeded().await;
    let bot = running(edges_over(&db), &[]).await;
    let refused = bot.reply_to(|bot| bot.command(STAFF, "index", &design()));
    assert!(refused.await.ephemeral);
    assert!(!bot.readable_by(LEAD).await.contains(&channel(DESIGN)));
    assert_eq!(db.count("app_setting").await, 0);
    // The attempt is on record.
    assert_eq!(db.count("config_audit").await, 1);
}

#[tokio::test]
async fn the_bot_process_writes_a_correction() {
    let db = seeded().await;
    asked(&db, 10).await;
    let bot = running(edges_over(&db), &[]).await;
    let options = json!([
        {"name": "ask", "type": 3, "value": "ask-10"},
        {"name": "outcome", "type": 3, "value": "not_mine"},
    ]);
    // Not the lead's to close.
    let refused = bot.reply_to(|bot| bot.command(LEAD, "resolve", &options));
    assert!(refused.await.ephemeral);
    assert_eq!(db.count("ask_correction").await, 0);

    let closed = bot.reply_to(|bot| bot.command(STAFF, "resolve", &options));
    assert!(closed.await.ephemeral);
    assert_eq!(db.count("ask_correction").await, 1);
}

#[tokio::test]
async fn the_privacy_report_states_what_the_deployment_is_configured_with() {
    let db = seeded().await;
    let periods = [
        ("TRACE_RETENTION_DAYS", "45"),
        ("MEMORY_RETENTION_DAYS", "7"),
        ("BACKUP_RETENTION_DAYS", "14"),
    ];
    let process = assembled(edges_over(&db), &periods).await;
    let privacy = process.features.privacy.unwrap();
    let report = privacy.report(&person(LEAD)).await.unwrap();
    let expected = RetentionFacts {
        tracing: false,
        trace_retention_days: 45,
        memory_retention_days: 7,
        backup_retention_days: Some(14),
    };
    assert_eq!(report.retention, expected);
}

/// Only the client of the edges knows this address. What is sent over it is tested with the adapter.
#[tokio::test]
async fn the_account_command_asks_the_issuer_over_the_edges_transport() {
    let db = seeded().await;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve("auth.example.com", address);
    let edges = Edges {
        issuer: IssuerHttp::new(client, Duration::from_secs(5)).unwrap(),
        ..edges_over(&db)
    };
    let process = assembled(
        edges,
        &[
            ("ACCOUNT_PROVISIONING_ENABLED", "true"),
            ("PROVISIONING_EMAIL_KEY", "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk"),
            ("ADMIN_PUBLIC_URL", "https://console.example.com"),
            ("ACCOUNT_PROVISIONING_ISSUER", "https://auth.example.com"),
            ("ACCOUNT_PROVISIONING_CLIENT_ID", "cf-provision"),
            ("ACCOUNT_PROVISIONING_CLIENT_SECRET", "s3cret"),
        ],
    )
    .await;
    let accounts = process.features.accounts.unwrap();
    let draft = ConsentDraft {
        name: Some("Leo".into()),
        email: Some("leo@example.com".into()),
        language: Language::English,
    };
    let greeting = async {
        let (mut connection, _) = server.accept().await.unwrap();
        let mut hello = vec![0; 2048];
        let length = connection.read(&mut hello).await.unwrap();
        String::from_utf8_lossy(&hello[..length]).into_owned()
    };
    let who = person(LEAD);
    let confirming = accounts.confirm(&who, &draft);
    let both = async { tokio::join!(confirming, greeting) };
    let (_, hello) = tokio::time::timeout(Duration::from_secs(5), both)
        .await
        .expect("the issuer was not asked");
    assert!(hello.contains("auth.example.com"), "{hello:?}");
}
