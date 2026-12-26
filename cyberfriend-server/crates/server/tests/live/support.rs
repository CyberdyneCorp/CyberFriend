use std::{env, fs, sync::Arc, time::Duration};

use cyberfriend_adapters::{
    http::{HttpClient, Request, ReqwestClient},
    llm::{embeddings::OpenAICompatibleEmbeddings, endpoint::Endpoint},
    mcp_client::{
        client::{Federation, connect},
        config::FederationConfig,
        invoker::{GuardedInvoker, InvocationOutcome},
        routing::RoutedTools,
        session::RemoteSessions,
    },
    web::local::LocalTools,
};
use cyberfriend_core::{
    app::{
        audit::InMemoryAuditTrail,
        authorization::{
            ActionOrigin, Arguments, Authorizer, ConfirmationLedger, InvocationRequest,
        },
        clock::system_clock,
    },
    domain::identity::PersonRef,
};
use cyberfriend_server::composition::outbound_http;
use serde_json::Value;

pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const OPENAI: &str = "https://api.openai.com/v1";
pub const EMBEDDING_MODEL: &str = "text-embedding-3-small";

fn set(name: &str) -> Option<String> {
    let value = env::var(name).ok()?.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// A key from the environment. Read and never printed.
pub fn key(name: &str) -> Option<String> {
    let found = set(name);
    if found.is_none() {
        println!("skipped: no {name} configured");
    }
    found
}

/// The OpenAI key, from the environment or from the file `OPENAI_KEY_FILE` names.
pub fn find_openai_key() -> Option<String> {
    set("OPENAI_API_KEY").or_else(|| {
        let file = fs::read_to_string(set("OPENAI_KEY_FILE")?).ok()?;
        let mut entries = file.lines().filter_map(|line| line.split_once('='));
        let (_, value) = entries.find(|(name, _)| name.trim() == "OPENAI_API_KEY")?;
        let value = value.trim().trim_matches(['"', '\'']);
        (!value.is_empty()).then(|| value.to_owned())
    })
}

pub fn openai_key() -> Option<String> {
    let found = find_openai_key();
    if found.is_none() {
        println!("skipped: no OPENAI_API_KEY configured");
    }
    found
}

pub fn http() -> Arc<dyn HttpClient> {
    outbound_http().unwrap()
}

/// Whether `url` answers at all. An offline laptop is no defect.
pub async fn online(url: &str) -> bool {
    let reached = http()
        .send(Request::get(url).unwrap().timeout(TIMEOUT))
        .await;
    if reached.is_err() {
        println!("skipped: no network access");
    }
    reached.is_ok()
}

pub fn openai(key: &str, base_url: &str) -> Endpoint {
    let http = ReqwestClient::new(Duration::from_secs(60), None).unwrap();
    Endpoint::new(Arc::new(http), base_url, key)
}

pub fn embeddings(key: &str, dimensions: usize) -> Arc<OpenAICompatibleEmbeddings> {
    let endpoint = openai(key, OPENAI);
    Arc::new(OpenAICompatibleEmbeddings::new(
        endpoint,
        EMBEDDING_MODEL,
        dimensions,
    ))
}

/// Local tools behind the guards production puts in front of them. One for a test, so a cached
/// figure is reused as in the bot.
pub struct Governed {
    pub federation: Arc<Federation>,
    pub audit: Arc<InMemoryAuditTrail>,
    invoker: GuardedInvoker,
    routed: RoutedTools,
}

pub fn arguments(json: Value) -> Arguments {
    let Value::Object(arguments) = json else {
        panic!("arguments are an object")
    };
    arguments
}

impl Governed {
    pub async fn over(tools: &LocalTools) -> Self {
        let config = tools.merge_into(&FederationConfig::default()).unwrap();
        let factory = tools.factory(Arc::new(RemoteSessions));
        let federation = Arc::new(connect(config, &*factory, None).await.unwrap());
        let ledger = Arc::new(ConfirmationLedger::default());
        let permits = federation.registration().permits();
        let authorizer = Arc::new(Authorizer::new(permits, ledger.clone(), Arc::default()));
        let audit = Arc::new(InMemoryAuditTrail::default());
        let clock = system_clock();
        let invoker =
            GuardedInvoker::new(federation.clone(), authorizer, audit.clone(), ledger, clock);
        let routed = RoutedTools {
            question: String::new(),
            tools: federation.registration().tools.to_vec(),
        };
        Self {
            federation,
            audit,
            invoker,
            routed,
        }
    }

    pub async fn ask(&self, question: &str, tool: &str, wanted: Value) -> InvocationOutcome {
        let request = InvocationRequest::new(
            PersonRef::new("discord", 9001),
            question,
            tool,
            arguments(wanted),
            ActionOrigin::RequesterRequest,
        );
        self.invoker.invoke(&request, &self.routed).await.unwrap()
    }
}

/// What the tool said, or why it was not called.
pub fn text_of(outcome: &InvocationOutcome) -> &str {
    assert!(outcome.invoked(), "{:?}", outcome.notice());
    &outcome.result.as_ref().unwrap().text
}

pub fn assert_matches(text: &str, pattern: &str) {
    assert!(
        regex::Regex::new(pattern).unwrap().is_match(text),
        "{pattern}: {text}"
    );
}
