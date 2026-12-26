//! Messages nobody just asked for: obligations, scheduled questions and suggestion news.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        ask::AskService,
        clock::Clock,
        feature_request_news::StatusNewsRunner,
        notifications::{
            NotificationDelivery, NotificationPolicy, NotificationPreferences, ObligationNotifier,
        },
        reasoning::errors::ConfigurationError,
        schedules::{ScheduleService, ScheduledTaskRunner, TaskMessenger},
    },
    ports::{acl::AclResolver, notifications::NotificationSender},
};
use cyberfriend_postgres::{
    feature_requests_postgres::PostgresStatusNewsStore, notify_postgres::PostgresNotificationQueue,
    schedules_postgres::PostgresScheduleStore,
};
use sqlx::PgPool;

use super::bounds::{count, hours, whole_seconds};
use crate::config::Settings;

/// The bounds on messaging somebody who asked for nothing.
///
/// Its confidence is the one the answer path reports from, so nobody is messaged about an obligation
/// that their own list would not show.
pub fn notification_policy(settings: &Settings) -> Result<NotificationPolicy, ConfigurationError> {
    Ok(NotificationPolicy {
        batch_window: whole_seconds(
            "NOTIFICATION_BATCH_WINDOW_SECONDS",
            settings.notification_batch_window_seconds,
        )?,
        min_interval: whole_seconds(
            "NOTIFICATION_MIN_INTERVAL_SECONDS",
            settings.notification_min_interval_seconds,
        )?,
        max_age: hours(
            "NOTIFICATION_MAX_AGE_HOURS",
            settings.notification_max_age_hours,
        )?,
        expire_after: hours(
            "NOTIFICATION_EXPIRE_HOURS",
            settings.notification_expire_hours,
        )?,
        max_items: count("NOTIFICATION_MAX_ITEMS", settings.notification_max_items)?,
        min_confidence: settings.ask_min_confidence,
        ..NotificationPolicy::default()
    })
}

fn queue(pool: &PgPool) -> Arc<PostgresNotificationQueue> {
    Arc::new(PostgresNotificationQueue::new(pool.clone()))
}

/// The ingest half: obligations become queue rows. It sends nothing.
pub fn build_obligation_notifier(
    settings: &Settings,
    pool: &PgPool,
) -> Result<ObligationNotifier, ConfigurationError> {
    tracing::info!(
        batch_window_seconds = settings.notification_batch_window_seconds,
        min_interval_seconds = settings.notification_min_interval_seconds,
        max_age_hours = settings.notification_max_age_hours,
        "composition.notifications"
    );
    Ok(ObligationNotifier::new(
        queue(pool),
        notification_policy(settings)?,
    ))
}

/// The bot half: queue rows become one direct message per person.
///
/// `acl` is the whole permission check at sending time. It must read live guild state and scope, so
/// that somebody who lost a channel since the extraction is not told what was said in it.
pub fn build_notification_delivery(
    settings: &Settings,
    pool: &PgPool,
    acl: Arc<dyn AclResolver>,
    sender: Arc<dyn NotificationSender>,
) -> Result<NotificationDelivery, ConfigurationError> {
    let policy = notification_policy(settings)?;
    Ok(NotificationDelivery::new(queue(pool), acl, sender, policy))
}

/// The person's own switch, for `/notifications`: the row that delivery reads.
pub fn build_notification_preferences(pool: &PgPool) -> NotificationPreferences {
    NotificationPreferences::new(queue(pool))
}

fn schedule_store(settings: &Settings, pool: &PgPool) -> Option<Arc<PostgresScheduleStore>> {
    let cap = settings.scheduled_tasks_per_person;
    let store = || Arc::new(PostgresScheduleStore::with_cap(pool.clone(), cap));
    settings.scheduled_tasks_enabled.then(store)
}

/// The `/schedule` commands, or `None` when the feature is off.
pub fn build_schedules(settings: &Settings, pool: &PgPool) -> Option<ScheduleService> {
    Some(ScheduleService::new(schedule_store(settings, pool)?))
}

/// The sweep that runs due tasks, or `None` when the feature is off.
///
/// `asks` is the process's own service: a scheduled run is the same question by the same person, and
/// a second service would be a second set of rules about what they may read.
pub fn build_task_runner(
    settings: &Settings,
    pool: &PgPool,
    asks: Arc<AskService>,
    messenger: Arc<dyn TaskMessenger>,
) -> Option<ScheduledTaskRunner> {
    let store = schedule_store(settings, pool)?;
    Some(ScheduledTaskRunner::new(store, asks, messenger))
}

/// The sweep that tells an author their suggestion's status changed. Only people who said Yes are
/// ever messaged, so it is not behind a setting.
pub fn build_feature_request_news(
    pool: &PgPool,
    messenger: Arc<dyn TaskMessenger>,
    clock: Clock,
) -> StatusNewsRunner {
    let store = Arc::new(PostgresStatusNewsStore::new(pool.clone()));
    StatusNewsRunner::new(store, messenger).with_clock(clock)
}
