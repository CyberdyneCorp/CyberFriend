//! The web user area through the real console, over a fake issuer.
//!
//! `/link` links an account to the person whose code it is, only in the browser that opened it, only
//! for the verified email they consented with, and only when the subjects agree. `/me` is reached
//! with the user cookie alone, which opens no console route. "Delete everything" needs a sign-in
//! from the last five minutes, proven by the id token's `auth_time`.
use std::{collections::BTreeMap, sync::Arc};

use anyhow::bail;
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use cyberfriend_core::{
    app::{
        accounts::{AccountLinking, code_digest, discord_label, email_hmac, mask_email},
        erasure::ErasureService,
        feature_requests::FeatureRequestService,
        optout::OptOutService,
        privacy::{PrivacyService, RetentionFacts},
    },
    domain::identity::PersonRef,
    ports::{
        accounts::{
            AccountCleanup, AccountStore, DiscordProfile, LinkCodeIssue, LinkNotice, LinkOutcome,
            NewLink, ProvisioningLimits, RedeemedCode, Reservation,
        },
        facts::FactKind,
        feature_requests::SourceKind,
        privacy::{
            ErasureCounts, ErasureMode, ErasureRequest, ErasureStep, ErasureStore, HeldFact,
            Inventory, PrivacyStore,
        },
    },
    testing::{
        Calls, Shared, erasure_store::FakeErasureStore,
        feature_request_store::FakeFeatureRequestStore, optout_registry::FakeRegistry,
    },
};
use cyberfriend_server::{
    admin::{
        auth::{LOGIN_COOKIE, SESSION_COOKIE},
        oidc::{crypto::TokenCipher, service::Beginning},
        user::{
            auth::USER_COOKIE,
            routes::{ACCOUNT_NOT_DELETED, NOT_LINKED, UserArea},
            service::{UserSignIn, UserSignInResult},
            store::{InMemoryUserSessionStore, UserSessionRecord},
        },
    },
    entrypoints::admin::{self, MisconfiguredConsole, Outbound, retention_facts},
};
use serde_json::{Value, json};

use crate::{
    browser::{Answer, Browser, CSRF, with_query},
    console::{Setup, TestConsole, environ},
    oidc::Shape,
    signing::{
        LOGIN, OTHER_ORIGIN, Rig, SAME_ORIGIN, clock_of, issuer_http, session_key, sign_in_environ,
        start,
    },
};

/// What a request is sent with.
type Headers<'a> = &'a [(&'static str, &'a str)];

const KEY: [u8; 32] = [b'k'; 32];
const LEO_EMAIL: &str = "leo@cyberdyne.test";
const CODE: &str = "leo-link-code";
const USER_LOGIN: &str = "/auth/user/login";
const FRESH_LOGIN: &str = "/auth/user/fresh";
const SUGGESTIONS: &str = "/me/feature-requests";

fn leo() -> PersonRef {
    PersonRef::new("discord", 7)
}

fn ana() -> PersonRef {
    PersonRef::new("discord", 8)
}

fn profile(person: &PersonRef) -> DiscordProfile {
    let display_name = if *person == leo() { "Leo" } else { "Ana <b>" };
    DiscordProfile {
        person: person.clone(),
        display_name: display_name.into(),
    }
}

// --- fakes -------------------------------------------------------------

#[derive(Clone)]
struct Code {
    person: PersonRef,
    email_hmac: Vec<u8>,
    expires_at: DateTime<Utc>,
    used: bool,
}

/// The linking half of `AccountStore`, with the same rules as the SQL.
#[derive(Default)]
struct MemoryAccounts {
    codes: Shared<BTreeMap<Vec<u8>, Code>>,
    links: Shared<BTreeMap<String, PersonRef>>,
}

impl MemoryAccounts {
    fn is_used(&self, code: &str) -> bool {
        self.codes.lock()[&code_digest(code)].used
    }

    fn live(&self, code_sha256: &[u8], now: DateTime<Utc>) -> Option<Code> {
        let code = self.codes.lock().get(code_sha256).cloned();
        code.filter(|code| !code.used && code.expires_at > now)
    }

    /// Drops the person's links; the subjects they were for.
    fn forget(&self, person: &PersonRef) -> Vec<String> {
        let mut links = self.links.lock();
        let of_person = links.iter().filter(|(_, linked)| *linked == person);
        let subjects: Vec<_> = of_person.map(|(sub, _)| sub.clone()).collect();
        links.retain(|_, linked| linked != person);
        subjects
    }
}

const ONLY_LINKS: &str = "this store keeps only codes and links";

#[async_trait]
impl AccountStore for MemoryAccounts {
    async fn link(&self, new: &NewLink, now: DateTime<Utc>) -> anyhow::Result<LinkOutcome> {
        let Some(code) = self.live(&new.code_sha256, now) else {
            return Ok(LinkOutcome::BadCode);
        };
        if code.email_hmac != new.email_hmac {
            return Ok(LinkOutcome::OtherEmail);
        }
        let owner = self.links.lock().get(&new.sub).cloned();
        if owner.is_some_and(|owner| owner != code.person) {
            return Ok(LinkOutcome::SubjectTaken);
        }
        self.forget(&code.person);
        self.links.lock().insert(new.sub.clone(), code.person);
        self.codes.lock().get_mut(&new.code_sha256).unwrap().used = true;
        Ok(LinkOutcome::Linked)
    }

