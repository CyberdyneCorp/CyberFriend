//! Whether the console is wired, and wired to nothing it must not hold.
//!
//! These are about the process: what `build` assembles from variables. What only a database can show
//! (which adapters answer, and which role a token gets) is in `integration/admin_api_wiring`.
use std::{collections::BTreeSet, fs, path::Path};

use cyberfriend_core::{
    admin::{audit::is_secret_setting, auth::InMemoryOperatorTokens},
    app::configuration::{
        ASK_MIN_CONFIDENCE, INDEXED_CHANNEL_IDS, SECRETS, SETTINGS, WINDOW_MAX_MESSAGES,
    },
    ports::configuration::SettingSource,
};
use cyberfriend_server::{
    admin::{oidc::config::REQUIRED_VARS, routing::Route, server::Console},
    config::Settings,
    entrypoints::admin::{
        self, ConsoleProcess, DEFAULT_PORT, Environ, FORBIDDEN_CREDENTIALS, MisconfiguredConsole,
        Outbound, environment_baseline, trace_retention_days,
    },
};

use crate::{browser::Browser, console::environ, console_files::Bundle, signing::sign_in_environ};

const ENTRYPOINT: &str = include_str!("../../src/entrypoints/admin.rs");
const DATABASE: (&str, &str) = (
    "DATABASE_URL",
    "postgresql+asyncpg://console:console@db/chatmemory",
);
const ENVIRON: [(&str, &str); 4] = [
    DATABASE,
    ("INDEXED_CHANNEL_IDS", "100 200"),
    ("ASK_MIN_CONFIDENCE", "0.75"),
    ("ADMIN_PORT", "8083"),
];

/// What the interface and the API were both written to. No `POST /api/tokens`: minting a credential
/// for the corpus is not something the console can do, and a screen that offered it would have no
/// server behind it.
const CONTRACT: [(&str, &str); 20] = [
    ("GET", "/api/status"),
    ("GET", "/api/settings"),
    ("PUT", "/api/settings/{key}"),
    ("GET", "/api/federation/servers"),
    ("POST", "/api/federation/servers"),
    ("DELETE", "/api/federation/servers/{name}"),
    ("GET", "/api/federation/allowlist"),
    ("POST", "/api/federation/allowlist"),
    ("DELETE", "/api/federation/allowlist/{server}/{tool}"),
    ("GET", "/api/channels"),
    ("POST", "/api/channels"),
    ("DELETE", "/api/channels/{id}"),
    ("GET", "/api/optouts"),
    ("POST", "/api/optouts"),
    ("DELETE", "/api/optouts/{platform}/{id}"),
    ("GET", "/api/tokens"),
    ("DELETE", "/api/tokens/{id}"),
    ("GET", "/api/audit"),
    ("GET", "/api/feature-requests"),
    ("PATCH", "/api/feature-requests/{id}"),
];

/// The variables of a deployment, and more.
fn with(extra: &[(&str, &str)]) -> Environ {
    environ(&[&ENVIRON, extra].concat())
}

/// The service as the container starts it. Connects to nothing.
fn build(environ: &Environ) -> anyhow::Result<ConsoleProcess> {
    admin::build(environ, Outbound::network()?)
}

fn settings(extra: &[(&str, &str)]) -> Option<Settings> {
    let required = [
        ("DISCORD_TOKEN", "x"),
        ("DISCORD_GUILD_ID", "1"),
        ("LLM_API_KEY", "k"),
    ];
    let variables = with(&[&required, extra].concat());
    Settings::from_variables(variables).ok()
}

// --- the process -------------------------------------------------------

#[tokio::test]
async fn every_route_in_the_contract_is_served() {
    let services = build(&with(&[])).unwrap().services;
    let tokens = InMemoryOperatorTokens::default();
    let routes = Console::new(services, std::sync::Arc::new(tokens)).routes();
    let served: BTreeSet<_> = routes.iter().flat_map(Route::keys).collect();
    for route in CONTRACT {
        assert!(served.contains(&route), "{route:?}");
    }
}

/// Without it the console reports the configuration it started with. Read from the source, because
/// running it binds a port: the same `select!` starts the server and the refresh.
#[test]
fn the_refresh_loop_runs_beside_the_server() {
    let (_, run) = ENTRYPOINT.split_once("pub async fn run()").unwrap();
    let (_, beside) = run.split_once("tokio::select! {").unwrap();
    let beside = beside.split("\n    }").next().unwrap();
    assert!(beside.contains("run_forever("), "{beside}");
    assert!(beside.contains("serving"), "{beside}");
}

// --- credentials the console must not hold -----------------------------

/// `Settings` requires the Discord token and the model key: loading it would couple starting the
/// console to holding the very credentials it exists not to hold.
#[test]
fn the_entrypoint_never_loads_the_application_settings() {
    assert!(!ENTRYPOINT.contains("Settings::from"));
    assert!(!ENTRYPOINT.contains("config::Settings"));
}

