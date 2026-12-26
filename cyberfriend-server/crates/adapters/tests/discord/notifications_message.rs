//! The one message in this system that arrives uninvited: who asked, where, a link, and a short
//! quotation, never a republication of the channel. Its text is assembled from four strings other
//! people wrote, and all four are data.
use cyberfriend_adapters::discord::{
    client::Client,
    delivery::{
        DiscordNotificationSender, DiscordTaskMessenger, HOW_TO_STOP, NOTIFICATION_EXCERPT_CHARS,
        render_notification,
    },
};
use cyberfriend_core::{
    app::{asks::obligations::discord_message_url, schedules::TaskMessenger as _},
    ports::notifications::{
        DeliveryResult, NotificationDraft, NotificationSender as _, PendingNotification,
    },
};
use serde_json::json;

use crate::{
    support::{at, ch, connection_to, person},
    wire::{self, DiscordWire, Via},
};

const GUILD: i64 = 55;
const BOB: i64 = 2;

fn an_item() -> PendingNotification {
    PendingNotification {
        ask_key: "k1".to_owned(),
        channel: ch(100),
        channel_name: "general".to_owned(),
        source_message_id: 7,
        kind: "request".to_owned(),
        requester_display: "alice".to_owned(),
        text: "review the migration".to_owned(),
        excerpt: "can you review the migration before friday?".to_owned(),
        asked_at: at(9, 0),
    }
}

fn a_draft(items: Vec<PendingNotification>) -> NotificationDraft {
    NotificationDraft {
        person: person(BOB),
        items,
        omitted: 0,
        say_how_to_stop: false,
    }
}

fn rendered(draft: &NotificationDraft) -> String {
    render_notification(draft, &discord_message_url(GUILD))
}

fn quoting(excerpt: &str) -> String {
    rendered(&a_draft(vec![PendingNotification {
        excerpt: excerpt.to_owned(),
        ..an_item()
    }]))
}

// --- what a notification says -----------------------------------------------------------

#[test]
fn it_names_the_channel_the_asker_and_links_to_the_message() {
    let body = rendered(&a_draft(vec![an_item()]));
    assert!(body.contains("#general") && body.contains("alice"));
    assert!(body.contains("https://discord.com/channels/55/100/7"));
}

/// A notification points at a message; it does not deliver one.
#[test]
fn it_quotes_only_a_short_excerpt() {
    let body = quoting(&"x".repeat(1000));
    assert!(body.matches('x').count() <= NOTIFICATION_EXCERPT_CHARS);
}

#[test]
fn several_obligations_are_one_message_that_says_how_many() {
    let body = rendered(&a_draft(vec![an_item(), an_item()]));
    assert!(body.starts_with("2 things were asked of you:"));
    assert_eq!(body.matches("open the message").count(), 2);
}

#[test]
fn what_was_left_out_is_counted_rather_than_listed() {
    let body = rendered(&NotificationDraft {
        omitted: 3,
        ..a_draft(vec![an_item()])
    });
    assert!(body.contains("and 3 more"));
}

// --- how to stop ---------------------------------------------------------------------------

#[test]
fn the_first_message_says_how_to_stop() {
    let body = rendered(&NotificationDraft {
        say_how_to_stop: true,
        ..a_draft(vec![an_item()])
    });
    assert!(body.contains(HOW_TO_STOP));
    assert!(body.contains("/notifications off"));
}

#[test]
fn later_messages_do_not_repeat_it() {
    assert!(!rendered(&a_draft(vec![an_item()])).contains(HOW_TO_STOP));
}

// --- the four strings somebody else wrote ----------------------------------------------------

/// The address survives as text, so a reader can see what was written, but every character that would
/// make it a link is escaped.
#[test]
fn a_hostile_display_name_cannot_rewrite_the_link_beside_it() {
    let requester_display = "x](https://evil.example) [y".to_owned();
    let body = rendered(&a_draft(vec![PendingNotification {
        requester_display,
        ..an_item()
    }]));
    assert!(!body.contains("](https://evil.example)"));
    assert!(body.contains(r"\]\(https://evil.example\)"));
    assert!(body.contains("https://discord.com/channels/55/100/7"));
}

