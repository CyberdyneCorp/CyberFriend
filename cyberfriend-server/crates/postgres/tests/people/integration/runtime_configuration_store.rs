//! Stored configuration against a real database.
//!
//! The unit tests pin the rules; these pin the statements, which is where the rules are actually
//! enforced: the audit row is written by the same statement as the setting, the "before" it records
//! is the value that was really displaced, and a database that cannot be reached is an error instead
//! of an empty configuration. The difference between "nothing is stored" and "we could not look" is
//! the whole failure rule.
use std::{collections::BTreeSet, sync::Arc};

use cyberfriend_core::{
    app::configuration::{
        ConfigurationEditor, ConfigurationRefused, Environment, INDEXED_CHANNEL_IDS, RefreshReport,
        RuntimeConfiguration, StartingSettings,
    },
    ports::configuration::{ConfigurationStore, SettingSource},
};
use cyberfriend_postgres::config_postgres::PostgresConfigurationStore;
use sqlx::FromRow;

use crate::{seeds::refusal, support::TestDatabase};

#[derive(Debug, Default, PartialEq, Eq, FromRow)]
struct AuditRow {
    operator: String,
    setting: String,
    kind: String,
    before_value: Option<String>,
    after_value: Option<String>,
    reason: Option<String>,
}

async fn audit_rows(db: &TestDatabase) -> Vec<AuditRow> {
    sqlx::query_as(
        "SELECT operator, setting, kind, before_value, after_value, reason \
         FROM config_audit ORDER BY id",
    )
    .fetch_all(&**db)
    .await
    .unwrap()
}

/// Channels 100 and 200 are indexed, as the environment says.
fn running(store: Arc<dyn ConfigurationStore>) -> RuntimeConfiguration {
    let settings = StartingSettings {
        indexed_channel_ids: BTreeSet::from([100, 200]),
        ..StartingSettings::default()
    };
    let environ = Environment::from([("INDEXED_CHANNEL_IDS".into(), "100 200".into())]);
    RuntimeConfiguration::from_settings(store, &settings, &environ)
}

fn indexed(config: &RuntimeConfiguration) -> Vec<i64> {
    let channels = config.current().get(&INDEXED_CHANNEL_IDS);
    channels.into_iter().collect()
}

fn problems(report: &RefreshReport) -> Vec<(&str, &str)> {
    let problems = report.problems.iter();
    problems.map(|p| (p.key.as_str(), p.kind)).collect()
}

#[tokio::test]
async fn a_stored_setting_round_trips_with_its_attribution() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    let before: chrono::DateTime<chrono::Utc> = db.value("SELECT now()").await;
    store
        .put("indexed_channel_ids", "100 200", "ana", None)
        .await
        .unwrap();
    let loaded = store.load().await.unwrap();
    assert_eq!(loaded.len(), 1);
    let setting = &loaded[0];
    assert_eq!(
        (&*setting.key, &*setting.raw, &*setting.updated_by),
        ("indexed_channel_ids", "100 200", "ana")
    );
    assert!((setting.updated_at - before).abs() < chrono::TimeDelta::minutes(1));
}

#[tokio::test]
async fn the_change_and_its_record_are_written_together() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    for (raw, operator) in [("100 200", "ana"), ("100", "bruno")] {
        store
            .put("indexed_channel_ids", raw, operator, None)
            .await
            .unwrap();
    }
    let applied = |operator: &str, before: Option<&str>, after: &str| AuditRow {
        operator: operator.to_owned(),
        setting: "indexed_channel_ids".to_owned(),
        kind: "applied".to_owned(),
        before_value: before.map(str::to_owned),
        after_value: Some(after.to_owned()),
        reason: None,
    };
    let expected = [
        applied("ana", None, "100 200"),
        // The value this write actually displaced, read in the same statement that displaced it.
        applied("bruno", Some("100 200"), "100"),
    ];
    assert_eq!(audit_rows(&db).await, expected);
}

#[tokio::test]
async fn clearing_records_what_was_removed() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    let key = "web_max_calls_per_run";
    store.put(key, "9", "ana", None).await.unwrap();
    store.clear(key, "bruno", None).await.unwrap();
    assert!(store.load().await.unwrap().is_empty());
    let cleared = audit_rows(&db).await.pop().unwrap();
    assert_eq!(cleared.before_value.as_deref(), Some("9"));
    assert_eq!(cleared.after_value, None);
}

/// A record of a change that did not happen is a record nobody can trust.
#[tokio::test]
async fn clearing_a_setting_that_is_not_stored_records_nothing() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    let cleared = store.clear("web_max_calls_per_run", "ana", None).await;
    cleared.unwrap();
    assert_eq!(audit_rows(&db).await, []);
}