#[tokio::test]
async fn starting_the_console_needs_no_credential_but_the_database() {
    assert_eq!(build(&environ(&[DATABASE])).unwrap().port, DEFAULT_PORT);
}

#[tokio::test]
async fn a_console_without_a_database_url_says_so() {
    let error = build(&environ(&[])).unwrap_err();
    let error = error.downcast::<MisconfiguredConsole>().unwrap();
    assert_eq!(error, MisconfiguredConsole::MissingDatabase);
    assert!(error.to_string().contains("DATABASE_URL"));
}

/// A console that can reach Discord can impersonate the bot. One binary holds every process, so this
/// asks what the console's own modules use.
#[test]
fn the_discord_sdk_is_never_imported_into_this_process() {
    fn sources(directory: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else {
                found.push(fs::read_to_string(path).unwrap());
            }
        }
    }
    let mut found = vec![ENTRYPOINT.to_owned()];
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/admin"),
        &mut found,
    );
    assert!(found.len() > 20);
    for source in found {
        let imported = source
            .split("use ")
            .skip(1)
            .filter_map(|used| used.split(';').next());
        for used in imported.filter(|used| used.starts_with(['c', 's', 't', '{'])) {
            for client in [
                "serenity",
                "twilight",
                "adapters::discord",
                "discord::",
                "bot::",
            ] {
                assert!(!used.contains(client), "{used}");
            }
        }
    }
}

/// Reported, not enforced: refusing to start would be an outage caused by a warning.
#[tokio::test]
async fn holding_a_credential_it_should_not_is_reported() {
    let forbidden = ["DISCORD_TOKEN", "LLM_API_KEY", "SERPAPI_KEY"];
    assert_eq!(FORBIDDEN_CREDENTIALS, forbidden);
    let process = build(&with(&[("DISCORD_TOKEN", "zzz")])).unwrap();
    assert_eq!(process.port, 8083);
    assert!(!format!("{process:?}").contains("zzz"));
}

#[tokio::test]
async fn an_assembled_console_shows_no_secret() {
    let secrets = [
        ("LANGFUSE_HOST", "https://langfuse.test"),
        ("LANGFUSE_SECRET_KEY", "sk-lf-1"),
    ];
    let mut environ = with(&secrets);
    environ.insert("LANGFUSE_PUBLIC_KEY".into(), "pk-lf-1".into());
    let sign_in = sign_in_environ("https://auth.test");
    environ.extend(sign_in.map(|(name, value)| (name.to_owned(), value)));
    let shown = format!("{:?}", build(&environ).unwrap());
    for name in [
        "ADMIN_OIDC_CLIENT_SECRET",
        "ADMIN_SESSION_KEY",
        "LANGFUSE_SECRET_KEY",
    ] {
        assert!(!shown.contains(&environ[name]), "{name}");
    }
    assert!(!shown.contains("console:console"), "{shown}");
}

// --- the environment baseline ------------------------------------------

#[test]
fn the_baseline_reports_what_the_environment_set() {
    let baseline = environment_baseline(&with(&[]));
    assert_eq!(
        baseline.get(&INDEXED_CHANNEL_IDS),
        BTreeSet::from([100, 200])
    );
    let source = baseline.source(&INDEXED_CHANNEL_IDS);
    assert_eq!(source, SettingSource::Environment);
    assert_eq!(baseline.get(&ASK_MIN_CONFIDENCE), 0.75);
}

/// A value nobody chose and one somebody chose that happens to match are different answers to "why
/// is it this".
#[test]
fn the_baseline_reports_a_default_as_a_default() {
    let baseline = environment_baseline(&with(&[]));
    assert_eq!(
        baseline.source(&WINDOW_MAX_MESSAGES),
        SettingSource::Default
    );
}

#[test]
fn the_baseline_covers_every_editable_setting() {
    let views = environment_baseline(&environ(&[])).explain();
    let covered: BTreeSet<_> = views.iter().map(|view| view.key.to_owned()).collect();
    let editable = SETTINGS.iter().map(|spec| spec.key.to_owned());
    assert_eq!(covered, editable.collect());
}

/// Each variable lands in its own setting, and nowhere else.
#[test]
fn the_baseline_reads_every_editable_setting() {
    let defaults = environment_baseline(&environ(&[]));
    for spec in SETTINGS {
        let before = &defaults.resolved(spec).value;
        let candidates = ["41", "0.41", "true", "false", "a=b"];
        let changed = candidates.iter().find(|raw| {
            let value = spec.value_type.read(raw);
            value.is_some_and(|value| value != *before)
        });
        let raw = changed.unwrap_or_else(|| panic!("no other value for {}", spec.key));
        let baseline = environment_baseline(&environ(&[(&spec.env_var(), raw)]));
        for other in SETTINGS {
            let resolved = baseline.resolved(other);
            let is_same = resolved.value == defaults.resolved(other).value;
            assert_eq!(
                is_same,
                other.key != spec.key,
                "{} in {}",
                spec.key,
                other.key
            );
        }
    }
}

