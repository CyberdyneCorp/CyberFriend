//! The provisioning adapter against a server that keeps the approved contract.
//!
//! The fake issuer is the contract: discovery naming the token endpoint, a `client_credentials`
//! grant for the provisioning client scoped `users:provision`, and `POST /api/v1/users/provision`
//! answering 202 whatever it did. Each test changes one answer and checks what the adapter makes of
//! it.
use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use cyberfriend_adapters::{
    accounts::cyberdyneauth::{
        CyberdyneAuthProvisioner, ProvisioningClient, TIMEOUT, provision_body,
    },
    oidc_client::IssuerHttp,
};
use cyberfriend_core::ports::accounts::{
    AccountProvisioner, ProvisioningFailed, ProvisioningRequest,
};
use serde_json::{Value, json};
use tracing_subscriber::fmt::MakeWriter;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

const PROVISION_PATH: &str = "/api/v1/users/provision";
const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";

/// The approved contract, with the knobs a test turns.
#[derive(Clone)]
struct Contract {
    token_path: &'static str,
    /// The last one repeats for every later call.
    provision_statuses: Vec<u16>,
    token_status: u16,
    expires_in: Option<i64>,
    discovered_issuer: Option<&'static str>,
    auth_methods: Vec<&'static str>,
    token_type: &'static str,
    names_token_endpoint: bool,
    /// Answers this path late.
    slow: Option<(&'static str, Duration)>,
    /// Answers this path with a redirect to another host.
    redirected: Option<(&'static str, String)>,
}

impl Default for Contract {
    fn default() -> Self {
        Self {
            token_path: "/oauth/token",
            provision_statuses: vec![202],
            token_status: 200,
            expires_in: Some(300),
            discovered_issuer: None,
            auth_methods: vec!["client_secret_basic"],
            token_type: "Bearer",
            names_token_endpoint: true,
            slow: None,
            redirected: None,
        }
    }
}

impl Contract {
    /// Its paths, its methods and its answers (`src/discovery.rs`, `src/token_http/service.rs`).
    fn pyloros() -> Self {
        Self {
            token_path: "/api/v1/auth/oauth2/token",
            auth_methods: vec!["client_secret_basic", "client_secret_post", "none"],
            ..Self::default()
        }
    }
}

struct Responder {
    contract: Contract,
    issuer: String,
    issued: AtomicUsize,
    provisioned: AtomicUsize,
}

impl Responder {
    fn answer(&self, request: &Request) -> ResponseTemplate {
        let contract = &self.contract;
        let path = request.url.path();
        if path == DISCOVERY_PATH {
            ResponseTemplate::new(200).set_body_json(self.discovery())
        } else if path == contract.token_path {
            self.token()
        } else if path == PROVISION_PATH && request.method.as_str() == "POST" {
            let call = self.provisioned.fetch_add(1, Ordering::SeqCst);
            let statuses = &contract.provision_statuses;
            let status = statuses[call.min(statuses.len() - 1)];
            let accepted = json!({"status": "accepted"});
            let body = if status == 202 { accepted } else { json!({}) };
            ResponseTemplate::new(status).set_body_json(body)
        } else {
            ResponseTemplate::new(404)
        }
    }

    fn discovery(&self) -> Value {
        let mut doc = json!({
            "issuer": self.contract.discovered_issuer.unwrap_or(&self.issuer),
            "token_endpoint_auth_methods_supported": self.contract.auth_methods,
        });
        if self.contract.names_token_endpoint {
            doc["token_endpoint"] = json!(format!("{}{}", self.issuer, self.contract.token_path));
        }
        doc
    }

    fn token(&self) -> ResponseTemplate {
        if self.contract.token_status != 200 {
            // A refusal that still looks like a token: only the status tells.
            let body = json!({"access_token": "refused", "token_type": "Bearer"});
            return ResponseTemplate::new(self.contract.token_status).set_body_json(body);
        }
        let number = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let mut body = json!({
            "access_token": format!("tok-{number}"), "token_type": self.contract.token_type,
        });
        if let Some(seconds) = self.contract.expires_in {
            body["expires_in"] = json!(seconds);
        }
        ResponseTemplate::new(200).set_body_json(body)
    }
}

impl Respond for Responder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let path = request.url.path();
        match (&self.contract.redirected, self.contract.slow) {
            (Some((redirected, to)), _) if *redirected == path => {
                ResponseTemplate::new(307).insert_header("location", to.as_str())
            }
            (_, Some((slow, delay))) if slow == path => self.answer(request).set_delay(delay),
            _ => self.answer(request),
        }
    }
}

