//! `my_*` tools, called with the asker's own key.
//!
//! The key is the bearer on that person's personal calls, in their direct messages, over a connection
//! opened for the call alone: never on the shared connection, never on an `intel_*` call, never for
//! anybody else. Proved against a real MCP server that refuses any bearer it does not know.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock, Mutex},
};

use async_trait::async_trait;
use cyberfriend_adapters::mcp_client::{
    client::{Failure, Federation, connect},
    config::{AllowedTool, FederationConfig, FederationLimits, ServerConfig},
    invoker::{InvocationOutcome, PersonalBearers},
    personal_auth::{KeyedSessionFactory, KeyedSessions, PersonalKeyRejected},
    registry::FederationStartupError,
    service_auth::AuthenticatedSessions,
};
use cyberfriend_core::{
    app::{
        audit::{AuditOutcome, AuditTrail},
        authorization::{ActionOrigin, Arguments, InvocationRequest, Refusal, ToolEffect},
        personal_keys::CYBERWEALTH,
    },
    domain::identity::PersonRef,
};
use serde_json::json;

use super::{
    federation_service_auth::source,
    servers::{Door, Issuer, Served, ServedIssuer, serve, stateless},
    support::{ALICE, FakeSession, Fakes, Logs, Stack, arguments, declared, read_tool, server},
};

static BOB: LazyLock<PersonRef> = LazyLock::new(|| PersonRef::new("discord", 1002));

const KEY: &str = "cwk_0123456789abcdef0123456789abcdef";
const REVOKED: &str = "cwk_0123456789abcdef0123456789ab0000";
const SERVICE: &str = "Bearer token-1";

/// Keys held in memory, and every lookup made.
struct Keys {
    held: BTreeMap<PersonRef, String>,
    lookups: Mutex<Vec<PersonRef>>,
}

#[async_trait]
impl PersonalBearers for Keys {
    fn covers(&self, server: &str) -> bool {
        server == CYBERWEALTH
    }

    async fn bearer(&self, person: &PersonRef, _server: &str) -> anyhow::Result<Option<String>> {
        self.lookups.lock().unwrap().push(person.clone());
        Ok(self.held.get(person).cloned())
    }
}

/// CyberWealth, reached with a service identity, and Alice's key.
struct Setting {
    stack: Stack,
    cw: Served,
    keys: Arc<Keys>,
    /// The requests of connecting.
    before: usize,
    _issuer: ServedIssuer,
}

impl Setting {
    async fn with_key(key: &str) -> Self {
        Self::behind(key, false).await
    }

    async fn behind(key: &str, challenge: bool) -> Self {
        let issuer = Issuer::default().serve().await;
        let cw = serve(stateless(), Door::accepting(["token-1", KEY], challenge)).await;
        let config = keyed_config(
            server(CYBERWEALTH, &cw.mcp(), 5.0),
            &["intel_server_info", "my_context"],
        );
        let sessions = AuthenticatedSessions::new([source(&issuer)]);
        let federation = connect(config, &sessions, Some(Arc::new(KeyedSessions)))
            .await
            .unwrap();
        let keys = Arc::new(Keys {
            held: [(ALICE.clone(), key.to_owned())].into(),
            lookups: Mutex::default(),
        });
        let bearers = keys.clone();
        let stack = Stack::with(federation, HashMap::new(), |invoker| {
            invoker.with_personal_keys(bearers)
        });
        let before = cw.seen().len();
        Self {
            stack,
            cw,
            keys,
            before,
            _issuer: issuer,
        }
    }

    async fn invoke(&self, request: InvocationRequest) -> InvocationOutcome {
        let routed = self.stack.offer_all();
        self.stack.invoker.invoke(&request, &routed).await.unwrap()
    }

    /// The bearers of the requests since connecting.
    fn sent(&self) -> Vec<String> {
        let sent = self.cw.authorizations().split_off(self.before);
        sent.into_iter().map(Option::unwrap_or_default).collect()
    }
}

