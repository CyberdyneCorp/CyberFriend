//! Stored configuration: precedence, provenance, and what a failure must not do.
//!
//! The rule this file exists for is the refresh-failure rule. Falling back to the environment when
//! the database cannot be read looks like the cautious choice and is the opposite of one: it
//! silently undoes a narrowing an operator has already made, at exactly the moment nobody is
//! watching. Several tests below assert the narrowing survives rather than asserting an error was
//! logged.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use cyberfriend_core::{
    app::configuration::{
        ASK_MIN_CONFIDENCE, ConfigurationEditor, ConfigurationRefused, ConfigurationSnapshot,
        Environment, FEDERATION_TOOL_ALLOWLIST, INDEXED_CHANNEL_IDS, RefreshReport,
        RuntimeConfiguration, SECRETS, SETTINGS, StartingSettings, WEB_MAX_CALLS_PER_RUN,
        WEB_TOOLS_ENABLED, WINDOW_MAX_MESSAGES, WINDOW_MAX_TOKENS, check_required_secrets,
    },
    ports::configuration::{SettingSource, SettingValue},
    testing::{
        Shared,
        configuration_store::{FakeConfigurationStore, stored_at},
    },
};

fn live_environ() -> Environment {
    let set = [
        ("DISCORD_TOKEN", "zzz-discord-bot-token-zzz"),
        ("DISCORD_GUILD_ID", "1"),
        ("DATABASE_URL", "postgresql://u:p@h/d"),
        ("LLM_API_KEY", "k"),
    ];
    set.map(|(name, value)| (name.into(), value.into())).into()
}

fn environ_with(extra: &[(&str, &str)]) -> Environment {
    let mut environ = live_environ();
    let extra = extra.iter();
    environ.extend(extra.map(|(name, value)| ((*name).into(), (*value).into())));
    environ
}

fn ids(channel_ids: &[i64]) -> BTreeSet<i64> {
    channel_ids.iter().copied().collect()
}

fn indexing(channel_ids: &[i64]) -> StartingSettings {
    StartingSettings {
        indexed_channel_ids: ids(channel_ids),
        ..StartingSettings::default()
    }
}

fn holding(rows: &[(&'static str, &'static str)]) -> Arc<FakeConfigurationStore> {
    Arc::new(FakeConfigurationStore::holding(rows.iter().copied()))
}

fn configured(
    store: &Arc<FakeConfigurationStore>,
    settings: &StartingSettings,
) -> RuntimeConfiguration {
    RuntimeConfiguration::from_settings(store.clone(), settings, &live_environ())
}

/// Over the default settings.
fn configuration(store: &Arc<FakeConfigurationStore>) -> RuntimeConfiguration {
    configured(store, &StartingSettings::default())
}

/// The key and the kind of each problem.
fn problems(report: &RefreshReport) -> Vec<(&str, &str)> {
    let problems = report.problems.iter();
    problems.map(|p| (p.key.as_str(), p.kind)).collect()
}

// --- precedence -------------------------------------------------------------

#[tokio::test]
async fn a_stored_setting_is_used_in_place_of_the_environment() {
    let store = holding(&[("indexed_channel_ids", "300 400")]);
    let config = configured(&store, &indexing(&[100, 200]));
    config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&INDEXED_CHANNEL_IDS), ids(&[300, 400]));
    let source = current.source(&INDEXED_CHANNEL_IDS);
    assert_eq!(source, SettingSource::Database);
}

#[tokio::test]
async fn an_unstored_setting_falls_back_to_the_environment() {
    let environ = environ_with(&[("INDEXED_CHANNEL_IDS", "100 200")]);
    let config =
        RuntimeConfiguration::from_settings(holding(&[]), &indexing(&[100, 200]), &environ);
    config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&INDEXED_CHANNEL_IDS), ids(&[100, 200]));
    let source = current.source(&INDEXED_CHANNEL_IDS);
    assert_eq!(source, SettingSource::Environment);
}

#[tokio::test]
async fn a_setting_nobody_configured_reports_a_default() {
    let config = configuration(&holding(&[]));
    config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&ASK_MIN_CONFIDENCE), 0.6);
    let source = current.source(&ASK_MIN_CONFIDENCE);
    assert_eq!(source, SettingSource::Default);
}

