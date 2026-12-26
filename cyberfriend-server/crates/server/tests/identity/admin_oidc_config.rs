//! Sign-in settings, and the cipher that keeps tokens unusable at rest.
use std::collections::HashMap;

use base64::{
    Engine,
    prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD},
};
use cyberfriend_server::admin::oidc::{
    config::{MisconfiguredSignIn, SignInSettings, sign_in_settings},
    crypto::{TokenCipher, digest, pkce_challenge, random_value, same_digest},
};
use tracing::Level;

use crate::support::{Logged, session_key, sign_in_environ, variables};

fn with(name: &str, value: &str) -> Result<Option<SignInSettings>, MisconfiguredSignIn> {
    let mut environ = sign_in_environ();
    environ.insert(name.into(), value.into());
    sign_in_settings(&environ)
}

fn refusal(outcome: Result<Option<SignInSettings>, MisconfiguredSignIn>) -> String {
    outcome.unwrap_err().to_string()
}

#[test]
fn nothing_set_is_sign_in_off() {
    assert!(sign_in_settings(&HashMap::new()).unwrap().is_none());
    let blank = sign_in_environ().into_keys().map(|name| (name, " ".into()));
    assert!(sign_in_settings(&blank.collect()).unwrap().is_none());
}

#[test]
fn everything_set_is_sign_in_on() {
    let settings = with("ADMIN_PUBLIC_URL", "https://admin.test/")
        .unwrap()
        .unwrap();
    assert_eq!(settings.redirect_uri(), "https://admin.test/auth/callback");
    assert_eq!(settings.public_origin(), "https://admin.test");
    assert_eq!(settings.console_url(), "https://admin.test/#/status");
    assert_eq!(settings.role_claim("admin"), "cyberfriend:admin");
    assert_eq!(settings.session_key, session_key());
    assert_eq!(settings.scopes, "openid email profile");
    let shown = format!("{settings:?}");
    assert!(!shown.contains("fake-client-secret") && !shown.contains("session_key"));
}

#[test]
fn the_origin_leaves_out_the_path() {
    let settings = with("ADMIN_PUBLIC_URL", "HTTPS://admin.test:8443/console/");
    let settings = settings.unwrap().unwrap();
    assert_eq!(settings.public_origin(), "https://admin.test:8443");
    assert_eq!(settings.public_url, "HTTPS://admin.test:8443/console");
}

#[test]
fn the_issuer_alone_is_refused_with_what_is_missing() {
    let environ = variables(&[("ADMIN_OIDC_ISSUER", "https://auth.test")]);
    assert_eq!(
        refusal(sign_in_settings(&environ)),
        "CyberdyneAuth sign-in is partly configured; also set ADMIN_OIDC_CLIENT_ID, \
         ADMIN_OIDC_CLIENT_SECRET, ADMIN_SESSION_KEY, ADMIN_PUBLIC_URL"
    );
}

/// Break-glass: unsetting the issuer alone turns sign-in off, and says what is ignored by name.
#[test]
fn without_the_issuer_the_rest_is_ignored_and_sign_in_is_off() {
    let (logged, _guard) = Logged::start(Level::INFO);
    let mut environ = sign_in_environ();
    environ.remove("ADMIN_OIDC_ISSUER");
    assert!(sign_in_settings(&environ).unwrap().is_none());
    environ.insert("ADMIN_OIDC_ISSUER".into(), "  ".into());
    assert!(sign_in_settings(&environ).unwrap().is_none());

    let text = logged.text();
    assert_eq!(logged.lines().len(), 2);
    assert!(text.contains("admin.oidc.off_without_issuer") && text.contains("ADMIN_SESSION_KEY"));
    let key = &environ["ADMIN_SESSION_KEY"];
    assert!(
        !text.contains("fake-client-secret") && !text.contains(key),
        "{text}"
    );
}

#[test]
fn an_issuer_with_one_other_missing_is_refused() {
    let names: Vec<String> = sign_in_environ().into_keys().collect();
    for name in names.iter().filter(|name| *name != "ADMIN_OIDC_ISSUER") {
        assert!(refusal(with(name, "")).ends_with(&format!("also set {name}")));
    }
}

#[test]
fn a_session_key_that_is_not_32_bytes_is_refused() {
    let short = BASE64_STANDARD.encode("short");
    let long = BASE64_STANDARD.encode([0; 33]);
    for key in ["not base64 !!", &short, &long] {
        let message = refusal(with("ADMIN_SESSION_KEY", key));
        assert!(message.starts_with("ADMIN_SESSION_KEY must"), "{message}");
        assert!(!message.contains(key), "{message}");
    }
}

#[test]
fn an_unpadded_urlsafe_key_is_accepted() {
    let key: [u8; 32] = std::array::from_fn(|i| 200 + i as u8);
    let encoded = BASE64_URL_SAFE_NO_PAD.encode(key);
    let settings = with("ADMIN_SESSION_KEY", &encoded).unwrap().unwrap();
    assert_eq!(settings.session_key, key);
}

