//! `/account` is offered only where an account can be requested.
use std::sync::Arc;

use cyberfriend_adapters::discord::bot::Features;
use cyberfriend_core::{
    app::accounts::AccountService,
    testing::{
        account_provisioner::RecordingProvisioner, account_store::FakeAccountStore,
        fact_store::FakeFactStore,
    },
};

use crate::{
    support::{ALICE, Answers, Desk, desk},
    wire::DiscordWire,
};

fn with_accounts() -> Features {
    let accounts = AccountService::new(
        Arc::new(FakeAccountStore::default()),
        Arc::new(RecordingProvisioner::default()),
        Arc::new(FakeFactStore::default()),
        &[b'k'; 32],
        "https://admin.example.com",
    );
    Features {
        accounts: Some(Arc::new(accounts)),
        ..Features::default()
    }
}

fn offers_account(wire: &DiscordWire) -> bool {
    let requests = wire.requests();
    let mut registered = requests
        .iter()
        .filter(|request| request.method == "PUT")
        .flat_map(|request| request.body.as_array().unwrap());
    registered.any(|command| command["name"] == "account")
}

#[tokio::test]
async fn the_command_is_offered_only_when_attached() {
    let answers = Answers::saying("ok");
    let without = desk(&answers).await;
    assert!(!offers_account(&without.wire));
    let with = Desk::start(&answers, |asks| asks, |_| with_accounts()).await;
    assert!(offers_account(&with.wire));
}

/// Somebody may still use it from before a restart that took it away.
#[tokio::test]
async fn using_it_without_accounts_answers_nothing_and_ends_nothing() {
    let desk = desk(&Answers::saying("ok")).await;
    let create = serde_json::json!({"id": "1", "name": "account", "type": 1,
                                    "options": [{"type": 1, "name": "create", "options": []}]});
    let channel_id = desk.wire.direct_channel(ALICE);
    desk.wire.command(ALICE, None, channel_id, create);
    desk.settle().await;
    desk.dm(ALICE, "still there?");
    assert_eq!(desk.only().await.content, "ok");
}
