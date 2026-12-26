//! When a member's own key may be used. How it is sent is tested with the adapters.
use cyberfriend_adapters::mcp_client::{
    config::{FederationConfig, FederationLimits},
    service_auth::origin,
};
use cyberfriend_server::composition::{cyberwealth_address, parse_server, with_personal_keys};

use crate::support::{capture_logs, events, logged, settings};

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

/// The Python release seals with the same text, so either can open what the other saved.
#[test]
fn an_origin_is_the_server_an_address_reaches() {
    for (url, expected) in [
        ("https://cw.example/mcp", "https://cw.example:443"),
        ("https://CW.example:443/other?x=1", "https://cw.example:443"),
        ("https://cw.example:8443/mcp", "https://cw.example:8443"),
        ("http://cw.example/mcp", "http://cw.example:80"),
        (
            "https://cw.example@elsewhere.example/mcp",
            "https://elsewhere.example:443",
        ),
    ] {
        assert_eq!(origin(url).as_deref(), Some(expected), "{url}");
    }
    assert_eq!(origin("cyberwealth"), None);
}

#[test]
fn keys_are_bound_to_the_configured_cyberwealth_server() {
    let address = Some("https://cw.example:443");
    for (servers, expected) in [
        ("cyberwealth=https://cw.example/mcp", address),
        (
            "issues=https://i.example,cyberwealth=https://cw.example/mcp",
            address,
        ),
        ("issues=https://i.example", None),
        ("", None),
        ("cyberwealth", None),
    ] {
        let settings = settings(&[("FEDERATION_SERVERS", servers)]);
        assert_eq!(
            cyberwealth_address(&settings).as_deref(),
            expected,
            "{servers}"
        );
    }
}
