//! Sign-in through the real console, over a fake issuer: every test drives the same routes, guards
//! and route table production runs. What depends on the issuer's shape runs once for each shape.
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock},
};

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::admin::{
    audit::ChangeKind,
    auth::{InMemoryOperatorTokens, OperatorTokens},
    oidc::store::{InMemorySessionStore, RefreshedTokens, SessionRecord, SessionStore},
};
use cyberfriend_server::admin::{
    access::Access,
    auth::{AdminGuard, Principal, Role, SESSION_COOKIE, SessionAuthenticator, UNAUTHENTICATED},
    http::{Request, json as answer},
    oidc::{
        crypto::{TokenCipher, digest},
        service::{Beginning, LOGIN_LIFETIME, SignIn, SignInResult},
    },
    routing::{Route, Routes},
    server::Guarded,
    user::auth::UserGuard,
};
use serde_json::{Value, json};

use crate::{
    browser::{Answer, Browser, CSRF, with_query},
    console::{TestConsole, operator},
    oidc::{Shape, State},
    signing::{LOGIN, OTHER_ORIGIN, PUBLIC_URL, Rig, SAME_ORIGIN, session_key, start},
};

const SHAPES: [Shape; 2] = [Shape::CyberdyneAuth, Shape::Pyloros];
const LOGIN_COOKIE: &str = "__Host-cf_login";
const STATUS: &str = "/api/status";
const OPT_OUTS: &str = "/api/optouts";

fn opt_out() -> Value {
    json!({"platform": "discord", "platform_user_id": 42})
}

fn cross_site() -> (u16, Value) {
    (403, json!({"error": "cross-site request refused"}))
}

struct Signing {
    rig: Rig,
    console: TestConsole,
}

impl Signing {
    async fn new() -> Self {
        Self::shaped(Shape::CyberdyneAuth).await
    }

    async fn shaped(shape: Shape) -> Self {
        let rig = Rig::shaped(shape).await;
        let console = rig.console().await;
        Self { rig, console }
    }

    async fn signed_in(sub: &str) -> Self {
        let signing = Self::new().await;
        assert_eq!(signing.sign_in(sub).await, 302);
        signing
    }

    /// Signed in with an access token already inside the refresh window.
    async fn near_expiry(shape: Shape, sub: &str) -> Self {
        let signing = Self::shaped(shape).await;
        signing.rig.fake.with(|fake| fake.access_ttl = 30);
        assert_eq!(signing.sign_in(sub).await, 302);
        signing.rig.fake.with(|fake| fake.access_ttl = 900);
        signing
    }

    fn browser(&self) -> &Browser {
        &self.console.client
    }

    /// Another browser on the same console: its own cookies.
    fn another(&self) -> Browser {
        Browser::new(self.browser().app.clone())
    }

    async fn sign_in(&self, sub: &str) -> u16 {
        self.rig.sign_in(self.browser(), sub).await
    }

    /// Begins in the console's browser. Returns the callback that would finish it.
    async fn callback_for(&self, sub: &str) -> String {
        let url = start(self.browser(), LOGIN).await;
        self.rig.callback(&url, sub)
    }

    fn session_id(&self) -> String {
        self.browser().cookie(SESSION_COOKIE.name).unwrap()
    }

    async fn status(&self) -> u16 {
        self.browser().get(STATUS).send().await.status.as_u16()
    }

    /// The status of a read by a browser that sends exactly this cookie header.
    async fn status_with(&self, cookies: &str) -> u16 {
        let fresh = self.another();
        let answer = fresh.get(STATUS).header(("Cookie", cookies)).send().await;
        answer.status.as_u16()
    }

    fn write(&self) -> crate::browser::Call<'_> {
        self.browser().post(OPT_OUTS).json(&opt_out())
    }

    fn nothing_purged(&self) -> bool {
        self.console.optouts.purged.lock().is_empty()
    }

    async fn is_revoked(&self) -> bool {
        self.rig.session().await.revoked_at.is_some()
    }

    fn change_user(&self, sub: &str, roles: Option<&[&str]>) {
        let email = self.rig.fake.with(|fake| fake.users[sub].email.clone());
        self.rig.fake.add(sub, &email, roles);
    }

    fn grants(&self) -> Vec<String> {
        self.rig.fake.with(|fake| fake.grants.clone())
    }

    /// Puts `token` in the one session, sealed as the service would seal it.
    async fn store_access_token(&self, token: &str) {
        let mut records = self.rig.sessions.records.lock().await;
        let session = records.values_mut().next().unwrap();
        let context = format!("access:{}", session.id_hash);
        session.access_token_enc = TokenCipher::new(&session_key()).seal(token, &context);
    }
}

