//! What opting out does to MCP tokens. The rest of the Python file is in `cyberfriend-postgres`.
use cyberfriend_core::{
    app::tokens::{TokenDirectory, TokenStore},
    domain::identity::PersonRef,
};
use cyberfriend_server::mcp::auth::PostgresTokenStore;

use crate::{
    database::TestDatabase,
    support::{alice, bob},
};

async fn known_people() -> (TestDatabase, PostgresTokenStore) {
    let db = TestDatabase::new().await;
    db.person(&alice(), "Alice").await;
    db.person(&bob(), "Bob").await;
    let tokens = PostgresTokenStore::new(db.pool());
    (db, tokens)
}

#[tokio::test]
async fn opting_out_removes_the_persons_mcp_tokens() {
    let (db, tokens) = known_people().await;
    let alices = tokens.issue(&alice(), "laptop").await.unwrap();
    let bobs = tokens.issue(&bob(), "desktop").await.unwrap();

    db.opt_out(&alice()).await;

    assert_eq!(tokens.person_for_token(&alices.token).await.unwrap(), None);
    let person = tokens.person_for_token(&bobs.token).await.unwrap();
    assert_eq!(person, Some(bob()));
    let theirs = format!(
        "mcp_token WHERE platform_user_id = {}",
        alice().platform_user_id
    );
    assert_eq!(db.count(&theirs).await, 0);
}

/// Neither `issue` nor `rotate` has a guard, so an operator may hand out a token afterwards. It
/// must not work.
#[tokio::test]
async fn a_token_issued_after_the_opt_out_never_authenticates() {
    let (db, tokens) = known_people().await;
    db.opt_out(&alice()).await;

    let issued = tokens.issue(&alice(), "late").await.unwrap();
    assert_eq!(tokens.person_for_token(&issued.token).await.unwrap(), None);
    let rotated = tokens.rotate(&alice(), "later").await.unwrap();
    assert_eq!(tokens.person_for_token(&rotated.token).await.unwrap(), None);

    let bobs = tokens.issue(&bob(), "desktop").await.unwrap();
    let person = tokens.person_for_token(&bobs.token).await.unwrap();
    assert_eq!(person, Some(bob()));
}

/// The check goes through the person's row, and somebody without one has not opted out.
#[tokio::test]
async fn a_token_for_somebody_never_seen_still_authenticates() {
    let db = TestDatabase::new().await;
    let tokens = PostgresTokenStore::new(db.pool());
    let stranger = PersonRef::new("discord", 8199);
    let issued = tokens.issue(&stranger, "").await.unwrap();
    let person = tokens.person_for_token(&issued.token).await.unwrap();
    assert_eq!(person, Some(stranger));
}

#[tokio::test]
async fn tokens_are_stored_as_hashes_and_listed_while_they_live() {
    let (db, tokens) = known_people().await;
    let first = tokens.issue(&alice(), "laptop").await.unwrap();
    let second = tokens.issue(&alice(), "phone").await.unwrap();
    let bobs = tokens.issue(&bob(), "").await.unwrap();

    let rows: Vec<String> = db.values("SELECT t::text FROM mcp_token t").await;
    let rows = rows.join("\n");
    for issued in [&first, &second, &bobs] {
        assert!(rows.contains(&issued.token_hash));
        assert!(!rows.contains(&issued.token));
        assert!(!rows.contains(&issued.token["cfm_".len()..]));
    }

    assert_eq!(tokens.revoke(&alice()).await.unwrap(), 2);
    assert_eq!(tokens.revoke(&alice()).await.unwrap(), 0);
    let live = tokens.active_tokens().await.unwrap();
    let live: Vec<_> = live.into_iter().map(|record| record.token_hash).collect();
    assert_eq!(live, [bobs.token_hash]);
}
