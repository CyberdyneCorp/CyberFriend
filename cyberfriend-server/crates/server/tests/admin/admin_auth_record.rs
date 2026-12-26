//! The change record: attributable, append-only, and refusals included.
//!
//! The record is the only review a configuration change gets, so these assert the properties that make
//! it worth having rather than the fields it happens to carry.
use std::{collections::BTreeSet, sync::LazyLock};

use chrono::{DateTime, TimeZone, Utc};
use cyberfriend_core::admin::{
    audit::{
        Change, ChangeKind, ChangeRecordStore, ConfigurationChange, InMemoryChangeRecord,
        SHELL_ACTOR, UnrecordableChange, applied, by_shell, escalation, is_secret_setting, refused,
    },
    auth::Operator,
};
use cyberfriend_server::admin::auth::{Principal, Role, Via};
use regex::Regex;

use crate::console::operator;

const AUDIT: &str = include_str!("../../../core/src/admin/audit.rs");
const STATEMENTS: &str = include_str!("../../../postgres/src/admin_sql.rs");

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 16, 12, 0, 0).unwrap()
}

fn retention(after: &str) -> ConfigurationChange {
    applied(&operator("ana"), "retention_days", Some("30"), Some(after)).unwrap()
}

// --- what a change captures --------------------------------------------

#[tokio::test]
async fn a_change_records_the_operator_the_setting_and_both_values() {
    let record = InMemoryChangeRecord::default();
    let entry = record.record(&retention("90"), Some(noon())).await.unwrap();
    assert_eq!(entry.operator, "ana");
    assert_eq!(entry.setting, "retention_days");
    assert_eq!(entry.before.as_deref(), Some("30"));
    assert_eq!(entry.after.as_deref(), Some("90"));
    assert_eq!(entry.kind, ChangeKind::Applied);
    assert_eq!(entry.recorded_at, noon());
}

/// "Somebody tried and was refused" is the entry that matters afterwards.
#[tokio::test]
async fn a_refused_change_is_recorded_with_what_was_attempted_and_why() {
    let reason = "no configured server offers github:merge_pr";
    let attempted = "github:search, github:merge_pr";
    let change = refused(
        &operator("ana"),
        "allowed_tools",
        reason,
        Some("github:search"),
        Some(attempted),
    );
    let record = InMemoryChangeRecord::default();
    let entry = record.record(&change.unwrap(), None).await.unwrap();
    assert_eq!(entry.kind, ChangeKind::Refused);
    assert_eq!(entry.before.as_deref(), Some("github:search"));
    assert_eq!(entry.after.as_deref(), Some(attempted));
    assert_eq!(entry.reason.as_deref(), Some(reason));
}

/// Distinct from an ordinary edit, so "what got more permissive" is a filter.
#[tokio::test]
async fn enabling_a_mutating_tool_is_recorded_as_an_escalation() {
    let change = escalation(
        &operator("ana"),
        "allowed_tools",
        Some("github:search"),
        Some("github:search, github:merge_pr"),
        Some("github:merge_pr modifies state"),
    );
    let record = InMemoryChangeRecord::default();
    let entry = record.record(&change.unwrap(), None).await.unwrap();
    assert_eq!(entry.kind, ChangeKind::Escalation);
}

#[tokio::test]
async fn the_newest_entries_come_back_first() {
    let record = InMemoryChangeRecord::default();
    for value in ["30", "60", "90"] {
        record.record(&retention(value), None).await.unwrap();
    }
    let recent = record.recent(2).await.unwrap();
    let after: Vec<_> = recent.iter().map(|e| e.after.as_deref().unwrap()).collect();
    assert_eq!(after, ["90", "60"]);
}

/// A reader is given copies: changing them changes nothing that is kept.
#[tokio::test]
async fn the_returned_entries_cannot_be_edited_by_their_reader() {
    let record = InMemoryChangeRecord::default();
    record.record(&retention("90"), None).await.unwrap();
    let mut entries = record.recent(10).await.unwrap();
    entries[0].operator = "ben".into();
    entries.clear();
    assert_eq!(record.recent(10).await.unwrap()[0].operator, "ana");
}