fn assert_cookie(cookie: &str, attributes: &[&str]) {
    let cookie = cookie.to_lowercase();
    for attribute in attributes {
        assert!(
            cookie.split("; ").any(|part| part == *attribute),
            "{attribute}: {cookie}"
        );
    }
}

// --- starting a sign-in ------------------------------------------------

#[tokio::test]
async fn login_redirects_with_pkce_and_binds_the_browser() {
    for (shape, path) in [
        (Shape::CyberdyneAuth, "/authorize?"),
        (Shape::Pyloros, "/api/v1/auth/oauth2/authorize?"),
    ] {
        let signing = Signing::shaped(shape).await;
        let started = signing.browser().get(LOGIN).send().await;
        assert_eq!(started.status, 302);
        let location = started.location();
        let issuer = format!("{}{path}", signing.rig.fake.url);
        assert!(location.starts_with(&issuer), "{location}");
        for part in [
            "code_challenge_method=S256",
            "code_challenge=",
            "state=",
            "nonce=",
            "redirect_uri=https%3A%2F%2Fadmin.test%2Fauth%2Fcallback",
        ] {
            assert!(location.contains(part), "{part}: {location}");
        }
        let cookies = started.set_cookies(LOGIN_COOKIE);
        assert_eq!(cookies.len(), 1);
        let flags = [
            "httponly",
            "secure",
            "samesite=lax",
            "path=/",
            "max-age=600",
        ];
        assert_cookie(cookies[0], &flags);
    }
}

#[tokio::test]
async fn without_sign_in_configured_the_auth_routes_are_not_there() {
    let plain = TestConsole::new().await;
    for path in [LOGIN, "/auth/callback?code=x&state=y"] {
        let answer = plain.client.get(path).send().await;
        assert_eq!(answer.status, 404, "{path}");
    }
}

#[tokio::test]
async fn the_console_is_told_sign_in_is_offered_without_a_credential() {
    let signing = Signing::new().await;
    let answer = signing.browser().get("/auth/config").send().await;
    assert_eq!(answer.both(), (200, json!({"sign_in": true})));
    assert_eq!(answer.header("cache-control"), "no-store");
}

#[tokio::test]
async fn without_sign_in_configured_the_console_is_told_it_is_not_offered() {
    let plain = TestConsole::new().await;
    let answer = plain.client.get("/auth/config").send().await;
    assert_eq!(answer.both(), (200, json!({"sign_in": false})));
}

// --- completing it -----------------------------------------------------

#[tokio::test]
async fn a_successful_sign_in_sets_only_an_opaque_session_cookie() {
    for shape in SHAPES {
        let signing = Signing::shaped(shape).await;
        let callback = signing.callback_for("ana-sub").await;
        let answer = signing.browser().get(&callback).send().await;
        assert_eq!(answer.status, 302, "{shape:?}");
        assert_eq!(answer.location(), format!("{PUBLIC_URL}/#/status"));
        let session = answer.set_cookies(SESSION_COOKIE.name);
        assert_eq!(session.len(), 1);
        assert_cookie(
            session[0],
            &["httponly", "secure", "samesite=strict", "path=/"],
        );
        // The pre-sign-in cookie is cleared.
        let cleared = answer.set_cookies(LOGIN_COOKIE);
        assert_eq!(cleared.len(), 1);
        assert_cookie(cleared[0], &["max-age=0"]);
        // No token reaches the browser, in a header or the body.
        let sent = format!("{}{:?}", answer.text, answer.headers);
        assert!(!sent.contains("eyJ"), "{shape:?}");
    }
}

/// Session fixation: whatever id a browser brings, a sign-in gives it one of its own.
#[tokio::test]
async fn a_sign_in_never_adopts_the_session_id_the_browser_brought() {
    let signing = Signing::new().await;
    let planted = "planted-by-somebody-else";
    signing.browser().set_cookie(SESSION_COOKIE.name, planted);
    assert_eq!(signing.sign_in("ana-sub").await, 302);
    let first = signing.session_id();
    assert_ne!(first, planted);
    assert_eq!(
        signing
            .status_with(&format!("{}={planted}", SESSION_COOKIE.name))
            .await,
        401
    );
    assert_eq!(signing.sign_in("ana-sub").await, 302);
    assert_ne!(signing.session_id(), first);
}

