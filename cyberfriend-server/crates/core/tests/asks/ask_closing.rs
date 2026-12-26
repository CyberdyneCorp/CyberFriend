//! Closing an obligation by an acknowledging reaction.
//!
//! An ask that can be extracted and never closed makes the feature worse than useless: a list that
//! only grows is one people stop reading. The other route, the addressee's own word, is in
//! `asks_corrections`.
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_core::{
    app::asks::{
        model::{Addressee, Ask, AskKind, AskPolicy, AskStatus, ClosedBy},
        state::{ACKNOWLEDGING_REACTIONS, AskStateService, canonical_reaction, is_acknowledging},
    },
    domain::identity::PersonRef,
    testing::{
        ask_store::FakeAskStore,
        builders::{alice, ask, ask_of, bob, cara, message, t0},
    },
};

const SOURCE: i64 = 10;

fn later() -> DateTime<Utc> {
    t0() + TimeDelta::minutes(5)
}

/// A store with one ask in it, and its state service.
struct Reactions {
    store: Arc<FakeAskStore>,
    state: AskStateService,
}

impl Reactions {
    fn on(ask: Ask) -> Self {
        let store = Arc::new(FakeAskStore::holding([ask]));
        let asked = message(SOURCE, alice(), "can you review the migration?");
        store.messages.lock().insert(SOURCE, asked);
        Self {
            state: AskStateService::new(store.clone(), AskPolicy::default()),
            store,
        }
    }

    async fn react(&self, person: PersonRef, emoji: &str) {
        let recorded = self.state.record_reaction(SOURCE, &person, emoji, later());
        recorded.await.unwrap();
    }

    async fn refresh(&self) -> Ask {
        self.state
            .refresh(t0() + TimeDelta::hours(1))
            .await
            .unwrap();
        self.store.all().remove(0)
    }
}

#[tokio::test]
async fn the_addressees_tick_closes_the_ask() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(bob(), "✅").await;

    let closed = reactions.refresh().await;
    assert_eq!(closed.status, AskStatus::Answered);
    assert_eq!(closed.closed_by, Some(ClosedBy::Reaction));
    assert_eq!(closed.closed_at, Some(later()));
}

#[tokio::test]
async fn somebody_elses_tick_is_their_opinion_about_somebody_elses_work() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(cara(), "✅").await;
    assert_eq!(reactions.refresh().await.status, AskStatus::Open);
}

#[tokio::test]
async fn the_requesters_own_tick_does_not_close_what_they_asked_for() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(alice(), "✅").await;
    assert_eq!(reactions.refresh().await.status, AskStatus::Open);
}

/// Eyes means somebody is looking, which is the opposite of finished; and this must not become a
/// general record of who reacted to what.
#[tokio::test]
async fn a_reaction_that_acknowledges_nothing_is_never_stored() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(bob(), "👀").await;
    reactions.react(bob(), "🎉").await;

    assert!(reactions.store.reactions.get().is_empty());
    assert_eq!(reactions.refresh().await.status, AskStatus::Open);
}

#[tokio::test]
async fn the_same_reaction_twice_is_one_close() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(bob(), "✅").await;
    let first = reactions.refresh().await;

    reactions.react(bob(), "✅").await;
    assert_eq!(first.status, AskStatus::Answered);
    assert_eq!(reactions.refresh().await, first);
}

/// One member clearing a group obligation hides it from the rest.
#[tokio::test]
async fn a_reaction_on_a_group_ask_closes_nothing() {
    let group = Addressee::Group("the platform team".into());
    let reactions = Reactions::on(ask_of(SOURCE, AskKind::Request, group));
    reactions.react(bob(), "✅").await;
    assert_eq!(reactions.refresh().await.status, AskStatus::Open);
}

/// U+FE0F only asks for the emoji rendering of the same character, and which spelling arrives
/// depends on the client that sent it.
#[test]
fn a_reaction_is_recognised_whichever_way_it_is_spelled() {
    for spelling in ["☑️", "☑", " ✅ ", "✔️", "✔"] {
        assert!(is_acknowledging(spelling), "{spelling:?}");
    }
}

/// The closing statement compares the stored emoji against exactly `ACKNOWLEDGING_REACTIONS`. A row
/// kept in the other spelling would sit there for ever and close nothing.
#[tokio::test]
async fn a_reaction_is_stored_as_the_form_the_closing_statement_matches() {
    let reactions = Reactions::on(ask(SOURCE));
    reactions.react(bob(), "☑").await;

    let (_, stored) = reactions.store.reactions.get().remove(0);
    assert!(ACKNOWLEDGING_REACTIONS.contains(&stored.emoji));
    assert_eq!(canonical_reaction("☑"), Some("☑️"));
}

/// Eyes is the one people reach for first.
#[test]
fn the_acknowledging_set_is_the_one_the_spec_names() {
    assert!(!is_acknowledging("👀"));
    assert_eq!(canonical_reaction("🎉"), None);
}