    async fn code_holder(
        &self,
        code_sha256: &[u8],
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<DiscordProfile>> {
        Ok(self
            .live(code_sha256, now)
            .map(|code| profile(&code.person)))
    }

    async fn linked_person(&self, sub: &str) -> anyhow::Result<Option<PersonRef>> {
        Ok(self.links.lock().get(sub).cloned())
    }

    async fn linked_profile(&self, sub: &str) -> anyhow::Result<Option<DiscordProfile>> {
        Ok(self.links.lock().get(sub).map(profile))
    }

    async fn unlink(&self, person: &PersonRef) -> anyhow::Result<bool> {
        Ok(!self.forget(person).is_empty())
    }

    async fn last_requests(
        &self,
        _: &PersonRef,
        _: DateTime<Utc>,
    ) -> anyhow::Result<Vec<DateTime<Utc>>> {
        bail!(ONLY_LINKS)
    }

    async fn reserve(
        &self,
        _: &PersonRef,
        _: &[u8],
        _: i32,
        _: DateTime<Utc>,
        _: &ProvisioningLimits,
    ) -> anyhow::Result<Reservation> {
        bail!(ONLY_LINKS)
    }

    async fn release(&self, _: i64) -> anyhow::Result<()> {
        bail!(ONLY_LINKS)
    }

    async fn issue_link_code(
        &self,
        _: &PersonRef,
        _: &[u8],
        _: DateTime<Utc>,
        _: TimeDelta,
        _: usize,
    ) -> anyhow::Result<LinkCodeIssue> {
        bail!(ONLY_LINKS)
    }

    async fn redeem_link_code(
        &self,
        _: &[u8],
        _: DateTime<Utc>,
    ) -> anyhow::Result<Option<RedeemedCode>> {
        bail!(ONLY_LINKS)
    }

    async fn cleanup(
        &self,
        _: DateTime<Utc>,
        _: &ProvisioningLimits,
    ) -> anyhow::Result<AccountCleanup> {
        bail!(ONLY_LINKS)
    }

    async fn unannounced_links(&self, _: usize) -> anyhow::Result<Vec<LinkNotice>> {
        bail!(ONLY_LINKS)
    }

    async fn mark_announced(&self, _: &LinkNotice, _: DateTime<Utc>) -> anyhow::Result<()> {
        bail!(ONLY_LINKS)
    }
}

/// Each person's own facts.
struct Inventories;

#[async_trait]
impl PrivacyStore for Inventories {
    async fn inventory(
        &self,
        person: &PersonRef,
        _: &[i64],
        _: NaiveDate,
    ) -> anyhow::Result<Inventory> {
        let is_leo = *person == leo();
        let email = if is_leo {
            LEO_EMAIL
        } else {
            "ana@cyberdyne.test"
        };
        Ok(Inventory {
            known: true,
            platforms: vec!["discord".into()],
            facts: vec![HeldFact {
                kind: FactKind::Email,
                value: email.into(),
            }],
            ..Inventory::default()
        })
    }
}

/// The erasure's records, with its purge of the link and the user sessions.
struct Erasures {
    steps: FakeErasureStore,
    accounts: Arc<MemoryAccounts>,
    sessions: Arc<InMemoryUserSessionStore>,
    done: Shared<Vec<(PersonRef, ErasureMode)>>,
}

#[async_trait]
impl ErasureStore for Erasures {
    async fn open(
        &self,
        person: &PersonRef,
        mode: ErasureMode,
        counts: &ErasureCounts,
    ) -> anyhow::Result<ErasureRequest> {
        self.done.lock().push((person.clone(), mode));
        self.steps.open(person, mode, counts).await
    }

    async fn stop_reimport(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        self.steps.stop_reimport(request).await
    }

    async fn record_traces(&self, request: &ErasureRequest, traces: i64) -> anyhow::Result<()> {
        self.steps.record_traces(request, traces).await
    }

    async fn purge_derived(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        for sub in self.accounts.forget(&request.person) {
            self.sessions.end_subject(&sub).await;
        }
        self.steps.purge_derived(request).await
    }

    async fn fold_voice(&self, request: &ErasureRequest) -> anyhow::Result<i64> {
        self.steps.fold_voice(request).await
    }

    async fn tombstone(&self, request: &ErasureRequest) -> anyhow::Result<()> {
        self.steps.tombstone(request).await
    }

    async fn advance(
        &self,
        request: &ErasureRequest,
        step: ErasureStep,
    ) -> anyhow::Result<ErasureRequest> {
        self.steps.advance(request, step).await
    }

    async fn open_requests(
        &self,
        idle_since: DateTime<Utc>,
        limit: usize,
    ) -> anyhow::Result<Vec<ErasureRequest>> {
        self.steps.open_requests(idle_since, limit).await
    }
}

// --- the harness -------------------------------------------------------

struct Area {
    rig: Rig,
    console: TestConsole,
    accounts: Arc<MemoryAccounts>,
    sessions: Arc<InMemoryUserSessionStore>,
    erasures: Arc<Erasures>,
    suggestions: Arc<FakeFeatureRequestStore>,
    sign_in: Arc<UserSignIn>,
}

/// An erasure of nobody yet: the store fills in who and how.
fn no_erasure() -> ErasureRequest {
    ErasureRequest {
        id: 1,
        person_id: 1,
        person: leo(),
        mode: ErasureMode::Erase,
        step: ErasureStep::Recorded,
        requested_at: Utc::now(),
        counts: ErasureCounts::default(),
    }
}

impl Area {
    async fn new() -> Self {
        Self::shaped(Shape::CyberdyneAuth).await
    }

