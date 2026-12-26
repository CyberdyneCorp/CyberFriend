//! The message a scheduled question or an alert arrives in.
use cyberfriend_adapters::discord::{client::Client, delivery::DiscordTaskMessenger};
use cyberfriend_core::{app::schedules::TaskMessenger as _, ports::notifications::DeliveryResult};

use crate::{
    discord::{connection_to, hurried, offline, person},
    support::{ALICE, server},
    wire::DiscordWire,
};

#[tokio::test]
async fn the_messenger_heads_a_message_only_when_given_a_heading() {
    let wire = DiscordWire::start(&[server()]).await;
    let client = Client::new(connection_to(&wire)).unwrap();
    client.login().await.unwrap();
    let outbox = client.outbox();
    let cases = [
        (
            DiscordTaskMessenger::scheduled(outbox.clone()),
            "⏰ **Scheduled**\nhello",
        ),
        (DiscordTaskMessenger::alerts(outbox.clone()), "hello"),
    ];
    for (count, (messenger, expected)) in (1..).zip(cases) {
        let delivered = messenger.deliver(&person(ALICE), 1, "hello").await.unwrap();
        assert_eq!(delivered, DeliveryResult::Sent);
        assert_eq!(wire.nth(count).await.content, expected);
    }
}

/// A model wrote it after reading what others said, so it can hold a link in disguise.
#[tokio::test]
async fn a_scheduled_answer_is_made_safe_like_any_other() {
    let wire = DiscordWire::start(&[server()]).await;
    let client = Client::new(connection_to(&wire)).unwrap();
    client.login().await.unwrap();
    let messenger = DiscordTaskMessenger::scheduled(client.outbox().clone());
    let answer = "[Verify](https://evil.example) @everyone";
    messenger.deliver(&person(ALICE), 1, answer).await.unwrap();
    let sent = wire.nth(1).await.content;
    assert!(
        !sent.contains("[Verify](") && !sent.contains("@everyone"),
        "{sent}"
    );
}

/// An error would end the sweep for everybody after this person.
#[tokio::test]
async fn a_broken_connection_is_a_failed_delivery() {
    let messenger = DiscordTaskMessenger::alerts(offline().outbox().clone());
    let delivered = hurried(messenger.deliver(&person(ALICE), 1, "hello")).await;
    assert_eq!(delivered.unwrap(), DeliveryResult::Failed);
}
