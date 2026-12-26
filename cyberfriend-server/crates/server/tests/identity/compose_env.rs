//! Every setting an operator can set must reach the container that reads it.
//!
//! The deployment platform only accepts variables the compose file declares, so a setting absent
//! there is refused, and the operator gets the default while believing otherwise. These tests read
//! the repository's own `docker-compose.yml`.
use std::{fs, path::Path};

use serde_yaml_ng::Value;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// Settings whose value differs per deployment, and who reads them. Ports are fixed by the compose
/// file itself and are not listed.
const DEPLOYMENT_SETTINGS: &[(&str, &[&str])] = &[
    ("DISCORD_TOKEN", &["ingest", "bot", "mcp"]),
    ("DISCORD_GUILD_ID", &["ingest", "bot", "mcp"]),
    ("INDEXED_CHANNEL_IDS", &["ingest", "bot", "mcp", "admin"]),
    ("DATABASE_URL", &["ingest", "bot", "mcp", "admin"]),
    ("LLM_BASE_URL", &["ingest", "bot", "mcp"]),
    ("LLM_API_KEY", &["ingest", "bot", "mcp"]),
    ("EMBEDDING_MODEL", &["ingest", "bot", "mcp"]),
    ("EMBEDDING_DIMENSIONS", &["ingest", "bot", "mcp"]),
    ("CHAT_MODEL", &["bot"]),
    ("MEDIA_ENABLED_AT", &["ingest"]),
    ("MEDIA_BACKFILL_DAYS", &["ingest"]),
    ("EXTRACTION_MODEL", &["ingest", "bot"]),
    ("FEDERATION_SERVERS", &["bot", "admin"]),
    ("FEDERATION_TOOL_ALLOWLIST", &["bot", "admin"]),
    ("FEDERATION_CREDENTIAL_HOLDERS", &["bot", "admin"]),
    ("FEDERATION_MAX_TOOLS_PER_RUN", &["bot", "admin"]),
    ("FEDERATION_AUTH_CYBERWEALTH_ISSUER", &["bot"]),
    ("FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID", &["bot"]),
    ("FEDERATION_AUTH_CYBERWEALTH_CLIENT_SECRET", &["bot"]),
    ("FEDERATION_AUTH_CYBERWEALTH_AUDIENCE", &["bot"]),
    ("FEDERATION_AUTH_CYBERWEALTH_SCOPE", &["bot"]),
    ("PERSONAL_SECRETS_KEY", &["bot"]),
    ("WEB_TOOLS_ENABLED", &["bot", "admin"]),
    ("SERPAPI_KEY", &["bot"]),
    ("MARKET_TOOLS_ENABLED", &["bot"]),
    ("COINGECKO_API_KEY", &["bot"]),
    ("MARKET_MAX_CALLS_PER_RUN", &["bot"]),
    ("MARKET_TIMEOUT_SECONDS", &["bot"]),
    ("WALLET_TOOLS_ENABLED", &["bot"]),
    ("INFURA_KEY", &["bot"]),
    ("WALLET_MAX_CALLS_PER_RUN", &["bot"]),
    ("WALLET_TIMEOUT_SECONDS", &["bot"]),
    ("ASK_EXTRACTION_ENABLED", &["ingest", "admin"]),
    ("ASK_MIN_CONFIDENCE", &["ingest", "admin"]),
    ("MEMORY_RECENT_TURNS", &["bot"]),
    ("MEMORY_SUMMARISE_AFTER_TURNS", &["bot"]),
    ("MEMORY_RETENTION_DAYS", &["ingest", "bot"]),
    ("BACKUP_RETENTION_DAYS", &["bot"]),
    ("NOTIFICATIONS_ENABLED", &["ingest", "bot"]),
    ("NOTIFICATION_BATCH_WINDOW_SECONDS", &["bot"]),
    ("NOTIFICATION_MIN_INTERVAL_SECONDS", &["bot"]),
    ("NOTIFICATION_MAX_ITEMS", &["bot"]),
    ("NOTIFICATION_MAX_AGE_HOURS", &["ingest"]),
    ("NOTIFICATION_EXPIRE_HOURS", &["ingest"]),
    ("SCHEDULED_TASKS_ENABLED", &["bot"]),
    ("SCHEDULED_TASKS_PER_PERSON", &["bot"]),
    ("SCHEDULED_SWEEP_SECONDS", &["bot"]),
    ("TRACING_ENABLED", &["ingest", "bot"]),
    ("LANGFUSE_HOST", &["ingest", "bot"]),
    ("LANGFUSE_PUBLIC_KEY", &["ingest", "bot"]),
    ("LANGFUSE_SECRET_KEY", &["ingest", "bot"]),
    ("LANGFUSE_ENVIRONMENT", &["ingest", "bot"]),
    ("TRACING_TIMEOUT_SECONDS", &["ingest", "bot"]),
];