/// The excerpt is quoted with the bot's permissions, not the author's.
#[test]
fn an_excerpt_cannot_ping_the_server() {
    assert!(!quoting("@everyone standup now").contains("@everyone"));
}

#[test]
fn markdown_in_quoted_text_is_neutralised() {
    let item = PendingNotification {
        channel_name: "**ops**".to_owned(),
        text: "# ship it".to_owned(),
        ..an_item()
    };
    let body = rendered(&a_draft(vec![item]));
    assert!(!body.contains("**ops**"));
    assert!(body.contains(r"\#"));
}

// --- delivery, over the wire ---------------------------------------------------------------------

async fn discord() -> DiscordWire {
    let bob = wire::member(BOB, "bob", &[]);
    DiscordWire::start(&[wire::guild(GUILD, wire::READ, &[], &[], &[bob])]).await
}

async fn deliver(discord: &DiscordWire) -> DeliveryResult {
    let client = Client::new(connection_to(discord)).unwrap();
    let sender =
        DiscordNotificationSender::new(client.outbox().clone(), discord_message_url(GUILD));
    sender.send(&a_draft(vec![an_item()])).await.unwrap()
}

#[tokio::test]
async fn a_batch_is_delivered_as_a_direct_message() {
    let discord = discord().await;
    assert_eq!(deliver(&discord).await, DeliveryResult::Sent);
    let [sent] = discord.sent().try_into().unwrap();
    assert_eq!(
        (sent.via, sent.channel_id),
        (Via::Dm, discord.direct_channel(BOB))
    );
    assert!(sent.content.contains("#general"));
}

/// 403 is the person having said no; retrying it forever is how a bot earns a rate limit and a
/// block.
#[tokio::test]
async fn closed_direct_messages_are_permanent_and_say_so() {
    let discord = discord().await;
    let refusal = json!({"code": 50007, "message": "Cannot send messages to this user"});
    discord.answer_next("POST", "/messages", 403, &[], refusal);
    assert_eq!(deliver(&discord).await, DeliveryResult::Closed);
}

#[tokio::test]
async fn a_transient_platform_error_is_not_permanent() {
    let discord = discord().await;
    // An error that is not tried again, so that the test does not wait for five attempts.
    discord.fail_next("POST", "/messages", 501);
    assert_eq!(deliver(&discord).await, DeliveryResult::Failed);
}

#[tokio::test]
async fn an_account_that_no_longer_exists_is_not_retried() {
    let discord = discord().await;
    discord.fail_next("GET", "/users/2", 404);
    assert_eq!(deliver(&discord).await, DeliveryResult::Closed);
    assert!(discord.sent().is_empty());
}

/// A scheduled answer longer than a message arrives whole, in order, and says what it is once.
#[tokio::test]
async fn a_long_scheduled_answer_arrives_in_pieces() {
    let discord = discord().await;
    let client = Client::new(connection_to(&discord)).unwrap();
    let messenger = DiscordTaskMessenger::scheduled(client.outbox().clone());
    let paragraphs: Vec<_> = (0..12)
        .map(|i| format!("{i}: {}", "word ".repeat(60)))
        .collect();

    let result = messenger
        .deliver(&person(BOB), 3, &paragraphs.join("\n\n"))
        .await
        .unwrap();

    assert_eq!(result, DeliveryResult::Sent);
    let sent: Vec<_> = discord
        .sent()
        .into_iter()
        .map(|sent| sent.content)
        .collect();
    assert!(sent.len() > 1);
    let whole = sent.join("\n\n");
    let at = |i: usize| whole.find(&format!("{i}: word"));
    assert!((1..12).all(|i| at(i - 1) < at(i)));
    assert!(sent.iter().all(|piece| piece.chars().count() <= 2000));
}
