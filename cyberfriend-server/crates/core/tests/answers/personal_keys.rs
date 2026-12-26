//! Taking a person's CyberWealth key: only in a direct message, only for them, never shown back.
//! Recognising one is tested in the federation area.
use std::sync::Arc;

use cyberfriend_core::app::personal_keys::{
    CYBERWEALTH, ConnectOutcome, ConnectResult, PersonalKeys,
};

use crate::support::{
    keys::{MemoryKeyStore, SECRET, key},
    logs::Logs,
    person,
};

fn keys_over(store: MemoryKeyStore) -> (PersonalKeys, Arc<MemoryKeyStore>) {
    let store = Arc::new(store);
    (PersonalKeys::new(store.clone()), store)
}

async fn connected() -> (PersonalKeys, Arc<MemoryKeyStore>) {
    let (keys, store) = keys_over(MemoryKeyStore::default());
    keys.connect(&person(1001), &key(), true).await.unwrap();
    (keys, store)
}

#[tokio::test]
async fn a_key_in_a_dm_is_stored() {
    let (keys, store) = keys_over(MemoryKeyStore::default());
    let alice = person(1001);
    let text = format!("minha chave é {}", key());
    let outcome = keys.connect(&alice, &text, true).await.unwrap();
    assert_eq!(outcome.result, ConnectResult::Connected);
    assert_eq!(outcome.held.unwrap().last4, "_Zq9");
    assert_eq!(store.stored(), [(alice, CYBERWEALTH.into(), key())]);
}

#[tokio::test]
async fn a_key_outside_a_dm_is_not_stored() {
    let (keys, store) = keys_over(MemoryKeyStore::default());
    let outcome = keys.connect(&person(1001), &key(), false).await.unwrap();
    assert_eq!(
        outcome,
        ConnectOutcome::without_key(ConnectResult::NotDirect)
    );
    assert!(store.stored().is_empty());
}

#[tokio::test]
async fn a_partial_key_is_not_stored() {
    let (keys, store) = keys_over(MemoryKeyStore::default());
    let outcome = keys.connect(&person(1001), "cwk_live_ABCDEF", true).await;
    assert_eq!(outcome.unwrap().result, ConnectResult::Malformed);
    assert!(store.stored().is_empty());
}

#[tokio::test]
async fn an_opted_out_person_stores_nothing() {
    let (keys, store) = keys_over(MemoryKeyStore {
        opted_out: [person(1001)].into(),
        ..MemoryKeyStore::default()
    });
    let outcome = keys.connect(&person(1001), &key(), true).await.unwrap();
    assert_eq!(outcome, ConnectOutcome::without_key(ConnectResult::Refused));
    assert!(store.stored().is_empty());
}

#[tokio::test]
async fn the_bearer_is_the_askers_own_key_and_only_for_cyberwealth() {
    let (keys, store) = connected().await;
    let (alice, bob) = (person(1001), person(2));
    assert_eq!(keys.bearer(&alice, CYBERWEALTH).await.unwrap(), Some(key()));
    assert_eq!(keys.bearer(&bob, CYBERWEALTH).await.unwrap(), None);
    assert_eq!(keys.bearer(&alice, "issues").await.unwrap(), None);
    assert!(keys.covers(CYBERWEALTH) && !keys.covers("issues"));
    // Looked up for whoever asked, and not at all for a server that takes no key.
    let opened = store.opened.lock().unwrap().clone();
    assert_eq!(opened, [alice, bob].map(|who| (who, CYBERWEALTH.into())));
}

#[tokio::test]
async fn what_is_held_is_the_requesters_own_and_never_opens_a_key() {
    let (keys, store) = connected().await;
    let held = keys.held(&person(1001)).await.unwrap().unwrap();
    assert_eq!((&*held.service, &*held.last4), (CYBERWEALTH, "_Zq9"));
    assert_eq!(keys.held(&person(2)).await.unwrap(), None);
    assert!(store.opened.lock().unwrap().is_empty());
}

#[tokio::test]
async fn forgetting_deletes_the_key() {
    let (keys, _) = connected().await;
    let alice = person(1001);
    assert_eq!(keys.forget(&person(2), None).await.unwrap(), 0);
    assert_eq!(keys.forget(&alice, Some("issues")).await.unwrap(), 0);
    assert_eq!(keys.forget(&alice, None).await.unwrap(), 1);
    assert_eq!(keys.bearer(&alice, CYBERWEALTH).await.unwrap(), None);
}

#[tokio::test]
async fn a_key_never_reaches_a_log_an_error_or_a_debug_form() {
    let logs = Logs::capture();
    let alice = person(1001);
    let (keys, _) = keys_over(MemoryKeyStore::default());
    let mut said = String::new();
    for (text, direct) in [
        (key(), true),
        (key(), false),
        (format!("{}x", key()), true),
        (key()[..40].to_owned(), true),
    ] {
        let outcome = keys.connect(&alice, &text, direct).await.unwrap();
        said += &format!("{outcome:?}");
    }
    said += &format!("{:?}", keys.held(&alice).await.unwrap());
    keys.bearer(&alice, CYBERWEALTH).await.unwrap();
    keys.forget(&alice, None).await.unwrap();

    let (failing, _) = keys_over(MemoryKeyStore {
        unreachable: true,
        ..MemoryKeyStore::default()
    });
    let error = failing.connect(&alice, &key(), true).await.unwrap_err();
    said += &format!("{error:?}");

    let logged = logs.text();
    for event in ["refused_outside_direct", "connected", "forgotten"] {
        assert!(
            logged.contains(&format!("personal_keys.{event}")),
            "{event}"
        );
    }
    for text in [said, logged] {
        assert!(
            !text.contains(&SECRET[..8]) && !text.contains("cwk_"),
            "{text}"
        );
    }
}
