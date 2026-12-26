//! Token verification, one rule at a time, against real RS256 tokens.
//!
//! Each negative case changes one claim of an otherwise valid token, so a pass here means that rule,
//! and not some other one, refused it.
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::TimeDelta;
use cyberfriend_server::admin::{
    auth::Role,
    oidc::{
        config::ACCESS_AUDIENCE,
        crypto::digest,
        provider::OidcProvider,
        verify::{
            AccessClaims, Expected, IdClaims, InvalidToken, VerifyError, verify_access_token,
            verify_id_token,
        },
    },
};
use serde_json::{Value, json};

use crate::{
    oidc::{CLIENT_ID, Clock, FakeOidc, Shape, jwk, rsa_key, unsigned},
    support::{http, provider, settings},
};

const NONCE: &str = "the-nonce";
const PYLOROS_SUB: &str = "3f0f8a4e-6f0b-4b57-9a3e-5d1c2b7a9e10";

struct Rig {
    fake: FakeOidc,
    provider: OidcProvider,
    clock: Clock,
    client_id: &'static str,
}

impl Rig {
    async fn new(shape: Shape) -> Self {
        let clock = Clock::new();
        let fake = FakeOidc::start(shape, clock.clone()).await;
        fake.add(
            "ana-sub",
            "ana@cyberdyne.test",
            Some(&["cyberfriend:admin"]),
        );
        fake.add("cass-sub", "cass@cyberdyne.test", None);
        let foreign = ["other-client:admin", "cyberfriendx:admin"];
        fake.add("dan-sub", "dan@cyberdyne.test", Some(&foreign));
        Self {
            provider: provider(&fake),
            fake,
            clock,
            client_id: CLIENT_ID,
        }
    }

    async fn cyberdyneauth() -> Self {
        Self::new(Shape::CyberdyneAuth).await
    }

    fn expected(&self) -> Expected<'_> {
        Expected {
            keys: &self.provider,
            issuer: &self.fake.url,
            client_id: self.client_id,
            now: self.clock.now(),
        }
    }

    async fn access(&self, token: &str) -> Result<AccessClaims, VerifyError> {
        verify_access_token(token, self.expected()).await
    }

    async fn id(&self, token: &str, nonce: Option<&str>) -> Result<IdClaims, VerifyError> {
        verify_id_token(token, self.expected(), nonce.map(digest).as_deref()).await
    }

    async fn ana(&self) -> Result<AccessClaims, VerifyError> {
        self.access(&self.fake.mint_access("ana-sub", json!({})))
            .await
    }
}

fn rule<T: std::fmt::Debug>(outcome: Result<T, VerifyError>) -> &'static str {
    match outcome {
        Err(VerifyError::Invalid(InvalidToken(rule))) => rule,
        other => panic!("not refused by a rule: {other:?}"),
    }
}

// --- the access token ---

#[tokio::test]
async fn a_valid_access_token_yields_the_subject_and_roles() {
    let rig = Rig::cyberdyneauth().await;
    let claims = rig.ana().await.unwrap();
    assert_eq!(claims.sub, "ana-sub");
    assert_eq!(claims.roles, Some(BTreeSet::from([Role::Admin])));
    let lifetime = claims.expires_at.timestamp() - rig.clock.now().timestamp();
    assert_eq!(lifetime, 900);
}

#[tokio::test]
async fn an_access_token_breaking_one_rule_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let cases = [
        (json!({"aud": "someone-else"}), "aud"),
        (json!({"aud": "cyberfriend-admin"}), "aud"),
        (json!({"iss": "https://evil.test"}), "iss"),
        (json!({"type": "refresh"}), "type"),
        (json!({"type": null}), "type"),
        // Beyond the Python tests:
        (json!({"aud": ["other", "cyberfriend", 1]}), "aud"),
        (json!({"aud": []}), "aud"),
        (json!({"aud": null}), "missing aud"),
        (json!({"iss": null}), "missing iss"),
        (json!({"iss": ["https://evil.test"]}), "iss"),
        (json!({"iss": format!("{}/", rig.fake.url)}), "iss"),
        (json!({"sub": null}), "missing sub"),
        (json!({"sub": 7}), "sub"),
        (json!({"sub": ""}), "sub"),
        (json!({"sub": "a".repeat(256)}), "sub"),
        (json!({"sub": "ana\u{e9}"}), "sub"),
        (json!({"exp": "9999999999"}), "exp"),
        (json!({"exp": true}), "exp"),
        (json!({"exp": 1e300}), "exp"),
        (json!({"nbf": "0"}), "nbf"),
        (json!({"jti": 7}), "signature"),
    ];
    for (change, broken) in cases {
        let token = rig.fake.mint_access("ana-sub", change.clone());
        assert_eq!(rule(rig.access(&token).await), broken, "{change}");
    }
}