    async fn shaped(shape: Shape) -> Self {
        let rig = Rig::shaped(shape).await;
        rig.fake.add("leo-sub", LEO_EMAIL, Some(&[]));
        rig.fake.add("mallory-sub", "mallory@cyberdyne.test", None);
        rig.fake.add("unverified-sub", LEO_EMAIL, None);
        rig.fake.with(|fake| {
            let user = fake.users.get_mut("unverified-sub").unwrap();
            user.email_verified = false;
        });
        let accounts = Arc::new(MemoryAccounts::default());
        let sessions = Arc::new(InMemoryUserSessionStore::default());
        let clock = clock_of(&rig.clock);
        let linking = AccountLinking::new(accounts.clone(), &KEY).with_clock(clock.clone());
        let signing = rig.sign_in.clone();
        let sign_in = UserSignIn::new(signing, sessions.clone(), linking, clock.clone());
        let sign_in = Arc::new(sign_in);
        let erasures = Arc::new(Erasures {
            steps: FakeErasureStore::holding(no_erasure(), Calls::default()),
            accounts: accounts.clone(),
            sessions: sessions.clone(),
            done: Shared::default(),
        });
        let registry = Arc::new(FakeRegistry::default());
        let optouts = OptOutService::new(registry, None, None);
        let erasure = ErasureService::new(erasures.clone(), Arc::new(optouts));
        let suggestions = Arc::new(FakeFeatureRequestStore::default());
        let user_area = UserArea {
            sign_in: sign_in.clone(),
            privacy: PrivacyService::new(Arc::new(Inventories), nothing_configured())
                .with_erasure(Arc::new(erasure)),
            suggestions: FeatureRequestService::new(suggestions.clone()).with_clock(clock),
        };
        let setup = Setup {
            sign_in: Some(rig.sign_in.clone()),
            user_area: Some(Arc::new(user_area)),
            ..Setup::default()
        };
        let area = Self {
            console: setup.build().await,
            rig,
            accounts,
            sessions,
            erasures,
            suggestions,
            sign_in,
        };
        area.issue(leo(), CODE);
        area
    }

    /// Leo followed his link in the console's browser.
    async fn linked() -> Self {
        let area = Self::new().await;
        assert_eq!(area.follow_link(area.browser(), "leo-sub", CODE).await, 302);
        area
    }

    /// Leo linked, and signed in again within the last five minutes.
    async fn fresh() -> Self {
        let area = Self::linked().await;
        assert_eq!(area.sign_in_again("leo-sub").await, 302);
        area
    }

    /// Leo linked, with an access token already inside the refresh window.
    async fn near_expiry(shape: Shape) -> Self {
        let area = Self::shaped(shape).await;
        area.rig.fake.with(|fake| fake.access_ttl = 30);
        assert_eq!(area.follow_link(area.browser(), "leo-sub", CODE).await, 302);
        area.rig.fake.with(|fake| fake.access_ttl = 900);
        area
    }

    /// A code for fifteen minutes. Every one of these is for Leo's email.
    fn issue(&self, person: PersonRef, code: &str) {
        let issued = Code {
            person,
            email_hmac: email_hmac(&KEY, LEO_EMAIL),
            expires_at: self.rig.clock.now() + TimeDelta::minutes(15),
            used: false,
        };
        self.accounts.codes.lock().insert(code_digest(code), issued);
    }

    fn browser(&self) -> &Browser {
        &self.console.client
    }

    fn another(&self) -> Browser {
        Browser::new(self.browser().app.clone())
    }

    async fn link_page(&self, code: &str) -> Answer {
        let path = with_query("/link", &[("code", code)]);
        self.browser().get(&path).send().await
    }

    /// Posts the link page's form; where the sign-in starts.
    async fn start_link(&self, browser: &Browser, code: &str) -> String {
        let form = browser.post("/link").form(&[("code", code)]);
        let started = form.header(SAME_ORIGIN).send().await;
        assert_eq!(started.status, 303, "{}", started.text);
        started.location().to_owned()
    }

    /// The form posted straight away, as for a code that expired on its page.
    async fn link_without_page(&self, browser: &Browser, sub: &str, code: &str) -> Answer {
        let url = self.start_link(browser, code).await;
        browser.get(&self.rig.callback(&url, sub)).send().await
    }

    async fn follow_link(&self, browser: &Browser, sub: &str, code: &str) -> u16 {
        let page = browser.get(&with_query("/link", &[("code", code)]));
        assert_eq!(page.send().await.status, 200);
        let done = self.link_without_page(browser, sub, code).await;
        done.status.as_u16()
    }

    async fn sign_in(&self, browser: &Browser, sub: &str) -> u16 {
        self.rig.go_through(browser, USER_LOGIN, sub).await
    }

    async fn sign_in_again(&self, sub: &str) -> u16 {
        self.rig.go_through(self.browser(), FRESH_LOGIN, sub).await
    }

    async fn session(&self) -> Answer {
        self.browser().get("/me/session").send().await
    }

    async fn post(&self, path: &str, body: &Value) -> Answer {
        let call = self.browser().post(path).json(body);
        call.header(CSRF).send().await
    }

