//! Settings read from variables: names, defaults, parsing and refusals.
use std::collections::BTreeSet;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_server::config::{ConfigError, Settings, federation_auth_environment};

use crate::support::variables;

const SECRET: &str = "zzz-discord-bot-token-zzz";

const BASE: [(&str, &str); 4] = [
    ("DISCORD_TOKEN", SECRET),
    ("DISCORD_GUILD_ID", "1"),
    ("DATABASE_URL", "postgresql+asyncpg://u:p@h/d"),
    ("LLM_API_KEY", "k"),
];

fn load(extra: &[(&str, &str)]) -> Result<Settings, ConfigError> {
    Settings::from_variables(variables(&[&BASE, extra].concat()))
}

fn refusal(extra: &[(&str, &str)]) -> String {
    load(extra).unwrap_err().to_string()
}

/// Whether each value of a setting is taken, as pydantic decided on the same value.
fn assert_taken(setting: &str, cases: &[(&str, bool)]) {
    for (value, taken) in cases {
        let outcome = load(&[(setting, value)]);
        assert_eq!(outcome.is_ok(), *taken, "{setting}={value:?}");
        if let Err(refusal) = outcome {
            let message = refusal.to_string();
            assert!(message.contains(&setting.to_lowercase()), "{message}");
        }
    }
}

/// Indexing is opt-in: a missing scope must index nothing, not everything.
#[test]
fn indexed_channels_default_to_empty() {
    assert_eq!(load(&[]).unwrap().indexed_channel_ids, BTreeSet::new());
}

#[test]
fn indexed_channels_parsed_from_string() {
    for raw in ["1,2,3", "1 2 3", "1, 2  3", "+1\n2\t0_3"] {
        let settings = load(&[("INDEXED_CHANNEL_IDS", raw)]).unwrap();
        assert_eq!(
            settings.indexed_channel_ids,
            BTreeSet::from([1, 2, 3]),
            "{raw:?}"
        );
    }
    let bad = [
        ("1,x", false),
        ("1.0", false),
        ("1__0", false),
        ("-3", true),
    ];
    assert_taken("INDEXED_CHANNEL_IDS", &bad);
}

#[test]
fn embedding_dimensions_must_be_positive() {
    assert_taken(
        "EMBEDDING_DIMENSIONS",
        &[("0", false), ("-1", false), ("1", true)],
    );
}

#[test]
fn answer_timezone_defaults_to_sao_paulo() {
    assert_eq!(
        load(&[]).unwrap().answer_timezone.name(),
        "America/Sao_Paulo"
    );
}

#[test]
fn an_unknown_answer_timezone_is_a_boot_failure() {
    let zones = [
        ("Mars/Olympus_Mons", false),
        ("../etc/passwd", false),
        ("BRT", false),
        (" UTC", false),
        ("utc", false),
        ("America", false),
        ("UTC", true),
        ("Etc/GMT+3", true),
        ("Brazil/East", true),
    ];
    assert_taken("ANSWER_TIMEZONE", &zones);
}

/// Tokens must not leak into logs through a debug print. There is no `Display` to leak through.
#[test]
fn secrets_are_not_stringified() {
    let settings = load(&[("ACCOUNT_PROVISIONING_CLIENT_ID", "")]).unwrap();
    assert!(!format!("{:?}", settings.discord_token).contains(SECRET));
    let shown = format!("{settings:?} {settings:#?}");
    assert!(
        !shown.contains(SECRET) && !shown.contains("u:p@h"),
        "{shown}"
    );
    assert_eq!(settings.discord_token.expose(), SECRET);
}

#[test]
fn channel_ids_parse_from_the_environment() {
    let settings = load(&[("INDEXED_CHANNEL_IDS", "100 200")]).unwrap();
    assert_eq!(settings.indexed_channel_ids, BTreeSet::from([100, 200]));
}

#[test]
fn comma_separated_channel_ids_from_the_environment() {
    let settings = load(&[("INDEXED_CHANNEL_IDS", "100,200,300")]).unwrap();
    assert_eq!(
        settings.indexed_channel_ids,
        BTreeSet::from([100, 200, 300])
    );
}

#[test]
fn missing_channel_ids_from_the_environment_indexes_nothing() {
    assert!(load(&[]).unwrap().indexed_channel_ids.is_empty());
}

