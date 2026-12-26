//! The three ways this server uses an issuer, against a real Pyloros.
//!
//! `PYLOROS_BIN` names the built service and `TEST_DATABASE_URL` a PostgreSQL server. Without
//! `PYLOROS_BIN` the tests say that they were skipped.
#![allow(clippy::unwrap_used, clippy::print_stderr)]

mod service;

use std::collections::BTreeSet;

use chrono::Utc;
use cyberfriend_adapters::{
    accounts::cyberdyneauth::{CyberdyneAuthProvisioner, ProvisioningClient},
    mcp_client::service_auth::{ServiceCredential, ServiceTokenSource},
    oidc_client::IssuerHttp,
};
use cyberfriend_core::{
    admin::auth::Role,
    ports::accounts::{AccountProvisioner, ProvisioningFailed, ProvisioningRequest},
};
use cyberfriend_server::admin::oidc::{
    config::{DEFAULT_SCOPES, SignInSettings},
    provider::{AuthorizationRequest, OidcProvider, TIMEOUT, TokenRequestError, TokenResponse},
    verify::{Expected, verify_access_token, verify_id_token},
};
use serde_json::json;
use sha2::{Digest, Sha256};

use service::{Account, Pyloros, base64url, claims};

/// What `ADMIN_OIDC_SCOPES` must be with Pyloros.
const SCOPES: &str = "openid email profile offline_access";
const CONSOLE: &str = "https://console.example";
const NONCE: &str = "a nonce only the console knows";

fn http() -> IssuerHttp {
    IssuerHttp::new(reqwest::Client::builder().no_proxy(), TIMEOUT).unwrap()
}

/// The console's client, registered as `docs/compatibility.md` tells an operator to.
async fn console(pyloros: &Pyloros) -> SignInSettings {
    let (client_id, client_secret) = pyloros
        .client(json!({
            "name": "CyberFriend console",
            "grant_types": ["authorization_code", "refresh_token"],
            "allowed_scopes": ["openid", "email", "profile", "offline_access", "roles"],
            "redirect_uris": [format!("{CONSOLE}/auth/callback")],
            "post_logout_redirect_uris": [format!("{CONSOLE}/")],
            "access_token_audience": "cyberfriend",
            "trusted": true,
        }))
        .await;
    SignInSettings {
        issuer: pyloros.base.clone(),
        client_id,
        client_secret,
        session_key: [7; 32],
        public_url: CONSOLE.into(),
        scopes: SCOPES.into(),
    }
}

/// Signs `account` in to the console, including the browser's part: following the console's link
/// while signed in to the issuer.
async fn sign_in(pyloros: &Pyloros, provider: &OidcProvider, account: &Account) -> TokenResponse {
    let verifier = "v".repeat(64);
    let challenge = base64url(&Sha256::digest(&verifier));
    let link = provider
        .authorization_url(AuthorizationRequest {
            state: "opaque state/1",
            nonce: NONCE,
            challenge: &challenge,
            ..AuthorizationRequest::default()
        })
        .await
        .unwrap();
    let returned = pyloros.follow(&link, account).await;
    assert_eq!(returned["state"], "opaque state/1", "{returned:?}");
    let tokens = provider.exchange_code(&returned["code"], &verifier).await;
    tokens.unwrap_or_else(|error| panic!("{error}"))
}

