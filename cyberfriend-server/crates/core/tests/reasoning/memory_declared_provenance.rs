//! Answers that read no channel, or read known ones, say so, and are remembered.
//!
//! A turn whose answer does not say what it consulted is refused. Two answer services never said, so
//! their turns were silently never remembered and a follow-up had nothing to refer back to.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        asks::{
            model::AskPolicy,
            obligations::{NOTHING_OUTSTANDING, ObligationService},
        },
        self_description::{Capabilities, SelfDescriptionAnswerService},
    },
    domain::identity::{Channels, Viewer},
    ports::{
        answers::{Answer, AnswerService},
        memory::{ConversationLocation, Recollection},
    },
    testing::{
        ask_store::FakeAskStore,
        builders::{ask, bob, open_channel, viewer},
        memory_store::FakeMemoryStore,
        reasoning::{RecordingModel, question},
    },
};

use crate::{conversation_memory::conversations, trace_features::Unreachable};

fn bob_in_the_open() -> Viewer {
    viewer(bob(), [open_channel()])
}

async fn is_remembered(answer: &Answer) -> bool {
    let store = Arc::new(FakeMemoryStore::default());
    let here = ConversationLocation {
        platform: "discord".into(),
        platform_location_id: 99,
        direct: true,
    };
    let memory = conversations(&store, Arc::new(RecordingModel::default()), (2, 3));
    let nothing = Recollection::default();
    let viewer = bob_in_the_open();
    let stored = memory.remember(&viewer, &here, "q", answer, &nothing);
    stored.await && store.turns.lock().len() == 1
}

#[tokio::test]
async fn the_capability_description_is_remembered() {
    let front = SelfDescriptionAnswerService::new(Arc::new(Unreachable), Capabilities::default());
    let answer = front.answer(&question("what can you do?")).await.unwrap();
    assert_eq!(answer.consulted_channels, Some(Channels::new()));
    assert!(is_remembered(&answer).await);
}

async fn obligations(store: FakeAskStore) -> Answer {
    let service = ObligationService::new(Arc::new(store), AskPolicy::default());
    let answer = service.what_i_need_to_do(&bob_in_the_open(), 10).await;
    answer.unwrap()
}

#[tokio::test]
async fn outstanding_obligations_are_remembered_with_their_channels() {
    let answer = obligations(FakeAskStore::holding([ask(1)])).await;
    assert_ne!(answer.text, NOTHING_OUTSTANDING);
    assert_eq!(answer.consulted_channels, Some([open_channel()].into()));
    assert!(is_remembered(&answer).await);
}

#[tokio::test]
async fn nothing_outstanding_is_remembered_against_the_channels_searched() {
    let answer = obligations(FakeAskStore::default()).await;
    assert_eq!(answer.text, NOTHING_OUTSTANDING);
    assert_eq!(answer.consulted_channels, Some([open_channel()].into()));
    assert!(is_remembered(&answer).await);
}