#[tokio::test]
async fn an_audience_list_that_names_the_console_is_accepted() {
    let rig = Rig::cyberdyneauth().await;
    let aud = json!({"aud": ["other", "cyberfriend"]});
    assert!(
        rig.access(&rig.fake.mint_access("ana-sub", aud))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_expired_access_token_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("ana-sub", json!({}));
    rig.clock.advance(TimeDelta::seconds(900));
    assert_eq!(rule(rig.access(&token).await), "exp");
}

/// To the microsecond, on both sides: the clock is the caller's and nothing is added to it.
#[tokio::test]
async fn times_are_compared_without_leeway() {
    let rig = Rig::cyberdyneauth().await;
    let now = rig.clock.now().timestamp_micros() as f64 / 1e6;
    let cases = [
        (json!({"exp": now}), Some("exp")),
        (json!({"exp": now + 0.001}), None),
        (json!({"nbf": now}), None),
        (json!({"nbf": now + 0.001}), Some("nbf")),
    ];
    for (change, broken) in cases {
        let token = rig.fake.mint_access("ana-sub", change.clone());
        let outcome = rig.access(&token).await;
        match broken {
            Some(broken) => assert_eq!(rule(outcome), broken, "{change}"),
            None => assert!(outcome.is_ok(), "{change}: {outcome:?}"),
        }
    }
}

#[tokio::test]
async fn a_token_without_exp_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("ana-sub", json!({"exp": null}));
    assert_eq!(rule(rig.access(&token).await), "missing exp");
}

#[tokio::test]
async fn a_token_signed_by_an_unpublished_key_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    rig.ana().await.unwrap(); // caches the key set
    rig.fake.rotate_key(false);
    assert_eq!(rule(rig.ana().await), "kid");
}

/// An attacker's own key under a published key id.
#[tokio::test]
async fn a_signature_of_another_key_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    rig.fake.rotate_key(false);
    let header = json!({"alg": "RS256", "kid": "k1"});
    let forged = rig.fake.sign_with_header(&header, &claims);
    assert_eq!(rule(rig.access(&forged).await), "signature");
}

#[tokio::test]
async fn a_changed_token_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("cass-sub", json!({}));
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let header = json!({"typ": "JWT", "alg": "RS256", "kid": "k1"});
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    let swapped = format!("{}.{signature}", unsigned(&header, &claims));
    assert_eq!(rule(rig.access(&swapped).await), "signature");
    assert_eq!(rule(rig.access(&format!("{signed}.")).await), "signature");
}

#[tokio::test]
async fn what_is_not_a_token_is_malformed() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("ana-sub", json!({}));
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    let with = |header: Value| rig.fake.sign_with_header(&header, &claims);
    let cases = [
        String::new(),
        "a.b".into(),
        "...".into(),
        format!("{token}.x"),
        format!("{token}!"),
        with(json!([])),
        with(json!({"alg": "RS256", "kid": 1})),
        with(json!({"alg": "RS256", "kid": "k1", "crit": ["exp"], "exp": 1})),
        with(json!({"alg": "RS256", "kid": "k1", "b64": false})),
    ];
    for case in cases {
        assert_eq!(rule(rig.access(&case).await), "malformed", "{case}");
    }
    assert_eq!(rig.fake.with(|f| f.jwks_fetches), 0);
}

#[tokio::test]
async fn the_key_set_is_refetched_at_most_once_a_minute() {
    let rig = Rig::cyberdyneauth().await;
    rig.ana().await.unwrap();
    assert_eq!(rig.fake.with(|f| f.jwks_fetches), 1);

    rig.fake.rotate_key(true);
    // Within a minute of the last fetch the key set is not refetched.
    assert_eq!(rule(rig.ana().await), "kid");
    assert_eq!(rig.fake.with(|f| f.jwks_fetches), 1);
}

#[tokio::test]
async fn an_unknown_kid_refetches_the_key_set_once() {
    let mut rig = Rig::cyberdyneauth().await;
    let (start, reads) = (Instant::now(), AtomicUsize::new(0));
    let ticks = [0, 61_000, 61_500, 62_000];
    rig.provider =
        OidcProvider::new(settings(&rig.fake.url), http()).with_clock(Arc::new(move || {
            start + Duration::from_millis(ticks[reads.fetch_add(1, Ordering::SeqCst)])
        }));
    rig.ana().await.unwrap();

    rig.fake.rotate_key(true);
    assert_eq!(rig.ana().await.unwrap().sub, "ana-sub");
    assert_eq!(rig.fake.with(|f| f.jwks_fetches), 2);
}