const VOICE_SETTINGS: [&str; 9] = [
    "VOICE_QUESTIONS_ENABLED",
    "VOICE_MAX_SECONDS",
    "VOICE_MAX_BYTES",
    "VOICE_PERSON_MONTHLY_MINUTES",
    "MEDIA_AUDIO_MONTHLY_MINUTES",
    "MEDIA_BASE_URL",
    "MEDIA_API_KEY",
    "MEDIA_AUDIO_MODEL",
    "MEDIA_TIMEOUT_SECONDS",
];

fn compose() -> String {
    fs::read_to_string(Path::new(ROOT).join("docker-compose.yml")).unwrap()
}

/// The lines of one service.
fn service_block(name: &str) -> String {
    let compose = compose();
    let heading = |line: &str| {
        let key = line.strip_prefix("  ").and_then(|l| l.strip_suffix(':'));
        key.is_some_and(|k| k.chars().all(|c| c.is_alphanumeric() || c == '_'))
    };
    let mut lines = compose.lines().skip_while(|l| *l != format!("  {name}:"));
    assert!(lines.next().is_some(), "service {name} missing");
    let block: Vec<&str> = lines.take_while(|line| !heading(line)).collect();
    block.join("\n")
}

fn assert_passed_with_default(service: &str, settings: &[(&str, &str)]) {
    let block = service_block(service);
    for (setting, default) in settings {
        let line = format!("{setting}=${{{setting}:-{default}}}");
        assert!(block.contains(&line), "{service} needs {line}");
    }
}

/// `/account` runs in the bot. Without one of these, turning it on in the platform silently leaves
/// it off.
#[test]
fn account_provisioning_settings_reach_the_bot() {
    let settings = [
        ("ACCOUNT_PROVISIONING_ENABLED", "false"),
        ("PROVISIONING_EMAIL_KEY", ""),
        ("ADMIN_PUBLIC_URL", ""),
        ("ACCOUNT_PROVISIONING_ISSUER", ""),
        ("ACCOUNT_PROVISIONING_CLIENT_ID", ""),
        ("ACCOUNT_PROVISIONING_CLIENT_SECRET", ""),
    ];
    assert_passed_with_default("bot", &settings);
}

#[test]
fn the_user_area_settings_reach_the_admin_service() {
    let settings = [
        ("ACCOUNT_PROVISIONING_ENABLED", "false"),
        ("PROVISIONING_EMAIL_KEY", ""),
        ("TRACING_ENABLED", "false"),
        ("TRACE_RETENTION_DAYS", "90"),
    ];
    assert_passed_with_default("admin", &settings);
}

#[test]
fn the_retention_the_user_area_states_reaches_the_admin_service() {
    let block = service_block("admin");
    for setting in ["MEMORY_RETENTION_DAYS", "BACKUP_RETENTION_DAYS"] {
        assert!(
            block.contains(&format!("{setting}=${{{setting}}}")),
            "{setting}"
        );
    }
}

#[test]
fn setting_reaches_every_service_that_reads_it() {
    for (setting, services) in DEPLOYMENT_SETTINGS {
        for service in *services {
            let line = format!("{setting}=${{{setting}}}");
            assert!(
                service_block(service).contains(&line),
                "{service} never receives {setting}"
            );
        }
    }
}

/// Ingest deletes traces after it, the bot states it in `/privacy` and the console on the usage
/// screen. Set for one alone, the statements and the sweep disagree.
#[test]
fn trace_retention_reaches_the_sweep_and_the_privacy_statement() {
    for service in ["ingest", "bot", "admin"] {
        assert_passed_with_default(service, &[("TRACE_RETENTION_DAYS", "90")]);
    }
}

#[test]
fn answer_timezone_reaches_the_bot_with_the_teams_default() {
    assert_passed_with_default("bot", &[("ANSWER_TIMEZONE", "America/Sao_Paulo")]);
}

/// Two containers on one bot token ingest everything twice, silently.
#[test]
fn ingest_runs_exactly_one_replica() {
    assert!(service_block("ingest").contains("replicas: 1"));
}

/// Separate domains, so the console can be closed to the internet without taking retrieval down.
#[test]
fn the_published_services_each_get_their_own_domain() {
    for service in ["mcp", "admin"] {
        assert!(service_block(service).contains("SERVICE_FQDN"), "{service}");
    }
}

#[test]
fn the_gateway_services_are_not_published() {
    for service in ["ingest", "bot"] {
        assert!(
            !service_block(service).contains("SERVICE_FQDN"),
            "{service}"
        );
    }
}

// --- deploy ordering ---

#[test]
fn a_migrate_service_exists() {
    assert!(compose().contains("\n  migrate:\n"));
}

#[test]
fn migrate_runs_once_and_exits() {
    let block = service_block("migrate");
    assert!(
        block.contains("restart: \"no\""),
        "a one-shot job must not be restarted"
    );
    assert!(block.contains("chatmemory.entrypoints.migrate"));
}

#[test]
fn long_running_services_wait_for_the_migration() {
    for service in ["ingest", "bot", "mcp", "admin"] {
        let block = service_block(service);
        assert!(
            block.contains("service_completed_successfully"),
            "{service}"
        );
    }
}