/// Declaring a setting in the compose file must not make it mandatory: the platform then writes a
/// blank for it.
#[test]
fn a_blank_optional_setting_falls_back_to_its_default() {
    let settings = load(&[
        ("WINDOW_MAX_MESSAGES", ""),
        ("WINDOW_MAX_TOKENS", ""),
        ("WINDOW_GAP_SECONDS", " \t"),
        ("CHAT_MODEL", ""),
        ("INDEXED_CHANNEL_IDS", ""),
        ("INFURA_KEY", ""),
    ])
    .unwrap();
    assert_eq!(settings.window_max_messages, 10);
    assert_eq!(settings.window_gap_seconds, 900);
    assert_eq!(settings.chat_model, "gpt-6-luna");
    assert!(settings.indexed_channel_ids.is_empty());
    assert!(settings.infura_key.is_none());
}

/// Blank must not become "not an integer": that names the wrong problem.
#[test]
fn a_blank_required_setting_reports_it_as_missing() {
    let message = refusal(&[("DISCORD_GUILD_ID", "")]);
    assert_eq!(
        message,
        "1 invalid settings\ndiscord_guild_id: Field required"
    );
}

/// Every wrong setting at once, by name, and no value: this ends up in a deployment log.
#[test]
fn a_refusal_names_every_setting_and_no_value() {
    let outcome = Settings::from_variables(variables(&[
        ("DISCORD_TOKEN", SECRET),
        ("DISCORD_GUILD_ID", "secret-guild"),
        ("INDEXED_CHANNEL_IDS", "1 secret-channel"),
        ("ANSWER_TIMEZONE", "secret-zone"),
        ("PROVISIONING_EMAIL_KEY", "secret-short"),
        ("ADMIN_PUBLIC_URL", "http://secret-host"),
    ]));
    let refusal = outcome.unwrap_err();
    for shown in [refusal.to_string(), format!("{refusal:?}")] {
        assert!(
            !shown.contains("secret-") && !shown.contains(SECRET),
            "{shown}"
        );
    }
    assert_eq!(
        refusal.to_string(),
        "7 invalid settings\n\
         discord_guild_id: must be an integer\n\
         indexed_channel_ids: must be a list of integers\n\
         database_url: Field required\n\
         llm_api_key: Field required\n\
         provisioning_email_key: must be at least 32 characters\n\
         admin_public_url: must be an https URL without query or fragment\n\
         answer_timezone: is not a known IANA zone"
    );
}

#[test]
fn numbers_and_booleans_are_read_as_pydantic_read_them() {
    let integers = [
        (" 5 ", 5),
        ("+5", 5),
        ("-5", -5),
        ("007", 7),
        ("1_000", 1000),
        ("5.0", 5),
        ("1_0.0", 10),
        ("\u{a0}5", 5),
        ("9223372036854775807", i64::MAX),
    ];
    for (raw, expected) in integers {
        let settings = load(&[("WINDOW_MAX_MESSAGES", raw)]).unwrap();
        assert_eq!(settings.window_max_messages, expected, "{raw:?}");
    }
    let refused = [
        "1__0", "_1", "5.", "5.5", "1e3", "0x10", "--5", "+-5", "5.00_0", "+ 5", "x",
    ];
    assert_taken("WINDOW_MAX_MESSAGES", &refused.map(|raw| (raw, false)));

    let floats = [
        (" 1.5 ", 1.5),
        ("1_0.5", 10.5),
        ("1e3", 1000.0),
        (".5", 0.5),
        ("5.", 5.0),
    ];
    for (raw, expected) in floats {
        let settings = load(&[("WEB_TIMEOUT_SECONDS", raw)]).unwrap();
        assert_eq!(settings.web_timeout_seconds, expected, "{raw:?}");
    }
    assert_taken(
        "WEB_TIMEOUT_SECONDS",
        &["0x1", "1__0", "_1", "1_"].map(|raw| (raw, false)),
    );

    let booleans = [
        (true, ["true", "TRUE", "On", "y", "t", "1", "yes"]),
        (false, ["false", "0", "off", "no", "N", "f", "FALSE"]),
    ];
    for (expected, spellings) in booleans {
        for raw in spellings {
            let settings = load(&[("TRACING_ENABLED", raw)]).unwrap();
            assert_eq!(settings.tracing_enabled, expected, "{raw}");
        }
    }
    assert_taken(
        "TRACING_ENABLED",
        &[" true", "yes ", "2", "1.0"].map(|raw| (raw, false)),
    );
}