    fn user_cookie(&self) -> String {
        self.browser().cookie(USER_COOKIE.name).unwrap()
    }

    fn has_user_cookie(&self) -> bool {
        self.browser().cookie(USER_COOKIE.name).is_some()
    }

    /// `/me/session` for a browser that copied the user cookie.
    async fn replayed(&self, cookie: &str) -> u16 {
        let thief = self.another();
        thief.set_cookie(USER_COOKIE.name, cookie);
        thief.get("/me/session").send().await.status.as_u16()
    }

    fn links(&self) -> Vec<(String, PersonRef)> {
        self.accounts.links.get().into_iter().collect()
    }

    async fn no_login_started(&self) -> bool {
        self.rig.logins.records.lock().await.is_empty()
    }

    /// The one user session there is.
    async fn record(&self) -> UserSessionRecord {
        let records = self.sessions.records.lock().await;
        assert_eq!(records.len(), 1);
        records.values().next().unwrap().clone()
    }

    fn state_auth_time(&self, ago: TimeDelta) {
        let auth_time = (self.rig.clock.now() - ago).timestamp();
        let claims = json!({"auth_time": auth_time});
        self.rig.fake.with(|fake| fake.id_overrides = claims);
    }

    fn nothing_erased(&self) -> bool {
        self.erasures.done.lock().is_empty()
    }