/// Open redirect: where a finished sign-in goes is fixed, whatever the request asks for.
#[tokio::test]
async fn a_request_cannot_choose_where_a_sign_in_lands() {
    let signing = Signing::new().await;
    let login = format!("{LOGIN}?next=https://evil.test&redirect_uri=https://evil.test");
    let url = start(signing.browser(), &login).await;
    assert!(!url.contains("evil"), "{url}");
    let callback = format!(
        "{}&next=https://evil.test",
        signing.rig.callback(&url, "ana-sub")
    );
    let call = signing
        .browser()
        .get(&callback)
        .header(("Host", "evil.test"));
    let answer = call.send().await;
    assert_eq!(answer.status, 302);
    assert_eq!(answer.location(), format!("{PUBLIC_URL}/#/status"));
}

#[tokio::test]
async fn the_session_names_the_person_and_their_role() {
    for shape in SHAPES {
        let signing = Signing::shaped(shape).await;
        assert_eq!(signing.sign_in("ana-sub").await, 302);
        let answer = signing.browser().get("/api/session").send().await;
        let expected = json!({
            "subject": "ana-sub",
            "display": "ana@cyberdyne.test",
            "roles": ["admin", "operator"],
            "via": "oidc",
        });
        assert_eq!(answer.json(), expected, "{shape:?}");
    }
}

#[tokio::test]
async fn the_stored_session_holds_ciphertext_and_hashes_only() {
    let signing = Signing::signed_in("ana-sub").await;
    let record = signing.rig.session().await;
    assert_eq!(record.id_hash, digest(&signing.session_id()));
    let refresh = record.refresh_token_enc.unwrap();
    for sealed in [record.access_token_enc, refresh, record.id_token_enc] {
        assert!(!sealed.windows(3).any(|part| part == b"eyJ"));
    }
}

#[tokio::test]
async fn a_replayed_state_is_refused() {
    let signing = Signing::new().await;
    let callback = signing.callback_for("ana-sub").await;
    assert_eq!(signing.browser().get(&callback).send().await.status, 302);
    assert_eq!(signing.browser().get(&callback).send().await.status, 400);
    signing.rig.session().await; // exactly one
}

#[tokio::test]
async fn an_unknown_state_is_refused() {
    let signing = Signing::new().await;
    let url = start(signing.browser(), LOGIN).await;
    let (code, _) = signing.rig.fake.authorize(&url, "ana-sub");
    let callback = with_query("/auth/callback", &[("code", &code), ("state", "made-up")]);
    assert_eq!(signing.browser().get(&callback).send().await.status, 400);
    assert!(!signing.rig.has_sessions().await);
}

/// Login CSRF and session swapping: the callback without the cookie that binds it to a browser.
#[tokio::test]
async fn a_callback_in_another_browser_is_refused() {
    let signing = Signing::new().await;
    let callback = signing.callback_for("ana-sub").await;
    let victim = signing.another();
    assert_eq!(victim.get(&callback).send().await.status, 400);
    assert_eq!(victim.cookie(SESSION_COOKIE.name), None);
    assert!(!signing.rig.has_sessions().await);
    // The state is spent: the right browser cannot finish it afterwards.
    assert_eq!(signing.browser().get(&callback).send().await.status, 400);
}

#[tokio::test]
async fn a_callback_with_a_wrong_binding_cookie_is_refused() {
    let signing = Signing::new().await;
    let callback = signing.callback_for("ana-sub").await;
    signing
        .browser()
        .set_cookie(LOGIN_COOKIE, "not-the-binding");
    assert_eq!(signing.browser().get(&callback).send().await.status, 400);
    assert!(!signing.rig.has_sessions().await);
}

#[tokio::test]
async fn a_sign_in_breaking_one_rule_creates_no_session() {
    type Tamper = fn(&mut State);
    let cases: [(&str, Tamper); 8] = [
        ("id token nonce missing", |f| f.omit_nonce = true),
        ("id token nonce wrong", |f| {
            f.id_overrides = json!({"nonce": "other"})
        }),
        ("id token aud wrong", |f| {
            f.id_overrides = json!({"aud": "other"})
        }),
        ("access aud wrong", |f| {
            f.access_overrides = json!({"aud": "other"})
        }),
        ("access iss wrong", |f| {
            f.access_overrides = json!({"iss": "https://x"})
        }),
        ("access type wrong", |f| {
            f.access_overrides = json!({"type": "id"})
        }),
        ("userinfo sub differs", |f| {
            f.userinfo_sub = Some("mallory".into())
        }),
        ("id token sub differs", |f| {
            f.id_overrides = json!({"sub": "ben-sub"})
        }),
    ];
    for shape in SHAPES {
        for (case, tamper) in cases {
            let signing = Signing::shaped(shape).await;
            signing.rig.fake.with(tamper);
            assert_eq!(signing.sign_in("ana-sub").await, 400, "{shape:?}: {case}");
            assert!(!signing.rig.has_sessions().await, "{shape:?}: {case}");
            assert_eq!(signing.browser().cookie(SESSION_COOKIE.name), None);
        }
    }
}

