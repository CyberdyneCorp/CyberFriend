//! Messages nobody is waiting for: notifications, scheduled answers and alerts, by direct message.
//!
//! "They do not accept direct messages from us" is told apart from every other failure, because only
//! the first is permanent: Discord answers a closed DM with 403, and treating that as transient means
//! knocking on a shut door on every pass, for ever.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::{
    app::{asks::obligations::MessageUrl, schedules::TaskMessenger},
    domain::identity::PersonRef,
    ports::notifications::{
        DeliveryResult, NotificationDraft, NotificationSender, PendingNotification,
    },
};

use super::{
    formatting::{escape_markdown, masked_link, sanitize_answer, split_message},
    outbound::Body,
    outbox::Outbox,
    rendering::clip,
    rest::{Rest, RestError},
};

pub const NOTIFICATIONS_COMMAND: &str = "/notifications";

/// Said in the first message somebody ever receives, and only there. A person who cannot find the
/// off switch will block the bot instead.
pub const HOW_TO_STOP: &str = "-# You're getting this because someone addressed a request to you in a \
    channel you can read. `/notifications off` stops these.";

/// Shorter than in an answer. A notification points to a message; a long quotation would republish
/// channel content into a direct message nobody asked for.
pub const NOTIFICATION_EXCERPT_CHARS: usize = 120;

/// Marks an answer nobody just asked for. Without it a message arriving at 3am reads as the assistant
/// volunteering something.
pub const SCHEDULED_PREFIX: &str = "⏰ **Scheduled**";

fn phrasing(kind: &str) -> &'static str {
    match kind {
        "request" => "asked you to",
        "commitment" => "noted that you would",
        _ => "asked you",
    }
}

/// One obligation: channel, who asked, what for, a link and a short quotation.
///
/// Every string is escaped, for somebody else chose them all: a display name spelled
/// `x](https://evil.example) [y` would otherwise rewrite the link next to it.
fn notification_line(item: &PendingNotification, url: &MessageUrl) -> String {
    let link = masked_link(
        "open the message",
        &url(&item.channel, item.source_message_id),
    );
    let mut line = format!(
        "- **#{}** — {} {}: {} ({link})",
        escape_markdown(&item.channel_name),
        escape_markdown(&item.requester_display),
        phrasing(&item.kind),
        escape_markdown(&item.text),
    );
    let excerpt = clip(&item.excerpt, NOTIFICATION_EXCERPT_CHARS);
    if !excerpt.is_empty() {
        line.push_str(&format!("\n  -# “{}”", escape_markdown(&excerpt)));
    }
    line
}

/// The whole batched message, the one piece of text in the system that arrives uninvited.
pub fn render_notification(draft: &NotificationDraft, url: &MessageUrl) -> String {
    let omitted = draft.omitted;
    let count = draft.items.len() + omitted;
    let mut lines = vec![match count {
        1 => "Someone asked you for something:".to_owned(),
        _ => format!("{count} things were asked of you:"),
    }];
    lines.extend(draft.items.iter().map(|item| notification_line(item, url)));
    if omitted > 0 {
        // Counted rather than listed: the rest are still queued and are not lost.
        lines.push(format!("-# …and {omitted} more."));
    }
    if draft.say_how_to_stop {
        lines.push(HOW_TO_STOP.to_owned());
    }
    lines.join("\n")
}

/// What the log calls each way a delivery fails.
struct Failures {
    not_found: &'static str,
    lookup_failed: &'static str,
    not_delivered: &'static str,
}

async fn send_pieces(outbox: &Outbox, user_id: i64, text: &str) -> Rest<()> {
    for piece in split_message(text) {
        outbox.send_direct(user_id, Body::text(piece), None).await?;
    }
    Ok(())
}

/// Never an error: one connection that breaks must not end a sweep over many people.
async fn deliver(
    outbox: &Outbox,
    person: &PersonRef,
    text: &str,
    failures: &Failures,
    task_id: Option<i64>,
) -> DeliveryResult {
    let user_id = person.platform_user_id;
    if let Err(error) = outbox.fetch_user(user_id).await {
        return not_looked_up(error, person, failures);
    }
    match send_pieces(outbox, user_id, text).await {
        Ok(()) => DeliveryResult::Sent,
        Err(error) => not_sent(error, person, failures, task_id),
    }
}

fn not_looked_up(error: RestError, person: &PersonRef, failures: &Failures) -> DeliveryResult {
    // The account no longer exists: permanent, like a closed DM.
    if error.is_not_found() {
        tracing::info!(%person, "{}", failures.not_found);
        return DeliveryResult::Closed;
    }
    tracing::warn!(%person, ?error, "{}", failures.lookup_failed);
    DeliveryResult::Failed
}

fn not_sent(
    error: RestError,
    person: &PersonRef,
    failures: &Failures,
    task_id: Option<i64>,
) -> DeliveryResult {
    // Their direct messages are closed, or they have blocked the bot. Either way they said no.
    if error.is_forbidden() {
        return DeliveryResult::Closed;
    }
    tracing::warn!(%person, task_id, ?error, "{}", failures.not_delivered);
    DeliveryResult::Failed
}

/// Delivers one batch of notifications as a direct message.
pub struct DiscordNotificationSender {
    outbox: Arc<Outbox>,
    message_url: MessageUrl,
}

impl DiscordNotificationSender {
    pub fn new(outbox: Arc<Outbox>, message_url: MessageUrl) -> Self {
        Self {
            outbox,
            message_url,
        }
    }
}

#[async_trait]
impl NotificationSender for DiscordNotificationSender {
    async fn send(&self, draft: &NotificationDraft) -> anyhow::Result<DeliveryResult> {
        const FAILURES: Failures = Failures {
            not_found: "notifications.user_not_found",
            lookup_failed: "notifications.user_lookup_failed",
            not_delivered: "notifications.not_delivered",
        };
        let text = render_notification(draft, &self.message_url);
        Ok(deliver(&self.outbox, &draft.person, &text, &FAILURES, None).await)
    }
}

/// Delivers a finished text somebody asked for earlier, such as the answer to a scheduled question.
pub struct DiscordTaskMessenger {
    outbox: Arc<Outbox>,
    prefix: &'static str,
}

impl DiscordTaskMessenger {
    pub fn scheduled(outbox: Arc<Outbox>) -> Self {
        Self {
            outbox,
            prefix: SCHEDULED_PREFIX,
        }
    }

    /// For position alerts, whose text carries its own heading in the alert's language.
    pub fn alerts(outbox: Arc<Outbox>) -> Self {
        Self { outbox, prefix: "" }
    }
}

#[async_trait]
impl TaskMessenger for DiscordTaskMessenger {
    async fn deliver(
        &self,
        person: &PersonRef,
        task_id: i64,
        text: &str,
    ) -> anyhow::Result<DeliveryResult> {
        const FAILURES: Failures = Failures {
            not_found: "schedules.user_not_found",
            lookup_failed: "schedules.user_lookup_failed",
            not_delivered: "schedules.not_delivered",
        };
        let body = if self.prefix.is_empty() {
            text.to_owned()
        } else {
            // A model wrote it after reading other people's messages, as it does any answer.
            format!("{}\n{}", self.prefix, sanitize_answer(text))
        };
        Ok(deliver(&self.outbox, person, &body, &FAILURES, Some(task_id)).await)
    }
}
