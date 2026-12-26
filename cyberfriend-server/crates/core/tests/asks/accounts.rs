//! `/account`: consent to exact values, per-person limits, HMAC email refs, link codes.
//!
//! What is asserted is what would leave the process and what would be stored. The SQL that enforces
//! the same limits under a lock is tested with the store.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use cyberfriend_core::{
    app::{
        accounts::{
            AccountService, CONSENT_VERSION, ConsentDraft, ProvisioningResult, account_name,
            code_digest, discord_label, email_hmac, mask_email,
        },
        language::Language,
    },
    domain::identity::PersonRef,
    ports::{
        accounts::{DiscordProfile, LinkCodeVerdict, ProvisioningFailed, ProvisioningRequest},
        facts::{FactKind, FactStore, PersonalFact},
    },
    testing::{
        Shared, account_provisioner::RecordingProvisioner, account_store::FakeAccountStore,
        fact_store::FakeFactStore,
    },
};
use sha2::{Digest, Sha256};

use crate::logs::Logs;

const KEY: &[u8] = &[b'k'; 32];
const EMAIL: &str = "leo@example.com";
const FULL_NAME: &str = "Leonardo Araujo dos Santos";
const CODE: &str = "abc123";

const EVERYTHING: [(FactKind, &str); 7] = [
    (FactKind::FullName, FULL_NAME),
    (FactKind::PreferredName, "Leo"),
    (FactKind::Email, EMAIL),
    (FactKind::Phone, "+5521980703795"),
    (
        FactKind::HomeAddress,
        "Rio de Janeiro Brasil, Vargem Grande",
    ),
    (FactKind::BirthDate, "1981-06-21"),
    (
        FactKind::EthWallet,
        "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0",
    ),
];

fn leo() -> PersonRef {
    PersonRef::new("discord", 42)
}

fn start() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 26, 12, 0, 0).unwrap()
}

struct Accounts {
    service: AccountService,
    store: Arc<FakeAccountStore>,
    provisioner: Arc<RecordingProvisioner>,
    now: Arc<Shared<DateTime<Utc>>>,
}

impl Accounts {
    async fn with_facts(facts: &[(FactKind, &str)]) -> Self {
        let held = FakeFactStore::default();
        for (kind, value) in facts {
            let fact = PersonalFact::new(*kind, value).unwrap();
            held.set_fact(&leo(), &fact).await.unwrap();
        }
        let store = Arc::new(FakeAccountStore::default());
        let provisioner = Arc::new(RecordingProvisioner::default());
        let now = Arc::new(Shared::new(start()));
        let clock = now.clone();
        let service = AccountService::new(
            store.clone(),
            provisioner.clone(),
            Arc::new(held),
            KEY,
            "https://console.example.com/",
        );
        Self {
            service: service
                .with_clock(Arc::new(move || clock.get()))
                .with_codes(|| CODE.into()),
            store,
            provisioner,
            now,
        }
    }

    /// Leo, with every fact on file.
    async fn new() -> Self {
        Self::with_facts(&EVERYTHING).await
    }

    async fn draft(&self, display_name: &str, language: Language) -> ConsentDraft {
        let person = leo();
        let draft = self.service.draft(&person, display_name, language);
        draft.await.unwrap()
    }

    async fn confirm(&self, draft: &ConsentDraft) -> ProvisioningResult {
        self.service.confirm(&leo(), draft).await.unwrap()
    }

    /// Confirms the draft made from the facts on file.
    async fn request(&self) -> ProvisioningResult {
        let draft = self.draft("", Language::English).await;
        self.confirm(&draft).await
    }

    fn refuse(&self, refusal: ProvisioningFailed) {
        self.provisioner.refusal.set(Some(refusal));
    }

    fn at(&self, later: TimeDelta) {
        self.now.set(start() + later);
    }
}

fn request(name: Option<&str>, locale: &str) -> ProvisioningRequest {
    ProvisioningRequest {
        email: EMAIL.into(),
        name: name.map(str::to_owned),
        locale: Some(locale.into()),
    }
}

// --- what is sent -----------------------------------------------------------

#[test]
fn the_request_has_no_field_for_anything_but_email_name_and_locale() {
    // Naming every field: one more does not compile.
    let ProvisioningRequest {
        email,
        name,
        locale,
    } = request(None, "en");
    assert_eq!((email.as_str(), name), (EMAIL, None));
    assert_eq!(locale.as_deref(), Some("en"));
}

#[tokio::test]
async fn only_email_name_and_locale_are_sent_whatever_else_is_on_file() {
    let accounts = Accounts::new().await;
    let draft = accounts.draft("leo_discord", Language::Portuguese).await;
    accounts.confirm(&draft).await;
    let expected = [request(Some(FULL_NAME), "pt-BR")];
    assert_eq!(accounts.provisioner.sent.get(), expected);
}

