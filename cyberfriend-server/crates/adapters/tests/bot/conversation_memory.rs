//! `/forget` erases the caller's own conversation, and finds it where a question was remembered.
use std::sync::Arc;

use cyberfriend_adapters::discord::bot::{
    Features,
    memory::{MEMORY_UNAVAILABLE, forget_request},
};
use cyberfriend_core::{
    app::{
        ask::AskRequest,
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
    },
    ports::answers::Answer,
    testing::{memory_store::FakeMemoryStore, reasoning::RecordingModel},
};

use crate::{
    discord::{ch, person},
    support::{ALICE, Answers, BOB, Desk, GENERAL, desk},
};

fn conversations(store: &Arc<FakeMemoryStore>) -> Arc<Conversations> {
    let model = Arc::new(RecordingModel::default());
    let summariser = ConversationSummariser::new(store.clone(), model, MemoryPolicy::default());
    Arc::new(Conversations::new(store.clone(), summariser, None).unwrap())
}

#[test]
fn forget_names_the_location_ask_remembered_under() {
    let lead = person(ALICE);
    for (channel_id, in_guild) in [(GENERAL, true), (55, false)] {
        let asked = AskRequest {
            asker: lead.clone(),
            text: "q".to_owned(),
            destination: in_guild.then(|| ch(channel_id)),
            location_id: channel_id,
        };
        let here = forget_request(lead.clone(), Some(channel_id), in_guild, false);
        assert_eq!(here.location, Some(asked.location()), "{channel_id}");
        let everywhere = forget_request(lead.clone(), Some(channel_id), in_guild, true);
        assert_eq!(everywhere.location, None, "{channel_id}");
    }
}

#[tokio::test]
async fn the_registered_forget_command_erases_the_callers_history() {
    for scope in ["here", "everywhere"] {
        let store = Arc::new(FakeMemoryStore::default());
        let answers = Answers::giving(Answer {
            consulted_channels: Some([ch(GENERAL)].into()),
            ..Answer::new("ok")
        });
        let asks = |asks: cyberfriend_core::app::ask::AskService| {
            asks.with_conversations(conversations(&store))
        };
        let desk = Desk::start(&answers, asks, |_| Features::default()).await;
        desk.mention(ALICE, "mine");
        desk.wire.nth(1).await;
        desk.mention(BOB, "theirs");
        desk.wire.nth(2).await;
        assert_eq!(store.questions(), ["mine", "theirs"]);

        desk.command(ALICE, "forget", &[("scope", scope)]);
        let note = desk.wire.nth(3).await;

        assert_eq!(store.questions(), ["theirs"], "{scope}");
        // What somebody erases is nobody else's business.
        assert!(note.ephemeral);
        assert_eq!(desk.deferrals(), [true]);
        assert!(note.content.contains("forgotten"));
    }
}

#[tokio::test]
async fn without_a_memory_there_is_nothing_to_forget() {
    let desk = desk(&Answers::saying("ok")).await;
    desk.command(ALICE, "forget", &[("scope", "here")]);
    assert_eq!(desk.only().await.content, MEMORY_UNAVAILABLE);
}
