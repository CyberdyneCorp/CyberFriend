//! The client that requests accounts exists where it is configured, and goes out over the edges.
use std::time::Duration;

use cyberfriend_adapters::{accounts::cyberdyneauth, oidc_client::IssuerHttp};
use cyberfriend_core::ports::accounts::ProvisioningRequest;
use cyberfriend_server::composition::build_account_provisioner;
use tokio::{io::AsyncReadExt, net::TcpListener};

use crate::support::settings;

const CONFIGURED: [(&str, &str); 3] = [
    ("ACCOUNT_PROVISIONING_ISSUER", "https://auth.example.com/"),
    ("ACCOUNT_PROVISIONING_CLIENT_ID", "cf-provision"),
    ("ACCOUNT_PROVISIONING_CLIENT_SECRET", "s3cret"),
];

fn issuer() -> IssuerHttp {
    IssuerHttp::new(reqwest::Client::builder(), cyberdyneauth::TIMEOUT).unwrap()
}

#[test]
fn without_the_client_there_is_no_adapter() {
    assert!(build_account_provisioner(&settings(&[]), &issuer()).is_none());
}

/// Compose passes `${VAR:-}`: an empty client is off, not half configured.
#[test]
fn empty_values_read_as_unset() {
    let empty = CONFIGURED.map(|(name, _)| (name, ""));
    assert!(build_account_provisioner(&settings(&empty), &issuer()).is_none());
}

/// The client of the edges is the only one that knows this address. What is sent over it is tested
/// with the adapter.
#[tokio::test]
async fn the_configured_client_goes_through_the_edges_transport() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let builder = reqwest::Client::builder()
        .no_proxy()
        .resolve("auth.example.com", address);
    let issuer = IssuerHttp::new(builder, Duration::from_secs(5)).unwrap();
    let settings = settings(&CONFIGURED);
    let provisioner = build_account_provisioner(&settings, &issuer).unwrap();

    let request = ProvisioningRequest {
        email: "leo@example.com".into(),
        name: None,
        locale: None,
    };
    let greeting = async {
        let (mut connection, _) = server.accept().await.unwrap();
        let mut hello = vec![0; 2048];
        let length = connection.read(&mut hello).await.unwrap();
        String::from_utf8_lossy(&hello[..length]).into_owned()
    };
    let (asked, hello) = tokio::join!(provisioner.request_account(&request), greeting);
    // The server hangs up in the middle of the handshake.
    assert!(asked.is_err());
    assert!(hello.contains("auth.example.com"), "{hello:?}");
}
