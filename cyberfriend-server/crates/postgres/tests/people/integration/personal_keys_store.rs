//! Connected-app keys on real PostgreSQL: sealed at rest, bound to their person, purged with them.
//!
//! `purge_person_derived` deletes them, so opting out and "Delete everything" remove the key in the
//! same transaction as the rest, and a key saved by an opted-out person is dropped by a trigger.
use chrono::NaiveDate;
use cyberfriend_core::{
    admin::oidc::crypto::TokenCipher,
    app::personal_keys::{CYBERWEALTH, PersonalKeyStore},
    domain::identity::PersonRef,
    ports::privacy::PrivacyStore,
};
use cyberfriend_postgres::{
    personal_keys_postgres::{PostgresPersonalKeyStore, UnusableSecretsKey, secrets_cipher},
    privacy_postgres::PostgresPrivacyStore,
};

use crate::{
    seeds::{discord, opt_out, person_id, purge},
    support::TestDatabase,
};

const SECRET: &str = "a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
const KEY: &str = "cwk_live_ABCDEFGHJK_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_a1B2-c3D4_Zq9";
const OTHER_KEY: &str = "cwk_live_ZZZZZZZZZZ_9qZ_4D3c-2B1a_4D3c-2B1a_4D3c-2B1a_4D3c-2B1a";
const SECRETS_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const ROTATED: &str = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=";

/// `KEY` of person 1, sealed under `SECRETS_KEY` by the Python release.
const SEALED_BY_PYTHON: &str = "685ac1828081aa3666cf2f5f6003d9e1f530aa0d0beaf8d4bf9b0ac203bc7736\
                                f01374c1108a9d9f93fd87e90750bd32f9b59d7408d6fa0840fdc2df96cec6eb\
                                721052f406d4753cd2ffe891b0a21bb1572923f9d9cd6561292d9b";

fn alice() -> PersonRef {
    discord(8201)
}

fn bob() -> PersonRef {
    discord(8202)
}

const HERE: Option<&str> = Some("https://cyberwealth.example:443");
const ELSEWHERE: Option<&str> = Some("https://attacker.example:443");

fn build(db: &TestDatabase, secrets_key: &str, address: Option<&str>) -> PostgresPersonalKeyStore {
    let cipher = secrets_cipher(secrets_key).unwrap();
    PostgresPersonalKeyStore::new(db.pool(), cipher, address.map(str::to_owned))
}

fn store_under(db: &TestDatabase, secrets_key: &str) -> PostgresPersonalKeyStore {
    build(db, secrets_key, HERE)
}

/// Keys for a server at `address`.
fn store_at(db: &TestDatabase, address: Option<&str>) -> PostgresPersonalKeyStore {
    build(db, SECRETS_KEY, address)
}

fn store(db: &TestDatabase) -> PostgresPersonalKeyStore {
    store_at(db, HERE)
}

async fn sealed(db: &TestDatabase) -> Vec<u8> {
    db.value("SELECT ciphertext FROM person_secret").await
}

async fn save(keys: &PostgresPersonalKeyStore, person: &PersonRef, key: &str) {
    let held = keys.save(person, CYBERWEALTH, key).await.unwrap();
    assert!(held.is_some());
}

async fn key_of(keys: &PostgresPersonalKeyStore, person: &PersonRef) -> Option<String> {
    keys.key_for(person, CYBERWEALTH).await.unwrap()
}

async fn last_four_of(keys: &PostgresPersonalKeyStore, person: &PersonRef) -> Option<String> {
    let held = keys.held(person, CYBERWEALTH).await.unwrap();
    held.map(|held| {
        assert_eq!(held.service, CYBERWEALTH);
        held.last4
    })
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    let mut windows = haystack.windows(needle.len());
    windows.any(|window| window == needle.as_bytes())
}

