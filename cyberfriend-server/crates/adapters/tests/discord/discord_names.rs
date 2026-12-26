//! Naming the people the corpus only knows by account id.
use async_trait::async_trait;
use cyberfriend_adapters::discord::{
    model::{Author, User},
    names::{MAX_NAMED_PER_RUN, PeopleNames, UserDirectory, name_people},
    rest::{Rest, RestError},
};
use cyberfriend_core::{domain::identity::PersonRef, testing::Shared};

use crate::support::{GUILD, capture_logs, logged, person};

const MEMBER: i64 = 10;
const LEFT: i64 = 20;
const DELETED: i64 = 30;

#[derive(Default)]
struct Store {
    unnamed: Vec<PersonRef>,
    broken: bool,
    named: Shared<Vec<(i64, String)>>,
}

#[async_trait]
impl PeopleNames for Store {
    async fn unnamed_people(&self, limit: usize) -> anyhow::Result<Vec<PersonRef>> {
        anyhow::ensure!(!self.broken, "database down");
        Ok(self.unnamed.iter().take(limit).cloned().collect())
    }

    async fn resolve_person(&self, person: &PersonRef, display_name: &str) -> anyhow::Result<i64> {
        self.named
            .lock()
            .push((person.platform_user_id, display_name.to_owned()));
        Ok(1)
    }
}

/// A member cache holding one person, and a user lookup for one who left.
#[derive(Default)]
struct Directory {
    fetched: Shared<Vec<i64>>,
}

#[async_trait]
impl UserDirectory for Directory {
    fn member(&self, guild_id: i64, user_id: i64) -> Option<Author> {
        let user = User {
            id: MEMBER,
            name: "ed".to_owned(),
            global_name: Some("Edvane".to_owned()),
            ..User::default()
        };
        let known = (guild_id, user_id) == (GUILD, MEMBER);
        known.then_some(Author {
            user,
            nick: Some("ed".to_owned()),
        })
    }

    async fn fetch_user(&self, user_id: i64) -> Rest<User> {
        self.fetched.lock().push(user_id);
        if user_id == LEFT {
            return Ok(User {
                id: LEFT,
                name: "bea_old".to_owned(),
                ..User::default()
            });
        }
        let message = "Unknown User".to_owned();
        Err(RestError::Refused {
            status: 404,
            code: 10013,
            message,
        })
    }
}

#[tokio::test]
async fn members_and_former_members_are_named_and_the_rest_left_alone() {
    let unnamed = [MEMBER, LEFT, DELETED].map(person).to_vec();
    let (store, directory) = (
        Store {
            unnamed,
            ..Store::default()
        },
        Directory::default(),
    );

    assert_eq!(
        name_people(&directory, &store, GUILD, MAX_NAMED_PER_RUN).await,
        2
    );

    let named = [(MEMBER, "Edvane".to_owned()), (LEFT, "bea_old".to_owned())];
    assert_eq!(store.named.get(), named);
    assert_eq!(
        directory.fetched.get(),
        [LEFT, DELETED],
        "the member cache answers first"
    );
}

#[tokio::test]
async fn a_store_failure_is_logged_and_never_raised() {
    capture_logs();
    let store = Store {
        broken: true,
        ..Store::default()
    };
    assert_eq!(
        name_people(&Directory::default(), &store, GUILD, MAX_NAMED_PER_RUN).await,
        0
    );
    assert!(logged().contains("ingest.naming_failed"));
}