#[tokio::test]
async fn a_made_up_kid_does_not_hammer_the_issuer() {
    let rig = Rig::cyberdyneauth().await;
    rig.ana().await.unwrap();
    for _ in 0..5 {
        rig.fake.rotate_key(false);
        assert_eq!(rule(rig.ana().await), "kid");
    }
    assert_eq!(rig.fake.with(|f| f.jwks_fetches), 1);
}

#[tokio::test]
async fn only_rs256_is_accepted() {
    let rig = Rig::cyberdyneauth().await;
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    for algorithm in ["HS256", "none", "None", "RS512", "PS256", "rs256", ""] {
        let header = json!({"alg": algorithm, "kid": "k1"});
        // Signed well with the published key, so that only the algorithm's name is wrong.
        let signed = rig.fake.sign_with_header(&header, &claims);
        assert_eq!(rule(rig.access(&signed).await), "alg", "{algorithm}");
        let bare = format!("{}.", unsigned(&header, &claims));
        assert_eq!(rule(rig.access(&bare).await), "alg", "{algorithm} unsigned");
    }
    let nameless = rig.fake.sign_with_header(&json!({"kid": "k1"}), &claims);
    assert_eq!(rule(rig.access(&nameless).await), "alg");
}

#[tokio::test]
async fn an_absent_roles_claim_is_unknown_not_empty() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("cass-sub", json!({}));
    assert_eq!(rig.access(&token).await.unwrap().roles, None);
}

#[tokio::test]
async fn roles_for_another_client_grant_nothing() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("dan-sub", json!({}));
    assert_eq!(
        rig.access(&token).await.unwrap().roles,
        Some(BTreeSet::new())
    );
}

#[tokio::test]
async fn a_roles_claim_that_is_not_a_list_is_unknown() {
    let rig = Rig::cyberdyneauth().await;
    let roles = json!({"roles": "cyberfriend:admin"});
    let token = rig.fake.mint_access("ana-sub", roles);
    assert_eq!(rig.access(&token).await.unwrap().roles, None);
}

// --- the id token ---

#[tokio::test]
async fn a_valid_id_token_carries_the_subject_and_auth_time() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_id("ana-sub", Some(NONCE), json!({}));
    let claims = rig.id(&token, Some(NONCE)).await.unwrap();
    assert_eq!(claims.sub, "ana-sub");
    let auth_time = claims.auth_time.unwrap().timestamp();
    assert_eq!(auth_time, rig.clock.now().timestamp());
}

#[tokio::test]
async fn an_id_token_without_the_nonce_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_id("ana-sub", None, json!({}));
    assert_eq!(rule(rig.id(&token, Some(NONCE)).await), "nonce");
}

#[tokio::test]
async fn an_id_token_with_another_nonce_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_id("ana-sub", Some("another"), json!({}));
    assert_eq!(rule(rig.id(&token, Some(NONCE)).await), "nonce");
}

#[tokio::test]
async fn an_id_token_for_another_client_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig
        .fake
        .mint_id("ana-sub", Some(NONCE), json!({"aud": "other-client"}));
    assert_eq!(rule(rig.id(&token, Some(NONCE)).await), "aud");
}

/// The production client id equals the access audience, so `aud` passes: the token type is what
/// refuses it, at sign-in and on refresh.
#[tokio::test]
async fn an_access_token_is_not_an_id_token() {
    assert_eq!(CLIENT_ID, ACCESS_AUDIENCE);
    for shape in [Shape::CyberdyneAuth, Shape::Pyloros] {
        let rig = Rig::new(shape).await;
        let token = rig.fake.mint_access("ana-sub", json!({"nonce": NONCE}));
        for nonce in [Some(NONCE), None] {
            assert_eq!(
                rule(rig.id(&token, nonce).await),
                "type",
                "{shape:?} {nonce:?}"
            );
        }
    }
}

/// `aud` is the contract's `cyberfriend`; roles are keyed on the client id.
#[tokio::test]
async fn the_access_audience_is_cyberfriend_whatever_the_client_id() {
    let mut rig = Rig::cyberdyneauth().await;
    rig.client_id = "console-client";
    rig.fake.with(|f| f.client_id = "console-client".into());
    let roles = ["console-client:admin"];
    rig.fake.add("eve-sub", "eve@cyberdyne.test", Some(&roles));

    let token = rig.fake.mint_access("eve-sub", json!({}));
    let claims = rig.access(&token).await.unwrap();
    assert_eq!(claims.roles, Some(BTreeSet::from([Role::Admin])));

    let other = rig
        .fake
        .mint_access("eve-sub", json!({"aud": "console-client"}));
    assert_eq!(rule(rig.access(&other).await), "aud");
}

