//! The admin process, assembled by the function its container runs. Only what it sends out goes to
//! fakes: the issuer is a server on this machine.
use std::sync::Arc;

use base64::{Engine, prelude::BASE64_STANDARD};
use cyberfriend_adapters::{http::HttpClient, oidc_client::IssuerHttp};
use cyberfriend_server::entrypoints::admin::{self, ConsoleProcess, Environ, Outbound};
use url::Url;

use crate::{
    browser::{Browser, with_query},
    database::TestDatabase,
    oidc::{CLIENT_ID, CLIENT_SECRET, Clock, FakeOidc, Shape},
};

pub async fn database_url(database: &TestDatabase) -> String {
    let mut url = Url::parse(&std::env::var("TEST_DATABASE_URL").unwrap()).unwrap();
    let name: String = database.value("SELECT current_database()::text").await;
    url.set_path(&name);
    url.into()
}

pub fn build(environ: &Environ, langfuse: Arc<dyn HttpClient>) -> ConsoleProcess {
    let client = reqwest::Client::builder().no_proxy();
    let issuer = IssuerHttp::new(client, std::time::Duration::from_secs(5)).unwrap();
    admin::build(environ, Outbound { issuer, langfuse }).unwrap()
}

/// The admin process with sign-in at a fake CyberdyneAuth.
pub struct Console {
    pub process: ConsoleProcess,
    pub issuer: FakeOidc,
}

impl Console {
    pub async fn start(
        database: &TestDatabase,
        public_url: &str,
        changes: &[(&str, &str)],
        langfuse: Arc<dyn HttpClient>,
    ) -> Self {
        let issuer = FakeOidc::start(Shape::CyberdyneAuth, Clock::new()).await;
        let session_key: [u8; 32] = std::array::from_fn(|i| i as u8);
        let (session_key, database_url) = (
            BASE64_STANDARD.encode(session_key),
            database_url(database).await,
        );
        let own = [
            ("DATABASE_URL", database_url.as_str()),
            ("ADMIN_OIDC_ISSUER", &issuer.url),
            ("ADMIN_OIDC_CLIENT_ID", CLIENT_ID),
            ("ADMIN_OIDC_CLIENT_SECRET", CLIENT_SECRET),
            ("ADMIN_SESSION_KEY", &session_key),
            ("ADMIN_PUBLIC_URL", public_url),
        ];
        let environ = own.iter().chain(changes);
        let environ = environ.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        Self {
            process: build(&environ.collect(), langfuse),
            issuer,
        }
    }

    pub fn browser(&self) -> Browser {
        Browser::new(self.process.app.clone())
    }

    /// Follows a redirect to the issuer, where `sub` signs in, and comes back. Returns where the
    /// browser is sent then.
    pub async fn come_back(&self, browser: &Browser, to_issuer: &str, sub: &str) -> String {
        let (code, state) = self.issuer.authorize(to_issuer, sub);
        let callback = with_query("/auth/callback", &[("code", &code), ("state", &state)]);
        let done = browser.get(&callback).send().await;
        assert_eq!(done.status, 302, "{}", done.text);
        done.location().to_owned()
    }

    /// Signs in from `route` ("/auth/login").
    pub async fn sign_in(&self, browser: &Browser, route: &str, sub: &str) -> String {
        let started = browser.get(route).send().await;
        assert_eq!(started.status, 302, "{}", started.text);
        self.come_back(browser, started.location(), sub).await
    }
}
