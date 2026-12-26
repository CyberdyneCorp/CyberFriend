//! One person's own key as the bearer, on a connection opened for their call alone.
//!
//! The shared connection to a server carries the deployment's service identity and serves every
//! asker. A personal (`my_*`) call must carry the asker's own key, which must not ride a connection
//! other people's calls use. So each keyed call opens a client of its own, makes the one call and
//! closes it. The key never reaches a default header, a shared client, the token endpoint or a log.
//!
//! A `401` is remembered, because the SDK turns it into a generic error: [`PersonalKeyRejected`] tells
//! "your key was refused" from "the server is down".
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use cyberfriend_core::app::authorization::Arguments;

use super::{
    config::ServerConfig,
    http::{self, Credential},
    session::{DiscoveredTool, McpToolSession, ToolResult, ToolSession},
};

/// The server answered 401 to the person's own key. Holds the server's name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PersonalKeyRejected(pub String);

/// Opens a server for one call with a person's key as the bearer.
#[async_trait]
pub trait KeyedSessionFactory: Send + Sync {
    async fn open(&self, server: &ServerConfig, key: &str) -> anyhow::Result<Arc<dyn ToolSession>>;
}

/// The person's key on every request of one connection. A 401 is noted, not retried.
struct PersonalBearer {
    key: String,
    rejected: AtomicBool,
}

#[async_trait]
impl Credential for PersonalBearer {
    async fn bearer(&self) -> anyhow::Result<String> {
        Ok(self.key.clone())
    }

    async fn rejected(&self, _bearer: &str) -> bool {
        self.rejected.store(true, Ordering::SeqCst);
        false
    }
}

impl PersonalBearer {
    /// The error of a failed step, or that the key was refused if it was. The SDK's own error is
    /// dropped then: a rejected key is fully described by its server's name.
    fn explain(&self, server: &str, error: anyhow::Error) -> anyhow::Error {
        if self.rejected.load(Ordering::SeqCst) {
            PersonalKeyRejected(server.to_owned()).into()
        } else {
            error
        }
    }
}

/// [`KeyedSessionFactory`] over streamable HTTP.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyedSessions;

#[async_trait]
impl KeyedSessionFactory for KeyedSessions {
    async fn open(&self, server: &ServerConfig, key: &str) -> anyhow::Result<Arc<dyn ToolSession>> {
        let bearer = Arc::new(PersonalBearer {
            key: key.to_owned(),
            rejected: AtomicBool::new(false),
        });
        let session = http::connect(server, Some(bearer.clone()))
            .await
            .map_err(|error| bearer.explain(&server.name, error))?;
        Ok(Arc::new(KeyedSession {
            session,
            bearer,
            server: server.name.clone(),
        }))
    }
}

struct KeyedSession {
    session: McpToolSession,
    bearer: Arc<PersonalBearer>,
    server: String,
}

#[async_trait]
impl ToolSession for KeyedSession {
    async fn list_tools(&self) -> anyhow::Result<Vec<DiscoveredTool>> {
        let listed = self.session.list_tools().await;
        listed.map_err(|error| self.bearer.explain(&self.server, error))
    }

    async fn call_tool(&self, name: &str, arguments: &Arguments) -> anyhow::Result<ToolResult> {
        let called = self.session.call_tool(name, arguments).await;
        called.map_err(|error| self.bearer.explain(&self.server, error))
    }

    async fn close(&self) {
        self.session.close().await;
    }
}