    fn revoked_at_the_issuer(&self) -> bool {
        self.rig.fake.with(|fake| !fake.revoked.is_empty())
    }
}

fn nothing_configured() -> RetentionFacts {
    RetentionFacts {
        tracing: false,
        trace_retention_days: 90,
        memory_retention_days: 30,
        backup_retention_days: None,
    }
}

fn leos_link() -> Vec<(String, PersonRef)> {
    vec![("leo-sub".into(), leo())]
}

fn assert_cleared(answer: &Answer) {
    let cookies = answer.set_cookies(USER_COOKIE.name);
    assert!(
        cookies.iter().any(|cookie| cookie.contains("Max-Age=0")),
        "{cookies:?}"
    );
}

// --- linking -----------------------------------------------------------

#[tokio::test]
async fn a_link_code_followed_and_signed_in_links_and_opens_the_user_area() {
    for shape in [Shape::CyberdyneAuth, Shape::Pyloros] {
        let area = Area::shaped(shape).await;
        assert_eq!(area.follow_link(area.browser(), "leo-sub", CODE).await, 302);
        assert_eq!(area.links(), leos_link(), "{shape:?}");
        assert!(area.has_user_cookie());
        assert_eq!(area.browser().cookie(SESSION_COOKIE.name), None);
        let asked = area
            .rig
            .fake
            .with(|fake| fake.authorizations.last().unwrap().clone());
        assert_eq!(asked["prompt"], "login");
        let expected = json!({
            "email": LEO_EMAIL,
            "linked": true,
            "discord": "Leo (Discord user 7)",
            "fresh": false,
        });
        assert_eq!(area.session().await.json(), expected, "{shape:?}");
    }
}

#[tokio::test]
async fn an_unverified_email_is_refused() {
    let area = Area::new().await;
    assert_eq!(
        area.follow_link(area.browser(), "unverified-sub", CODE)
            .await,
        403
    );
    assert!(area.links().is_empty());
    assert!(!area.has_user_cookie());
    assert!(!area.accounts.is_used(CODE), "the owner can still use it");
}

/// A forwarded code, signed in as somebody else: no link.
#[tokio::test]
async fn a_different_email_is_refused() {
    let area = Area::new().await;
    assert_eq!(
        area.follow_link(area.browser(), "mallory-sub", CODE).await,
        403
    );
    assert!(area.links().is_empty());
    assert!(!area.has_user_cookie());
}

#[tokio::test]
async fn a_subject_mismatch_is_refused() {
    let area = Area::new().await;
    area.rig
        .fake
        .with(|fake| fake.userinfo_sub = Some("someone-else".into()));
    assert_eq!(area.follow_link(area.browser(), "leo-sub", CODE).await, 400);
    assert!(area.links().is_empty());
}

#[tokio::test]
async fn a_callback_in_another_browser_is_refused() {
    let area = Area::new().await;
    let url = area.start_link(area.browser(), CODE).await;
    let victim = area.another();
    let done = victim.get(&area.rig.callback(&url, "leo-sub")).send().await;
    assert_eq!(done.status, 400);
    assert!(area.links().is_empty());
    assert_eq!(victim.cookie(USER_COOKIE.name), None);
}

#[tokio::test]
async fn a_used_code_is_refused() {
    let area = Area::linked().await;
    area.accounts.links.lock().clear();
    assert_eq!(area.link_page(CODE).await.status, 400);
    let again = area
        .link_without_page(&area.another(), "leo-sub", CODE)
        .await;
    assert_eq!(again.status, 403);
    assert!(area.links().is_empty());
}

#[tokio::test]
async fn an_expired_code_is_refused() {
    let area = Area::new().await;
    area.rig.clock.advance(TimeDelta::minutes(16));
    assert_eq!(area.link_page(CODE).await.status, 400);
    let late = area
        .link_without_page(area.browser(), "leo-sub", CODE)
        .await;
    assert_eq!(late.status, 403);
    assert!(area.links().is_empty());
}

#[tokio::test]
async fn a_link_without_a_code_starts_nothing() {
    let area = Area::new().await;
    assert_eq!(area.browser().get("/link").send().await.status, 400);
    assert!(area.no_login_started().await);
}

/// Someone sent another person's link sees whose it is before signing in.
#[tokio::test]
async fn the_link_page_names_the_discord_account_and_starts_nothing() {
    let area = Area::new().await;
    let page = area.link_page(CODE).await;
    assert_eq!(page.status, 200);
    for part in [
        "Leo (Discord user 7)",
        "Continue only if you asked for this link yourself",
        r#"method="post" action="/link""#,
    ] {
        assert!(page.text.contains(part), "{part}");
    }
    assert_eq!(page.header("cache-control"), "no-store");
    assert!(area.no_login_started().await);
    assert_eq!(area.browser().cookie(LOGIN_COOKIE.name), None);
    assert!(!area.accounts.is_used(CODE));
}

#[tokio::test]
async fn the_link_page_escapes_the_name() {
    let area = Area::new().await;
    area.issue(ana(), "ana-code");
    let page = area.link_page("ana-code").await.text;
    assert!(page.contains("Ana &lt;b&gt; (Discord user 8)"));
    assert!(!page.contains("<b>"));
}

#[tokio::test]
async fn an_unknown_code_gets_no_page() {
    let area = Area::new().await;
    assert_eq!(area.link_page("nope").await.status, 400);
    assert!(area.no_login_started().await);
}

/// A cross-site form cannot skip the page that names the Discord account.
#[tokio::test]
async fn the_link_form_starts_a_sign_in_only_from_this_origin() {
    let area = Area::new().await;
    let cases: [(&str, Headers); 4] = [
        ("no origin", &[]),
        ("other origin", &[OTHER_ORIGIN]),
        ("opaque origin", &[("Origin", "null")]),
        (
            "cross-site fetch",
            &[SAME_ORIGIN, ("Sec-Fetch-Site", "cross-site")],
        ),
    ];
    for (case, headers) in cases {
        let mut call = area.browser().post("/link").form(&[("code", CODE)]);
        for header in headers {
            call = call.header(*header);
        }
        assert_eq!(call.send().await.status, 403, "{case}");
        assert!(area.no_login_started().await, "{case}");
    }
}

#[tokio::test]
async fn the_link_form_without_a_code_starts_nothing() {
    let area = Area::new().await;
    let call = area.browser().post("/link").form(&[]).header(SAME_ORIGIN);
    assert_eq!(call.send().await.status, 400);
    assert!(area.no_login_started().await);
}

#[test]
fn the_masked_email_names_only_the_first_letter_and_the_domain() {
    assert_eq!(mask_email("leonardo@example.com"), "l***@example.com");
}

// --- the two sessions never cross --------------------------------------

#[tokio::test]
async fn each_cookie_is_401_on_the_others_routes() {
    let area = Area::linked().await;
    let console = area.another();
    assert_eq!(area.rig.go_through(&console, LOGIN, "ana-sub").await, 302);
    let user = format!("{}={}", USER_COOKIE.name, area.user_cookie());
    let session = console.cookie(SESSION_COOKIE.name).unwrap();
    let admin = format!("{}={session}", SESSION_COOKIE.name);
    let bearer = format!("Bearer {}", area.console.credential);
    let (user, admin) = (("Cookie", &*user), ("Cookie", &*admin));
    let bearer = ("Authorization", &*bearer);
    let cases: [(&str, &str, Headers); 4] = [
        ("user on console", "/api/status", &[user]),
        ("admin on me", "/me/privacy", &[admin]),
        ("bearer on me", "/me/privacy", &[bearer]),
        ("both on me", "/me/privacy", &[bearer, user]),
    ];
    for (case, path, headers) in cases {
        let browser = area.another();
        let mut call = browser.get(path);
        for header in headers {
            call = call.header(*header);
        }
        assert_eq!(call.send().await.status, 401, "{case}");
    }
    assert_eq!(area.browser().get("/me/privacy").send().await.status, 200);
}

#[tokio::test]
async fn a_user_session_does_not_open_unclaimed_paths_under_me() {
    let area = Area::linked().await;
    assert_eq!(area.browser().get("/me/anything").send().await.status, 403);
    assert_eq!(area.another().get("/me/anything").send().await.status, 401);
}

#[tokio::test]
async fn without_the_user_area_its_routes_are_not_there() {
    let console = Rig::new().await.console().await;
    let browser = &console.client;
    assert_eq!(browser.get("/link?code=x").send().await.status, 404);
    let form = browser.post("/link").form(&[("code", "x")]);
    assert_eq!(form.header(SAME_ORIGIN).send().await.status, 404);
    assert_eq!(browser.get("/me/privacy").send().await.status, 401);
}

// --- whose data --------------------------------------------------------

#[tokio::test]
async fn the_privacy_dashboard_is_the_linked_persons_whatever_is_asked() {
    let area = Area::linked().await;
    let asked = "/me/privacy?person_id=8&platform_user_id=8";
    let mine = area.browser().get(asked).send().await;
    assert_eq!(mine.status, 200);
    let body = mine.json();
    assert_eq!(
        body["facts"],
        json!([{"kind": "email", "value": LEO_EMAIL}])
    );
    assert_eq!(body["retention"]["backup_retention_days"], Value::Null);
    assert_eq!(body["identity_account"], ACCOUNT_NOT_DELETED);
}

#[tokio::test]
async fn an_unlinked_account_and_an_unknown_one_get_the_same_answer() {
    let area = Area::new().await;
    area.rig
        .fake
        .add("stranger-sub", "stranger@cyberdyne.test", None);
    let other = area.another();
    assert_eq!(area.sign_in(area.browser(), "mallory-sub").await, 302);
    assert_eq!(area.sign_in(&other, "stranger-sub").await, 302);
    for browser in [area.browser(), &other] {
        let answer = browser.get("/me/privacy").send().await;
        assert_eq!(answer.both(), (404, json!({"error": NOT_LINKED})));
    }
    let session = other.get("/me/session").send().await.json();
    assert_eq!(session["linked"], false);
}

#[tokio::test]
async fn a_suggestion_with_a_phone_number_is_refused_with_the_reason() {
    let area = Area::linked().await;
    let text = json!({"text": "call me on +55 11 98765 4321"});
    let refused = area.post(SUGGESTIONS, &text).await;
    let stored = area
        .post(SUGGESTIONS, &json!({"text": "a dark mode please"}))
        .await;
    assert_eq!(refused.status, 422);
    let message = refused.json()["message"].as_str().unwrap().to_owned();
    assert!(message.contains("phone number"), "{message}");
    assert_eq!(stored.status, 201);
    let submitted = area.suggestions.submitted.lock();
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].0.person, leo());
    assert_eq!(submitted[0].0.source.kind, SourceKind::Web);
}