#[test]
fn the_media_moment_is_read_as_pydantic_read_it() {
    let moments = [
        ("2026-01-01", "2026-01-01T00:00:00Z"),
        ("2026-01-01T10:00", "2026-01-01T10:00:00Z"),
        ("2026-01-01 10:00:00", "2026-01-01T10:00:00Z"),
        ("2026-01-01_10:00:00z", "2026-01-01T10:00:00Z"),
        ("2026-01-01T10:00:00-03:00", "2026-01-01T13:00:00Z"),
        (
            "2026-01-01T10:00:00.1234567+0300",
            "2026-01-01T07:00:00.123456Z",
        ),
        ("1700000000", "2023-11-14T22:13:20Z"),
        ("1700000000000", "2023-11-14T22:13:20Z"),
        ("1700000000.5", "2023-11-14T22:13:20.5Z"),
        ("20260101", "1970-08-23T11:48:21Z"),
        ("-1", "1969-12-31T23:59:59Z"),
    ];
    for (raw, expected) in moments {
        let settings = load(&[("MEDIA_ENABLED_AT", raw)]);
        let settings = settings.unwrap_or_else(|refusal| panic!("{raw}: {refusal}"));
        let expected: DateTime<Utc> = expected.parse().unwrap();
        assert_eq!(settings.media_enabled_at, Some(expected), "{raw}");
    }
    let refused = [
        "2026-1-1",
        "x",
        " 2026-01-01",
        "2026-01-01T24:00:00Z",
        "1e9",
        "2026-13-01",
        "2026-01-01T10:00:00 +03:00",
        "2026-01-01T10",
    ];
    assert_taken("MEDIA_ENABLED_AT", &refused.map(|raw| (raw, false)));
}

#[test]
fn media_is_recorded_from_the_backfill_on() {
    assert_eq!(load(&[]).unwrap().media_capture_since(), None);
    let settings = load(&[
        ("MEDIA_ENABLED_AT", "2026-01-08"),
        ("MEDIA_BACKFILL_DAYS", "7"),
    ]);
    let settings = settings.unwrap();
    let week = settings.media_enabled_at.unwrap() - settings.media_capture_since().unwrap();
    assert_eq!(week, TimeDelta::days(7));
    assert_taken("MEDIA_BACKFILL_DAYS", &[("-1", false), ("0", true)]);
}

#[test]
fn urls_are_checked_and_lose_their_trailing_slash() {
    let read = |name: &str, url: &str| load(&[(name, url)]).unwrap();
    let url = read("ADMIN_PUBLIC_URL", "https://a/x//").admin_public_url;
    assert_eq!(url.as_deref(), Some("https://a/x"));
    let url = read("ACCOUNT_PROVISIONING_ISSUER", " https://a/ ").account_provisioning_issuer;
    assert_eq!(url.as_deref(), Some("https://a"));
    assert_eq!(
        read("MEDIA_BASE_URL", "HTTP://a/v1/").media_base_url,
        "HTTP://a/v1"
    );

    let https_only = [
        ("HTTPS://a", true),
        ("https:a", false),
        ("http://a", false),
        ("https://?x", false),
        ("https://a?x=1", false),
        ("https://a#x", false),
        ("https:///p", false),
        ("https://[a", false),
    ];
    assert_taken("ADMIN_PUBLIC_URL", &https_only);
    assert_taken("ACCOUNT_PROVISIONING_ISSUER", &https_only);
    assert_taken(
        "MEDIA_BASE_URL",
        &[("ftp://a", false), (" https://a", false)],
    );
}