#[tokio::test]
async fn the_key_is_stored_sealed_and_read_back_by_its_owner() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    let held = keys.save(&alice(), CYBERWEALTH, KEY).await.unwrap();
    assert_eq!(held.unwrap().last4, "_Zq9");

    let rows: Vec<(String, Vec<u8>, String)> =
        sqlx::query_as("SELECT kind, ciphertext, last4 FROM person_secret")
            .fetch_all(&*db)
            .await
            .unwrap();
    let [(kind, ciphertext, last4)] = rows.as_slice() else {
        panic!("{} rows", rows.len());
    };
    assert_eq!((kind.as_str(), last4.as_str()), (CYBERWEALTH, "_Zq9"));
    assert!(!contains(ciphertext, KEY) && !contains(ciphertext, SECRET));
    assert_eq!(key_of(&keys, &alice()).await.as_deref(), Some(KEY));
    assert_eq!(key_of(&keys, &bob()).await, None);
}

#[tokio::test]
async fn connecting_again_replaces_the_key() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &alice(), OTHER_KEY).await;
    assert_eq!(db.count("person_secret").await, 1);
    assert_eq!(key_of(&keys, &alice()).await.as_deref(), Some(OTHER_KEY));
}

/// The person id is associated data: a copied row is not Bob's bearer.
#[tokio::test]
async fn a_ciphertext_moved_to_another_person_does_not_open() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &bob(), OTHER_KEY).await;
    db.run(format!(
        "UPDATE person_secret SET ciphertext = \
         (SELECT ciphertext FROM person_secret WHERE person_id = {}) WHERE person_id = {}",
        person_id(&db, &alice()).await,
        person_id(&db, &bob()).await
    ))
    .await;
    assert_eq!(key_of(&keys, &bob()).await, None);
    assert_eq!(key_of(&keys, &alice()).await.as_deref(), Some(KEY));
}

/// Nor is a row relabelled as another service's key opened for that service.
#[tokio::test]
async fn a_ciphertext_under_another_kind_does_not_open() {
    let cipher = secrets_cipher(SECRETS_KEY).unwrap();
    let sealed = cipher.seal(KEY, "person_secret:1:cyberwealth");
    assert!(cipher.open(&sealed, "person_secret:1:other").is_err());
}

#[tokio::test]
async fn a_rotated_secrets_key_reads_no_key() {
    let db = TestDatabase::new().await;
    save(&store(&db), &alice(), KEY).await;
    let rotated = store_under(&db, ROTATED);
    assert_eq!(key_of(&rotated, &alice()).await, None);
}

/// An admin who points `cyberwealth` elsewhere does not get people's keys there. Moving it back makes
/// them usable again: nothing was rewritten meanwhile.
#[tokio::test]
async fn a_key_is_not_opened_for_a_server_at_another_address() {
    let db = TestDatabase::new().await;
    save(&store(&db), &alice(), KEY).await;
    let before = sealed(&db).await;
    for address in [ELSEWHERE, None] {
        assert_eq!(key_of(&store_at(&db, address), &alice()).await, None);
    }
    assert_eq!(sealed(&db).await, before);
    assert_eq!(key_of(&store(&db), &alice()).await.as_deref(), Some(KEY));
}

/// Keys from before the address was sealed in keep working, and only here.
#[tokio::test]
async fn a_key_saved_without_an_address_is_bound_by_its_first_use() {
    let db = TestDatabase::new().await;
    save(&store_at(&db, None), &alice(), KEY).await;
    let unbound = sealed(&db).await;
    assert_eq!(key_of(&store(&db), &alice()).await.as_deref(), Some(KEY));

    assert_ne!(sealed(&db).await, unbound);
    assert_eq!(
        last_four_of(&store(&db), &alice()).await.as_deref(),
        Some("_Zq9")
    );
    assert_eq!(key_of(&store(&db), &alice()).await.as_deref(), Some(KEY));
    assert_eq!(key_of(&store_at(&db, ELSEWHERE), &alice()).await, None);
}