/// The contract behind a local port, and an adapter whose clock the test moves.
struct Rig {
    server: MockServer,
    token_path: &'static str,
    adapter: CyberdyneAuthProvisioner,
    now: Arc<Mutex<Instant>>,
}

impl Rig {
    async fn new(contract: Contract) -> Self {
        Self::with_client(contract, "cf-provision", "s3cret", TIMEOUT).await
    }

    async fn with_client(contract: Contract, id: &str, secret: &str, timeout: Duration) -> Self {
        let server = MockServer::start().await;
        let token_path = contract.token_path;
        let responder = Responder {
            contract,
            issuer: server.uri(),
            issued: AtomicUsize::new(0),
            provisioned: AtomicUsize::new(0),
        };
        Mock::given(any())
            .respond_with(responder)
            .mount(&server)
            .await;
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = now.clone();
        let client = ProvisioningClient {
            issuer: format!("{}/", server.uri()),
            client_id: id.into(),
            client_secret: secret.into(),
        };
        let http = IssuerHttp::new(reqwest::Client::builder(), timeout).unwrap();
        let adapter = CyberdyneAuthProvisioner::new(client, http)
            .with_clock(Arc::new(move || *clock.lock().unwrap()));
        Self {
            server,
            token_path,
            adapter,
            now,
        }
    }

    async fn request(&self) -> Result<(), ProvisioningFailed> {
        self.adapter.request_account(&request()).await
    }

    fn advance(&self, seconds: u64) {
        *self.now.lock().unwrap() += Duration::from_secs(seconds);
    }

    async fn sent_to(&self, path: &str) -> Vec<Request> {
        let mut sent = self.server.received_requests().await.unwrap();
        sent.retain(|request| request.url.path() == path);
        sent
    }

    async fn token_requests(&self) -> Vec<Request> {
        self.sent_to(self.token_path).await
    }

    async fn provisions(&self) -> Vec<Request> {
        self.sent_to(PROVISION_PATH).await
    }
}

fn request() -> ProvisioningRequest {
    ProvisioningRequest {
        email: "leo@example.com".into(),
        name: Some("Leo Moreira".into()),
        locale: Some("pt-BR".into()),
    }
}

fn authorization(request: &Request) -> Option<&str> {
    request
        .headers
        .get("authorization")
        .map(|v| v.to_str().unwrap())
}

fn form(request: &Request) -> HashMap<String, String> {
    url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect()
}

fn is_unavailable(outcome: &Result<(), ProvisioningFailed>) -> bool {
    matches!(outcome, Err(ProvisioningFailed::Unavailable(_)))
}

#[tokio::test]
async fn a_202_is_accepted_and_only_email_name_and_locale_are_sent() {
    let rig = Rig::new(Contract::default()).await;
    rig.request().await.unwrap();
    let sent = rig.provisions().await;
    assert_eq!(sent.len(), 1);
    let body: Value = sent[0].body_json().unwrap();
    let expected = json!({"email": "leo@example.com", "name": "Leo Moreira", "locale": "pt-BR"});
    assert_eq!(body, expected);
    assert_eq!(authorization(&sent[0]), Some("Bearer tok-1"));
}

#[tokio::test]
async fn the_token_is_client_credentials_for_users_provision_only() {
    let rig = Rig::new(Contract::default()).await;
    rig.request().await.unwrap();
    let sent = rig.token_requests().await;
    assert_eq!(sent.len(), 1);
    let expected = [
        ("grant_type", "client_credentials"),
        ("scope", "users:provision"),
    ];
    let expected = expected.map(|(name, value)| (name.to_owned(), value.to_owned()));
    assert_eq!(form(&sent[0]), HashMap::from(expected));
    let basic = format!("Basic {}", BASE64_STANDARD.encode("cf-provision:s3cret"));
    assert_eq!(authorization(&sent[0]), Some(basic.as_str()));
}

#[tokio::test]
async fn client_secret_post_when_the_issuer_offers_only_that() {
    let rig = Rig::new(Contract {
        auth_methods: vec!["client_secret_post"],
        ..Contract::default()
    })
    .await;
    rig.request().await.unwrap();
    let sent = rig.token_requests().await;
    assert_eq!(authorization(&sent[0]), None);
    assert_eq!(form(&sent[0])["client_id"], "cf-provision");
    assert_eq!(form(&sent[0])["client_secret"], "s3cret");
}

