//! What the process does around the application.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use cyberfriend_adapters::discord::gateway::GatewayLiveness;
use cyberfriend_server::entrypoints::mcp::{Gateway, allowed_hosts, keep_connected};
use tokio::time::Instant;

use crate::support::{capture_logs, logged};

#[test]
fn hosts_are_listed_with_commas_or_spaces() {
    assert_eq!(
        allowed_hosts(" a.example, b:*\n c,,"),
        ["a.example", "b:*", "c"]
    );
    assert!(allowed_hosts(" , ").is_empty());
}

/// Connects, and loses the connection at once.
struct Flaky {
    liveness: Arc<GatewayLiveness>,
    tried_at: Mutex<Vec<Duration>>,
    started: Instant,
}

#[async_trait]
impl Gateway for Flaky {
    async fn run(&self) -> anyhow::Result<()> {
        self.tried_at.lock().unwrap().push(self.started.elapsed());
        self.liveness.mark_live();
        anyhow::bail!("the connection broke")
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_gateway_is_retried_ever_later_and_leaves_permissions_stale() {
    capture_logs();
    let liveness = Arc::new(GatewayLiveness::default());
    let gateway = Flaky {
        liveness: liveness.clone(),
        tried_at: Mutex::default(),
        started: Instant::now(),
    };
    let kept = keep_connected(&gateway, &liveness);
    let ended = tokio::time::timeout(Duration::from_secs(1300), kept).await;
    assert!(ended.is_err(), "it never gives up");

    assert!(!liveness.live());
    let tried_at = gateway.tried_at.lock().unwrap().clone();
    let waited = tried_at
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_secs());
    let waited: Vec<_> = waited.collect();
    assert_eq!(waited, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
    let logged = logged();
    assert!(logged.contains("mcp.permissions_stale"), "{logged}");
    assert!(logged.contains("mcp.gateway_failed"), "{logged}");
}