#[tokio::test]
async fn binding_leaves_a_key_replaced_meanwhile_alone() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&store_at(&db, None), &alice(), KEY).await;
    let unbound = sealed(&db).await;
    save(&keys, &alice(), OTHER_KEY).await;
    let person = person_id(&db, &alice()).await;
    keys.reseal(person, CYBERWEALTH, &unbound, KEY)
        .await
        .unwrap();
    assert_eq!(key_of(&keys, &alice()).await.as_deref(), Some(OTHER_KEY));
}

#[tokio::test]
async fn forget_deletes_only_the_askers_key() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &bob(), OTHER_KEY).await;
    assert_eq!(keys.forget(&alice(), None).await.unwrap(), 1);
    assert_eq!(key_of(&keys, &alice()).await, None);
    assert_eq!(key_of(&keys, &bob()).await.as_deref(), Some(OTHER_KEY));
}

/// Under a secrets key that cannot open it, the key is still shown held: "what do you know about
/// me?" never decrypts to list it.
#[tokio::test]
async fn held_reads_the_last_four_without_opening_the_key() {
    let db = TestDatabase::new().await;
    save(&store(&db), &alice(), KEY).await;
    let unopenable = store_under(&db, ROTATED);
    let last_four = last_four_of(&unopenable, &alice()).await;
    assert_eq!(last_four.as_deref(), Some("_Zq9"));
    assert_eq!(key_of(&unopenable, &alice()).await, None);
    assert_eq!(last_four_of(&unopenable, &bob()).await, None);
}

#[tokio::test]
async fn held_follows_a_replaced_key() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &alice(), OTHER_KEY).await;
    let last_four = last_four_of(&keys, &alice()).await;
    assert_eq!(last_four.as_deref(), Some("2B1a"));
}

#[tokio::test]
async fn forgetting_one_service_deletes_only_the_askers_key() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &bob(), OTHER_KEY).await;
    for removed in [1, 0] {
        let forgotten = keys.forget(&alice(), Some(CYBERWEALTH)).await;
        assert_eq!(forgotten.unwrap(), removed);
    }
    assert_eq!(last_four_of(&keys, &alice()).await, None);
    assert_eq!(key_of(&keys, &bob()).await.as_deref(), Some(OTHER_KEY));
}

#[tokio::test]
async fn opting_out_deletes_the_key_and_refuses_a_new_one() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    opt_out(&db, &alice()).await;
    assert_eq!(db.count("person_secret").await, 0);
    let refused = keys.save(&alice(), CYBERWEALTH, KEY).await.unwrap();
    assert_eq!(refused, None);
    assert_eq!(db.count("person_secret").await, 0);
}

/// Erasure calls `purge_person_derived` directly, without an opt-out row.
#[tokio::test]
async fn delete_everything_purges_the_key_and_only_theirs() {
    let db = TestDatabase::new().await;
    let keys = store(&db);
    save(&keys, &alice(), KEY).await;
    save(&keys, &bob(), OTHER_KEY).await;
    purge(&db, &alice()).await;
    let owners: Vec<i64> = db.values("SELECT person_id FROM person_secret").await;
    assert_eq!(owners, [person_id(&db, &bob()).await]);
}

#[tokio::test]
async fn privacy_lists_the_key_by_its_last_four_characters() {
    let db = TestDatabase::new().await;
    save(&store(&db), &alice(), KEY).await;
    let month = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    let inventory = PostgresPrivacyStore::new(db.pool())
        .inventory(&alice(), &[], month)
        .await
        .unwrap();
    let held: Vec<_> = inventory
        .keys
        .iter()
        .map(|key| (key.service.as_str(), key.last4.as_str()))
        .collect();
    assert_eq!(held, [(CYBERWEALTH, "_Zq9")]);
    assert_eq!(inventory.summary().keys, 1);
}