/// The settings are read from `.env` too, which the process environment does not show. Reporting such
/// a value as a default would tell an operator nobody had configured it, which is the one thing
/// provenance exists to prevent.
#[tokio::test]
async fn a_value_from_a_dotenv_file_is_not_reported_as_a_default() {
    let settings = StartingSettings {
        web_tools_enabled: true,
        ..StartingSettings::default()
    };
    let config = configured(&holding(&[]), &settings);
    config.refresh().await;

    let source = config.current().source(&WEB_TOOLS_ENABLED);
    assert_eq!(source, SettingSource::Environment);
}

#[tokio::test]
async fn clearing_a_stored_setting_hands_it_back_to_the_environment() {
    let store = holding(&[("web_max_calls_per_run", "9")]);
    let config = configuration(&store);
    config.refresh().await;
    assert_eq!(config.current().get(&WEB_MAX_CALLS_PER_RUN), 9);

    let editor = ConfigurationEditor::new(store);
    let cleared = editor.clear("web_max_calls_per_run", "ana", None).await;
    cleared.unwrap();
    config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&WEB_MAX_CALLS_PER_RUN), 3);
    let source = current.source(&WEB_MAX_CALLS_PER_RUN);
    assert_eq!(source, SettingSource::Default);
}

#[tokio::test]
async fn a_value_explains_where_it_came_from_and_who_changed_it() {
    let config = configuration(&holding(&[("indexed_channel_ids", "7")]));
    config.refresh().await;

    let views = config.current().explain();

    let view = |key| views.iter().find(|view| view.key == key).unwrap();
    let scope = &view("indexed_channel_ids").resolved;
    assert_eq!(scope.source, SettingSource::Database);
    assert_eq!(scope.updated_by.as_deref(), Some("ana"));
    assert_eq!(scope.updated_at, Some(stored_at()));
    let confidence = &view("ask_min_confidence").resolved;
    assert_eq!(confidence.source, SettingSource::Default);
    assert_eq!(confidence.updated_by, None);
    // Every editable setting is explainable, not merely the stored ones.
    let explained: BTreeSet<_> = views.iter().map(|view| view.key).collect();
    assert_eq!(explained, SETTINGS.iter().map(|spec| spec.key).collect());
}

// --- a change reaches a running process -------------------------------------

#[tokio::test]
async fn removing_a_channel_from_scope_narrows_without_a_restart() {
    let store = holding(&[("indexed_channel_ids", "100 200")]);
    let config = configured(&store, &indexing(&[100, 200]));
    config.refresh().await;

    // What a running job does: consult the snapshot each pass rather than capture a value at
    // construction.
    let is_indexed = |channel| {
        config
            .current()
            .get(&INDEXED_CHANNEL_IDS)
            .contains(&channel)
    };
    assert!(is_indexed(200));

    store.hold_scope(&[100]);
    let report = config.refresh().await;

    assert!(!is_indexed(200));
    assert_eq!(report.changed, ["indexed_channel_ids"]);
}

#[tokio::test]
async fn revoking_a_tool_reaches_a_registered_observer() {
    let store = holding(&[("federation_tool_allowlist", "issues:list:ro")]);
    let config = configuration(&store);
    config.refresh().await;
    let seen = Arc::new(Shared::<Vec<Vec<String>>>::default());
    let told = seen.clone();
    config.on_change(Box::new(move |snapshot| {
        told.lock().push(snapshot.get(&FEDERATION_TOOL_ALLOWLIST));
        Ok(())
    }));

    store.rows.set(Vec::new());
    config.refresh().await;

    assert_eq!(seen.get(), [Vec::<String>::new()]);
}

