//! The issuer's endpoints, for both issuers the console signs in with.
use std::{collections::HashMap, time::Duration};

use cyberfriend_adapters::oidc_client::IssuerHttp;
use cyberfriend_server::admin::oidc::{
    crypto::{digest, pkce_challenge, random_value},
    provider::{AuthorizationRequest, OidcProvider, ProviderUnavailable, TokenRequestError},
    verify::{Expected, VerifyError, verify_access_token, verify_id_token},
};
use serde_json::json;
use url::Url;

use crate::{
    oidc::{Clock, FakeOidc, Shape},
    support::{Logged, http, provider, settings},
};

const SHAPES: [Shape; 2] = [Shape::CyberdyneAuth, Shape::Pyloros];

async fn issuer(shape: Shape) -> (FakeOidc, Clock) {
    let clock = Clock::new();
    let fake = FakeOidc::start(shape, clock.clone()).await;
    fake.add(
        "ana-sub",
        "ana@cyberdyne.test",
        Some(&["cyberfriend:admin"]),
    );
    (fake, clock)
}

fn query(url: &str) -> HashMap<String, String> {
    let url = Url::parse(url).unwrap();
    url.query_pairs().into_owned().collect()
}

/// The same code signs a person in, refreshes and revokes at either issuer: only the URL differs.
#[tokio::test]
async fn a_whole_sign_in_works_at_either_issuer() {
    for shape in SHAPES {
        let (fake, clock) = issuer(shape).await;
        let provider = provider(&fake);
        let (state, nonce, verifier) = (random_value(), random_value(), random_value());
        let request = AuthorizationRequest {
            state: &state,
            nonce: &nonce,
            challenge: &pkce_challenge(&verifier),
            ..Default::default()
        };
        let url = provider.authorization_url(request).await.unwrap();
        let (code, returned) = fake.authorize(&url, "ana-sub");
        assert_eq!(returned, state);

        let tokens = provider.exchange_code(&code, &verifier).await.unwrap();
        let expected = Expected {
            keys: &provider,
            issuer: provider.issuer().await.unwrap(),
            client_id: "cyberfriend",
            now: clock.now(),
        };
        let access = verify_access_token(&tokens.access_token, expected)
            .await
            .unwrap();
        assert_eq!(access.sub, "ana-sub", "{shape:?}");
        let id_token = tokens.id_token.unwrap();
        let nonce_hash = digest(&nonce);
        let id = verify_id_token(&id_token, expected, Some(&nonce_hash))
            .await
            .unwrap();
        assert_eq!(id.sub, "ana-sub", "{shape:?}");
        let info = provider.userinfo(&tokens.access_token).await.unwrap();
        assert_eq!(info["email"], "ana@cyberdyne.test", "{shape:?}");

        // Pyloros does not say how long a refresh token lives.
        let lifetime = (shape == Shape::CyberdyneAuth).then_some(30 * 86400);
        assert_eq!(tokens.refresh_expires_in, lifetime, "{shape:?}");

        let first = tokens.refresh_token.unwrap();
        let refreshed = provider.refresh(&first).await.unwrap();
        // Pyloros sends an id token on refresh, without a nonce.
        assert_eq!(refreshed.id_token.is_some(), shape == Shape::Pyloros);
        if let Some(id_token) = refreshed.id_token {
            let outcome = verify_id_token(&id_token, expected, Some(&nonce_hash)).await;
            assert!(matches!(outcome, Err(VerifyError::Invalid(rule)) if rule.0 == "nonce"));
            verify_id_token(&id_token, expected, None).await.unwrap();
        }

        let second = refreshed.refresh_token.unwrap();
        provider.revoke(&second).await;
        assert_eq!(
            fake.with(|f| f.revoked.clone()),
            std::slice::from_ref(&second),
            "{shape:?}"
        );
        let refused = provider.refresh(&second).await;
        assert!(
            matches!(refused, Err(TokenRequestError::Refused(error)) if error == "invalid_grant")
        );
        assert_eq!(fake.with(|f| f.discoveries), 1, "{shape:?}");
    }
}

#[tokio::test]
async fn the_authorization_url_carries_pkce_and_what_was_asked() {
    let (fake, _) = issuer(Shape::Pyloros).await;
    let request = AuthorizationRequest {
        state: "a b",
        nonce: "n&n",
        challenge: "ch",
        max_age: Some(300),
        prompt: Some("login"),
    };
    let url = provider(&fake).authorization_url(request).await.unwrap();

    let endpoint = format!("{}/api/v1/auth/oauth2/authorize?", fake.url);
    assert_eq!(
        url.strip_prefix(&endpoint).unwrap(),
        "response_type=code&client_id=cyberfriend\
         &redirect_uri=https%3A%2F%2Fadmin.test%2Fauth%2Fcallback\
         &scope=openid+email+profile&state=a+b&nonce=n%26n\
         &code_challenge=ch&code_challenge_method=S256&max_age=300&prompt=login"
    );
}