fn keyed_config(server: ServerConfig, tools: &[&str]) -> FederationConfig {
    let limits = FederationLimits {
        personal_key_servers: [server.name.clone()].into(),
        ..FederationLimits::default()
    };
    FederationConfig::new(vec![server], reads(tools), limits).unwrap()
}

fn reads(tools: &[&str]) -> Vec<AllowedTool> {
    let read = |tool: &&str| declared(CYBERWEALTH, tool, ToolEffect::ReadOnly);
    tools.iter().map(read).collect()
}

fn request(tool: &str, requester: &PersonRef, direct: bool) -> InvocationRequest {
    InvocationRequest {
        private: direct,
        direct,
        ..InvocationRequest::new(
            requester.clone(),
            "how is my budget",
            format!("cyberwealth:{tool}"),
            Arguments::new(),
            ActionOrigin::RequesterRequest,
        )
    }
}

#[tokio::test]
async fn a_personal_call_in_a_dm_carries_the_askers_own_key() {
    let setting = Setting::with_key(KEY).await;
    let outcome = setting.invoke(request("my_context", &ALICE, true)).await;
    assert!(outcome.invoked());
    assert!(outcome.result.unwrap().text.contains("Household: Silva"));
    let sent = setting.sent();
    assert!(!sent.is_empty());
    assert!(
        sent.iter().all(|sent| *sent == format!("Bearer {KEY}")),
        "{sent:?}"
    );
    // The shared connection never carried it, before or after.
    let info = setting.invoke(request("intel_server_info", &ALICE, true));
    assert!(info.await.invoked());
    assert_eq!(setting.sent().last().unwrap(), SERVICE);
    let connecting = &setting.cw.authorizations()[..setting.before];
    assert!(connecting.iter().all(|s| s.as_deref() == Some(SERVICE)));
}

