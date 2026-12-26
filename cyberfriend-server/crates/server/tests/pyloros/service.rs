//! One Pyloros process on a database of its own.
use std::{
    collections::HashMap,
    env,
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};

use aws_lc_rs::{
    encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der},
    rsa::{KeyPair, KeySize},
    signature::KeyPair as _,
};
use base64::{
    Engine,
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
};
use reqwest::{StatusCode, header::LOCATION, redirect::Policy};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use url::Url;
use uuid::Uuid;

const PASSWORD: &str = "C0ntract-test-Passw0rd!";

pub fn base64url(bytes: &[u8]) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

/// What a token claims, unverified.
pub fn claims(token: &str) -> Value {
    let payload = token.split('.').nth(1).unwrap();
    serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap()
}

pub struct Account {
    pub id: String,
    pub email: String,
    session: String,
}

pub struct Pyloros {
    pub base: String,
    server: Child,
    database: String,
    administrator: String,
    http: reqwest::Client,
}

impl Pyloros {
    /// `None`, and a note, when there is no `PYLOROS_BIN`.
    pub async fn start() -> Option<Self> {
        let Ok(binary) = env::var("PYLOROS_BIN") else {
            eprintln!("skipped: PYLOROS_BIN is not set");
            return None;
        };
        let database = new_database().await;
        let migrated = Command::new(&binary)
            .arg("migrate")
            .env("DATABASE_URL", &database)
            .output()
            .unwrap();
        assert!(migrated.status.success(), "{migrated:?}");

        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let address = format!("127.0.0.1:{}", port.unwrap().port());
        let base = format!("http://{address}");
        let (private_key, public_key) = signing_keys();
        let server = Command::new(&binary)
            .env("DATABASE_URL", &database)
            .env("BIND_ADDR", address)
            .env("OIDC_ENABLED", "true")
            .env("OIDC_ISSUER", &base)
            .env("JWT_ISSUER", &base)
            .env("JWT_ALGORITHM", "RS256")
            .env("JWT_PRIVATE_KEY", private_key)
            .env("JWT_PUBLIC_KEY", public_key)
            .env("MASTER_KEY", BASE64_STANDARD.encode([7; 32]))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut pyloros = Self {
            base,
            server,
            database,
            administrator: String::new(),
            http: reqwest::Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .build()
                .unwrap(),
        };
        pyloros.wait_until_live().await;
        pyloros.administrator = pyloros.new_administrator().await;
        Some(pyloros)
    }

    async fn wait_until_live(&self) {
        for _ in 0..100 {
            let probe = self.http.get(format!("{}/api/v1/health", self.base));
            if probe.send().await.is_ok_and(|r| r.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("Pyloros did not become live");
    }

    async fn post(&self, path: &str, token: &str, body: &Value) -> (StatusCode, Value) {
        let request = self.http.post(format!("{}/api/v1{path}", self.base));
        let request = match token {
            "" => request,
            token => request.bearer_auth(token),
        };
        let response = request.json(body).send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn created(&self, path: &str, token: &str, body: Value) -> Value {
        let (status, created) = self.post(path, token, &body).await;
        assert_eq!(status, StatusCode::CREATED, "{path}: {created}");
        created
    }

    async fn new_administrator(&self) -> String {
        let account = self.account().await;
        let mut database = PgConnection::connect(&self.database).await.unwrap();
        sqlx::query("UPDATE users SET is_admin = true WHERE id = $1::uuid")
            .bind(&account.id)
            .execute(&mut database)
            .await
            .unwrap();
        self.sign_in(&account.email).await
    }

    async fn sign_in(&self, email: &str) -> String {
        let credentials = json!({"email": email, "password": PASSWORD});
        let (status, tokens) = self.post("/auth/login", "", &credentials).await;
        assert_eq!(status, StatusCode::OK, "{tokens}");
        tokens["access_token"].as_str().unwrap().to_owned()
    }

    /// A registered person who is signed in.
    pub async fn account(&self) -> Account {
        let email = format!("user-{}@example.com", Uuid::new_v4().simple());
        let credentials = json!({"email": email, "password": PASSWORD});
        let registered = self.created("/auth/register", "", credentials).await;
        Account {
            id: registered["user_id"].as_str().unwrap().to_owned(),
            session: self.sign_in(&email).await,
            email,
        }
    }

    /// Registers a client and returns its id and secret.
    pub async fn client(&self, registration: Value) -> (String, String) {
        let path = "/admin/oauth/clients";
        let created = self.created(path, &self.administrator, registration).await;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        (
            text(&created["client"]["client_id"]),
            text(&created["client_secret"]),
        )
    }

    pub async fn grant_role(&self, account: &Account, client: &str, role: &str) {
        let define = format!("/admin/clients/{client}/roles");
        let definition = json!({"role_key": role});
        self.created(&define, &self.administrator, definition).await;
        let grant = format!("/admin/users/{}/roles", account.id);
        let granted = json!({"client_id": client, "role_key": role});
        self.created(&grant, &self.administrator, granted).await;
    }

    /// Opens a link as `account`'s browser would, and returns what the redirect carries back.
    pub async fn follow(&self, link: &str, account: &Account) -> HashMap<String, String> {
        let request = self.http.get(link).bearer_auth(&account.session);
        let response = request.send().await.unwrap();
        let status = response.status();
        let target = response.headers().get(LOCATION).cloned();
        let body = response.text().await.unwrap();
        assert_eq!(status, StatusCode::FOUND, "{body}");
        let target = Url::parse(target.unwrap().to_str().unwrap()).unwrap();
        target.query_pairs().into_owned().collect()
    }
}

impl Drop for Pyloros {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let database = self.database.clone();
        // A thread of its own: a runtime cannot be entered from within the test's.
        let dropped = std::thread::spawn(move || drop_database(&database));
        let _ = dropped.join();
    }
}

async fn new_database() -> String {
    let server = env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL names a test server");
    let name = format!("pyloros_{}", Uuid::new_v4().simple());
    let mut connection = PgConnection::connect(&server).await.unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut connection)
        .await
        .unwrap();
    let mut url = Url::parse(&server).unwrap();
    url.set_path(&name);
    url.into()
}

/// Best effort: a leftover database fails no test.
fn drop_database(url: &str) {
    let name = Url::parse(url).unwrap().path().replace('/', "");
    let server = env::var("TEST_DATABASE_URL").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let statement = sqlx::AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)"));
    runtime.block_on(async {
        if let Ok(mut connection) = PgConnection::connect(&server).await {
            let _ = sqlx::raw_sql(statement).execute(&mut connection).await;
        }
    });
}

/// A private and a public key, as PEM.
fn signing_keys() -> (String, String) {
    let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let private: Pkcs8V1Der<'_> = pair.as_der().unwrap();
    let public: PublicKeyX509Der<'_> = pair.public_key().as_der().unwrap();
    (
        pem("PRIVATE KEY", private.as_ref()),
        pem("PUBLIC KEY", public.as_ref()),
    )
}

fn pem(label: &str, der: &[u8]) -> String {
    let encoded = BASE64_STANDARD.encode(der);
    let lines: Vec<&str> = (0..encoded.len())
        .step_by(64)
        .map(|at| &encoded[at..encoded.len().min(at + 64)])
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}
