//! Local tools behind the federation layer, wired as production wires them. Holds no tests.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::{
    mcp_client::{
        client::{Federation, connect},
        config::{FederationConfig, FederationLimits, ServerConfig},
        invoker::{GuardedInvoker, InvocationOutcome},
        routing::RoutedTools,
        session::{SessionFactory, ToolSession},
    },
    web::local::LocalTools,
};
use cyberfriend_core::{
    app::{
        audit::InMemoryAuditTrail,
        authorization::{
            ActionOrigin, Arguments, Authorizer, ConfirmationLedger, CredentialBroker,
            InvocationRequest,
        },
        clock::system_clock,
    },
    domain::identity::PersonRef,
};

pub fn alice() -> PersonRef {
    PersonRef::new("discord", 1001)
}

pub fn no_servers() -> FederationConfig {
    FederationConfig::new(vec![], vec![], FederationLimits::default()).unwrap()
}

/// There is no remote server here.
pub struct NoRemote;

#[async_trait]
impl SessionFactory for NoRemote {
    async fn open(&self, server: &ServerConfig) -> anyhow::Result<Arc<dyn ToolSession>> {
        anyhow::bail!("{} is not a local tool", server.name)
    }
}

pub struct Governed {
    pub federation: Arc<Federation>,
    pub invoker: GuardedInvoker,
    pub audit: Arc<InMemoryAuditTrail>,
}

impl Governed {
    pub async fn over(tools: &[LocalTools]) -> Self {
        let mut config = no_servers();
        let mut factory: Arc<dyn SessionFactory> = Arc::new(NoRemote);
        for tools in tools {
            config = tools.merge_into(&config).unwrap();
            factory = tools.factory(factory);
        }
        let federation = Arc::new(connect(config, &*factory, None).await.unwrap());
        let confirmations = Arc::new(ConfirmationLedger::default());
        let audit = Arc::new(InMemoryAuditTrail::default());
        let authorizer = Authorizer::new(
            federation.registration().permits(),
            confirmations.clone(),
            Arc::new(CredentialBroker::default()),
        );
        let invoker = GuardedInvoker::new(
            federation.clone(),
            Arc::new(authorizer),
            audit.clone(),
            confirmations,
            system_clock(),
        );
        Self {
            federation,
            invoker,
            audit,
        }
    }

    /// The call, offered every registered tool.
    pub async fn invoke(&self, request: InvocationRequest) -> InvocationOutcome {
        let routed = RoutedTools {
            question: request.question.clone(),
            tools: self.federation.registration().tools.clone(),
        };
        self.invoker.invoke(&request, &routed).await.unwrap()
    }
}

/// A call Alice asked for.
pub fn asked(question: &str, tool: &str, arguments: Arguments) -> InvocationRequest {
    let origin = ActionOrigin::RequesterRequest;
    InvocationRequest::new(alice(), question, tool, arguments, origin)
}

/// The same call, proposed while reading a retrieved message.
pub fn proposed_by_content(request: InvocationRequest) -> InvocationRequest {
    InvocationRequest {
        origin: ActionOrigin::RetrievedContent,
        ..request
    }
}