/// A failed sign-in is one page whatever failed: it says nothing about why.
#[tokio::test]
async fn a_failed_sign_in_shows_one_page_whatever_failed() {
    let signing = Signing::new().await;
    let callback = signing.callback_for("ana-sub").await;
    let page = |answer: Answer| (answer.status.as_u16(), answer.text);
    let no_browser = page(signing.another().get(&callback).send().await);
    let no_state = page(signing.browser().get("/auth/callback").send().await);
    signing
        .rig
        .fake
        .with(|fake| fake.client_secret = "rotated".into());
    let callback = signing.callback_for("ana-sub").await;
    let refused = page(signing.browser().get(&callback).send().await);
    assert_eq!(no_browser, no_state);
    assert_eq!(no_browser, refused);
}

#[tokio::test]
async fn no_console_role_means_no_session_and_says_only_no_access() {
    for shape in SHAPES {
        for (case, sub) in [("no roles claim", "cass-sub"), ("neither role", "dan-sub")] {
            let signing = Signing::shaped(shape).await;
            let callback = signing.callback_for(sub).await;
            let answer = signing.browser().get(&callback).send().await;
            assert_eq!(answer.status, 403, "{case}");
            assert!(answer.text.contains("No access."), "{case}");
            assert!(!answer.text.contains(sub), "{case}");
            assert!(!signing.rig.has_sessions().await, "{case}");
        }
    }
}

// --- what a session may do ---------------------------------------------

#[tokio::test]
async fn an_operator_reads_and_cannot_change() {
    let signing = Signing::signed_in("ben-sub").await;
    assert_eq!(signing.status().await, 200);
    let answer = signing.write().header(CSRF).send().await;
    assert_eq!(answer.both(), (403, json!({"error": "requires admin"})));
    assert!(signing.nothing_purged());
}

#[tokio::test]
async fn an_admin_change_is_recorded_as_oidc_sub_with_the_email() {
    let signing = Signing::signed_in("ana-sub").await;
    let answer = signing.write().header(CSRF).send().await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let mut applied = signing.console.recorded().await;
    applied.retain(|entry| entry.kind == ChangeKind::Applied);
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].operator, "oidc:ana-sub");
    assert_eq!(
        applied[0].operator_display.as_deref(),
        Some("ana@cyberdyne.test")
    );
    let audit = signing.browser().get("/api/audit").send().await.json();
    assert_eq!(audit[0]["operator"], "oidc:ana-sub");
    assert_eq!(audit[0]["operator_display"], "ana@cyberdyne.test");
}

#[tokio::test]
async fn a_setting_edited_after_sign_in_carries_the_email() {
    let signing = Signing::signed_in("ana-sub").await;
    let call = signing.browser().put("/api/settings/ask_min_confidence");
    let answer = call
        .json(&json!({"value": "0.7"}))
        .header(CSRF)
        .send()
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text);
    let store = &signing.console.store;
    let editor = store.stored.rows.lock().last().unwrap().updated_by.clone();
    assert_eq!(editor, "oidc:ana-sub");
    assert_eq!(
        store.displays.get(),
        [Some("ana@cyberdyne.test".to_owned())]
    );
}

// --- CSRF --------------------------------------------------------------

#[tokio::test]
async fn a_cookie_write_without_the_console_header_is_refused() {
    let signing = Signing::signed_in("ana-sub").await;
    assert_eq!(signing.write().send().await.both(), cross_site());
    let wrong = signing.write().header((CSRF.0, "yes")).send().await;
    assert_eq!(wrong.both(), cross_site());
    assert!(signing.nothing_purged());
}

/// A cross-site request must not even spend the refresh token.
#[tokio::test]
async fn a_cross_site_write_does_not_refresh_the_session() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    assert_eq!(signing.write().send().await.both(), cross_site());
    assert_eq!(signing.grants(), ["authorization_code"]);
}

#[tokio::test]
async fn a_cookie_write_from_another_origin_is_refused() {
    let signing = Signing::signed_in("ana-sub").await;
    for origin in [
        OTHER_ORIGIN,
        ("Origin", "null"),
        ("Origin", "https://admin.test.evil"),
    ] {
        let answer = signing.write().header(CSRF).header(origin).send().await;
        assert_eq!(answer.both(), cross_site(), "{origin:?}");
    }
    let both = signing
        .write()
        .header(CSRF)
        .header(SAME_ORIGIN)
        .header(OTHER_ORIGIN);
    assert_eq!(both.send().await.both(), cross_site());
    assert!(signing.nothing_purged());
}

