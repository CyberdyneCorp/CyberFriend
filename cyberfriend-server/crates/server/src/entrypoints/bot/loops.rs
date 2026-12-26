//! What the bot does unasked, beside the gateway.
//!
//! Every pass can only end in a direct message, and most first look up what somebody may read. Both
//! need the gateway: before it has told us about the guild everybody reads nothing, so a scheduled
//! question would be answered "nothing found", which is said as silence. So each loop waits for it.
//!
//! Each also survives its own failures and reports its passes on the health endpoint. A sweep that
//! died is silent, and so is one with nothing to say.
use std::time::Duration;

use cyberfriend_adapters::discord::accounts::LinkNotices;
use cyberfriend_core::app::{
    alerts::AlertRunner, clock::Clock, feature_request_news::StatusNewsRunner,
    notifications::NotificationDelivery, schedules::ScheduledTaskRunner,
};
use serde_json::{Value, json};
use tokio::{sync::watch, time::sleep};

use crate::health::HealthState;

/// How soon a queued notification is noticed. How long it waits is decided by the batching window.
pub const NOTIFICATION_DRAIN_INTERVAL: Duration = Duration::from_secs(15);
/// How soon after linking on the web the person is told.
pub const LINK_NOTICE_INTERVAL: Duration = Duration::from_secs(30);

/// When a loop starts, how often it runs, and where it says so.
#[derive(Clone)]
pub struct Pace {
    pub interval: Duration,
    /// True once the gateway has connected for the first time.
    pub ready: watch::Receiver<bool>,
    pub state: HealthState,
    pub clock: Clock,
}

impl Pace {
    /// Runs `pass` for ever. What it returns is reported as `detail`, with the time.
    async fn keep<F>(
        mut self,
        detail: &str,
        mut pass: impl FnMut() -> F,
        failed: impl Fn(anyhow::Error),
    ) where
        F: Future<Output = anyhow::Result<Value>>,
    {
        if self.ready.wait_for(|ready| *ready).await.is_err() {
            // The connection is gone for good, and the process ends with it.
            return std::future::pending().await;
        }
        loop {
            match pass().await {
                Ok(mut report) => {
                    let now = (self.clock)().timestamp_micros() as f64 / 1e6;
                    report["last_run_at"] = json!(now);
                    self.state.detail(detail, report);
                }
                Err(error) => failed(error),
            }
            sleep(self.interval).await;
        }
    }
}

/// Sends what ingest queued. A notification that was not sent stays queued until it expires.
pub async fn notification_loop(delivery: NotificationDelivery, pace: Pace) {
    let clock = pace.clock.clone();
    let pass = || async { Ok(delivery.deliver(clock()).await?.as_json()) };
    let failed = |error| tracing::error!(?error, "notifications.drain_failed");
    pace.keep("notifications", pass, failed).await;
}

/// Asks the questions people scheduled. The time of the next run is set before a question is asked,
/// so one that failed is asked again then.
pub async fn scheduled_task_loop(runner: ScheduledTaskRunner, pace: Pace) {
    let clock = pace.clock.clone();
    let pass = || async { Ok(json!({"delivered": runner.run_due(clock()).await?})) };
    let failed = |error| tracing::error!(?error, "schedules.sweep_failed");
    pace.keep("scheduled_tasks", pass, failed).await;
}

pub async fn alert_loop(runner: AlertRunner, pace: Pace) {
    let clock = pace.clock.clone();
    let pass = || async { Ok(json!({"delivered": runner.run_due(clock()).await?})) };
    let failed = |error| tracing::error!(?error, "alerts.sweep_failed");
    pace.keep("position_alerts", pass, failed).await;
}

/// Tells people about accounts the admin process linked, which cannot message them itself.
pub async fn link_notice_loop(notices: LinkNotices, pace: Pace) {
    let pass = || async { Ok(json!({"sent": notices.announce().await?})) };
    let failed = |error| tracing::error!(?error, "accounts.link_notices_failed");
    pace.keep("link_notices", pass, failed).await;
}

/// Tells authors that the status of their suggestion changed in the console.
pub async fn suggestion_news_loop(runner: StatusNewsRunner, pace: Pace) {
    let pass = || async { Ok(json!({"delivered": runner.run_due().await?})) };
    let failed = |error| tracing::error!(?error, "suggestions.status_sweep_failed");
    pace.keep("suggestion_news", pass, failed).await;
}