#[tokio::test]
async fn the_name_is_the_full_name_else_preferred_else_display() {
    let full = (FactKind::FullName, "Leonardo Santos");
    let preferred = (FactKind::PreferredName, "Leo");
    let domain = (FactKind::PreferredName, "www.evil.com");
    let cases: [(&[_], _, _); 6] = [
        (&[full, preferred], "Leo D", Some("Leonardo Santos")),
        (&[preferred], "Leo D", Some("Leo")),
        (&[], "  Leo   D ", Some("Leo D")),
        (&[], "  ", None),
        // A name fact that looks like a domain is skipped for the next candidate.
        (&[domain], "Leo D", Some("Leo D")),
        // A display name the provider would refuse sends no name at all.
        (&[], "leo_d", None),
    ];
    for (facts, display, expected) in cases {
        let accounts = Accounts::with_facts(facts).await;
        let draft = accounts.draft(display, Language::English).await;
        assert_eq!(draft.name.as_deref(), expected, "{facts:?} {display:?}");
        assert_eq!((draft.email.as_deref(), draft.locale()), (None, "en"));
    }
}

#[tokio::test]
async fn a_display_name_with_links_markup_or_control_characters_is_not_sent() {
    let too_long = "L".repeat(129);
    for display in [
        "<b>Leo</b>",
        "Leo > Ana",
        "https://evil.example/x",
        "www.evil.com",
        "evil.co",
        "Leo\u{7}",
        "Leo\u{202e}atad",
        "Leo\u{200b}D",
        &too_long,
    ] {
        let accounts = Accounts::with_facts(&[(FactKind::Email, EMAIL)]).await;
        let draft = accounts.draft(display, Language::English).await;
        let result = accounts.confirm(&draft).await;
        assert_eq!(draft.name, None, "{display:?}");
        assert_eq!(result, ProvisioningResult::Requested);
        assert_eq!(accounts.provisioner.sent.get(), [request(None, "en")]);
    }
}

#[test]
fn account_names_follow_the_full_name_rule_without_domains() {
    for (candidate, expected) in [
        ("J.R.R. Tolkien", Some("J.R.R. Tolkien")),
        ("José  da   Silva", Some("José da Silva")),
        ("D’Ávila-Neto", Some("D’Ávila-Neto")),
        ("www.evil.com", None),
        ("a/b", None),
    ] {
        assert_eq!(account_name(candidate).as_deref(), expected, "{candidate}");
    }
}

#[test]
fn a_typed_email_is_checked_like_an_email_fact() {
    let draft = ConsentDraft {
        name: Some("Leo".into()),
        email: None,
        language: Language::English,
    };
    let with_email = ConsentDraft {
        email: Some("Leo@example.com".into()),
        ..draft.clone()
    };
    assert_eq!(draft.with_email("  Leo@Example.com "), Some(with_email));
    assert_eq!(draft.with_email("not an email"), None);
    assert_eq!(draft.with_email("x@y.z`@evil"), None);
}

// --- limits -----------------------------------------------------------------

#[tokio::test]
async fn a_second_request_within_a_day_is_refused_and_nothing_is_sent() {
    let accounts = Accounts::new().await;
    accounts.request().await;

    accounts.at(TimeDelta::hours(23));
    let second = accounts.request().await;

    let retry_at = Some(start() + TimeDelta::hours(24));
    assert_eq!(second, ProvisioningResult::Limited { retry_at });
    assert_eq!(accounts.provisioner.sent.get().len(), 1);
    let next = accounts.service.next_allowed(&leo()).await.unwrap();
    assert_eq!(next, retry_at);
}

#[tokio::test]
async fn a_fourth_request_in_thirty_days_is_refused_and_nothing_is_sent() {
    let accounts = Accounts::new().await;
    for day in [0, 2, 4] {
        accounts.at(TimeDelta::days(day));
        assert_eq!(accounts.request().await, ProvisioningResult::Requested);
    }

    accounts.at(TimeDelta::days(6));
    let fourth = accounts.request().await;

    let retry_at = Some(start() + TimeDelta::days(30));
    assert_eq!(fourth, ProvisioningResult::Limited { retry_at });
    assert_eq!(accounts.provisioner.sent.get().len(), 3);
    accounts.at(TimeDelta::days(30) + TimeDelta::seconds(1));
    assert_eq!(accounts.request().await, ProvisioningResult::Requested);
}

fn rate_limited() -> ProvisioningFailed {
    ProvisioningFailed::RateLimited("429".into())
}

fn unavailable() -> ProvisioningFailed {
    ProvisioningFailed::Unavailable("503".into())
}

fn invalid_name() -> ProvisioningFailed {
    ProvisioningFailed::InvalidName("422".into())
}

#[tokio::test]
async fn a_refused_request_says_try_later_and_is_not_counted() {
    for refusal in [rate_limited(), invalid_name(), unavailable()] {
        let accounts = Accounts::new().await;
        accounts.refuse(refusal);
        assert_eq!(accounts.request().await, ProvisioningResult::TryLater);
        assert!(accounts.store.requests.get().is_empty());

        accounts.provisioner.refusal.set(None);
        assert_eq!(accounts.request().await, ProvisioningResult::Requested);
    }
}