#[tokio::test]
async fn a_cookie_write_from_the_console_origin_is_served() {
    let signing = Signing::signed_in("ana-sub").await;
    let call = signing.write().header(CSRF).header(SAME_ORIGIN);
    assert_eq!(call.send().await.status, 200);
}

#[tokio::test]
async fn every_response_carries_the_security_headers() {
    let signing = Signing::new().await;
    for path in ["/health", STATUS] {
        let answer = signing.browser().get(path).send().await;
        assert_eq!(answer.header("x-content-type-options"), "nosniff", "{path}");
        assert_eq!(answer.header("referrer-policy"), "no-referrer", "{path}");
        let policy = answer.header("content-security-policy");
        assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
        let form = format!("form-action 'self' {}", signing.rig.fake.url);
        assert!(policy.contains(&form), "{policy}");
    }
}

// --- a bearer header wins ----------------------------------------------

#[tokio::test]
async fn bearer_with_a_valid_cookie_is_served_as_the_bearer_and_the_session_untouched() {
    let signing = Signing::signed_in("ana-sub").await;
    let before = signing.rig.session().await;
    signing.rig.clock.advance(TimeDelta::seconds(5));
    let console = &signing.console;
    let session = console.get("/api/session").send().await.json();
    let write = console.post(OPT_OUTS, &opt_out()).header(CSRF).send().await;
    assert_eq!(session["via"], "token");
    assert_eq!(session["subject"], "ana");
    // Sign-in is configured, so the token is operator even though the cookie is admin.
    assert_eq!(write.status, 403);
    assert_eq!(signing.rig.session().await, before);
}

#[tokio::test]
async fn an_invalid_bearer_with_a_valid_cookie_is_refused() {
    let signing = Signing::signed_in("ana-sub").await;
    let call = signing.browser().get(STATUS).bearer("cfa_not-a-real-one");
    let answer = call.send().await;
    assert_eq!(answer.status, 401);
    assert_eq!(answer.text, r#"{"error":"unauthorized"}"#);
}

#[tokio::test]
async fn a_repeated_session_cookie_is_refused() {
    let signing = Signing::signed_in("ana-sub").await;
    let (name, id) = (SESSION_COOKIE.name, signing.session_id());
    let cookies = format!("{name}={id}; {name}=other");
    assert_eq!(signing.status_with(&cookies).await, 401);
}

// --- signing out -------------------------------------------------------

#[tokio::test]
async fn logout_needs_the_console_header() {
    let signing = Signing::signed_in("ana-sub").await;
    let logout = || signing.browser().post("/auth/logout");
    assert_eq!(logout().send().await.status, 403);
    let elsewhere = logout().header(CSRF).header(OTHER_ORIGIN);
    assert_eq!(elsewhere.send().await.status, 403);
    assert_eq!(signing.status().await, 200);
}

#[tokio::test]
async fn logout_ends_the_session_and_sends_the_browser_to_end_session() {
    for (shape, path) in [
        (Shape::CyberdyneAuth, "/logout?"),
        (Shape::Pyloros, "/api/v1/auth/oauth2/logout?"),
    ] {
        let signing = Signing::shaped(shape).await;
        signing.sign_in("ana-sub").await;
        let session_id = signing.session_id();
        let logout = signing.browser().post("/auth/logout").header(CSRF);
        let answer = logout.send().await;
        assert_eq!(answer.status, 200);
        let body = answer.json();
        let url = body["end_session_url"].as_str().unwrap();
        let page = format!("{}{path}", signing.rig.fake.url);
        assert!(url.starts_with(&page), "{url}");
        assert!(url.contains("id_token_hint=eyJ"), "{url}");
        let back = "post_logout_redirect_uri=https%3A%2F%2Fadmin.test%2F";
        assert!(url.contains(back), "{url}");
        assert_eq!(signing.rig.fake.with(|fake| fake.revoked.len()), 1);
        assert_eq!(signing.browser().cookie(SESSION_COOKIE.name), None);
        // The cookie stops working at once, even if a copy of it is replayed.
        let replayed = format!("{}={session_id}", SESSION_COOKIE.name);
        assert_eq!(signing.status_with(&replayed).await, 401);
    }
}

// --- refresh -----------------------------------------------------------

#[tokio::test]
async fn a_session_near_expiry_is_refreshed_before_the_request() {
    for shape in SHAPES {
        let signing = Signing::near_expiry(shape, "ana-sub").await;
        assert_eq!(signing.status().await, 200);
        assert_eq!(signing.status().await, 200);
        assert_eq!(
            signing.grants(),
            ["authorization_code", "refresh_token"],
            "{shape:?}"
        );
    }
}

#[tokio::test]
async fn a_refreshed_token_without_a_roles_claim_ends_the_session_as_401() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    signing.change_user("ana-sub", None);
    assert_eq!(signing.status().await, 401);
    assert!(signing.is_revoked().await);
}