#[test]
fn the_baseline_carries_no_credential() {
    let secrets = [("DISCORD_TOKEN", "zzz"), ("LLM_API_KEY", "sk-zzz")];
    let baseline = environment_baseline(&with(&secrets));
    for view in baseline.explain() {
        assert!(
            SECRETS.iter().all(|secret| secret.key != view.key),
            "{}",
            view.key
        );
        assert!(!format!("{view:?}").contains("zzz"));
    }
}

/// The least useful moment for the console to be unavailable is the one where somebody has just
/// mistyped a variable.
#[test]
fn one_unreadable_variable_does_not_stop_the_console_starting() {
    let baseline = environment_baseline(&with(&[("ASK_MIN_CONFIDENCE", "banana")]));
    assert_eq!(baseline.source(&ASK_MIN_CONFIDENCE), SettingSource::Default);
    assert_eq!(
        baseline.get(&INDEXED_CHANNEL_IDS),
        BTreeSet::from([100, 200])
    );
}

/// The console must describe the same world the bot runs in: parsed here and validated there.
#[test]
fn the_baseline_agrees_with_the_settings_class() {
    let settings = settings(&[]).unwrap();
    let baseline = environment_baseline(&with(&[]));
    assert_eq!(
        baseline.get(&INDEXED_CHANNEL_IDS),
        settings.indexed_channel_ids
    );
    assert_eq!(
        baseline.get(&ASK_MIN_CONFIDENCE),
        settings.ask_min_confidence
    );
}

// --- the retention it states -------------------------------------------

fn stated(raw: &str) -> Option<i64> {
    trace_retention_days(&environ(&[("TRACE_RETENTION_DAYS", raw)]))
}

/// The same variable and default as the bot and ingest: the console states no period of its own.
#[test]
fn the_usage_screen_states_the_retention_the_sweep_enforces() {
    let default = settings(&[]).unwrap().trace_retention_days;
    assert_eq!(trace_retention_days(&environ(&[])), Some(default));
    assert_eq!(stated(" 30 "), Some(30));
}

#[test]
fn an_unreadable_retention_states_no_period_and_still_starts() {
    for raw in ["banana", "0", "-5", "３０", "30.5", "1e2"] {
        assert_eq!(stated(raw), None, "{raw}");
    }
}

/// Whatever the sweep and `/privacy` enforce, the console states; whatever stops the bot and ingest
/// from starting, it states no period for.
#[test]
fn the_console_reads_the_retention_exactly_as_settings_does() {
    for raw in ["30", " 30 ", "+30", "30.0", "1_000", "banana", "0", "30.5"] {
        let settings = settings(&[("TRACE_RETENTION_DAYS", raw)]);
        let enforced = settings.map(|settings| settings.trace_retention_days);
        assert_eq!(stated(raw), enforced, "{raw}");
    }
}

// --- the interface -----------------------------------------------------

/// One container: the API serves the interface it belongs to, so there is no second domain and no
/// cross-origin policy on the highest-privilege surface.
#[tokio::test]
async fn the_console_bundle_is_served_when_it_is_there() {
    let bundle = Bundle::new("wired", &[("index.html", "<title>console</title>")]);
    let directory = bundle.path.to_str().unwrap();
    let process = build(&with(&[("ADMIN_CONSOLE_DIR", directory)])).unwrap();
    let answer = Browser::new(process.app).get("/").send().await;
    assert_eq!(answer.status, 200);
    assert!(answer.text.contains("console"));
}

/// The deploy where the bundle did not get copied in must read as that, not as a broken API.
#[tokio::test]
async fn a_missing_bundle_says_so_rather_than_404() {
    for environ in [with(&[]), with(&[("ADMIN_CONSOLE_DIR", "/nowhere")])] {
        let answer = Browser::new(build(&environ).unwrap().app)
            .get("/")
            .send()
            .await;
        assert_eq!(answer.status, 200);
        assert!(answer.text.contains("interface bundle is not here"));
    }
}

// --- sign-in -----------------------------------------------------------

/// The issuer without the rest would leave nobody able to sign in as admin.
#[tokio::test]
async fn sign_in_partly_configured_refuses_to_start() {
    let rest = REQUIRED_VARS
        .into_iter()
        .filter(|name| *name != "ADMIN_OIDC_ISSUER");
    for missing in rest {
        let mut environ = with(&[]);
        let sign_in = sign_in_environ("https://auth.test").into_iter();
        let others = sign_in.filter(|(name, _)| *name != missing);
        environ.extend(others.map(|(name, value)| (name.to_owned(), value)));
        let error = build(&environ).unwrap_err().to_string();
        assert!(error.contains(missing), "{error}");
        assert!(!error.contains("fake-client-secret"), "{error}");
    }
}

#[test]
fn sign_in_secrets_are_never_recorded() {
    assert!(is_secret_setting("admin_oidc_client_secret"));
    assert!(is_secret_setting("admin_session_key"));
}
