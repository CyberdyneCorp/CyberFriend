//! Answering obligation questions from records rather than from resemblance.
use std::{collections::BTreeMap, sync::Arc};

use chrono::TimeDelta;
use cyberfriend_core::{
    app::asks::{
        model::{Addressee, Ask, AskKind, AskPolicy, AskStatus},
        obligations::{
            NOTHING_OUTSTANDING, OBLIGATIONS_LIMIT, ObligationService, discord_message_url,
        },
    },
    domain::identity::{ChannelRef, PersonRef, Viewer},
    ports::answers::Answer,
    testing::{
        Shared,
        ask_store::FakeAskStore,
        builders::{
            alice, ask, ask_of, bob, cara, message, open_channel, private_channel, t0, viewer,
        },
    },
};

fn store_with(asks: impl IntoIterator<Item = Ask>) -> FakeAskStore {
    let asks: Vec<_> = asks.into_iter().collect();
    let source = |ask: &Ask| {
        let id = ask.source_message_id;
        let content = "can you review the migration?";
        (id, message(id, ask.requester.clone(), content))
    };
    let messages: BTreeMap<_, _> = asks.iter().map(source).collect();
    FakeAskStore {
        messages: Shared::new(messages),
        ..FakeAskStore::holding(asks)
    }
}

fn service(store: FakeAskStore) -> ObligationService {
    ObligationService::new(Arc::new(store), AskPolicy::default())
}

fn reading(channels: &[ChannelRef]) -> Viewer {
    viewer(bob(), channels.iter().cloned())
}

async fn asked_of_bob(store: FakeAskStore) -> Answer {
    service(store)
        .asked_of_me(&reading(&[open_channel()]), None, None, OBLIGATIONS_LIMIT)
        .await
        .unwrap()
}

async fn what_bob_needs_to_do(service: ObligationService) -> Answer {
    service
        .what_i_need_to_do(&reading(&[open_channel()]), OBLIGATIONS_LIMIT)
        .await
        .unwrap()
}

fn cited(answer: &Answer) -> Vec<i64> {
    answer.citations.iter().map(|c| c.message_id).collect()
}

fn promise_of(person: PersonRef) -> Ask {
    Ask {
        requester: person.clone(),
        ..ask_of(12, AskKind::Commitment, Addressee::Person(person))
    }
}

#[tokio::test]
async fn what_was_asked_of_me_returns_asks_addressed_to_me() {
    let of_cara = ask_of(11, AskKind::Request, Addressee::Person(cara()));
    let answer = asked_of_bob(store_with([ask(10), of_cara])).await;
    assert_eq!(cited(&answer), [10]);
}

#[tokio::test]
async fn the_period_is_applied() {
    let old = Ask {
        asked_at: t0() - TimeDelta::days(30),
        ..ask(11)
    };
    let yesterday = Some(t0() - TimeDelta::days(1));
    let answer = service(store_with([ask(10), old]))
        .asked_of_me(&reading(&[open_channel()]), yesterday, None, 50)
        .await
        .unwrap();
    assert_eq!(cited(&answer), [10]);
}

/// They are things I said, not things anybody asked of me.
#[tokio::test]
async fn what_was_asked_of_me_excludes_my_own_commitments() {
    let answer = asked_of_bob(store_with([promise_of(bob())])).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
}

#[tokio::test]
async fn what_i_need_to_do_includes_my_commitments() {
    let promise = Ask {
        text: "push the fix tonight".into(),
        ..promise_of(bob())
    };
    let answer = what_bob_needs_to_do(service(store_with([ask(10), promise]))).await;
    assert_eq!(cited(&answer), [10, 12]);
    assert_eq!(
        answer.text,
        "2 outstanding:\n\
         1. 2026-09-10: 1 asked you to review the migration [1]\n\
         2. 2026-09-10: you said you would push the fix tonight [2]"
    );
}

