//! The credential itself: what is stored, and what rotation disturbs.
//!
//! A token is a *capability for one person*. Nothing here may let a holder of one credential reach
//! another person's identity, and nothing may store the credential in a replayable form.
use std::collections::BTreeSet;

use cyberfriend_core::{
    app::tokens::{
        InMemoryTokenStore, TOKEN_PREFIX, TokenDirectory, TokenStore, generate_token, hash_token,
        hashes_match,
    },
    domain::identity::PersonRef,
};

fn alice() -> PersonRef {
    PersonRef::new("discord", 1001)
}

fn bob() -> PersonRef {
    PersonRef::new("discord", 1002)
}

#[test]
fn generated_tokens_are_prefixed_and_unique() {
    let tokens: BTreeSet<_> = (0..200).map(|_| generate_token()).collect();
    assert_eq!(tokens.len(), 200);
    assert!(tokens.iter().all(|t| t.starts_with(TOKEN_PREFIX)));
    // 32 bytes, url-safe base64. Short enough to catch a truncated generator.
    assert!(tokens.iter().all(|t| t.len() > TOKEN_PREFIX.len() + 40));
}

#[test]
fn hashing_is_stable_and_hides_the_token() {
    let token = generate_token();
    let digest = hash_token(&token);
    assert_eq!(digest, hash_token(&token));
    assert!(!digest.contains(&token));
    assert_ne!(digest, hash_token(&generate_token()));
}

/// Tokens issued by the Python release have to keep working: this is `hash_token` there.
#[test]
fn hashes_are_those_of_the_python_release() {
    assert_eq!(
        hash_token("cfm_example"),
        "65f4d91c67d68d750993967afbe24eae977a4048cd94dc63b38f5e294c8b7042"
    );
}

#[test]
fn hashes_match_compares_equal_digests() {
    let digest = hash_token("cfm_example");
    assert!(hashes_match(&digest, &hash_token("cfm_example")));
    assert!(!hashes_match(&digest, &hash_token("cfm_other")));
}

#[tokio::test]
async fn a_token_resolves_to_exactly_one_person() {
    let store = InMemoryTokenStore::default();
    let issued = store.issue(&alice(), "laptop").await.unwrap();
    let person = store.person_for_token(&issued.token).await.unwrap();
    assert_eq!(person, Some(alice()));
}

#[tokio::test]
async fn an_unknown_token_resolves_to_nobody() {
    let store = InMemoryTokenStore::default();
    store.issue(&alice(), "").await.unwrap();
    let person = store.person_for_token(&generate_token()).await.unwrap();
    assert_eq!(person, None);
}

/// A dump of the table must yield nothing replayable.
#[tokio::test]
async fn the_plaintext_token_is_never_stored() {
    let store = InMemoryTokenStore::default();
    let issued = store.issue(&alice(), "").await.unwrap();
    let records = store.active_tokens().await.unwrap();
    assert!(!records.is_empty());
    for record in records {
        assert!(!format!("{record:?}").contains(&issued.token));
        assert_eq!(record.token_hash, hash_token(&issued.token));
    }
}

#[tokio::test]
async fn an_issued_token_is_not_written_by_its_debug_output() {
    let store = InMemoryTokenStore::default();
    let issued = store.issue(&alice(), "laptop").await.unwrap();
    let written = format!("{issued:?}");
    assert!(!written.contains(&issued.token) && !written.contains(&issued.token_hash));
}

#[tokio::test]
async fn revoking_stops_the_token_working() {
    let store = InMemoryTokenStore::default();
    let issued = store.issue(&alice(), "").await.unwrap();
    assert_eq!(store.revoke(&alice()).await.unwrap(), 1);
    assert_eq!(store.person_for_token(&issued.token).await.unwrap(), None);
}

/// A distinct answer would tell a caller holding a stale token that it was once real, and for whom.
#[tokio::test]
async fn a_revoked_token_is_indistinguishable_from_an_unknown_one() {
    let store = InMemoryTokenStore::default();
    let issued = store.issue(&alice(), "").await.unwrap();
    store.revoke(&alice()).await.unwrap();
    assert_eq!(store.person_for_token(&issued.token).await.unwrap(), None);
    let unknown = store.person_for_token(&generate_token()).await.unwrap();
    assert_eq!(unknown, None);
}

/// The property that decides whether rotation actually gets done.
#[tokio::test]
async fn rotation_replaces_one_person_and_disturbs_nobody_else() {
    let store = InMemoryTokenStore::default();
    let alice_old = store.issue(&alice(), "laptop").await.unwrap();
    let bobs = store.issue(&bob(), "laptop").await.unwrap();

    let alice_new = store.rotate(&alice(), "replacement").await.unwrap();

    let person = async |token: &str| store.person_for_token(token).await.unwrap();
    assert_eq!(person(&alice_old.token).await, None);
    assert_eq!(person(&alice_new.token).await, Some(alice()));
    assert_eq!(person(&bobs.token).await, Some(bob()));
}

#[tokio::test]
async fn rotation_yields_a_different_token() {
    let store = InMemoryTokenStore::default();
    let first = store.issue(&alice(), "").await.unwrap();
    let second = store.rotate(&alice(), "").await.unwrap();
    assert_ne!(second.token, first.token);
}

/// One per client, so revoking a laptop does not break CI.
#[tokio::test]
async fn a_person_may_hold_several_tokens() {
    let store = InMemoryTokenStore::default();
    for label in ["laptop", "ci"] {
        let issued = store.issue(&alice(), label).await.unwrap();
        let person = store.person_for_token(&issued.token).await.unwrap();
        assert_eq!(person, Some(alice()));
    }
    assert_eq!(store.active_tokens().await.unwrap().len(), 2);
}