#[tokio::test]
async fn a_token_not_yet_valid_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    let nbf = rig.clock.now().timestamp() + 60;
    let token = rig.fake.mint_access("ana-sub", json!({"nbf": nbf}));
    assert_eq!(rule(rig.access(&token).await), "nbf");
}

#[tokio::test]
async fn a_token_without_a_kid_is_refused_when_several_keys_are_published() {
    let rig = Rig::cyberdyneauth().await;
    rig.fake.rotate_key(true); // two published keys
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    let token = rig.fake.sign_with_header(&json!({"alg": "RS256"}), &claims);
    assert_eq!(rule(rig.access(&token).await), "kid");
}

#[tokio::test]
async fn a_token_without_a_kid_is_accepted_when_one_key_is_published() {
    let rig = Rig::cyberdyneauth().await;
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    let token = rig.fake.sign_with_header(&json!({"alg": "RS256"}), &claims);
    assert_eq!(rig.access(&token).await.unwrap().sub, "ana-sub");
}

#[tokio::test]
async fn a_subject_with_whitespace_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    for sub in ["bad sub", "bad\n", "\tbad"] {
        let token = rig.fake.mint_access(sub, json!({}));
        assert_eq!(rule(rig.access(&token).await), "sub", "{sub:?}");
    }
}

#[tokio::test]
async fn discovery_naming_another_issuer_is_refused() {
    let rig = Rig::cyberdyneauth().await;
    rig.fake
        .with(|f| f.issuer = "https://auth.test/other".into());
    let refusal = rig.provider.discovery().await.unwrap_err();
    assert_eq!(refusal.to_string(), "discovery names a different issuer");
}

/// Not a refusal of the token: nobody could judge it.
#[tokio::test]
async fn without_the_issuers_keys_a_token_is_neither_valid_nor_invalid() {
    let rig = Rig::cyberdyneauth().await;
    let token = rig.fake.mint_access("ana-sub", json!({}));
    rig.fake
        .with(|f| f.redirect_to = Some("https://evil.test/".into()));
    let outcome = rig.access(&token).await;
    assert!(
        matches!(outcome, Err(VerifyError::Unavailable(_))),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn only_rs256_signing_keys_of_the_set_are_used() {
    let rig = Rig::cyberdyneauth().await;
    let with = |kid: &str, field: &str, value: Value| {
        let mut key = jwk(&rsa_key(1), kid);
        key[field] = value;
        key
    };
    let extra = vec![
        with("encryption", "use", json!("enc")),
        with("other-alg", "alg", json!("RS512")),
        with("other-type", "kty", json!("EC")),
        with("broken", "n", json!("!!")),
        with("tiny", "e", json!("AQ")),
        json!("not an object"),
    ];
    rig.fake.with(|f| f.extra_keys = extra);
    rig.ana().await.unwrap();
    rig.fake.rotate_key(false); // signs with the key all of those hold
    let claims = rig.fake.access_claims("ana-sub", json!({}));
    for kid in ["encryption", "other-alg", "other-type", "broken", "tiny"] {
        let header = json!({"alg": "RS256", "kid": kid});
        let token = rig.fake.sign_with_header(&header, &claims);
        assert_eq!(rule(rig.access(&token).await), "kid", "{kid}");
    }
}

// --- Pyloros ---

#[tokio::test]
async fn tokens_shaped_like_pyloros_are_verified_the_same() {
    let rig = Rig::new(Shape::Pyloros).await;
    let roles = ["cyberfriend:operator", "library:admin"];
    rig.fake
        .add(PYLOROS_SUB, "eva@cyberdyne.test", Some(&roles));

    let access = rig.fake.mint_access(PYLOROS_SUB, json!({}));
    let claims = rig.access(&access).await.unwrap();
    assert_eq!(claims.sub, PYLOROS_SUB);
    assert_eq!(claims.roles, Some(BTreeSet::from([Role::Operator])));

    let id = rig.fake.mint_id(PYLOROS_SUB, Some(NONCE), json!({}));
    assert_eq!(rig.id(&id, Some(NONCE)).await.unwrap().sub, PYLOROS_SUB);

    // A service token is signed by the same key and names no user.
    let service = json!({"type": "service", "sub": "client:cyberfriend"});
    let service = rig.fake.mint_access(PYLOROS_SUB, service);
    assert_eq!(rule(rig.access(&service).await), "type");
}

/// Pyloros puts `aud` into an access token only if its client has a default audience.
#[tokio::test]
async fn a_pyloros_access_token_without_an_audience_is_refused() {
    let rig = Rig::new(Shape::Pyloros).await;
    let token = rig.fake.mint_access("ana-sub", json!({"aud": null}));
    assert_eq!(rule(rig.access(&token).await), "missing aud");
}