#[test]
fn the_public_url_must_be_https() {
    for url in [
        "http://admin.test",
        "admin.test",
        "https://admin.test/?x=1",
        "https://",
        "https:a",
    ] {
        assert_eq!(
            refusal(with("ADMIN_PUBLIC_URL", url)),
            "ADMIN_PUBLIC_URL must be the console's https URL, e.g. https://admin.example.com"
        );
    }
}

#[test]
fn a_ciphertext_opens_only_in_its_own_row_and_column() {
    let cipher = TokenCipher::new(&session_key());
    let sealed = cipher.seal("eyJ.token", "access:row-1");
    assert!(!sealed.windows(3).any(|part| part == b"eyJ"));
    assert_eq!(cipher.open(&sealed, "access:row-1").unwrap(), "eyJ.token");
    for context in ["access:row-2", "refresh:row-1"] {
        assert!(cipher.open(&sealed, context).is_err(), "{context}");
    }
    let other = TokenCipher::new(&[0; 32]).open(&sealed, "access:row-1");
    assert_eq!(other.unwrap_err().to_string(), "access");
}

#[test]
fn a_changed_or_short_ciphertext_does_not_open() {
    let cipher = TokenCipher::new(&session_key());
    let sealed = cipher.seal("token", "access:row-1");
    for at in 0..sealed.len() {
        let mut changed = sealed.clone();
        changed[at] ^= 1;
        assert!(cipher.open(&changed, "access:row-1").is_err(), "byte {at}");
        assert!(
            cipher.open(&sealed[..at], "access:row-1").is_err(),
            "{at} bytes"
        );
    }
    // A repeated nonce would give the tokens away.
    assert_ne!(sealed[..12], cipher.seal("token", "access:row-1")[..12]);
}

#[test]
fn the_pkce_challenge_is_rfc_7636_s256() {
    // The example from RFC 7636, appendix B.
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        pkce_challenge(verifier),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

#[test]
fn random_values_are_32_bytes_and_differ() {
    let (one, two) = (random_value(), random_value());
    assert_eq!(BASE64_URL_SAFE_NO_PAD.decode(&one).unwrap().len(), 32);
    assert_ne!(one, two);
}

// --- sessions of the Python release ---

/// `digest("python-session-id")` by `chatmemory.admin.oidc.crypto`.
const PYTHON_ID_HASH: &str = "7ce438386f0fee07c067b94d0a6909ddc59bacbe3c844805e0f390e929bdd1c3";

/// Sealed by the Python `TokenCipher` under the key `00 01 .. 1f`, each as
/// `(column, plaintext, sealed)` with the context `<column>:<PYTHON_ID_HASH>`.
const PYTHON_SEALED: [(&str, &str, &str); 5] = [
    (
        "access",
        "eyJ.python-access.sig",
        "2b8e7e7379861e065455cf5728bc0aada9f4800d84736e5ffa421f74827a0806d3bc0b83aca0d2fcdbce8885\
         c268ece9ab",
    ),
    (
        "refresh",
        "python-refresh-\u{e7}\u{e3}",
        "463ad8f490639833fab344a601e15cb74ddb212787812f1242c8b27b37ac48a18681d2599078911f89be19ec\
         200c4d",
    ),
    (
        "user-access",
        "eyJ.python-user.sig",
        "58de4ef4226695c376878147a42f34c8502fb07fa7f0852c701224094fa7ad8b829843181142644d5da52094\
         20f5d2",
    ),
    (
        "verifier",
        "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv",
        "70ee7637f57cb0ede0d1057a66718c62293a4ef8e5c96438a22d74aa7475f12c417f9b49a02b08d9d201db22\
         7b6d309cc8fff023f1fbf3a7a20f5044d462b8432a1a8587919664",
    ),
    (
        "id",
        "",
        "dd2f696d61f6e8410fd79d23dc32919c9f96b571330609825baa5b93",
    ),
];

/// People stay signed in when the Python release is replaced.
#[test]
fn a_session_of_the_python_release_opens() {
    assert_eq!(digest("python-session-id"), PYTHON_ID_HASH);
    assert!(same_digest("python-session-id", PYTHON_ID_HASH));
    assert!(!same_digest("python-session-ie", PYTHON_ID_HASH));
    assert!(!same_digest("python-session-id", &PYTHON_ID_HASH[1..]));
    let challenge = "9pNDim8gJBsqS3BpU0hq-ps3qkapCdKRaAl6nmVwSpw";
    assert_eq!(pkce_challenge("python-verifier"), challenge);

    let cipher = TokenCipher::new(&session_key());
    for (column, plaintext, sealed) in PYTHON_SEALED {
        let sealed = hex::decode(sealed).unwrap();
        let context = format!("{column}:{PYTHON_ID_HASH}");
        assert_eq!(
            cipher.open(&sealed, &context).unwrap(),
            plaintext,
            "{column}"
        );
        assert!(cipher.open(&sealed, "access:other").is_err(), "{column}");
    }
}
