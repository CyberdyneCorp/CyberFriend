//! What reaches an answer: memory, facts, the routes before the search, the notice, the confirmation.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::app::{
    authorization::ToolEffect,
    reasoning::{
        capabilities::MissingCapabilityError,
        features::{CORPUS_CATCHUP, CORPUS_SAID_BY},
        ports::{
            ChatModel, JsonCompletion, TextCompletion, ToolCall, ToolCapableChat, ToolCompletion,
            ToolDefinition,
        },
    },
};
use cyberfriend_server::composition::Edges;
use http::Method;
use serde_json::{Value, json};

use super::{edges_over, said, seeded};
use crate::{
    running::{ALICE, running, until},
    support::{
        Chat, FakeSession, Fakes, GENERAL, LEAD, LEADERSHIP, STAFF, TRACED, Web, arguments, tool,
    },
};

const DEPLOY: &str = "what happened with the deploy?";

/// Both are kept in the database, and the second question is answered with the first in mind.
#[tokio::test]
async fn the_bot_process_remembers_the_conversation_and_what_a_person_says_of_themselves() {
    let db = seeded().await;
    said(&db, 10, GENERAL, "the deploy was rolled back at noon").await;
    let chat = Arc::new(Chat::default());
    let edges = Edges {
        chat: chat.clone(),
        ..edges_over(&db)
    };
    let bot = running(edges, &[]).await;

    let answer = bot.answer(LEAD, DEPLOY).await;
    assert!(answer.text().contains("rolled back"), "{}", answer.text());
    assert_eq!(db.count("conversation_turn").await, 1);
    bot.answer(LEAD, "and why was that?").await;
    let shown = chat.shown.get();
    let recalled = |prompt: &String| prompt.contains(DEPLOY);
    assert!(shown.iter().any(recalled), "{shown:?}");

    bot.answer(LEAD, "call me Leo").await;
    let names = "SELECT value FROM person_fact WHERE kind = 'preferred_name'";
    assert_eq!(db.values::<String>(names).await, ["Leo"]);
}

/// Catch-up and "what did Ana say" are answered before the answer chain, so each is there and traced
/// only if the process handed it down, with the tracer of its stack.
#[tokio::test]
async fn the_routes_before_the_search_are_there_and_traced() {
    let db = seeded().await;
    said(&db, 10, GENERAL, "the deploy was rolled back at noon").await;
    let langfuse = Web::answering(200, json!({"data": [], "meta": {"totalPages": 1}}));
    let edges = Edges {
        http: langfuse.clone(),
        ..edges_over(&db)
    };
    let bot = running(edges, &TRACED).await;
    // Said an hour ago on the clock of the edges, and months ago on the one on the wall: a catch-up on
    // that one would find nothing.
    for (question, feature) in [
        ("what did I miss in <#100>?", CORPUS_CATCHUP),
        ("what did Ana say about the deploy?", CORPUS_SAID_BY),
    ] {
        langfuse.requests.lock().clear();
        let answer = bot.answer(LEAD, question).await.text();
        assert!(answer.contains("rolled back"), "{question}: {answer}");
        let exported = until(|| {
            let requests = langfuse.requests.lock();
            let posted = requests.iter().find(|sent| sent.method == Method::POST)?;
            Some(String::from_utf8_lossy(&posted.body).into_owned())
        })
        .await;
        assert!(exported.contains(feature), "{question}: {exported}");
    }
}

/// The channel is told what everybody there may read. That there is more is said to the lead alone, and
/// only because they may read it.
#[tokio::test]
async fn somebody_who_could_read_more_is_told_so_in_private() {
    let db = seeded().await;
    let secret = "the deploy moves to the riverside building";
    said(&db, 10, GENERAL, "the deploy was rolled back at noon").await;
    said(&db, 11, LEADERSHIP, secret).await;
    let bot = running(edges_over(&db), &[]).await;

    let answer = bot.answer(LEAD, DEPLOY).await;
    assert_eq!(answer.channel_id, GENERAL);
    assert!(!answer.text().contains("riverside"), "{}", answer.text());
    let notice = bot.wire.nth(2).await;
    assert_eq!(notice.channel_id, bot.wire.direct_channel(LEAD));
    assert!(notice.text().contains("#general"), "{}", notice.text());
    assert!(!notice.text().contains("riverside"));

    bot.answer(STAFF, DEPLOY).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let to_staff = bot.wire.direct_channel(STAFF);
    let sent = bot.wire.sent();
    assert!(sent.iter().all(|sent| sent.channel_id != to_staff));
}

/// Finds nothing in the corpus, and wants to close the issue.
#[derive(Default)]
struct Closing(Chat);

#[async_trait]
impl ChatModel for Closing {
    async fn complete_json(
        &self,
        system: &str,
        user: &str,
        schema: &Value,
        schema_name: &str,
    ) -> anyhow::Result<JsonCompletion> {
        self.0
            .complete_json(system, user, schema, schema_name)
            .await
    }

    async fn complete_text(&self, system: &str, user: &str) -> anyhow::Result<TextCompletion> {
        self.0.complete_text(system, user).await
    }

    async fn complete_with_tools(
        &self,
        _system: &str,
        _user: &str,
        _tools: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        Ok(ToolCompletion {
            call: Some(ToolCall {
                name: "issues:close".into(),
                arguments: arguments(json!({"issue": 42})),
                call_id: "c1".into(),
            }),
            ..ToolCompletion::default()
        })
    }
}

impl ToolCapableChat for Closing {
    fn tool_caller(&self) -> Result<Arc<dyn ChatModel>, MissingCapabilityError> {
        Ok(Arc::new(Self::default()))
    }
}

/// The whole way: a run wants to change something, the person who asked is shown the call, and what
/// they press is what the gate in front of the tool server reads.
#[tokio::test]
async fn a_change_is_made_only_when_the_person_who_asked_approves_it() {
    for (pressed, calls) in [("Approve", 1), ("Decline", 0)] {
        let db = seeded().await;
        let close = tool("close", "close an issue", ToolEffect::Mutating);
        let session = FakeSession::offering([close]);
        let edges = Edges {
            chat: Arc::new(Closing::default()),
            sessions: Fakes::one("issues", &session),
            ..edges_over(&db)
        };
        let changes = [
            ("FEDERATION_SERVERS", "issues=inproc://issues"),
            ("FEDERATION_TOOL_ALLOWLIST", "issues:close:enable-mutation"),
            ("FEDERATION_CREDENTIAL_HOLDERS", "issues=discord:1001"),
        ];
        let bot = running(edges, &changes).await;

        let prompt = bot.answer(ALICE, "close issue 42 please").await;
        assert_eq!(prompt.channel_id, bot.wire.direct_channel(ALICE));
        assert!(prompt.text().contains("42"), "{}", prompt.text());
        assert!(session.calls.get().is_empty(), "called before the answer");
        // The bot learns the id of the prompt from the reply to sending it.
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        bot.wire.press(ALICE, &prompt, pressed);
        let in_channel = |wire: &crate::wire::DiscordWire| {
            let sent = wire.sent().into_iter();
            sent.rev().find(|sent| sent.channel_id == GENERAL)
        };
        bot.wire.until("the answer", in_channel).await;
        assert_eq!(session.calls.get().len(), calls, "{pressed}");
    }
}
