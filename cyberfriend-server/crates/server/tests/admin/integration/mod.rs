//! The console against a database, wired exactly as the container wires it: every process here is
//! assembled by the `build` the service calls at startup.
use cyberfriend_postgres::admin_postgres::grant_console_access;
use cyberfriend_server::entrypoints::admin::{self, ConsoleProcess, Environ, Outbound};

use crate::{
    browser::{Browser, Call},
    console::{environ, operator},
    database::TestDatabase,
    signing::issuer_http,
};

mod admin_api;
mod admin_api_wiring;
mod admin_auth;

const ENVIRON: [(&str, &str); 4] = [
    ("INDEXED_CHANNEL_IDS", "100 200"),
    ("FEDERATION_SERVERS", "issues=https://issues.internal/mcp"),
    ("FEDERATION_TOOL_ALLOWLIST", "issues:search_issues:ro"),
    ("FEDERATION_CREDENTIAL_HOLDERS", "issues=discord:7"),
];

/// What an operator would put in `DATABASE_URL`.
async fn database_url(database: &TestDatabase) -> String {
    let mut url = url::Url::parse(&std::env::var("TEST_DATABASE_URL").unwrap()).unwrap();
    let name: String = database.value("SELECT current_database()::text").await;
    url.set_path(&name);
    url.into()
}

async fn variables(database: &TestDatabase) -> Environ {
    let mut environ = environ(&ENVIRON);
    environ.insert("DATABASE_URL".into(), database_url(database).await);
    environ
}

fn build(environ: &Environ) -> ConsoleProcess {
    let outbound = Outbound {
        issuer: issuer_http(),
        ..Outbound::network().unwrap()
    };
    admin::build(environ, outbound).unwrap()
}

/// A token the way production issues one.
async fn credential(database: &TestDatabase, name: &str) -> String {
    let operator = operator(name);
    let issued = grant_console_access(database, &operator, "laptop").await;
    issued.unwrap().token
}

/// The service as the container builds it, on a database of its own, and Ana's token.
struct Console {
    // Closed before the database is dropped.
    process: ConsoleProcess,
    browser: Browser,
    ana: String,
    database: TestDatabase,
}

impl Console {
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        let process = build(&variables(&database).await);
        process.services.configuration.refresh().await;
        Self {
            browser: Browser::new(process.app.clone()),
            ana: credential(&database, "ana").await,
            process,
            database,
        }
    }

    fn get(&self, path: &str) -> Call<'_> {
        self.browser.get(path).bearer(&self.ana)
    }

    fn delete(&self, path: &str) -> Call<'_> {
        self.browser.delete(path).bearer(&self.ana)
    }

    fn post(&self, path: &str) -> Call<'_> {
        self.browser.post(path).bearer(&self.ana)
    }

    async fn read(&self, path: &str) -> serde_json::Value {
        let answer = self.get(path).send().await;
        assert_eq!(answer.status, 200, "{path}: {}", answer.text);
        answer.json()
    }

    async fn audit(&self) -> Vec<serde_json::Value> {
        self.read("/api/audit").await.as_array().unwrap().clone()
    }
}
