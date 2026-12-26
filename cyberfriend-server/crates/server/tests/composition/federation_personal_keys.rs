//! When a member's own key may be used. How it is sent is tested with the adapters.
use cyberfriend_adapters::mcp_client::config::{FederationConfig, FederationLimits};
use cyberfriend_server::composition::{parse_server, with_personal_keys};

use crate::support::{capture_logs, events, logged};

fn serving(spec: &str) -> FederationConfig {
    let servers = vec![parse_server(spec).unwrap()];
    FederationConfig::new(servers, Vec::new(), FederationLimits::default()).unwrap()
}

#[test]
fn keys_are_turned_on_for_cyberwealth_over_https_only() {
    let keyed = |spec, has_keys| {
        let before = serving(spec);
        let after = with_personal_keys(before.clone(), has_keys);
        assert_eq!(after.servers(), before.servers());
        let servers = after.limits().personal_key_servers.clone();
        servers.into_iter().collect::<Vec<_>>()
    };
    let https = "cyberwealth=https://cw.example/mcp";
    assert_eq!(keyed(https, true), ["cyberwealth"]);
    assert!(keyed("issues=https://i.example", true).is_empty());
    assert!(keyed(https, false).is_empty());

    capture_logs();
    assert!(keyed("cyberwealth=http://cw.example/mcp", true).is_empty());
    let refused = events(&logged(), "composition.federation.personal_keys_refused");
    assert_eq!(refused[0]["level"], "ERROR");
}