#[tokio::test]
async fn absent_name_and_locale_are_left_out() {
    let rig = Rig::new(Contract::default()).await;
    let bare = ProvisioningRequest {
        email: "leo@example.com".into(),
        name: None,
        locale: None,
    };
    rig.adapter.request_account(&bare).await.unwrap();
    let body: Value = rig.provisions().await[0].body_json().unwrap();
    assert_eq!(body, json!({"email": "leo@example.com"}));
    let empty = ProvisioningRequest {
        email: "a@b.c".into(),
        name: Some(String::new()),
        locale: Some(String::new()),
    };
    assert_eq!(provision_body(&empty), json!({"email": "a@b.c"}));
}

#[tokio::test]
async fn every_answer_but_202_raises_what_it_means() {
    for status in [429, 422, 200, 201, 400, 403, 500, 503] {
        let rig = Rig::new(Contract {
            provision_statuses: vec![status],
            ..Contract::default()
        })
        .await;
        let refusal = rig.request().await.unwrap_err();
        let meant = match status {
            429 => matches!(refusal, ProvisioningFailed::RateLimited(_)),
            422 => matches!(refusal, ProvisioningFailed::InvalidName(_)),
            _ => matches!(refusal, ProvisioningFailed::Unavailable(_)),
        };
        assert!(meant, "{status}: {refusal:?}");
    }
}

#[tokio::test]
async fn the_token_is_reused_until_it_nearly_expires() {
    let rig = Rig::new(Contract::default()).await;
    rig.request().await.unwrap();
    rig.advance(200);
    rig.request().await.unwrap();
    assert_eq!(rig.token_requests().await.len(), 1);

    rig.advance(80); // within the 30-second margin of expiry
    rig.request().await.unwrap();
    assert_eq!(rig.token_requests().await.len(), 2);
    let sent = rig.provisions().await;
    assert_eq!(authorization(sent.last().unwrap()), Some("Bearer tok-2"));
}

#[tokio::test]
async fn a_token_without_expires_in_is_still_renewed() {
    let rig = Rig::new(Contract {
        expires_in: None,
        ..Contract::default()
    })
    .await;
    rig.request().await.unwrap();
    rig.advance(60);
    rig.request().await.unwrap();
    assert_eq!(rig.token_requests().await.len(), 2);
}

#[tokio::test]
async fn a_401_gets_one_fresh_token_and_one_retry() {
    let rig = Rig::new(Contract {
        provision_statuses: vec![401, 202],
        ..Contract::default()
    })
    .await;
    rig.request().await.unwrap();
    assert_eq!(rig.token_requests().await.len(), 2);
    let sent = rig.provisions().await;
    let tokens: Vec<_> = sent.iter().map(authorization).collect();
    assert_eq!(tokens, [Some("Bearer tok-1"), Some("Bearer tok-2")]);
}

#[tokio::test]
async fn a_second_401_is_unavailable_not_a_loop() {
    let rig = Rig::new(Contract {
        provision_statuses: vec![401],
        ..Contract::default()
    })
    .await;
    assert!(is_unavailable(&rig.request().await));
    assert_eq!(rig.provisions().await.len(), 2);
}

#[tokio::test]
async fn a_refused_token_sends_nothing() {
    let rig = Rig::new(Contract {
        token_status: 401,
        ..Contract::default()
    })
    .await;
    assert!(is_unavailable(&rig.request().await));
    assert!(rig.provisions().await.is_empty());
}

#[tokio::test]
async fn discovery_naming_another_issuer_sends_nothing() {
    let rig = Rig::new(Contract {
        discovered_issuer: Some("https://evil.example.com"),
        ..Contract::default()
    })
    .await;
    assert!(is_unavailable(&rig.request().await));
    assert!(rig.token_requests().await.is_empty());
    assert!(rig.provisions().await.is_empty());
}

#[tokio::test]
async fn a_token_that_is_not_bearer_sends_nothing() {
    let rig = Rig::new(Contract {
        token_type: "mac",
        ..Contract::default()
    })
    .await;
    assert!(is_unavailable(&rig.request().await));
    assert!(rig.provisions().await.is_empty());
}

#[tokio::test]
async fn discovery_naming_no_token_endpoint_sends_nothing() {
    let rig = Rig::new(Contract {
        names_token_endpoint: false,
        ..Contract::default()
    })
    .await;
    assert!(is_unavailable(&rig.request().await));
    assert!(rig.token_requests().await.is_empty());
    assert!(rig.provisions().await.is_empty());
}

