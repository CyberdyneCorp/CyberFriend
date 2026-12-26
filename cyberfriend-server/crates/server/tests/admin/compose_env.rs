//! What the compose file hands the console: the database, its own settings, and nothing else.
//!
//! The rest of `compose_env` is in `tests/identity`. The file is parsed rather than matched line by
//! line, so a quoted item or the map form of `environment:` cannot slip past.
use std::{fs, path::Path};

use cyberfriend_core::app::configuration::{SECRETS, SETTINGS};
use serde_yaml_ng::Value;

/// What the console reads for its own sake: the database; Langfuse for the usage view, and the trace
/// retention it states; the user area's switch, the key `/link` compares emails with (it opens
/// nothing), and the retention periods `/me/privacy` states.
const CONSOLE_EXTRAS: [&str; 11] = [
    "DATABASE_URL",
    "TRACE_RETENTION_DAYS",
    "LANGFUSE_HOST",
    "LANGFUSE_PUBLIC_KEY",
    "LANGFUSE_SECRET_KEY",
    "LANGFUSE_ENVIRONMENT",
    "ACCOUNT_PROVISIONING_ENABLED",
    "PROVISIONING_EMAIL_KEY",
    "TRACING_ENABLED",
    "MEMORY_RETENTION_DAYS",
    "BACKUP_RETENTION_DAYS",
];

fn compose() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    fs::read_to_string(root.join("docker-compose.yml")).unwrap()
}

fn admin_service(compose: &str) -> Value {
    let parsed: Value = serde_yaml_ng::from_str(compose).unwrap();
    parsed["services"]["admin"].clone()
}

/// The variables a service declares, in the list form or the map form, as `NAME=value`.
fn environment(service: &Value) -> Vec<String> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match &service["environment"] {
        Value::Mapping(map) => {
            let pairs = map.iter();
            pairs
                .map(|(name, value)| format!("{}={}", text(name), text(value)))
                .collect()
        }
        Value::Sequence(items) => items.iter().map(text).collect(),
        _ => panic!("no environment for the admin service"),
    }
}

fn names(service: &Value) -> Vec<String> {
    let declared = environment(service).into_iter();
    declared
        .map(|item| item.split('=').next().unwrap().to_owned())
        .collect()
}

fn unexpected(service: &Value) -> Vec<String> {
    let mut names = names(service);
    names.retain(|name| {
        let is_baseline = SETTINGS.iter().any(|spec| spec.env_var() == *name);
        let is_own = name.starts_with("ADMIN_") || name.starts_with("SERVICE_FQDN_");
        !(is_baseline || is_own || CONSOLE_EXTRAS.contains(&&**name))
    });
    names
}

/// Derived from the registry, not from a list beside it. The console reports whether a value came
/// from the database, the environment or a default; one the platform never passes reads as "default"
/// there while the agent uses the operator's value.
#[test]
fn every_editable_setting_reaches_the_console() {
    let declared = environment(&admin_service(&compose()));
    for spec in SETTINGS {
        let name = spec.env_var();
        assert!(declared.contains(&format!("{name}=${{{name}}}")), "{name}");
    }
}

/// A console holding the bot's token could impersonate the bot everywhere it is installed.
#[test]
fn the_console_holds_database_credentials_and_no_others() {
    let text = serde_yaml_ng::to_string(&admin_service(&compose())).unwrap();
    let secrets = SECRETS.iter().map(|secret| secret.env_var());
    let held: Vec<_> = secrets.filter(|name| text.contains(name)).collect();
    assert_eq!(held, ["DATABASE_URL"]);
}

/// An allowlist, so a variable pasted into the wrong service fails here.
#[test]
fn the_console_environment_is_the_database_its_own_settings_and_nothing_else() {
    let service = admin_service(&compose());
    assert!(!names(&service).is_empty());
    assert_eq!(unexpected(&service), Vec::<String>::new());
}

#[test]
fn the_allowlist_sees_quoted_and_plain_list_items() {
    let marker = "      - DATABASE_URL=${DATABASE_URL}\n      - INDEXED_CHANNEL_IDS";
    let compose = compose();
    let (before, after) = compose.split_once(marker).expect("the admin block moved");
    for (item, name) in [
        (r#""SENTRY_DSN=${SENTRY_DSN}""#, "SENTRY_DSN"),
        ("SERPAPI_KEY=${SERPAPI_KEY}", "SERPAPI_KEY"),
    ] {
        let changed = [before, after].join(&format!(
            "      - DATABASE_URL=${{DATABASE_URL}}\n      - {item}\n      - INDEXED_CHANNEL_IDS"
        ));
        assert_eq!(unexpected(&admin_service(&changed)), [name]);
    }
}

#[test]
fn the_allowlist_sees_the_map_form() {
    let service = "{environment: {DATABASE_URL: x, DISCORD_TOKEN: y}}";
    let service: Value = serde_yaml_ng::from_str(service).unwrap();
    assert_eq!(unexpected(&service), ["DISCORD_TOKEN"]);
}