#[tokio::test]
async fn a_refusal_is_recorded_without_the_value_it_refused() {
    let db = TestDatabase::new().await;
    let store = Arc::new(PostgresConfigurationStore::new(db.pool()));
    let secret = "sk-live-do-not-store-this";
    let editor = ConfigurationEditor::new(store.clone());
    let error = editor.set("llm_api_key", secret, "ana", None).await;
    let error = error.unwrap_err();
    let refused = error.downcast_ref::<ConfigurationRefused>();
    assert!(matches!(refused, Some(ConfigurationRefused::Secret(_))));

    assert!(store.load().await.unwrap().is_empty());
    let refusal = audit_rows(&db).await.pop().unwrap();
    assert_eq!(
        (&*refusal.kind, &*refusal.setting),
        ("refused", "llm_api_key")
    );
    assert_eq!((refusal.before_value, refusal.after_value), (None, None));
    assert!(!refusal.reason.unwrap_or_default().contains(secret));
}

/// The record is the only review a change without a deploy ever gets.
#[tokio::test]
async fn the_record_cannot_be_rewritten() {
    let db = TestDatabase::new().await;
    let store = PostgresConfigurationStore::new(db.pool());
    let stored = store.put("window_max_tokens", "600", "ana", None).await;
    stored.unwrap();
    for statement in [
        "UPDATE config_audit SET operator = 'nobody'",
        "DELETE FROM config_audit",
    ] {
        let message = refusal(&db, statement).await;
        assert!(message.contains("append-only"), "{message}");
    }
    assert_eq!(audit_rows(&db).await.len(), 1);
}

/// A narrowing applies without a restart: the process here is the snapshot a job consults, and
/// nothing is replaced except the snapshot itself.
#[tokio::test]
async fn an_edit_reaches_a_running_configuration_on_its_next_refresh() {
    let db = TestDatabase::new().await;
    let store = Arc::new(PostgresConfigurationStore::new(db.pool()));
    let config = running(store.clone());
    config.refresh().await;
    assert_eq!(indexed(&config), [100, 200]);
    let source = config.current().source(&INDEXED_CHANNEL_IDS);
    assert_eq!(source, SettingSource::Environment);

    let editor = ConfigurationEditor::new(store);
    let set = editor.set("indexed_channel_ids", "100", "ana", None).await;
    set.unwrap();
    config.refresh().await;

    assert_eq!(indexed(&config), [100]);
    let current = config.current();
    let resolved = current.resolved(&INDEXED_CHANNEL_IDS.spec);
    assert_eq!(resolved.source, SettingSource::Database);
    assert_eq!(resolved.updated_by.as_deref(), Some("ana"));
}

/// A store that answered "no rows" when it could not connect would widen the indexing scope back to
/// what the environment says. The failure here is the driver's own: its connections are gone.
#[tokio::test]
async fn an_unreachable_database_keeps_the_narrowing_in_force() {
    let db = TestDatabase::new().await;
    let pool = crate::seeds::wider_pool(&db, 1).await;
    let store = Arc::new(PostgresConfigurationStore::new(pool.clone()));
    let config = running(store.clone());
    let editor = ConfigurationEditor::new(store);
    let set = editor.set("indexed_channel_ids", "100", "ana", None).await;
    set.unwrap();
    config.refresh().await;
    assert_eq!(indexed(&config), [100]);

    pool.close().await;
    let report = config.refresh().await;

    assert!(!report.applied);
    assert_eq!(indexed(&config), [100]);
}

/// Nothing stops a row being written at a psql prompt during an incident.
#[tokio::test]
async fn a_malformed_row_written_directly_is_skipped_not_obeyed() {
    let db = TestDatabase::new().await;
    db.run(
        "INSERT INTO app_setting (key, value, updated_by) \
         VALUES ('indexed_channel_ids', 'the marketing ones', 'ana')",
    )
    .await;
    let config = running(Arc::new(PostgresConfigurationStore::new(db.pool())));
    let report = config.refresh().await;
    assert_eq!(indexed(&config), [100, 200]);
    let expected = [("indexed_channel_ids", "value_rejected")];
    assert_eq!(problems(&report), expected);
}

#[tokio::test]
async fn a_credential_row_written_directly_is_ignored() {
    let db = TestDatabase::new().await;
    db.run(
        "INSERT INTO app_setting (key, value, updated_by) \
         VALUES ('discord_token', 'stolen', 'ana')",
    )
    .await;
    let config = running(Arc::new(PostgresConfigurationStore::new(db.pool())));
    let report = config.refresh().await;
    let current = config.current();
    let listed = current.explain();
    assert!(listed.iter().all(|setting| setting.key != "discord_token"));
    assert_eq!(problems(&report), [("discord_token", "secret_ignored")]);
}