#[tokio::test]
async fn discovery_is_fetched_once() {
    let rig = Rig::new(Contract {
        expires_in: Some(60),
        ..Contract::default()
    })
    .await;
    rig.request().await.unwrap();
    rig.advance(3600); // the token is renewed; the endpoint is not rediscovered
    rig.request().await.unwrap();
    assert_eq!(rig.token_requests().await.len(), 2);
    assert_eq!(rig.sent_to(DISCOVERY_PATH).await.len(), 1);
}

/// RFC 6749 2.3.1: a secret with reserved characters is percent-encoded.
#[tokio::test]
async fn basic_credentials_are_form_encoded_first() {
    let rig = Rig::with_client(Contract::default(), "cf:prov", "a+b/c=d:e", TIMEOUT).await;
    rig.request().await.unwrap();
    let basic = BASE64_STANDARD.encode("cf%3Aprov:a%2Bb%2Fc%3Dd%3Ae");
    let sent = rig.token_requests().await;
    assert_eq!(
        authorization(&sent[0]),
        Some(format!("Basic {basic}").as_str())
    );
}

/// Whichever of the three requests is slow, it is given up after the configured time.
#[tokio::test]
async fn the_configured_timeout_reaches_every_request() {
    for path in [DISCOVERY_PATH, "/oauth/token", PROVISION_PATH] {
        let contract = Contract {
            slow: Some((path, Duration::from_secs(20))),
            ..Contract::default()
        };
        let timeout = Duration::from_millis(300);
        let rig = Rig::with_client(contract, "cf-provision", "s3cret", timeout).await;
        let started = Instant::now();
        assert!(is_unavailable(&rig.request().await), "{path}");
        assert!(started.elapsed() < Duration::from_secs(10), "{path}");
    }
}

#[tokio::test]
async fn the_kept_token_is_not_in_its_repr() {
    let rig = Rig::new(Contract::default()).await;
    rig.request().await.unwrap();
    let shown = format!("{:?}", rig.adapter);
    assert!(
        shown.contains("lifetime_seconds"),
        "no token is kept: {shown}"
    );
    assert!(
        !shown.contains("tok-1") && !shown.contains("s3cret"),
        "{shown}"
    );
}

#[tokio::test]
async fn no_answer_is_unavailable() {
    let client = ProvisioningClient {
        // Port 9 of the local host: nothing listens there.
        issuer: "http://127.0.0.1:9".into(),
        client_id: "cf-provision".into(),
        client_secret: "s3cret".into(),
    };
    let http = IssuerHttp::new(reqwest::Client::builder(), TIMEOUT).unwrap();
    let adapter = CyberdyneAuthProvisioner::new(client, http);
    assert!(is_unavailable(&adapter.request_account(&request()).await));
}

/// A redirect would take the client secret, or the token and the email, to another host.
#[tokio::test]
async fn a_redirect_is_never_followed() {
    let elsewhere = MockServer::start().await;
    for path in [DISCOVERY_PATH, "/oauth/token", PROVISION_PATH] {
        let rig = Rig::new(Contract {
            redirected: Some((path, elsewhere.uri())),
            ..Contract::default()
        })
        .await;
        assert!(is_unavailable(&rig.request().await), "{path}");
    }
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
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
struct Logged(Arc<Mutex<Vec<u8>>>);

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

#[tokio::test]
async fn nothing_personal_or_secret_is_logged() {
    ask_every_subscriber();
    let logged = Logged::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(logged.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let rig = Rig::new(Contract {
        provision_statuses: vec![422],
        ..Contract::default()
    })
    .await;
    let refusal = rig.request().await.unwrap_err();

    let mut written = String::from_utf8(logged.0.lock().unwrap().clone()).unwrap();
    assert!(
        written.contains("accounts.provisioning_answer"),
        "{written}"
    );
    written += &format!("{refusal} {refusal:?} {:?}", rig.adapter);
    for value in ["leo@example.com", "Leo Moreira", "s3cret", "tok-1"] {
        assert!(!written.contains(value), "{value} in {written}");
    }
}

// --- Pyloros ---

#[tokio::test]
async fn pyloros_is_asked_the_same_way() {
    let rig = Rig::new(Contract::pyloros()).await;
    rig.request().await.unwrap();
    let sent = rig.token_requests().await;
    // Three methods offered, and basic is the one used.
    let basic = format!("Basic {}", BASE64_STANDARD.encode("cf-provision:s3cret"));
    assert_eq!(authorization(&sent[0]), Some(basic.as_str()));
    assert!(!form(&sent[0]).contains_key("client_secret"));
    assert_eq!(rig.provisions().await.len(), 1);
}