#[tokio::test]
async fn a_suggestion_without_the_console_header_is_refused() {
    let area = Area::linked().await;
    let call = area.browser().post(SUGGESTIONS);
    let answer = call.json(&json!({"text": "dark mode"})).send().await;
    assert_eq!(answer.status, 403);
    assert!(area.suggestions.submitted.lock().is_empty());
}

// --- delete everything -------------------------------------------------

fn erase() -> Value {
    json!({"mode": "erase_and_opt_out", "confirm": "DELETE"})
}

#[tokio::test]
async fn erasing_needs_a_fresh_sign_in() {
    let area = Area::linked().await;
    let stale = area.post("/me/erase", &erase()).await;
    assert_eq!(stale.status, 403);
    assert_eq!(stale.json()["reauth"], FRESH_LOGIN);
    assert!(area.nothing_erased());
}

#[tokio::test]
async fn a_fresh_sign_in_asks_for_max_age_and_records_auth_time() {
    let area = Area::fresh().await;
    let asked = area
        .rig
        .fake
        .with(|fake| fake.authorizations.last().unwrap().clone());
    assert_eq!(asked["max_age"], "300");
    assert_eq!(area.session().await.json()["fresh"], true);
}

#[tokio::test]
async fn a_stale_fresh_sign_in_is_refused() {
    let area = Area::fresh().await;
    area.rig.clock.advance(TimeDelta::minutes(6));
    assert_eq!(area.post("/me/erase", &erase()).await.status, 403);
    assert!(area.nothing_erased());
}

#[tokio::test]
async fn an_id_token_without_auth_time_after_max_age_is_refused() {
    let area = Area::linked().await;
    let before = area.record().await;
    let none = json!({"auth_time": null});
    area.rig.fake.with(|fake| fake.id_overrides = none);
    assert_eq!(area.sign_in_again("leo-sub").await, 400);
    assert_eq!(area.record().await, before);
}

#[tokio::test]
async fn an_old_auth_time_after_max_age_is_refused() {
    let area = Area::linked().await;
    area.state_auth_time(TimeDelta::minutes(10));
    assert_eq!(area.sign_in_again("leo-sub").await, 400);
}

#[tokio::test]
async fn erasing_needs_the_typed_word_and_the_console_header() {
    let area = Area::fresh().await;
    let lowercase = json!({"mode": "erase_and_opt_out", "confirm": "delete"});
    assert_eq!(area.post("/me/erase", &lowercase).await.status, 400);
    let call = || area.browser().post("/me/erase").json(&erase());
    assert_eq!(call().send().await.status, 403);
    let elsewhere = call().header(CSRF).header(OTHER_ORIGIN);
    assert_eq!(elsewhere.send().await.status, 403);
    assert!(area.nothing_erased());
}

#[tokio::test]
async fn erasing_deletes_with_the_chosen_mode_and_ends_the_session() {
    let area = Area::fresh().await;
    let cookie = area.user_cookie();
    let erased = area.post("/me/erase", &erase()).await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["identity_account"], ACCOUNT_NOT_DELETED);
    let done = area.erasures.done.get();
    assert_eq!(done, [(leo(), ErasureMode::EraseAndOptOut)]);
    assert!(area.links().is_empty());
    assert!(area.revoked_at_the_issuer());
    assert_cleared(&erased);
    assert_eq!(area.replayed(&cookie).await, 401);
}

#[tokio::test]
async fn signing_out_ends_the_user_session() {
    let area = Area::linked().await;
    let cookie = area.user_cookie();
    let out = area.browser().post("/me/logout").header(CSRF).send().await;
    assert_eq!(out.status, 200);
    assert_eq!(area.replayed(&cookie).await, 401);
    assert!(area.record().await.revoked_at.is_some());
}

// --- a link made by somebody else's code -------------------------------