#[tokio::test]
async fn a_refreshed_token_with_neither_role_ends_the_session_as_403() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    signing.change_user("ana-sub", Some(&["other-client:admin"]));
    let answer = signing.browser().get(STATUS).send().await;
    assert_eq!(answer.both(), (403, json!({"error": "no console access"})));
    assert!(signing.is_revoked().await);
    assert_eq!(signing.status().await, 401);
}

#[tokio::test]
async fn an_admin_lowered_to_operator_continues_as_operator() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    signing.change_user("ana-sub", Some(&["cyberfriend:operator"]));
    let session = signing.browser().get("/api/session").send().await;
    assert_eq!(session.json()["roles"], json!(["operator"]));
    assert_eq!(signing.write().header(CSRF).send().await.status, 403);
    assert!(!signing.is_revoked().await);
}

#[tokio::test]
async fn a_failed_refresh_ends_the_session() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    // The token endpoint now refuses the console.
    signing
        .rig
        .fake
        .with(|fake| fake.client_secret = "rotated".into());
    assert_eq!(signing.status().await, 401);
    assert!(signing.is_revoked().await);
}

#[tokio::test]
async fn a_session_idle_for_twelve_hours_has_ended() {
    let signing = Signing::signed_in("ana-sub").await;
    signing
        .rig
        .clock
        .advance(TimeDelta::hours(12) + TimeDelta::seconds(1));
    assert_eq!(signing.status().await, 401);
}

/// However much it is used, a session ends with the refresh token it was given: 30 days, also when
/// the issuer does not say, as Pyloros does not.
#[tokio::test]
async fn a_session_ends_after_thirty_days_however_much_it_is_used() {
    for shape in SHAPES {
        let signing = Signing::shaped(shape).await;
        // No refresh, which would start the thirty days again.
        signing.rig.fake.with(|fake| fake.access_ttl = 40 * 86400);
        signing.sign_in("ana-sub").await;
        for _ in 0..59 {
            signing.rig.clock.advance(TimeDelta::hours(11));
            signing.rig.clock.advance(TimeDelta::minutes(59));
            assert_eq!(signing.status().await, 200, "{shape:?}");
        }
        signing.rig.clock.advance(TimeDelta::hours(11));
        assert_eq!(signing.status().await, 200, "{shape:?}");
        signing.rig.clock.advance(TimeDelta::hours(2));
        assert_eq!(signing.status().await, 401, "{shape:?}");
    }
}

/// Signs Ana in through the service itself; the session id.
async fn signed_in(rig: &Rig) -> String {
    let begun = rig.sign_in.begin(Beginning::default()).await.unwrap();
    let (code, state) = rig.fake.authorize(&begun.authorization_url, "ana-sub");
    let result = rig
        .sign_in
        .complete(Some(&state), Some(&code), Some(&begun.binding));
    match result.await.unwrap() {
        SignInResult::SignedIn { session_id, .. } => session_id,
        _ => panic!("the sign-in was refused"),
    }
}

/// Refresh tokens rotate with reuse detection: spending one twice would end the session.
#[tokio::test]
async fn two_concurrent_requests_near_expiry_trigger_exactly_one_refresh() {
    for shape in SHAPES {
        let rig = Rig::shaped(shape).await;
        rig.fake.with(|fake| fake.access_ttl = 30);
        let session_id = signed_in(&rig).await;
        rig.fake.with(|fake| fake.access_ttl = 900);
        let ask = || rig.sign_in.authenticate(&session_id);
        let answers: [_; 4] = tokio::join!(ask(), ask(), ask(), ask()).into();
        let grants = rig.fake.with(|fake| fake.grants.clone());
        assert_eq!(grants, ["authorization_code", "refresh_token"], "{shape:?}");
        for answer in answers {
            let principal: Principal = answer.unwrap().unwrap();
            assert!(principal.has(Role::Admin));
        }
    }
}