#[tokio::test]
async fn the_end_session_url_names_the_client_and_the_way_back() {
    let (fake, _) = issuer(Shape::CyberdyneAuth).await;
    let provider = provider(&fake);
    let url = provider.end_session_url(Some("eyJ.hint")).await.unwrap();
    assert!(url.starts_with(&format!("{}/logout?", fake.url)));
    let asked = query(&url);
    assert_eq!(asked["client_id"], "cyberfriend");
    assert_eq!(asked["post_logout_redirect_uri"], "https://admin.test/");
    assert_eq!(asked["id_token_hint"], "eyJ.hint");
    let without = provider.end_session_url(None).await.unwrap();
    assert!(!query(&without).contains_key("id_token_hint"));
}

#[tokio::test]
async fn the_secret_goes_into_the_form_when_the_issuer_offers_only_that() {
    let (fake, _) = issuer(Shape::CyberdyneAuth).await;
    fake.with(|f| f.auth_methods = Some(vec!["client_secret_post".into()]));
    let refused = provider(&fake).refresh("unknown").await;
    // The fake answers `invalid_client` unless the client authenticated.
    assert!(matches!(refused, Err(TokenRequestError::Refused(e)) if e == "invalid_grant"));
}

#[tokio::test]
async fn a_wrong_client_secret_is_a_refusal() {
    let (fake, _) = issuer(Shape::Pyloros).await;
    fake.with(|f| f.client_secret = "rotated".into());
    let refused = provider(&fake).refresh("any").await;
    assert!(matches!(refused, Err(TokenRequestError::Refused(e)) if e == "invalid_client"));
}

#[tokio::test]
async fn a_token_response_that_is_not_bearer_is_unusable() {
    let (fake, _) = issuer(Shape::CyberdyneAuth).await;
    fake.with(|f| f.token_type = "mac".into());
    let provider = provider(&fake);
    let request = AuthorizationRequest {
        state: "s",
        nonce: "n",
        challenge: &pkce_challenge("v"),
        ..Default::default()
    };
    let url = provider.authorization_url(request).await.unwrap();
    let (code, _) = fake.authorize(&url, "ana-sub");
    let refused = provider.exchange_code(&code, "v").await;
    assert!(matches!(refused, Err(TokenRequestError::Unavailable(_))));
}

/// The client secret and the tokens go to the endpoints discovery named and nowhere else.
#[tokio::test]
async fn a_redirect_is_never_followed() {
    let (fake, clock) = issuer(Shape::CyberdyneAuth).await;
    let elsewhere = FakeOidc::start(Shape::CyberdyneAuth, clock).await;
    let provider = provider(&fake);
    provider.discovery().await.unwrap();
    fake.with(|f| f.redirect_to = Some(format!("{}/token", elsewhere.url)));

    assert!(provider.refresh("r").await.is_err());
    provider.revoke("r").await;
    assert!(provider.userinfo("t").await.is_err());
    elsewhere.with(|f| {
        assert_eq!((f.grants.len(), f.revoked.len(), f.discoveries), (0, 0, 0));
    });
}

#[tokio::test]
async fn an_issuer_that_does_not_answer_is_unavailable_and_nothing_secret_is_logged() {
    let (logged, _guard) = Logged::start(tracing::Level::DEBUG);
    let quick = Duration::from_millis(500);
    let http = IssuerHttp::new(reqwest::Client::builder(), quick).unwrap();
    // Port 9 of the local host: nothing listens there.
    let provider = OidcProvider::new(settings("http://127.0.0.1:9"), http);
    let refusal: ProviderUnavailable = provider.discovery().await.unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "/.well-known/openid-configuration unreachable"
    );
    provider.revoke("the-refresh-token").await;
    assert_eq!(provider.end_session_url(None).await, None);

    let text = logged.text();
    assert!(text.contains("admin.oidc.revoke_failed"), "{text}");
    for secret in ["the-refresh-token", "fake-client-secret"] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn requests_that_wait_for_the_same_keys_cause_one_fetch() {
    let (fake, clock) = issuer(Shape::Pyloros).await;
    let provider = OidcProvider::new(settings(&fake.url), http());
    let token = fake.mint_access("ana-sub", json!({}));
    let expected = Expected {
        keys: &provider,
        issuer: &fake.url,
        client_id: "cyberfriend",
        now: clock.now(),
    };
    let one = || verify_access_token(&token, expected);
    let (a, b, c) = tokio::join!(one(), one(), one());
    assert!(a.is_ok() && b.is_ok() && c.is_ok());
    assert_eq!(fake.with(|f| (f.discoveries, f.jwks_fetches)), (1, 1));
}