#[tokio::test]
async fn an_observer_that_fails_neither_stops_the_others_nor_the_refresh() {
    let store = holding(&[]);
    let config = configuration(&store);
    config.refresh().await;
    let seen = Arc::new(Shared::<usize>::default());
    let told = seen.clone();
    config.on_change(Box::new(|_| anyhow::bail!("consumer is broken")));
    config.on_change(Box::new(move |_| {
        *told.lock() += 1;
        Ok(())
    }));

    store.hold("window_max_messages", "40");

    assert!(config.refresh().await.applied);
    assert_eq!(seen.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_refresh_loop_reads_before_its_first_sleep() {
    let store = holding(&[("window_max_tokens", "999")]);
    let config = Arc::new(configuration(&store));

    let hour = Duration::from_secs(3600);
    let running = config.clone();
    let task = tokio::spawn(async move { running.run_forever(hour).await });
    tokio::time::sleep(hour / 2).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    assert_eq!(store.loads.get(), 1);
    assert_eq!(config.current().get(&WINDOW_MAX_TOKENS), 999);
}

// --- the failure rule -------------------------------------------------------

#[tokio::test]
async fn a_failed_refresh_keeps_the_current_configuration() {
    let store = holding(&[("indexed_channel_ids", "100")]);
    let config = configured(&store, &indexing(&[100, 200]));
    config.refresh().await;

    store.fail("database is gone");
    let report = config.refresh().await;

    assert!(!report.applied);
    assert!(report.changed.is_empty());
    assert_eq!(config.current().get(&INDEXED_CHANNEL_IDS), ids(&[100]));
}

/// The whole reason the rule exists, stated as a test.
///
/// An operator has just removed a channel from scope and revoked a tool. A database blip must not put
/// either back: the dangerous direction is widening, so the safe default is to change nothing.
#[tokio::test]
async fn a_failed_refresh_does_not_undo_a_narrowing_by_reverting_to_the_environment() {
    let tool = "issues:close:enable-mutation";
    let store = holding(&[
        ("indexed_channel_ids", "100"),
        ("federation_tool_allowlist", ""),
    ]);
    let environ = environ_with(&[
        ("INDEXED_CHANNEL_IDS", "100 200"),
        ("FEDERATION_TOOL_ALLOWLIST", tool),
    ]);
    let settings = StartingSettings {
        federation_tool_allowlist: vec![tool.into()],
        ..indexing(&[100, 200])
    };
    let config = RuntimeConfiguration::from_settings(store.clone(), &settings, &environ);
    config.refresh().await;

    store.fail("connection pool exhausted");
    config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&INDEXED_CHANNEL_IDS), ids(&[100]));
    assert!(current.get(&FEDERATION_TOOL_ALLOWLIST).is_empty());
}

/// The loop that calls this has to outlive every failure it can meet.
#[tokio::test]
async fn a_failed_refresh_never_raises_at_the_caller() {
    let store = holding(&[]);
    store.fail("anything at all");
    assert!(!configuration(&store).refresh().await.applied);
}

// --- invalid stored configuration -------------------------------------------

#[tokio::test]
async fn a_malformed_value_keeps_the_previous_one_and_is_reported() {
    let store = holding(&[("window_max_messages", "40")]);
    let config = configuration(&store);
    config.refresh().await;

    store.hold("window_max_messages", "not a number");
    let report = config.refresh().await;

    assert_eq!(config.current().get(&WINDOW_MAX_MESSAGES), 40);
    assert_eq!(
        problems(&report),
        [("window_max_messages", "value_rejected")]
    );
}

#[tokio::test]
async fn a_malformed_value_at_startup_leaves_the_environment_in_force() {
    let environ = environ_with(&[("ASK_MIN_CONFIDENCE", "0.8")]);
    let settings = StartingSettings {
        ask_min_confidence: 0.8,
        ..StartingSettings::default()
    };
    let store = holding(&[("ask_min_confidence", "7.5")]);
    let config = RuntimeConfiguration::from_settings(store, &settings, &environ);

    let report = config.refresh().await;

    let current = config.current();
    assert_eq!(current.get(&ASK_MIN_CONFIDENCE), 0.8);
    let source = current.source(&ASK_MIN_CONFIDENCE);
    assert_eq!(source, SettingSource::Environment);
    assert!(report.applied);
    assert_eq!(report.problems[0].key, "ask_min_confidence");
}

#[tokio::test]
async fn one_bad_row_does_not_stop_the_good_ones_being_applied() {
    let store = holding(&[
        ("window_max_messages", "zero"),
        ("indexed_channel_ids", "5"),
    ]);
    let config = configuration(&store);
    config.refresh().await;
    assert_eq!(config.current().get(&INDEXED_CHANNEL_IDS), ids(&[5]));
}

#[tokio::test]
async fn a_row_for_a_setting_that_does_not_exist_is_reported_and_skipped() {
    let config = configuration(&holding(&[("retention_forever", "true")]));
    let report = config.refresh().await;
    assert!(report.applied);
    assert_eq!(
        problems(&report),
        [("retention_forever", "unknown_setting")]
    );
}

// --- secrets ----------------------------------------------------------------

/// Reachable only by writing to the table directly. Checked anyway: a resolver that obeyed such a row
/// would let anyone with a database connection swap the bot's identity or point the model calls
/// elsewhere.
#[tokio::test]
async fn a_credential_stored_in_the_database_is_ignored_and_reported() {
    for key in ["discord_token", "llm_api_key", "database_url"] {
        let config = configuration(&holding(&[(key, "stolen-value")]));
        let report = config.refresh().await;

        let views = config.current().explain();
        assert!(!views.iter().any(|view| view.key == key), "{key}");
        assert_eq!(problems(&report), [(key, "secret_ignored")]);
    }
}

