//! Whether `/account` is there is decided by the settings, which are refused when half given.
use std::sync::Arc;

use cyberfriend_core::{
    app::clock::fixed_clock, ports::accounts::AccountProvisioner,
    testing::account_provisioner::RecordingProvisioner,
};
use cyberfriend_server::composition::build_accounts;

use crate::support::{load, no_database, now, settings};

const URL: &str = "https://admin.example.com";
const KEY: &str = "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk";

fn is_built(changes: &[(&str, &str)], with_provisioner: bool) -> bool {
    let provisioner = || Arc::new(RecordingProvisioner::default()) as Arc<dyn AccountProvisioner>;
    let provisioner = with_provisioner.then(provisioner);
    let clock = fixed_clock(now());
    build_accounts(&settings(changes), &no_database(), provisioner, clock).is_some()
}

#[tokio::test]
async fn provisioning_is_off_by_default() {
    assert!(!settings(&[]).account_provisioning_enabled);
    assert!(!is_built(&[], true));
}

#[tokio::test]
async fn enabled_without_a_provisioner_stays_hidden() {
    let enabled = [
        ("ACCOUNT_PROVISIONING_ENABLED", "true"),
        ("PROVISIONING_EMAIL_KEY", KEY),
        ("ADMIN_PUBLIC_URL", URL),
    ];
    assert!(!is_built(&enabled, false));
    assert!(is_built(&enabled, true));
}

#[test]
fn enabling_needs_a_long_key_and_the_public_url() {
    let short = &KEY[1..];
    let incomplete: [&[(&str, &str)]; 4] = [
        &[],
        &[("PROVISIONING_EMAIL_KEY", KEY)],
        &[("ADMIN_PUBLIC_URL", URL)],
        &[("PROVISIONING_EMAIL_KEY", short), ("ADMIN_PUBLIC_URL", URL)],
    ];
    for given in incomplete {
        let changes = [&[("ACCOUNT_PROVISIONING_ENABLED", "true")], given].concat();
        assert!(load(&changes).is_err(), "{given:?}");
    }
}

/// The code in a link is a secret, appended as `{url}/link?code=...`.
#[test]
fn the_public_url_is_https_without_query_or_fragment() {
    for url in [
        "http://admin.example.com",
        "https://admin.example.com/?a=b",
        "https://admin.example.com/#top",
        "https://",
        "admin.example.com",
    ] {
        assert!(load(&[("ADMIN_PUBLIC_URL", url)]).is_err(), "{url}");
    }
}

#[test]
fn the_public_url_loses_its_trailing_slash() {
    let settings = settings(&[("ADMIN_PUBLIC_URL", "https://admin.example.com/")]);
    assert_eq!(settings.admin_public_url.as_deref(), Some(URL));
}