/// The session is not merely ignored: nothing downstream can read the cookie.
#[tokio::test]
async fn a_bearer_request_reaches_the_handler_without_its_cookies() {
    let rig = Rig::new().await;
    let tokens = Arc::new(InMemoryOperatorTokens::default());
    let issued = tokens.issue(&operator("ana"), "").await.unwrap();
    let echo = |_, request: Request| async move {
        let cookie = request.headers.contains_key("cookie");
        Ok(answer(
            axum::http::StatusCode::OK,
            &json!({"cookie": cookie}),
        ))
    };
    let route = Route::new(&Arc::new(()), &["GET"], "/api/echo", echo);
    let access = HashMap::from([(("GET", "/api/echo"), Access::Operator)]);
    let guarded = Guarded {
        routes: Routes::new(vec![route], access),
        admin: AdminGuard {
            tokens,
            oidc_configured: true,
            sessions: Some(rig.sign_in.clone()),
            public_origin: None,
        },
        user: UserGuard {
            sign_in: None,
            public_origin: None,
        },
    };
    let browser = Browser::new(guarded.into_router());
    browser.set_cookie(SESSION_COOKIE.name, "x");
    let answer = browser.get("/api/echo").bearer(&issued.token).send().await;
    assert_eq!(answer.both(), (200, json!({"cookie": false})));
}

/// The second refresh must present the token the first one was given, or the issuer revokes the
/// family.
#[tokio::test]
async fn a_session_refreshes_again_with_the_rotated_refresh_token() {
    for shape in SHAPES {
        let signing = Signing::near_expiry(shape, "ana-sub").await;
        assert_eq!(signing.status().await, 200);
        for _ in 0..2 {
            signing.rig.clock.advance(TimeDelta::seconds(900 - 30));
            assert_eq!(signing.status().await, 200, "{shape:?}");
        }
        let refreshes = ["refresh_token"; 3];
        assert_eq!(signing.grants()[0], "authorization_code");
        assert_eq!(signing.grants()[1..], refreshes, "{shape:?}");
        assert!(!signing.is_revoked().await);
    }
}

/// Signs the session out just before the refreshed tokens are stored.
struct SignsOutDuringRefresh {
    sessions: Arc<InMemorySessionStore>,
    signing_out: Arc<OnceLock<(Arc<SignIn>, String)>>,
}

#[async_trait]
impl SessionStore for SignsOutDuringRefresh {
    async fn create(&self, session: SessionRecord) -> anyhow::Result<()> {
        self.sessions.create(session).await
    }

    async fn live(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
        idle: TimeDelta,
    ) -> anyhow::Result<Option<SessionRecord>> {
        self.sessions.live(id_hash, now, idle).await
    }

    async fn refreshed(
        &self,
        id_hash: &str,
        tokens: RefreshedTokens,
        now: DateTime<Utc>,
    ) -> anyhow::Result<bool> {
        let (sign_in, session_id) = self.signing_out.get().unwrap();
        sign_in.sign_out(Some(session_id)).await?;
        self.sessions.refreshed(id_hash, tokens, now).await
    }

    async fn touch(&self, id_hash: &str, now: DateTime<Utc>) -> anyhow::Result<()> {
        self.sessions.touch(id_hash, now).await
    }

    async fn revoke(
        &self,
        id_hash: &str,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<SessionRecord>> {
        self.sessions.revoke(id_hash, now).await
    }
}

#[tokio::test]
async fn a_sign_out_during_a_refresh_leaves_nothing_live() {
    let signing_out = Arc::new(OnceLock::new());
    let hook = signing_out.clone();
    let sessions = Arc::new(InMemorySessionStore::default());
    let rig = Rig::with_store(Shape::CyberdyneAuth, sessions, |sessions| {
        Arc::new(SignsOutDuringRefresh {
            sessions,
            signing_out: hook,
        })
    });
    let rig = rig.await;
    rig.fake.with(|fake| fake.access_ttl = 30);
    let session_id = signed_in(&rig).await;
    let _ = signing_out.set((rig.sign_in.clone(), session_id.clone()));
    let before = rig.session().await;

    let result = rig.sign_in.authenticate(&session_id).await.unwrap();

    assert_eq!(result, Err(UNAUTHENTICATED));
    // Sign-out revoked the spent token; the refresh revoked the one it was given.
    let revoked = rig.fake.with(|fake| fake.revoked.clone());
    assert_eq!(revoked.len(), 2);
    assert_eq!(BTreeSet::from_iter(&revoked).len(), 2);
    let after = rig.session().await;
    assert!(after.revoked_at.is_some());
    assert_eq!(after.refresh_token_enc, before.refresh_token_enc);
}

#[tokio::test]
async fn a_bearer_write_from_another_origin_is_refused() {
    let signing = Signing::new().await;
    let call = signing.console.post(OPT_OUTS, &opt_out());
    assert_eq!(call.header(OTHER_ORIGIN).send().await.both(), cross_site());
}

#[tokio::test]
async fn a_repeated_session_cookie_is_refused_whichever_copy_is_valid() {
    let signing = Signing::signed_in("ana-sub").await;
    let (name, id) = (SESSION_COOKIE.name, signing.session_id());
    let cookies = format!("{name}=other; {name}={id}");
    assert_eq!(signing.status_with(&cookies).await, 401);
}

#[tokio::test]
async fn a_refresh_for_another_subject_ends_the_session() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    let other = json!({"sub": "ben-sub"});
    signing.rig.fake.with(|fake| fake.access_overrides = other);
    assert_eq!(signing.status().await, 401);
    assert!(signing.is_revoked().await);
}

