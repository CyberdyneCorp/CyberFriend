//! The settings of the provisioning client. The adapter's own tests are in the adapters crate.
use cyberfriend_server::config::{ConfigError, Settings};

use crate::support::variables;

const CONFIGURED: [(&str, &str); 3] = [
    ("ACCOUNT_PROVISIONING_ISSUER", "https://auth.example.com/"),
    ("ACCOUNT_PROVISIONING_CLIENT_ID", "cf-provision"),
    ("ACCOUNT_PROVISIONING_CLIENT_SECRET", "s3cret"),
];

fn load(extra: &[(&str, &str)]) -> Result<Settings, ConfigError> {
    let base = [
        ("DISCORD_TOKEN", "t"),
        ("DISCORD_GUILD_ID", "1"),
        ("DATABASE_URL", "postgresql+asyncpg://x/y"),
        ("LLM_API_KEY", "k"),
    ];
    Settings::from_variables(variables(&[&base, extra].concat()))
}

#[test]
fn a_partial_or_insecure_client_refuses_to_start() {
    let [issuer, id, secret] = CONFIGURED;
    let cases: [&[(&str, &str)]; 6] = [
        &[id],
        &[secret],
        &[id, (secret.0, "")],
        &[(issuer.0, ""), id, secret],
        &[(issuer.0, "http://auth.example.com"), id, secret],
        &[(issuer.0, "https://auth.example.com/?x=1"), id, secret],
    ];
    for case in cases {
        let refusal = load(case).expect_err("refused").to_string();
        assert!(refusal.contains("account_provisioning_"), "{refusal}");
        assert!(!refusal.contains("s3cret"), "{refusal}");
    }
}

#[test]
fn a_whole_client_is_read_and_its_secret_not_shown() {
    let settings = load(&CONFIGURED).unwrap();
    let issuer = settings.account_provisioning_issuer.as_deref();
    assert_eq!(issuer, Some("https://auth.example.com"));
    assert!(!format!("{settings:?}").contains("s3cret"));
}

/// Compose passes `${VAR:-}`: an empty client is off, not half configured. That no adapter is built
/// from it is for the composition's tests.
#[test]
fn an_empty_client_starts_with_none() {
    let settings = load(&CONFIGURED.map(|(name, _)| (name, ""))).unwrap();
    assert!(settings.account_provisioning_issuer.is_none());
    assert!(settings.account_provisioning_client_id.is_none());
    assert!(settings.account_provisioning_client_secret.is_none());
}