#[tokio::test]
async fn an_operator_signs_in_to_the_console_through_pyloros() {
    let Some(pyloros) = Pyloros::start().await else {
        return;
    };
    let settings = console(&pyloros).await;
    let operator = pyloros.account().await;
    pyloros
        .grant_role(&operator, &settings.client_id, "operator")
        .await;
    let provider = OidcProvider::new(settings.clone(), http());

    let tokens = sign_in(&pyloros, &provider, &operator).await;
    let expected = Expected {
        keys: &provider,
        issuer: provider.issuer().await.unwrap(),
        client_id: &settings.client_id,
        now: Utc::now(),
    };
    let access = verify_access_token(&tokens.access_token, expected)
        .await
        .unwrap();
    assert_eq!(access.sub, operator.id);
    assert_eq!(access.roles, Some(BTreeSet::from([Role::Operator])));
    let nonce_hash = hex::encode(Sha256::digest(NONCE));
    let id_token = tokens.id_token.as_deref().unwrap();
    let identity = verify_id_token(id_token, expected, Some(&nonce_hash)).await;
    assert_eq!(identity.unwrap().sub, operator.id);
    assert!(
        verify_id_token(id_token, expected, Some("another"))
            .await
            .is_err()
    );

    let profile = provider.userinfo(&tokens.access_token).await.unwrap();
    assert_eq!(profile["email"], operator.email.as_str());
    // The console then falls back to its own session lifetime.
    assert_eq!(tokens.refresh_expires_in, None);

    let spent = tokens.refresh_token.unwrap();
    let renewed = provider.refresh(&spent).await;
    let renewed = renewed.unwrap_or_else(|error| panic!("{error}"));
    let access = verify_access_token(&renewed.access_token, expected)
        .await
        .unwrap();
    assert_eq!(access.roles, Some(BTreeSet::from([Role::Operator])));

    let current = renewed.refresh_token.unwrap();
    provider.revoke(&current).await;
    let refused = provider.refresh(&current).await.err();
    assert_eq!(
        refused,
        Some(TokenRequestError::Refused("invalid_grant".into()))
    );
    assert!(provider.end_session_url(Some(id_token)).await.is_some());
}

/// Without a refresh token a console session ends with its first access token.
#[tokio::test]
async fn pyloros_gives_a_refresh_token_only_for_offline_access() {
    let Some(pyloros) = Pyloros::start().await else {
        return;
    };
    let settings = SignInSettings {
        scopes: DEFAULT_SCOPES.into(),
        ..console(&pyloros).await
    };
    let operator = pyloros.account().await;
    let provider = OidcProvider::new(settings, http());
    let tokens = sign_in(&pyloros, &provider, &operator).await;
    assert_eq!(tokens.refresh_token, None);
}

#[tokio::test]
async fn an_account_is_requested_through_pyloros_without_learning_if_it_existed() {
    let Some(pyloros) = Pyloros::start().await else {
        return;
    };
    let (client_id, client_secret) = pyloros
        .client(json!({"name": "CyberFriend bot", "allowed_scopes": ["users:provision"]}))
        .await;
    let client = ProvisioningClient {
        issuer: pyloros.base.clone(),
        client_id,
        client_secret,
    };
    let provisioner = CyberdyneAuthProvisioner::new(client.clone(), http());
    let existing = pyloros.account().await;
    for email in ["somebody-new@example.com", &existing.email] {
        let request = ProvisioningRequest {
            email: email.into(),
            name: Some("Ana".into()),
            locale: Some("pt-BR".into()),
        };
        let answer = provisioner.request_account(&request).await;
        assert!(answer.is_ok(), "{email}: {answer:?}");
    }

    let impostor = ProvisioningClient {
        client_secret: "wrong".into(),
        ..client
    };
    let refused = CyberdyneAuthProvisioner::new(impostor, http())
        .request_account(&ProvisioningRequest {
            email: "somebody-else@example.com".into(),
            name: None,
            locale: None,
        })
        .await;
    assert!(matches!(refused, Err(ProvisioningFailed::Unavailable(_))));
}

#[tokio::test]
async fn a_federated_server_gets_a_service_token_from_pyloros() {
    let Some(pyloros) = Pyloros::start().await else {
        return;
    };
    let (client_id, client_secret) = pyloros
        .client(json!({
            "name": "CyberFriend federation",
            "allowed_scopes": ["openid"],
            "access_token_audience": "mnemosyne",
        }))
        .await;
    let source = ServiceTokenSource::new(ServiceCredential {
        server: "mnemosyne".into(),
        issuer: pyloros.base.clone(),
        client_id: client_id.clone(),
        client_secret,
        audience: Some("mnemosyne".into()),
        scope: Some("openid".into()),
    });
    let token = source.bearer().await.unwrap();
    let claims = claims(&token);
    assert_eq!(claims["iss"], pyloros.base.as_str(), "{claims}");
    assert_eq!(claims["aud"], "mnemosyne", "{claims}");
    // Kept until it is about to expire, and replaced once a server refused it.
    assert_eq!(source.bearer().await.unwrap(), token);
    source.invalidate(&token).await;
    assert_ne!(source.bearer().await.unwrap(), token);
}
