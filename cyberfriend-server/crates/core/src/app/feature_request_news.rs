//! Telling a person their suggestion's status changed, when they asked to be told.
//!
//! The admin console changes a status; it cannot message anybody. This sweep runs in the bot
//! process, which can, and sends one direct message per status change to the author of a suggestion
//! who asked for it. Nobody else is ever messaged:
//!
//! - **Opt-in only.** Answering Yes starts `notified_status` at the status they already know, so the
//!   first message is about the first change.
//! - **Once per change.** A row is claimed by advancing `notified_status` to the status it is about
//!   to announce, before the message is sent.
//! - **Never where they said no.** Opted-out people, people who turned notifications off and people
//!   whose direct messages are closed are not claimed.
//!
//! An unsent message is put back: a transient failure is retried on the next sweep, and a closed
//! direct message records the person as undeliverable, which leaves their news unclaimed until they
//! turn notifications back on.
use std::sync::Arc;

use crate::{
    app::{
        clock::{Clock, system_clock},
        feature_requests::status_label,
        language::Language,
        schedules::TaskMessenger,
        wording::say,
    },
    ports::{
        feature_requests::{StatusNews, StatusNewsStore},
        notifications::DeliveryResult,
    },
    pytext,
};

/// How often the bot looks for status changes to announce.
pub const SWEEP_INTERVAL_SECONDS: f64 = 600.0;

/// Messages per sweep at most; the rest wait for the next one.
pub const BATCH: usize = 50;

/// How much of their own suggestion the message quotes back to them.
pub const QUOTED_TEXT_CHARS: usize = 200;

/// `text` on one line, and at most `chars` characters long.
pub(crate) fn clip(text: &str, chars: usize) -> String {
    let line = pytext::collapse(text);
    if pytext::len(&line) <= chars {
        return line;
    }
    format!("{}…", pytext::head(&line, chars - 1))
}

/// The direct message, in the suggestion's own language.
pub fn status_message(news: &StatusNews) -> String {
    let language = match news.language.as_deref() {
        Some("pt") => Language::Portuguese,
        _ => Language::English,
    };
    let id = news.request_id;
    let status = status_label(news.status, language);
    let text = clip(&news.text, QUOTED_TEXT_CHARS);
    say!(
        language,
        "Your suggestion **#{id}** is now **{status}**.\n> {text}\n`/suggestions` lists all of \
         yours.",
        "Sua sugestão **#{id}** agora está: **{status}**.\n> {text}\n`/suggestions` mostra todas \
         as suas.",
    )
}

/// One sweep: claim the changes to announce, send each, put back the unsent.
pub struct StatusNewsRunner {
    store: Arc<dyn StatusNewsStore>,
    messenger: Arc<dyn TaskMessenger>,
    clock: Clock,
    batch: usize,
}

impl StatusNewsRunner {
    pub fn new(store: Arc<dyn StatusNewsStore>, messenger: Arc<dyn TaskMessenger>) -> Self {
        Self {
            store,
            messenger,
            clock: system_clock(),
            batch: BATCH,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_batch(mut self, batch: usize) -> Self {
        self.batch = batch;
        self
    }

    /// Sends what is due; how many messages arrived.
    ///
    /// One item's failure never abandons the rest of the batch: every claim is either sent or put
    /// back, so no status change is lost for good.
    pub async fn run_due(&self) -> anyhow::Result<usize> {
        let mut sent = 0;
        for news in self.store.claim_status_news(self.batch).await? {
            sent += usize::from(self.announce(&news).await);
        }
        Ok(sent)
    }

    async fn announce(&self, news: &StatusNews) -> bool {
        let request_id = news.request_id;
        let text = status_message(news);
        let delivery = self.messenger.deliver(&news.person, request_id, &text);
        let result = delivery.await.unwrap_or_else(|error| {
            // An unexpected failure is a transient one.
            tracing::error!(request_id, ?error, "suggestions.status_news_deliver_failed");
            DeliveryResult::Failed
        });
        if result == DeliveryResult::Sent {
            return true;
        }
        if let Err(error) = self.put_back(news, result).await {
            tracing::error!(request_id, ?error, "suggestions.status_news_release_failed");
        }
        tracing::info!(
            request_id,
            result = result.as_str(),
            "suggestions.status_news_not_sent"
        );
        false
    }

    async fn put_back(&self, news: &StatusNews, result: DeliveryResult) -> anyhow::Result<()> {
        self.store.release(news).await?;
        if result == DeliveryResult::Closed {
            let now = (self.clock)();
            self.store.record_undeliverable(&news.person, now).await?;
        }
        Ok(())
    }
}
