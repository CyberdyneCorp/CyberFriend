//! What several files of this area share.
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, OnceLock},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use cyberfriend_adapters::oidc_client::IssuerHttp;
use cyberfriend_server::{
    admin::oidc::{
        config::{DEFAULT_SCOPES, SignInSettings},
        provider::{OidcProvider, TIMEOUT},
    },
    logging,
};
use tracing_subscriber::fmt::MakeWriter;

use crate::oidc::{CLIENT_ID, CLIENT_SECRET, FakeOidc};

pub const PUBLIC_URL: &str = "https://admin.test";

/// `00 01 .. 1f`, the key every test session is sealed under.
pub fn session_key() -> [u8; 32] {
    std::array::from_fn(|i| i as u8)
}

pub fn variables(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
    pairs.iter().map(owned).collect()
}

/// The environment of a console with sign-in on.
pub fn sign_in_environ() -> HashMap<String, String> {
    variables(&[
        ("ADMIN_OIDC_ISSUER", "https://auth.test"),
        ("ADMIN_OIDC_CLIENT_ID", CLIENT_ID),
        ("ADMIN_OIDC_CLIENT_SECRET", CLIENT_SECRET),
        ("ADMIN_SESSION_KEY", &BASE64_STANDARD.encode(session_key())),
        ("ADMIN_PUBLIC_URL", PUBLIC_URL),
    ])
}

pub fn settings(issuer: &str) -> SignInSettings {
    SignInSettings {
        issuer: issuer.into(),
        client_id: CLIENT_ID.into(),
        client_secret: CLIENT_SECRET.into(),
        session_key: session_key(),
        public_url: PUBLIC_URL.into(),
        scopes: DEFAULT_SCOPES.into(),
    }
}

pub fn http() -> IssuerHttp {
    IssuerHttp::new(reqwest::Client::builder(), TIMEOUT).unwrap()
}

pub fn provider(fake: &FakeOidc) -> OidcProvider {
    OidcProvider::new(settings(&fake.url), http())
}

/// While only one subscriber exists, `tracing` asks the thread that first reaches an event whether
/// anybody listens, and keeps the answer for all threads. A second subscriber makes it ask all of
/// them, so that a test running alongside cannot switch an event off for this one.
fn ask_every_subscriber() {
    static SECOND: OnceLock<tracing::Dispatch> = OnceLock::new();
    SECOND.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new()));
}

/// Everything logged on this thread while the guard lives.
#[derive(Clone, Default)]
pub struct Logged(Arc<Mutex<Vec<u8>>>);

impl Logged {
    pub fn start(level: tracing::Level) -> (Self, tracing::subscriber::DefaultGuard) {
        ask_every_subscriber();
        let logged = Self::default();
        let subscriber = logging::subscriber(level, logged.clone());
        (logged, tracing::subscriber::set_default(subscriber))
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    pub fn lines(&self) -> Vec<serde_json::Value> {
        let text = self.text();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl io::Write for Logged {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MakeWriter<'_> for Logged {
    type Writer = Self;

    fn make_writer(&self) -> Self {
        self.clone()
    }
}