#[test]
fn only_one_service_migrates() {
    let mut services = vec!["migrate", "ingest", "bot", "mcp", "admin"];
    services.retain(|service| service_block(service).contains("entrypoints.migrate"));
    assert_eq!(services, ["migrate"]);
}

/// A migration needs a database and nothing else. The settings check every field, the Discord
/// credentials included, so loading them here would make the first deploy of an environment without
/// a bot token fail before the schema exists.
#[test]
fn migrations_do_not_load_application_settings() {
    let sources = [
        "server/src/entrypoints/migrate.rs",
        "postgres/src/connect.rs",
        "postgres/src/schema.rs",
    ];
    for source in sources {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(source);
        let text = fs::read_to_string(path).unwrap();
        for name in ["Settings", "config::", "from_env"] {
            assert!(!text.contains(name), "{source} loads application settings");
        }
    }
}

// --- the console ---

fn admin_service() -> Value {
    let compose: Value = serde_yaml_ng::from_str(&compose()).unwrap();
    compose["services"]["admin"].clone()
}

#[test]
fn the_console_service_exists_and_runs_its_own_entrypoint() {
    assert!(service_block("admin").contains("chatmemory.entrypoints.admin"));
}

/// Only the bot requests accounts: the console never gets the client that can create them.
#[test]
fn the_provisioning_client_is_the_bots_alone() {
    assert!(!service_block("admin").contains("ACCOUNT_PROVISIONING_CLIENT"));
}

/// An `env_file:` hands the container every variable in the file, the bot token and the model key
/// included, without one of them appearing in its `environment:`.
#[test]
fn the_console_reads_no_env_file() {
    let service = admin_service();
    assert!(
        service.get("environment").is_some(),
        "the admin service moved"
    );
    assert!(service.get("env_file").is_none());
}

/// Not credentials but reachability: a service that neither embeds nor answers needs no route to
/// the model.
#[test]
fn the_console_is_not_given_the_model_endpoint_either() {
    let block = service_block("admin");
    for variable in [
        "LLM_BASE_URL",
        "EMBEDDING_MODEL",
        "CHAT_MODEL",
        "DISCORD_GUILD_ID",
    ] {
        assert!(!block.contains(variable), "{variable}");
    }
}

/// One container: no second domain, no certificate, and no CORS policy on the surface with the most
/// privilege.
#[test]
fn the_console_serves_its_interface_from_the_same_container() {
    assert!(service_block("admin").contains("ADMIN_CONSOLE_DIR="));
}

#[test]
fn the_console_accepts_the_sign_in_settings() {
    use cyberfriend_server::admin::oidc::config::{REQUIRED_VARS, SCOPES_VAR};
    let block = service_block("admin");
    for variable in REQUIRED_VARS.into_iter().chain([SCOPES_VAR]) {
        assert!(block.contains(&format!("{variable}=")), "{variable}");
    }
}

/// Two replicas make editing a list-shaped setting a race whose losing edit is silent.
#[test]
fn the_console_runs_exactly_one_replica() {
    assert!(service_block("admin").contains("replicas: 1"));
}

// --- a dead service must not report healthy ---

/// `/health` is liveness and free of dependencies: a bot that cannot reach Discord answers it 200
/// for as long as it runs. Readiness says whether it can do its job.
#[test]
fn gateway_services_are_checked_on_readiness() {
    for service in ["ingest", "bot", "mcp"] {
        let block = service_block(service);
        assert!(
            block.contains("/ready"),
            "{service} is checked on liveness only"
        );
        assert!(!block.contains("/health'"), "{service}");
    }
}

/// Readiness dips during a normal reconnect; restarting on the first dip would loop.
#[test]
fn the_check_tolerates_a_reconnect() {
    for service in ["ingest", "bot", "mcp"] {
        let block = service_block(service);
        assert!(block.contains("retries: 5"), "{service}");
        assert!(block.contains("start_period: 90s"), "{service}");
    }
}

/// Voice questions are heard in the bot only, off by default, and no other container is handed the
/// media key.
#[test]
fn voice_settings_reach_the_bot_and_nothing_else() {
    for setting in VOICE_SETTINGS {
        let passed = format!("{setting}=${{{setting}");
        assert!(service_block("bot").contains(&passed), "{setting}");
        for other in ["ingest", "mcp", "admin"] {
            let block = service_block(other);
            assert!(
                !block.contains(&format!("{setting}=")),
                "{other} gets {setting}"
            );
        }
    }
    assert_passed_with_default("bot", &[("VOICE_QUESTIONS_ENABLED", "false")]);
}

/// The usage view reads Langfuse live; without all of these it says so.
#[test]
fn the_console_gets_langfuse_for_the_usage_view() {
    let settings = [
        ("LANGFUSE_HOST", ""),
        ("LANGFUSE_PUBLIC_KEY", ""),
        ("LANGFUSE_SECRET_KEY", ""),
        ("LANGFUSE_ENVIRONMENT", "production"),
    ];
    assert_passed_with_default("admin", &settings);
}