// --- attribution -------------------------------------------------------

/// A handler cannot attribute a change to a name it was handed: text is not `Acting`, and only the
/// types a credential turns into are.
#[test]
fn the_console_constructors_take_an_actor_not_a_name() {
    for constructor in ["applied", "refused", "escalation"] {
        let signature = format!("pub fn {constructor}(\n    operator: &dyn Acting,");
        assert!(AUDIT.contains(&signature), "{constructor}");
    }
    let acting = Regex::new(r"impl Acting for (\w+)").unwrap();
    let acting: Vec<_> = acting
        .captures_iter(AUDIT)
        .map(|c| c[1].to_owned())
        .collect();
    assert_eq!(acting, ["Operator", "Actor"]);
}

#[test]
fn a_signed_in_person_is_recorded_as_oidc_sub_with_their_email() {
    let principal = Principal {
        subject: "ana-sub".into(),
        display: "ana@cyberdyne.test".into(),
        roles: BTreeSet::from([Role::Admin]),
        via: Via::Oidc,
    };
    let change = applied(
        &principal.actor(),
        "ask_min_confidence",
        Some("0.6"),
        Some("0.7"),
    );
    let change = change.unwrap();
    assert_eq!(change.operator(), "oidc:ana-sub");
    assert_eq!(change.operator_display(), Some("ana@cyberdyne.test"));
}

#[test]
fn a_token_holder_is_recorded_exactly_as_before() {
    let actor = Principal::for_token(&operator("ana"), true).actor();
    let change = applied(&actor, "ask_min_confidence", Some("0.6"), Some("0.7")).unwrap();
    assert_eq!(
        (change.operator(), change.operator_display()),
        ("ana", None)
    );
}

/// The first credential is issued by somebody who holds none; inventing a name for that would be a
/// lie.
#[test]
fn a_cli_change_is_attributed_to_the_shell_not_to_a_person() {
    let change = by_shell(Change {
        setting: "console_access:ana",
        kind: ChangeKind::Escalation,
        before: Some("0"),
        after: Some("1"),
        reason: None,
    });
    assert_eq!(change.unwrap().operator(), SHELL_ACTOR);
    assert!(Operator::new(SHELL_ACTOR).is_err());
}

#[test]
fn a_change_must_name_who_made_it_and_what_it_changed() {
    let change = |operator, setting| {
        let change = Change {
            setting,
            kind: ChangeKind::Applied,
            before: None,
            after: None,
            reason: None,
        };
        ConfigurationChange::new(operator, None, change).unwrap_err()
    };
    assert_eq!(
        change("  ", "retention_days"),
        UnrecordableChange::NoOperator
    );
    assert_eq!(change("ana", " "), UnrecordableChange::NoSetting);
}

// --- secrets never reach the record ------------------------------------

/// The three the bot holds, and the console's own sign-in secrets.
const SECRETS: [&str; 5] = [
    "discord_token",
    "llm_api_key",
    "database_url",
    "admin_oidc_client_secret",
    "admin_session_key",
];

fn assert_never_recorded(setting: &str) {
    let ana = operator("ana");
    let edits = [
        applied(&ana, setting, Some("old"), Some("hunter2")),
        // A refusal recorded with the value it refused would defeat the refusal.
        refused(&ana, setting, "environment-only", None, Some("hunter2")),
    ];
    for edit in edits {
        let error = edit.unwrap_err();
        let expected = UnrecordableChange::SecretNeverRecorded(setting.into());
        assert_eq!(error, expected);
        assert!(!error.to_string().contains("hunter2"));
    }
}

#[test]
fn a_change_naming_an_environment_only_secret_cannot_be_recorded() {
    for setting in SECRETS {
        assert_never_recorded(setting);
    }
}

#[test]
fn the_secret_check_is_not_defeated_by_spelling() {
    for setting in ["DISCORD_TOKEN", " Database_URL "] {
        assert_never_recorded(setting);
    }
}