/// Ana ran /account with Leo's email and sent Leo her link. Leo's `/me` names Ana's Discord account,
/// and Leo can undo the link from there.
#[tokio::test]
async fn a_link_to_someone_elses_discord_shows_whose_and_can_be_unlinked_on_the_web() {
    let area = Area::new().await;
    area.issue(ana(), "ana-code");
    assert!(
        area.link_page("ana-code")
            .await
            .text
            .contains("Discord user 8")
    );
    assert_eq!(
        area.follow_link(area.browser(), "leo-sub", "ana-code")
            .await,
        302
    );
    let cookie = area.user_cookie();
    let shown = area.session().await.json();
    assert_eq!(shown["discord"], "Ana <b> (Discord user 8)");
    let unlinked = area.browser().post("/me/unlink").header(CSRF).send().await;
    assert_eq!(unlinked.both(), (200, json!({"unlinked": true})));
    assert!(area.links().is_empty());
    assert!(area.revoked_at_the_issuer());
    assert_cleared(&unlinked);
    assert_eq!(area.replayed(&cookie).await, 401);
    // Leo's own link now works.
    assert_eq!(
        area.follow_link(&area.another(), "leo-sub", CODE).await,
        302
    );
    assert_eq!(area.links(), leos_link());
}

#[tokio::test]
async fn unlinking_on_the_web_needs_the_console_header() {
    let area = Area::linked().await;
    let call = || area.browser().post("/me/unlink");
    assert_eq!(call().send().await.status, 403);
    let elsewhere = call().header(CSRF).header(OTHER_ORIGIN);
    assert_eq!(elsewhere.send().await.status, 403);
    assert_eq!(area.links(), leos_link());
}

#[tokio::test]
async fn unlinking_an_unlinked_account_says_so() {
    let area = Area::new().await;
    assert_eq!(area.sign_in(area.browser(), "mallory-sub").await, 302);
    let answer = area.browser().post("/me/unlink").header(CSRF).send().await;
    assert_eq!(answer.both(), (404, json!({"error": NOT_LINKED})));
}

#[tokio::test]
async fn the_refused_page_says_where_to_unlink() {
    let area = Area::linked().await;
    area.issue(ana(), "ana-code");
    let refused = area
        .link_without_page(&area.another(), "leo-sub", "ana-code")
        .await;
    assert_eq!(refused.status, 403);
    assert!(refused.text.contains("press Unlink there"));
    assert_eq!(area.links(), leos_link());
}

#[test]
fn the_discord_account_is_named_by_its_id_and_any_real_name() {
    let cases = [
        ("Leo", "Leo (Discord user 7)"),
        ("7", "Discord user 7"),
        ("", "Discord user 7"),
        ("(erased)", "Discord user 7"),
    ];
    for (name, label) in cases {
        let profile = DiscordProfile {
            person: leo(),
            display_name: name.into(),
        };
        assert_eq!(discord_label(&profile), label, "{name:?}");
    }
}

// --- the session's own checks ------------------------------------------

#[tokio::test]
async fn the_user_cookie_is_host_only_secure_http_only_and_strict() {
    let area = Area::new().await;
    let done = area
        .link_without_page(area.browser(), "leo-sub", CODE)
        .await;
    let cookies = done.set_cookies(USER_COOKIE.name);
    assert_eq!(cookies.len(), 1);
    let cookie = cookies[0].to_lowercase();
    let attributes: Vec<_> = cookie.split(';').map(str::trim).collect();
    for attribute in ["samesite=strict", "secure", "httponly", "path=/"] {
        assert!(attributes.contains(&attribute), "{attribute}: {cookie}");
    }
    assert!(!cookie.contains("domain="), "{cookie}");
}

/// An issuer clock far ahead must not buy a "fresh" sign-in that lasts.
#[tokio::test]
async fn an_auth_time_in_the_future_is_not_fresh() {
    let area = Area::linked().await;
    area.state_auth_time(TimeDelta::minutes(-10));
    assert_eq!(area.sign_in_again("leo-sub").await, 400);
    assert_eq!(area.session().await.json()["fresh"], false);
}

#[tokio::test]
async fn an_auth_time_within_the_clock_skew_is_fresh() {
    let area = Area::linked().await;
    area.state_auth_time(TimeDelta::seconds(-30));
    assert_eq!(area.sign_in_again("leo-sub").await, 302);
}

#[tokio::test]
async fn a_refresh_is_used_for_a_session_near_expiry() {
    for shape in [Shape::CyberdyneAuth, Shape::Pyloros] {
        let area = Area::near_expiry(shape).await;
        assert_eq!(area.session().await.status, 200, "{shape:?}");
        let last = area
            .rig
            .fake
            .with(|fake| fake.grants.last().unwrap().clone());
        assert_eq!(last, "refresh_token", "{shape:?}");
    }
}

/// Like the console's: one rotating refresh token is never spent twice.
#[tokio::test]
async fn concurrent_requests_near_expiry_refresh_the_user_session_once() {
    let area = Area::near_expiry(Shape::CyberdyneAuth).await;
    let answers = tokio::join!(area.session(), area.session(), area.session());
    for answer in [answers.0, answers.1, answers.2] {
        assert_eq!(answer.status, 200);
    }
    let grants = area.rig.fake.with(|fake| fake.grants.clone());
    assert_eq!(grants, ["authorization_code", "refresh_token"]);
}

#[tokio::test]
async fn a_refreshed_id_token_for_another_subject_ends_the_user_session() {
    let area = Area::near_expiry(Shape::CyberdyneAuth).await;
    area.rig.fake.with(|fake| {
        fake.id_token_on_refresh = true;
        fake.id_overrides = json!({"sub": "mallory-sub"});
    });
    assert_eq!(area.session().await.status, 401);
    assert!(area.record().await.revoked_at.is_some());
}