#[tokio::test]
async fn a_refreshed_id_token_for_another_subject_ends_the_session() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    signing.rig.fake.with(|fake| {
        fake.id_token_on_refresh = true;
        fake.id_overrides = json!({"sub": "ben-sub"});
    });
    assert_eq!(signing.status().await, 401);
    assert!(signing.is_revoked().await);
}

#[tokio::test]
async fn a_refreshed_id_token_for_the_same_subject_replaces_the_stored_one() {
    let signing = Signing::near_expiry(Shape::CyberdyneAuth, "ana-sub").await;
    let before = signing.rig.session().await;
    signing
        .rig
        .fake
        .with(|fake| fake.id_token_on_refresh = true);
    assert_eq!(signing.status().await, 200);
    assert_ne!(
        signing.rig.session().await.id_token_enc,
        before.id_token_enc
    );
}

#[tokio::test]
async fn a_stored_access_token_for_another_subject_is_refused() {
    let signing = Signing::signed_in("ana-sub").await;
    let token = signing.rig.fake.mint_access("ben-sub", json!({}));
    signing.store_access_token(&token).await;
    assert_eq!(signing.status().await, 401);
}

#[tokio::test]
async fn a_stored_access_token_without_a_console_role_is_refused() {
    let cases = [
        ("no roles claim", json!(null)),
        ("neither", json!(["other-client:admin"])),
    ];
    for (case, roles) in cases {
        let signing = Signing::signed_in("ana-sub").await;
        let token = signing
            .rig
            .fake
            .mint_access("ana-sub", json!({"roles": roles}));
        signing.store_access_token(&token).await;
        assert_eq!(signing.status().await, 401, "{case}");
    }
}

/// Roles come from the token. The ones kept beside the session are for review only.
#[tokio::test]
async fn roles_written_in_the_session_row_grant_nothing() {
    let signing = Signing::signed_in("ben-sub").await;
    let mut records = signing.rig.sessions.records.lock().await;
    records.values_mut().next().unwrap().roles = vec!["admin".into(), "operator".into()];
    drop(records);
    assert_eq!(signing.write().header(CSRF).send().await.status, 403);
    assert!(signing.nothing_purged());
}

#[tokio::test]
async fn a_login_purpose_refusal_is_the_state_rule() {
    let rig = Rig::new().await;
    let begun = rig.sign_in.begin(Beginning::default()).await.unwrap();
    let (code, state) = rig.fake.authorize(&begun.authorization_url, "ana-sub");
    for (login, _) in rig.logins.records.lock().await.values_mut() {
        login.purpose = "link".into();
    }
    let result = rig
        .sign_in
        .complete(Some(&state), Some(&code), Some(&begun.binding));
    let result = result.await.unwrap();
    assert!(matches!(result, SignInResult::Failed(reason) if reason == "state"));
}

#[tokio::test]
async fn a_login_older_than_ten_minutes_is_refused() {
    let signing = Signing::new().await;
    let callback = signing.callback_for("ana-sub").await;
    signing
        .rig
        .clock
        .advance(LOGIN_LIFETIME + TimeDelta::seconds(1));
    assert_eq!(signing.browser().get(&callback).send().await.status, 400);
    assert!(!signing.rig.has_sessions().await);
}

#[tokio::test]
async fn a_used_login_is_dropped_when_the_next_begins() {
    let signing = Signing::signed_in("ana-sub").await;
    start(&signing.another(), LOGIN).await;
    let records = signing.rig.logins.records.lock().await;
    let used: Vec<_> = records.values().map(|(_, used)| *used).collect();
    assert_eq!(used, [None]);
}

#[tokio::test]
async fn a_token_response_that_is_not_bearer_creates_no_session() {
    let signing = Signing::new().await;
    signing.rig.fake.with(|fake| fake.token_type = "mac".into());
    assert_eq!(signing.sign_in("ana-sub").await, 400);
    assert!(!signing.rig.has_sessions().await);
}

#[tokio::test]
async fn each_request_keeps_a_session_from_going_idle() {
    let signing = Signing::new().await;
    // No refresh: only the request marks it seen.
    signing.rig.fake.with(|fake| fake.access_ttl = 2 * 86400);
    signing.sign_in("ana-sub").await;
    for _ in 0..2 {
        signing.rig.clock.advance(TimeDelta::hours(11));
        assert_eq!(signing.status().await, 200);
    }
}