/// Every one of them, and no setting an operator edits.
#[test]
fn the_environment_only_secrets_are_the_ones_the_specs_name() {
    assert!(SECRETS.iter().all(|name| is_secret_setting(name)));
    for spec in cyberfriend_core::app::configuration::SETTINGS {
        assert!(!is_secret_setting(spec.key), "{}", spec.key);
    }
    for harmless in [
        "admin_oidc_issuer",
        "admin_oidc_client_id",
        "admin_public_url",
    ] {
        assert!(!is_secret_setting(harmless), "{harmless}");
    }
}

// --- append-only -------------------------------------------------------

/// The names of the functions in `source`.
fn functions(source: &str) -> Vec<&str> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfn (\w+)").unwrap());
    let names = NAME.captures_iter(source);
    names.map(|found| found.get(1).unwrap().as_str()).collect()
}

/// From `start` to the first line that closes it.
fn block<'a>(source: &'a str, start: &str) -> &'a str {
    let (_, after) = source
        .split_once(start)
        .unwrap_or_else(|| panic!("{start}"));
    after.split("\n}").next().unwrap()
}

#[test]
fn the_port_can_express_nothing_but_an_append_and_a_read() {
    let port = block(AUDIT, "pub trait ChangeRecordStore");
    assert_eq!(functions(port), ["record", "recent"]);
}

#[test]
fn no_implementation_offers_an_edit_or_a_delete() {
    let postgres = include_str!("../../../postgres/src/admin_postgres.rs");
    let stores = [
        (AUDIT, "InMemoryChangeRecord"),
        (postgres, "PostgresChangeRecord"),
    ];
    for (source, store) in stores {
        let port = block(source, &format!("impl ChangeRecordStore for {store}"));
        assert_eq!(functions(port), ["record", "recent"], "{store}");
        let own = block(source, &format!("\nimpl {store} {{"));
        for name in functions(own) {
            let words = ["update", "delete", "remove", "edit", "purge"];
            let is_edit = words.iter().any(|word| name.contains(word));
            assert!(!is_edit, "{store}::{name}");
        }
    }
}

/// The statements are the reachable surface. Read from the module's source, because the failure this
/// guards is a statement somebody adds later without reading this file.
#[test]
fn no_sql_rewrites_the_change_record() {
    let statement = Regex::new(r#"(?s)const (\w+): &str =\s*r?#?"(.*?)";"#).unwrap();
    let mut found = 0;
    for statement in statement.captures_iter(STATEMENTS) {
        found += 1;
        let sql = statement[2].to_uppercase();
        let rewrites = ["UPDATE ", "DELETE ", "TRUNCATE "]
            .iter()
            .any(|v| sql.contains(v));
        assert!(
            !(sql.contains("CONFIG_AUDIT") && rewrites),
            "{}",
            &statement[1]
        );
    }
    assert!(
        found >= 7,
        "{found} statements were found; the scan is broken"
    );
}

/// The port only binds callers that went through it, not a psql prompt. That the trigger works is
/// tested against the database in `integration/admin_auth`.
#[test]
fn the_migration_refuses_a_rewrite_at_the_database_too() {
    let schema = include_str!("../../../postgres/migrations/0001_python_release_0037.sql");
    let trigger = schema
        .lines()
        .find(|line| line.contains("CREATE TRIGGER") && line.contains("ON public.config_audit"));
    let trigger = trigger.expect("a trigger on config_audit");
    assert!(trigger.contains("BEFORE DELETE OR UPDATE"), "{trigger}");
    let (_, function) = trigger.split_once("EXECUTE FUNCTION ").unwrap();
    let function = function.trim_end_matches(';');
    let body = schema
        .split_once(&format!("CREATE FUNCTION {function}"))
        .unwrap()
        .1;
    let body = body.split("$$;").next().unwrap();
    assert!(body.contains("RAISE EXCEPTION"), "{body}");
}

#[test]
fn the_recent_statement_reads_the_record_and_never_writes_it() {
    let (_, recent) = STATEMENTS.split_once("RECENT_CONFIG_AUDIT").unwrap();
    let sql = recent.split('"').nth(1).unwrap();
    let sql = sql.trim_start_matches('\\').trim();
    assert!(sql.starts_with("SELECT"), "{sql}");
}
