//! A sign-in over the fake issuer, and a browser going through it.
use std::sync::Arc;

use base64::{Engine, prelude::BASE64_STANDARD};
use cyberfriend_adapters::oidc_client::IssuerHttp;
use cyberfriend_core::admin::oidc::store::{
    InMemoryLoginStore, InMemorySessionStore, SessionRecord,
};
use cyberfriend_server::admin::oidc::{
    config::{DEFAULT_SCOPES, SignInSettings},
    provider::{OidcProvider, TIMEOUT},
    service::SignIn,
    store::SessionStore,
};

use crate::{
    browser::{Browser, with_query},
    console::{Setup, TestConsole},
    oidc::{CLIENT_ID, CLIENT_SECRET, Clock, FakeOidc, Shape},
};

pub const PUBLIC_URL: &str = "https://admin.test";
pub const SAME_ORIGIN: (&str, &str) = ("Origin", PUBLIC_URL);
pub const OTHER_ORIGIN: (&str, &str) = ("Origin", "https://evil.test");
pub const LOGIN: &str = "/auth/login";

/// `00 01 .. 1f`, the key every test session is sealed under.
pub fn session_key() -> [u8; 32] {
    std::array::from_fn(|i| i as u8)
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

/// The variables that turn sign-in on.
pub fn sign_in_environ(issuer: &str) -> [(&'static str, String); 5] {
    [
        ("ADMIN_OIDC_ISSUER", issuer.into()),
        ("ADMIN_OIDC_CLIENT_ID", CLIENT_ID.into()),
        ("ADMIN_OIDC_CLIENT_SECRET", CLIENT_SECRET.into()),
        ("ADMIN_SESSION_KEY", BASE64_STANDARD.encode(session_key())),
        ("ADMIN_PUBLIC_URL", PUBLIC_URL.into()),
    ]
}

pub fn issuer_http() -> IssuerHttp {
    IssuerHttp::new(reqwest::Client::builder(), TIMEOUT).unwrap()
}

/// The issuer, the sign-in and its stores. Ana is an admin, Ben an operator, Cass has no roles claim
/// and Dan only a role of another client.
pub struct Rig {
    pub fake: FakeOidc,
    pub sign_in: Arc<SignIn>,
    pub logins: Arc<InMemoryLoginStore>,
    pub sessions: Arc<InMemorySessionStore>,
    pub clock: Clock,
}

impl Rig {
    pub async fn new() -> Self {
        Self::shaped(Shape::CyberdyneAuth).await
    }

    pub async fn shaped(shape: Shape) -> Self {
        let sessions = Arc::new(InMemorySessionStore::default());
        Self::with_store(shape, sessions.clone(), |sessions| sessions).await
    }

    /// `wrap` puts something between the sign-in and its session store.
    pub async fn with_store(
        shape: Shape,
        sessions: Arc<InMemorySessionStore>,
        wrap: impl FnOnce(Arc<InMemorySessionStore>) -> Arc<dyn SessionStore>,
    ) -> Self {
        let clock = Clock::new();
        let fake = FakeOidc::start(shape, clock.clone()).await;
        fake.add(
            "ana-sub",
            "ana@cyberdyne.test",
            Some(&["cyberfriend:admin"]),
        );
        fake.add(
            "ben-sub",
            "ben@cyberdyne.test",
            Some(&["cyberfriend:operator"]),
        );
        fake.add("cass-sub", "cass@cyberdyne.test", None);
        fake.add(
            "dan-sub",
            "dan@cyberdyne.test",
            Some(&["other-client:admin"]),
        );
        let settings = settings(&fake.url);
        let logins = Arc::new(InMemoryLoginStore::default());
        let sign_in = SignIn::new(
            settings.clone(),
            OidcProvider::new(settings, issuer_http()),
            logins.clone(),
            wrap(sessions.clone()),
            clock_of(&clock),
        );
        Self {
            fake,
            sign_in: Arc::new(sign_in),
            logins,
            sessions,
            clock,
        }
    }

    /// The console with this sign-in.
    pub async fn console(&self) -> TestConsole {
        let sign_in = Some(self.sign_in.clone());
        let setup = Setup {
            sign_in,
            ..Setup::default()
        };
        setup.build().await
    }

    /// The whole round trip in one browser from `route`; the callback's status.
    pub async fn go_through(&self, browser: &Browser, route: &str, sub: &str) -> u16 {
        let callback = self.callback(&start(browser, route).await, sub);
        browser.get(&callback).send().await.status.as_u16()
    }

    /// The console's own sign-in.
    pub async fn sign_in(&self, browser: &Browser, sub: &str) -> u16 {
        self.go_through(browser, LOGIN, sub).await
    }

    /// The person signs in at the issuer. Returns the callback the issuer sends their browser to.
    pub fn callback(&self, authorization_url: &str, sub: &str) -> String {
        let (code, state) = self.fake.authorize(authorization_url, sub);
        with_query("/auth/callback", &[("code", &code), ("state", &state)])
    }

    /// The one session there is.
    pub async fn session(&self) -> SessionRecord {
        let records = self.sessions.records.lock().await;
        assert_eq!(records.len(), 1);
        records.values().next().unwrap().clone()
    }

    pub async fn has_sessions(&self) -> bool {
        !self.sessions.records.lock().await.is_empty()
    }
}

pub fn clock_of(clock: &Clock) -> cyberfriend_core::app::clock::Clock {
    let clock = clock.clone();
    Arc::new(move || clock.now())
}

/// Starts a sign-in; the authorization URL it redirects to.
pub async fn start(browser: &Browser, route: &str) -> String {
    let started = browser.get(route).send().await;
    assert_eq!(started.status, 302, "{}", started.text);
    started.location().to_owned()
}
