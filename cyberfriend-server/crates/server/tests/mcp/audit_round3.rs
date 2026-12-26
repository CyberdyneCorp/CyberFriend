//! Whether permissions are current. The other tests of the Python file are about quoting.
use cyberfriend_adapters::discord::gateway::GatewayLiveness;

use crate::support::{capture_logs, logged};

/// Before the first connection there is nothing to go by.
#[test]
fn permissions_start_stale() {
    assert!(!GatewayLiveness::default().live());
}

#[test]
fn connecting_makes_permissions_authoritative() {
    let liveness = GatewayLiveness::default();
    liveness.mark_live();
    assert!(liveness.live());
}

/// A server as last seen outlives its connection, so reading it does not fail closed.
#[test]
fn a_dead_gateway_marks_permissions_stale() {
    capture_logs();
    let liveness = GatewayLiveness::default();
    liveness.mark_live();
    liveness.mark_dead("gateway returned");
    assert!(!liveness.live());

    // Said once, not at every attempt to reconnect.
    liveness.mark_dead("gateway returned");
    assert_eq!(logged().matches("mcp.permissions_stale").count(), 1);
}