// --- what the Python release sealed -------------------------------------------------

/// Through the store: the row is as the Python release left it.
#[tokio::test]
async fn a_key_sealed_by_the_python_release_opens_for_its_owner_only() {
    let db = TestDatabase::new().await;
    for (id, person) in [(1, alice()), (2, bob())] {
        db.run(format!(
            "INSERT INTO person (id, display_name) VALUES ({id}, 'p'); \
             INSERT INTO person_platform_id (platform, platform_user_id, person_id) \
             VALUES ('discord', {}, {id}); \
             INSERT INTO person_secret (person_id, kind, ciphertext, last4) \
             VALUES ({id}, 'cyberwealth', '\\x{SEALED_BY_PYTHON}', '_Zq9')",
            person.platform_user_id
        ))
        .await;
    }
    let keys = store(&db);
    assert_eq!(key_of(&keys, &alice()).await.as_deref(), Some(KEY));
    assert_eq!(key_of(&keys, &bob()).await, None);
}

#[test]
fn associated_data_is_what_the_python_release_used() {
    let cipher = secrets_cipher(SECRETS_KEY).unwrap();
    // The largest ids and text outside ASCII are written the same way.
    for (sealed, context, plain) in [
        (SEALED_BY_PYTHON, "person_secret:1:cyberwealth", KEY),
        (
            "43797e81323a50457d7801aa48e96f982d599535ef2834a11eb74d007ccfee61\
             8643dd81fdde6c029ee16cc8f2cbe9a007c25b36da89cd017c3ae32f01ea2d9e\
             bb979558c94d8c68b487c8a67bd3b813cc63cbf0f6415a4b4d85a7",
            "person_secret:9007199254740993:cyberwealth",
            KEY,
        ),
        (
            "4521c9692e264e14330647aaaee31dd4f8b4948b8057224ec64b94420fceb9d0\
             bf791bcd94b10b6dc285f7",
            "person_secret:1:other",
            "chave-ç-日本",
        ),
    ] {
        let sealed = hex::decode(sealed).unwrap();
        assert_eq!(cipher.open(&sealed, context).as_deref(), Ok(plain));
        for other in [
            "person_secret:2:cyberwealth",
            "person_secret:1:",
            "cyberwealth",
            "",
        ] {
            assert!(cipher.open(&sealed, other).is_err(), "{context} as {other}");
        }
        let rotated = secrets_cipher(ROTATED).unwrap();
        assert!(rotated.open(&sealed, context).is_err());
    }
}

/// Every form of the variable the Python release read, and what it refused.
#[test]
fn the_secrets_key_is_read_as_the_python_release_reads_it() {
    let key = "4OHi4+Tl5ufo6err7O3u7/Dx8vP09fb3+Pn6+/z9/v8=";
    let sealed = hex::decode("0bb0b696361529ebf4b5ff9d1cd0a1e1933cac2d25616ba98b99a4ac32").unwrap();
    let opens = |cipher: TokenCipher| cipher.open(&sealed, "person_secret:1:x");
    for form in [
        key.to_owned(),
        key.replace('+', "-").replace('/', "_"),
        key.trim_end_matches('=').to_owned(),
        format!(" {key}\n"),
        format!("{}\n{}", &key[..10], &key[10..]),
        format!("{}!{}", &key[..10], &key[10..]),
        format!("{key}AAAA"),
    ] {
        let opened = opens(secrets_cipher(&form).unwrap());
        assert_eq!(opened.as_deref(), Ok("k"), "{form:?}");
    }
    for (form, expected) in [
        ("", UnusableSecretsKey::WrongLength),
        ("AAAA", UnusableSecretsKey::WrongLength),
        ("A", UnusableSecretsKey::NotBase64),
        ("not base64!", UnusableSecretsKey::NotBase64),
    ] {
        assert_eq!(secrets_cipher(form).err(), Some(expected), "{form:?}");
    }
}