const CREDENTIALS: [&str; 4] = [
    "discord_token",
    "llm_api_key",
    "database_url",
    "serpapi_key",
];

/// What the editor says to `raw` under `key`, and what the store was then asked.
async fn refused(key: &str, raw: &str) -> (ConfigurationRefused, Arc<FakeConfigurationStore>) {
    let store = holding(&[]);
    let editor = ConfigurationEditor::new(store.clone());
    let refusal = editor.set(key, raw, "ana", None).await.unwrap_err();
    assert!(store.puts.get().is_empty(), "{key} was stored");
    (refusal.downcast().unwrap(), store)
}

#[tokio::test]
async fn storing_a_credential_is_refused_and_recorded() {
    for key in CREDENTIALS {
        let (refusal, store) = refused(key, "a-real-looking-secret").await;
        assert!(matches!(refusal, ConfigurationRefused::Secret(_)), "{key}");
        assert!(refusal.to_string().contains(key), "{refusal}");
        let refusals = store.refusals.get();
        let [(recorded, operator, _)] = refusals.as_slice() else {
            panic!("{key}: {refusals:?}")
        };
        assert_eq!((recorded.as_str(), operator.as_str()), (key, "ana"));
    }
}

#[tokio::test]
async fn a_refusal_never_records_the_value_that_was_refused() {
    let secret = "sk-do-not-write-this-down";
    for key in CREDENTIALS {
        let (_, store) = refused(key, secret).await;
        assert!(!format!("{:?}", store.refusals).contains(secret), "{key}");
    }
}

/// Two registries, one of which must never grow into the other.
#[test]
fn no_credential_is_also_an_editable_setting() {
    for secret in SECRETS {
        assert!(!SETTINGS.iter().any(|spec| spec.key == secret.key));
    }
}

#[test]
fn startup_fails_naming_a_required_credential_that_is_absent() {
    let required = [
        ("discord_token", "DISCORD_TOKEN"),
        ("llm_api_key", "LLM_API_KEY"),
        ("database_url", "DATABASE_URL"),
    ];
    for (key, env_var) in required {
        let mut environ = live_environ();
        environ.remove(env_var);
        let failure = check_required_secrets(&environ).unwrap_err().to_string();
        assert!(failure.contains(key), "{failure}");
        assert!(failure.contains(env_var), "{failure}");
    }
}

/// A platform that renders every variable writes a blank for the unset ones.
#[test]
fn a_blank_credential_counts_as_absent() {
    let failure = check_required_secrets(&environ_with(&[("LLM_API_KEY", "   ")]));
    assert!(failure.unwrap_err().to_string().contains("llm_api_key"));
}

#[test]
fn an_optional_credential_does_not_stop_startup() {
    check_required_secrets(&live_environ()).unwrap();
}

// --- editing ----------------------------------------------------------------

#[tokio::test]
async fn a_stored_edit_is_readable_by_the_next_refresh() {
    let store = holding(&[]);
    let config = configuration(&store);

    let editor = ConfigurationEditor::new(store.clone());
    let set = editor.set("indexed_channel_ids", "11, 12", "ana", None);
    assert_eq!(set.await.unwrap(), SettingValue::ChannelIds(ids(&[11, 12])));
    config.refresh().await;

    assert_eq!(config.current().get(&INDEXED_CHANNEL_IDS), ids(&[11, 12]));
    let put = ("indexed_channel_ids", "11, 12", "ana");
    assert_eq!(
        store.puts.get(),
        [(put.0.into(), put.1.into(), put.2.into())]
    );
}

#[tokio::test]
async fn a_malformed_edit_is_refused_while_the_operator_is_watching() {
    let (refusal, store) = refused("ask_min_confidence", "2.0").await;
    assert!(matches!(refusal, ConfigurationRefused::Malformed(_)));
    assert_eq!(store.refusals.get()[0].0, "ask_min_confidence");
}

#[tokio::test]
async fn a_setting_that_does_not_exist_is_refused() {
    let (refusal, store) = refused("retention_forever", "true").await;
    assert!(matches!(refusal, ConfigurationRefused::Unknown(_)));
    assert_eq!(store.refusals.get()[0].0, "retention_forever");
}