#[tokio::test]
async fn a_refreshed_access_token_for_another_subject_ends_the_user_session() {
    let area = Area::near_expiry(Shape::CyberdyneAuth).await;
    let other = json!({"sub": "mallory-sub"});
    area.rig.fake.with(|fake| fake.access_overrides = other);
    assert_eq!(area.session().await.status, 401);
    assert!(area.record().await.revoked_at.is_some());
}

#[tokio::test]
async fn a_stored_access_token_for_another_subject_is_refused() {
    let area = Area::linked().await;
    let other = area.rig.fake.mint_access("mallory-sub", json!({}));
    let mut records = area.sessions.records.lock().await;
    let session = records.values_mut().next().unwrap();
    let context = format!("user-access:{}", session.id_hash);
    session.access_token_enc = TokenCipher::new(&session_key()).seal(&other, &context);
    drop(records);
    assert_eq!(area.session().await.status, 401);
}

#[tokio::test]
async fn a_console_login_is_not_finished_as_a_user_sign_in() {
    let area = Area::new().await;
    let begun = area.rig.sign_in.begin(Beginning::default()).await.unwrap();
    let records = area.rig.logins.records.lock().await.clone();
    let (login, _) = records.values().next().unwrap();
    assert_eq!(login.purpose, "admin");
    let (code, _) = area.rig.fake.authorize(&begun.authorization_url, "leo-sub");
    let done = area
        .sign_in
        .complete(login, Some(&code), Some(&begun.binding));
    assert!(matches!(done.await.unwrap(), UserSignInResult::Failed(_)));
    assert!(area.sessions.records.lock().await.is_empty());
}

#[tokio::test]
async fn the_user_session_holds_ciphertext_and_hashes_only() {
    let area = Area::linked().await;
    let record = area.record().await;
    assert!(!record.id_hash.contains(&area.user_cookie()));
    assert!(
        !record
            .access_token_enc
            .windows(3)
            .any(|part| part == b"eyJ")
    );
    assert_eq!(record.sub, "leo-sub");
}

/// Starting a user sign-in elsewhere finishes only in the browser that started it, so nobody can be
/// signed in to somebody else's data page.
#[tokio::test]
async fn a_user_sign_in_finishes_only_in_its_own_browser() {
    let area = Area::new().await;
    for route in [USER_LOGIN, FRESH_LOGIN] {
        let url = start(area.browser(), route).await;
        let victim = area.another();
        let done = victim.get(&area.rig.callback(&url, "leo-sub")).send().await;
        assert_eq!(done.status, 400, "{route}");
        assert_eq!(victim.cookie(USER_COOKIE.name), None);
    }
}

// --- wiring ------------------------------------------------------------

/// Whether the process built from these variables, sign-in included or not, has a user area.
fn has_user_area(signs_in: bool, extra: &[(&str, &str)]) -> anyhow::Result<bool> {
    let mut environ = environ(extra);
    environ.insert(
        "DATABASE_URL".into(),
        "postgresql+asyncpg://u:p@localhost/db".into(),
    );
    if signs_in {
        let sign_in = sign_in_environ("https://auth.test").into_iter();
        environ.extend(sign_in.map(|(name, value)| (name.to_owned(), value)));
    }
    let outbound = Outbound {
        issuer: issuer_http(),
        ..Outbound::network()?
    };
    Ok(admin::build(&environ, outbound)?.user_area.is_some())
}

const SWITCHED_ON: [(&str, &str); 2] = [
    ("ACCOUNT_PROVISIONING_ENABLED", "true"),
    ("PROVISIONING_EMAIL_KEY", "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk"),
];

#[tokio::test]
async fn the_user_area_is_off_unless_switched_on() {
    assert!(!has_user_area(true, &[]).unwrap());
    assert!(has_user_area(true, &SWITCHED_ON).unwrap());
}

#[tokio::test]
async fn switched_on_without_the_email_key_refuses_to_start() {
    let short = [SWITCHED_ON[0], ("PROVISIONING_EMAIL_KEY", "short")];
    let error = has_user_area(true, &short).unwrap_err();
    let error = error.downcast::<MisconfiguredConsole>().unwrap();
    assert_eq!(error, MisconfiguredConsole::MissingEmailKey);
    assert!(!error.to_string().contains("short"));
}

#[tokio::test]
async fn switched_on_without_sign_in_stays_off() {
    assert!(!has_user_area(false, &SWITCHED_ON).unwrap());
}

#[test]
fn the_stated_retention_comes_from_the_settings_that_enforce_it() {
    assert_eq!(retention_facts(&environ(&[])), nothing_configured());
    let configured = retention_facts(&environ(&[
        ("TRACING_ENABLED", "true"),
        ("LANGFUSE_HOST", "https://langfuse.example.com"),
        ("TRACE_RETENTION_DAYS", "30"),
        ("BACKUP_RETENTION_DAYS", "7"),
    ]));
    assert!(configured.tracing);
    assert_eq!(configured.trace_retention_days, 30);
    assert_eq!(configured.backup_retention_days, Some(7));
    let no_host = retention_facts(&environ(&[("TRACING_ENABLED", "true")]));
    assert!(!no_host.tracing);
}