/// Not an abstention: "nothing" is the true answer to the question.
#[tokio::test]
async fn nothing_outstanding_is_a_successful_answer() {
    let answer = what_bob_needs_to_do(service(FakeAskStore::default())).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert!(!answer.abstained);
    assert_eq!(answer.citations, []);
    // Declared, or conversation memory refuses to store the turn.
    assert_eq!(answer.consulted_channels, Some([open_channel()].into()));
}

#[tokio::test]
async fn every_reported_ask_carries_a_citation() {
    let service = service(store_with([ask(10), ask(11)])).with_message_url(discord_message_url(5));
    let answer = what_bob_needs_to_do(service).await;

    assert_eq!(answer.citations.len(), 2);
    for (index, citation) in (1..).zip(&answer.citations) {
        let id = citation.message_id;
        assert_eq!(
            citation.url,
            format!("https://discord.com/channels/5/100/{id}")
        );
        assert!(!citation.excerpt.is_empty());
        // Every reported line points at the citation that backs it.
        assert!(answer.text.contains(&format!("[{index}]")));
    }
}

/// A citation exists so the model's claim can be checked against the words.
#[tokio::test]
async fn the_citation_quotes_the_source_not_the_extraction() {
    let answer = what_bob_needs_to_do(service(store_with([ask(10)]))).await;
    assert_eq!(answer.citations[0].excerpt, "can you review the migration?");
}

#[tokio::test]
async fn asks_in_unreadable_channels_are_not_returned() {
    let private = Ask {
        channel: private_channel(),
        ..ask(10)
    };
    let answer = what_bob_needs_to_do(service(store_with([private]))).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
}

/// A count that includes them reports the conversation exists.
#[tokio::test]
async fn asks_in_unreadable_channels_are_not_counted() {
    let private = Ask {
        channel: private_channel(),
        ..ask(10)
    };
    let service = service(store_with([private, ask(11)]));
    for (channels, count) in [
        (vec![open_channel()], 1),
        (vec![open_channel(), private_channel()], 2),
    ] {
        let viewer = reading(&channels);
        assert_eq!(service.outstanding_count(&viewer).await.unwrap(), count);
    }
}

#[tokio::test]
async fn a_viewer_with_no_channels_sees_nothing() {
    let service = service(store_with([ask(10)]));
    assert_eq!(service.outstanding_count(&reading(&[])).await.unwrap(), 0);
}

#[tokio::test]
async fn low_confidence_asks_are_not_presented_as_obligations() {
    let weak = Ask {
        confidence: 0.3,
        ..ask(10)
    };
    let answer = what_bob_needs_to_do(service(store_with([weak]))).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
}

#[tokio::test]
async fn answered_asks_are_not_reported() {
    let done = Ask {
        status: AskStatus::Answered,
        ..ask(10)
    };
    let answer = what_bob_needs_to_do(service(store_with([done]))).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
}

/// Ageing hides nothing; it is exactly what the person is asking about.
#[tokio::test]
async fn a_stale_ask_is_still_reported_and_labelled() {
    let stale = Ask {
        status: AskStatus::Stale,
        ..ask(10)
    };
    let answer = what_bob_needs_to_do(service(store_with([stale]))).await;
    assert_eq!(answer.citations.len(), 1);
    assert!(answer.text.contains("(stale)"));
}

#[tokio::test]
async fn an_ask_whose_source_was_deleted_is_not_reported() {
    let store = store_with([ask(10)]);
    store.deleted.lock().insert(10);
    let service = service(store);
    let bob = reading(&[open_channel()]);
    assert_eq!(service.outstanding_count(&bob).await.unwrap(), 0);
    assert_eq!(
        what_bob_needs_to_do(service).await.text,
        NOTHING_OUTSTANDING
    );
}

/// A full page is all that was read, not all there is.
#[tokio::test]
async fn an_answer_cut_at_its_limit_says_it_is_partial() {
    let service = service(store_with([ask(10), ask(11)]));
    let bob = reading(&[open_channel()]);
    assert_eq!(alice(), ask(10).requester);
    for (limit, partial) in [(1, true), (2, true), (3, false)] {
        let answer = service.what_i_need_to_do(&bob, limit).await.unwrap();
        assert_eq!(answer.partial, partial, "limit {limit}");
    }
}