/// A credential pasted into the wrong box must not become a stored secret.
///
/// The refused text is not a secret *setting*, so nothing on the secret path protects it. The record
/// is append-only, so a value that lands there cannot be scrubbed afterwards.
#[tokio::test]
async fn a_malformed_value_is_never_quoted_back_or_recorded() {
    let secret = "sk-live-9f3a-REAL-MODEL-KEY-zzz";
    for key in [
        "ask_min_confidence",
        "web_timeout_seconds",
        "window_max_messages",
        "ask_extraction_enabled",
        "federation_max_tools_per_run",
    ] {
        let (refusal, store) = refused(key, secret).await;
        assert!(
            matches!(refusal, ConfigurationRefused::Malformed(_)),
            "{key}"
        );
        assert!(!refusal.to_string().contains(secret), "{refusal}");
        assert_eq!(store.refusals.get().len(), 1, "{key}");
        assert!(!format!("{:?}", store.refusals).contains(secret), "{key}");
    }
}

/// Not quoting the value must not degrade into an unactionable refusal.
#[tokio::test]
async fn a_refused_value_still_says_what_would_have_been_accepted() {
    let (refusal, _) = refused("ask_min_confidence", "2.0").await;
    assert!(refusal.to_string().contains("between 0 and 1"), "{refusal}");
}

/// The row was written directly, so its text is equally untrusted. The problems are logged and served
/// to operators, which is the same disclosure by a different door.
#[tokio::test]
async fn a_malformed_stored_row_is_reported_without_its_value() {
    let secret = "sk-live-9f3a-REAL-MODEL-KEY-zzz";
    let config = configuration(&holding(&[("window_max_messages", secret)]));

    let report = config.refresh().await;

    assert_eq!(
        problems(&report),
        [("window_max_messages", "value_rejected")]
    );
    assert!(!report.problems[0].detail.contains(secret));
}

#[tokio::test]
async fn clearing_something_that_is_not_a_setting_is_refused_too() {
    let store = holding(&[]);
    let editor = ConfigurationEditor::new(store.clone());

    let refusal = editor
        .clear("discord_token", "ana", None)
        .await
        .unwrap_err();

    let refusal = refusal.downcast_ref().unwrap();
    assert!(matches!(refusal, ConfigurationRefused::Secret(_)));
    assert!(store.cleared.get().is_empty());
}

// --- parity with the environment --------------------------------------------

/// What each text means, as the Python settings read it from an environment variable.
#[test]
fn a_stored_value_parses_exactly_as_the_environment_variable_does() {
    use SettingValue::{ChannelIds, Flag, Integer, Number, Words};
    let words = |words: &[&str]| Words(words.iter().map(|w| (*w).into()).collect());
    let issues = "issues=https://issues.internal/mcp";
    let tools = "issues:list:ro, issues:close:enable-mutation";
    let cases = [
        (
            "indexed_channel_ids",
            "100 200",
            ChannelIds(ids(&[100, 200])),
        ),
        (
            "indexed_channel_ids",
            "100,200",
            ChannelIds(ids(&[100, 200])),
        ),
        (
            "indexed_channel_ids",
            "100, 200  300",
            ChannelIds(ids(&[100, 200, 300])),
        ),
        ("federation_servers", issues, words(&[issues])),
        (
            "federation_tool_allowlist",
            tools,
            words(&["issues:list:ro", "issues:close:enable-mutation"]),
        ),
        (
            "federation_credential_holders",
            "issues=discord:1001",
            words(&["issues=discord:1001"]),
        ),
        ("ask_extraction_enabled", "false", Flag(false)),
        ("web_tools_enabled", "true", Flag(true)),
        ("ask_min_confidence", "0.75", Number(0.75)),
        ("window_gap_seconds", "600", Integer(600)),
        ("web_timeout_seconds", "2.5", Number(2.5)),
    ];
    for (key, raw, expected) in cases {
        let spec = SETTINGS.iter().find(|spec| spec.key == key).unwrap();
        assert_eq!(spec.value_type.read(raw), Some(expected), "{key}={raw}");
    }
}

#[test]
fn the_environment_baseline_covers_every_editable_setting() {
    let baseline =
        ConfigurationSnapshot::of_environment(&StartingSettings::default(), &live_environ());
    // Asking for a setting it lacks panics.
    for spec in SETTINGS {
        assert_eq!(baseline.resolved(spec).source, SettingSource::Default);
    }
    assert_eq!(baseline.explain().len(), SETTINGS.len());
}