#[tokio::test]
async fn an_intel_call_in_a_dm_carries_the_service_identity_not_the_key() {
    let setting = Setting::with_key(KEY).await;
    let request = request("intel_server_info", &ALICE, true);
    assert!(setting.invoke(request).await.invoked());
    assert_eq!(setting.sent(), [SERVICE]);
    assert!(setting.keys.lookups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn somebody_without_a_key_is_refused_and_nothing_is_sent() {
    let setting = Setting::with_key(KEY).await;
    let outcome = setting.invoke(request("my_context", &BOB, true)).await;
    assert!(!outcome.invoked());
    assert_eq!(
        outcome.notice().unwrap(),
        "cyberwealth answers this only with your own key; send it to me in a DM to connect it."
    );
    assert_eq!(
        outcome.result.unwrap().failure,
        Some(Failure::NoPersonalKey)
    );
    assert!(setting.sent().is_empty());
    let entries = setting.stack.audit.entries();
    assert_eq!(entries.last().unwrap().outcome, AuditOutcome::Refused);
}

#[tokio::test]
async fn the_key_is_never_looked_up_for_a_channel_answer() {
    let setting = Setting::with_key(KEY).await;
    let outcome = setting.invoke(request("my_context", &ALICE, false)).await;
    assert_eq!(
        outcome.decision.refusal,
        Some(Refusal::PersonalOutsideDirect)
    );
    assert!(setting.sent().is_empty());
    assert!(setting.keys.lookups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_revoked_key_is_reported_as_such_and_costs_nobody_else() {
    for challenge in [false, true] {
        let setting = Setting::behind(REVOKED, challenge).await;
        let logs = Logs::capture();
        let outcome = setting.invoke(request("my_context", &ALICE, true)).await;
        let logged = logs.text();
        drop(logs);

        assert_eq!(
            outcome.notice().unwrap(),
            "cyberwealth refused your key (expired or revoked); send me a new one in a DM."
        );
        // Tried once: another try would send the same key.
        assert_eq!(setting.sent(), [format!("Bearer {REVOKED}")]);
        assert!(!format!("{outcome:?}").contains(REVOKED));
        assert!(
            logged.contains("federation.keyed_call.key_rejected"),
            "{logged}"
        );
        assert!(!logged.contains(REVOKED), "{logged}");
        assert_eq!(outcome.result.unwrap().failure, Some(Failure::KeyRejected));

        // One person's expired key is not the server going away.
        assert!(setting.stack.federation.lost_servers().is_empty());
        let intel = setting.invoke(request("intel_server_info", &BOB, false));
        assert!(intel.await.invoked());
    }
}

/// Such as a model that writes a key-shaped argument.
#[tokio::test]
async fn nothing_in_the_arguments_chooses_whose_key_is_used() {
    let setting = Setting::with_key(KEY).await;
    let request = InvocationRequest {
        arguments: arguments(json!({"requester": 1001})),
        ..request("my_context", &BOB, true)
    };
    let outcome = setting.invoke(request).await;
    assert_eq!(
        outcome.result.unwrap().failure,
        Some(Failure::NoPersonalKey)
    );
    let lookups = setting.keys.lookups.lock().unwrap().clone();
    assert_eq!(lookups, std::slice::from_ref(&*BOB));
}

#[tokio::test]
async fn a_rejected_key_is_told_apart_from_a_server_that_is_down() {
    let cw = serve(stateless(), Door::accepting([], true)).await;
    let refused = KeyedSessions
        .open(&server(CYBERWEALTH, &cw.mcp(), 5.0), KEY)
        .await;
    let refused = refused.err().unwrap();
    assert_eq!(
        refused.downcast_ref::<PersonalKeyRejected>(),
        Some(&PersonalKeyRejected(CYBERWEALTH.into()))
    );
    assert!(!format!("{refused:?}").contains(KEY));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let target = format!("http://{}/mcp", listener.local_addr().unwrap());
    drop(listener);
    let down = KeyedSessions
        .open(&server(CYBERWEALTH, &target, 5.0), KEY)
        .await;
    let down = down.err().unwrap();
    assert!(!down.is::<PersonalKeyRejected>());
    assert!(!format!("{down:?}").contains(KEY));
}

async fn registered(
    config: FederationConfig,
    session: FakeSession,
) -> Result<Federation, FederationStartupError> {
    let session = Arc::new(session);
    connect(config, &Fakes::new([(CYBERWEALTH, &session)]), None).await
}

fn cw() -> ServerConfig {
    server(CYBERWEALTH, "https://cw.example/mcp", 5.0)
}

/// CyberWealth lists only what the credential asking may call, and the service principal sees
/// `intel_*`: `my_*` is still callable with a key.
#[tokio::test]
async fn a_personal_tool_the_service_cannot_list_is_registered_for_keyed_calls() {
    let session = FakeSession::offering([read_tool("intel_server_info", "")]);
    let config = keyed_config(cw(), &["intel_server_info", "my_unpaid_bills"]);
    let federation = registered(config, session).await.unwrap();
    let tool = federation.registration().get("cyberwealth:my_unpaid_bills");
    let tool = tool.unwrap();
    assert!(tool.permit.personal);
    assert_eq!(tool.permit.effect, ToolEffect::ReadOnly);
    assert_eq!(
        tool.description,
        "my unpaid bills: the asker's own cyberwealth data, with their own key"
    );
    assert!(tool.input_schema.is_empty());
}

#[tokio::test]
async fn without_keys_an_unlisted_tool_is_still_a_startup_error() {
    let session = FakeSession::offering([read_tool("intel_server_info", "")]);
    let allowlist = reads(&["intel_server_info", "my_unpaid_bills"]);
    let config = super::support::config(vec![cw()], allowlist);
    assert!(registered(config, session).await.is_err());
}

#[tokio::test]
async fn an_unlisted_intel_tool_is_still_a_startup_error() {
    let config = keyed_config(cw(), &["intel_asset_price"]);
    assert!(registered(config, FakeSession::default()).await.is_err());
}