#[test]
fn every_bound_is_checked_at_boot() {
    let positive = [
        "ASK_STALE_AFTER_DAYS",
        "ASK_EXTRACTION_WINDOW_MESSAGES",
        "NOTIFICATION_BATCH_WINDOW_SECONDS",
        "NOTIFICATION_MIN_INTERVAL_SECONDS",
        "NOTIFICATION_MAX_AGE_HOURS",
        "NOTIFICATION_EXPIRE_HOURS",
        "NOTIFICATION_MAX_ITEMS",
        "MEMORY_RECENT_TURNS",
        "MEMORY_RETENTION_DAYS",
        "TRACE_RETENTION_DAYS",
        "BACKUP_RETENTION_DAYS",
        "MARKET_MAX_CALLS_PER_RUN",
        "MARKET_TIMEOUT_SECONDS",
        "VOICE_MAX_SECONDS",
        "VOICE_MAX_BYTES",
        "VOICE_PERSON_MONTHLY_MINUTES",
        "MEDIA_AUDIO_MONTHLY_MINUTES",
        "MEDIA_TIMEOUT_SECONDS",
    ];
    for setting in positive {
        assert_taken(setting, &[("0", false), ("-1", false), ("1", true)]);
    }
    assert_taken(
        "MEMORY_SUMMARISE_AFTER_TURNS",
        &[("0", false), ("6", false), ("7", true)],
    );
    let probability = [
        ("-0.1", false),
        ("0", true),
        ("1", true),
        ("1.1", false),
        ("nan", false),
    ];
    assert_taken("ASK_MIN_CONFIDENCE", &probability);
    assert_taken("DECISION_MIN_SIMILARITY", &probability);
    assert_taken("ALERT_SWEEP_SECONDS", &[("59.9", false), ("60", true)]);
    // Characters, not bytes.
    let keys = [("\u{e9}".repeat(31), false), ("\u{e9}".repeat(32), true)];
    for (key, taken) in keys {
        assert_taken("PROVISIONING_EMAIL_KEY", &[(&key, taken)]);
    }
}

#[test]
fn settings_that_contradict_each_other_are_refused() {
    let key = "k".repeat(32);
    let cases: [(&[(&str, &str)], &str); 4] = [
        (
            &[("MEMORY_RECENT_TURNS", "12")],
            "memory_summarise_after_turns: must exceed memory_recent_turns",
        ),
        (
            &[("VOICE_QUESTIONS_ENABLED", "true")],
            "voice_questions_enabled: needs media_api_key",
        ),
        (
            &[
                ("ACCOUNT_PROVISIONING_ENABLED", "true"),
                ("PROVISIONING_EMAIL_KEY", &key),
            ],
            "account_provisioning_enabled: needs provisioning_email_key and admin_public_url",
        ),
        (
            &[
                ("ACCOUNT_PROVISIONING_ENABLED", "true"),
                ("ADMIN_PUBLIC_URL", "https://admin.test"),
            ],
            "account_provisioning_enabled: needs provisioning_email_key and admin_public_url",
        ),
    ];
    for (extra, reason) in cases {
        assert_eq!(refusal(extra), format!("1 invalid settings\n{reason}"));
    }
}

#[test]
fn lists_keep_the_operators_order_and_names_ignore_case() {
    let settings = load(&[
        ("federation_servers", "b=1, a=2\nb=1"),
        ("Chat_Model_Capabilities", "tool_calling,chat"),
        ("UNKNOWN_SETTING", "ignored"),
    ])
    .unwrap();
    assert_eq!(settings.federation_servers, ["b=1", "a=2", "b=1"]);
    let capabilities = BTreeSet::from(["chat".to_owned(), "tool_calling".to_owned()]);
    assert_eq!(settings.chat_model_capabilities, capabilities);
}

/// Of a repeated variable the last counts, which is how the process wins over `.env`, blanks
/// included.
#[test]
fn a_later_source_wins() {
    let file = [
        ("CHAT_MODEL", "from-file"),
        ("EMBEDDING_MODEL", "from-file"),
    ];
    let process = [("CHAT_MODEL", ""), ("EMBEDDING_MODEL", "from-process")];
    let all = [&BASE[..], &file, &process].concat();
    let owned = all.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    let settings = Settings::from_variables(owned).unwrap();
    assert_eq!(settings.chat_model, "gpt-6-luna");
    assert_eq!(settings.embedding_model, "from-process");
}

#[test]
fn federation_credentials_come_from_the_env_file_too() {
    let directory = std::env::temp_dir().join(format!("cyberfriend-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let file = directory.join(".env");
    let text = "FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID=cw\nOTHER=1\nFEDERATION_AUTH_X\n";
    std::fs::write(&file, text).unwrap();
    let read = federation_auth_environment(&file);
    let missing = federation_auth_environment(&directory.join("none"));
    std::fs::remove_dir_all(&directory).unwrap();

    let read = read.unwrap();
    assert_eq!(read["FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID"], "cw");
    assert!(!read.contains_key("OTHER") && !read.contains_key("FEDERATION_AUTH_X"));
    assert!(
        !missing
            .unwrap()
            .contains_key("FEDERATION_AUTH_CYBERWEALTH_CLIENT_ID")
    );
}