/// A 422 on a name `account_name` passed means the name rules drifted apart.
#[tokio::test]
async fn a_refused_name_warns_the_operator_without_the_name_or_email() {
    let accounts = Accounts::new().await;
    accounts.refuse(invalid_name());
    let logs = Logs::capture();

    accounts.request().await;

    let written = logs.text();
    let rejected: Vec<_> = written
        .lines()
        .filter(|line| line.contains("accounts.provisioning_name_rejected"))
        .collect();
    assert_eq!(rejected.len(), 1, "{written}");
    assert!(rejected[0].contains("WARN"), "{written}");
    assert!(!written.contains(EMAIL) && !written.contains(FULL_NAME));
}

#[tokio::test]
async fn other_refusals_do_not_warn_about_the_name() {
    for refusal in [rate_limited(), unavailable()] {
        let accounts = Accounts::new().await;
        accounts.refuse(refusal);
        let logs = Logs::capture();

        accounts.request().await;

        let written = logs.text();
        let about: Vec<_> = written
            .lines()
            .filter(|l| l.contains("accounts."))
            .collect();
        assert_eq!(about.len(), 1, "{written}");
        assert!(about[0].contains("INFO"), "{written}");
    }
}

// --- the email is stored only as an HMAC ------------------------------------

#[test]
fn email_hmac_is_keyed_and_ignores_case() {
    let digest = email_hmac(KEY, "Leo@Example.com ");
    assert_eq!(digest, email_hmac(KEY, EMAIL));
    assert_eq!(digest.len(), 32);
    assert_ne!(digest, email_hmac(&[b'j'; 32], EMAIL));
    assert_ne!(digest, Sha256::digest(EMAIL).to_vec());
}

#[tokio::test]
async fn the_store_is_never_handed_the_email() {
    let accounts = Accounts::new().await;
    accounts.request().await;
    accounts.service.link_code(&leo()).await.unwrap();

    // All the store is handed besides the person and the time.
    let consent = (leo(), email_hmac(KEY, EMAIL), CONSENT_VERSION);
    assert_eq!(accounts.store.consents.get(), [consent]);
    let codes: Vec<_> = accounts.store.codes.get().into_keys().collect();
    assert_eq!(codes, [code_digest(CODE)]);
}

// --- link codes -------------------------------------------------------------

#[tokio::test]
async fn a_link_code_is_dmed_in_the_url_and_stored_hashed() {
    let accounts = Accounts::new().await;
    accounts.request().await;

    let issued = accounts.service.link_code(&leo()).await.unwrap();

    let url = "https://console.example.com/link?code=abc123";
    assert_eq!(issued.url.as_deref(), Some(url));
    let codes = accounts.store.codes.get();
    let until = start() + TimeDelta::minutes(15);
    assert_eq!(codes.len(), 1);
    assert_eq!(codes[&code_digest(CODE)], (leo(), until));
    let stored = codes.keys().next().unwrap();
    assert_eq!(*stored, Sha256::digest(CODE).to_vec());
}

#[tokio::test]
async fn no_link_code_without_consent() {
    let accounts = Accounts::new().await;
    let issued = accounts.service.link_code(&leo()).await.unwrap();
    assert_eq!(issued.verdict, LinkCodeVerdict::NoConsent);
    assert_eq!(issued.url, None);
}

/// A code nobody chose is 32 random bytes in a URL-safe alphabet.
#[tokio::test]
async fn codes_are_long_random_and_fit_a_url() {
    let accounts = Accounts::new().await;
    accounts.request().await;
    let service = AccountService::new(
        accounts.store.clone(),
        accounts.provisioner.clone(),
        Arc::new(FakeFactStore::default()),
        KEY,
        "https://console.example.com",
    );
    let mut codes = Vec::new();
    for _ in 0..2 {
        let url = service.link_code(&leo()).await.unwrap().url.unwrap();
        codes.push(url.split_once("code=").unwrap().1.to_owned());
    }
    assert_ne!(codes[0], codes[1]);
    for code in codes {
        assert_eq!(code.len(), 43, "{code}");
        let fits = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
        assert!(code.chars().all(fits), "{code}");
    }
}

// --- naming an account without disclosing it --------------------------------

#[test]
fn an_email_is_masked_and_a_profile_always_shows_its_id() {
    for (email, masked) in [
        ("leo@example.com", "l***@example.com"),
        ("@example.com", "***"),
        ("leo", "***"),
    ] {
        assert_eq!(mask_email(email), masked);
    }
    for (name, label) in [
        ("Leo", "Leo (Discord user 42)"),
        ("42", "Discord user 42"),
        ("  ", "Discord user 42"),
        ("(erased)", "Discord user 42"),
    ] {
        let profile = DiscordProfile {
            person: leo(),
            display_name: name.into(),
        };
        assert_eq!(discord_label(&profile), label);
    }
}
