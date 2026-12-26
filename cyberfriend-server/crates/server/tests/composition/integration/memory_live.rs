//! Conversation memory on the ask path, over the real store.
//!
//! What the bot remembers survives a restart, is erased on /forget, is not replayed once its channel
//! is revoked, and is summarised in the background. The model is scripted; what is between it and the
//! guild is what production runs.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_adapters::discord::{acl::GuildSource, cache::Cache};
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskRequest, AskService, ForgetRequest},
        clock::system_clock,
        conversation::{ConversationSummariser, Conversations, MemoryPolicy},
        reasoning::ports::{
            ChatModel, JsonCompletion, TextCompletion, ToolCompletion, ToolDefinition,
        },
        scope::StaticScope,
    },
    ports::answers::{Answer, AnswerService, Citation, Question},
    testing::Shared,
};
use cyberfriend_postgres::memory_postgres::PostgresMemoryStore;
use cyberfriend_server::composition::{AskParts, GuildReaders, build_ask_service, build_opt_out};
use serde_json::{Value, json};

use super::support::TestDatabase;
use crate::support::{GENERAL, GUILD, LEAD, LEADERSHIP, STAFF, channel, guild_payload, person};

/// Cites and consults every channel the audience may read.
#[derive(Default)]
struct Consulting(Shared<Vec<Question>>);

#[async_trait]
impl AnswerService for Consulting {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        self.0.lock().push(question.clone());
        let readable = question.audience.readable_channels.clone();
        let cited = readable
            .iter()
            .map(|place| Citation::corpus(place.clone(), 1, "x", "y", "https://z"));
        Ok(Answer {
            text: format!("answer to {}", question.text),
            citations: cited.collect(),
            consulted_channels: Some(readable),
            ..Answer::default()
        })
    }
}

struct Summary;

#[async_trait]
impl ChatModel for Summary {
    async fn complete_json(
        &self,
        _: &str,
        _: &str,
        _: &Value,
        _: &str,
    ) -> anyhow::Result<JsonCompletion> {
        unreachable!()
    }

    async fn complete_text(&self, _: &str, _: &str) -> anyhow::Result<TextCompletion> {
        Ok(TextCompletion {
            text: "they were asking about the deploy freeze".into(),
            ..TextCompletion::default()
        })
    }

    async fn complete_with_tools(
        &self,
        _: &str,
        _: &str,
        _: &[ToolDefinition],
    ) -> anyhow::Result<ToolCompletion> {
        unreachable!()
    }
}

/// One bot process: nothing in it is older than itself.
struct Bot {
    asks: AskService,
    seen: Arc<Consulting>,
    memory: Arc<Conversations>,
}

fn bot_in(db: &TestDatabase, guild: &Value, policy: MemoryPolicy) -> Bot {
    let cache = Cache::default();
    cache.apply("GUILD_CREATE", guild);
    let guild = cache.guild(GUILD).unwrap();
    let source = GuildSource::plain(Arc::new(move || Some(guild.clone())));
    let readers = GuildReaders::over(source, Arc::new(StaticScope::new([GENERAL, LEADERSHIP])));
    let store = Arc::new(PostgresMemoryStore::new(db.pool()));
    let summariser = ConversationSummariser::new(store.clone(), Arc::new(Summary), policy);
    let memory = Arc::new(Conversations::new(store, summariser, None).unwrap());
    let seen = Arc::new(Consulting::default());
    let parts = AskParts {
        conversations: Some(memory.clone()),
        ..AskParts::default()
    };
    let asks = build_ask_service(readers, seen.clone(), parts, system_clock());
    Bot { asks, seen, memory }
}

fn bot(db: &TestDatabase) -> Bot {
    bot_in(db, &guild_payload(), MemoryPolicy::default())
}

fn in_general(who: i64, words: &str) -> AskRequest {
    AskRequest {
        asker: person(who),
        text: words.into(),
        destination: Some(channel(GENERAL)),
        location_id: GENERAL,
    }
}

fn in_dm(who: i64, words: &str) -> AskRequest {
    AskRequest {
        destination: None,
        location_id: 900 + who,
        ..in_general(who, words)
    }
}

impl Bot {
    /// Asks, and returns the earlier questions the answer was given with.
    async fn ask(&self, request: AskRequest) -> Vec<String> {
        let outcome = self
            .asks
            .ask(&request, AskOptions::default())
            .await
            .unwrap();
        assert!(outcome.answered());
        let seen = self.seen.0.lock();
        let turns = &seen.last().unwrap().memory.turns;
        turns.iter().map(|turn| turn.question.clone()).collect()
    }
}

const FREEZE: &str = "what did we decide about the deploy freeze?";

#[tokio::test]
async fn a_follow_up_is_interpreted_with_the_earlier_turn_after_a_restart() {
    let db = TestDatabase::new().await;
    bot(&db).ask(in_general(LEAD, FREEZE)).await;
    let restarted = bot(&db);
    assert_eq!(
        restarted.ask(in_general(LEAD, "and last month?")).await,
        [FREEZE]
    );
    let seen = restarted.seen.0.lock();
    let answer = &seen[0].memory.turns[0].answer;
    assert!(
        answer.starts_with("answer to what did we decide"),
        "{answer}"
    );
}

#[tokio::test]
async fn people_in_one_channel_and_one_persons_dm_stay_apart() {
    let db = TestDatabase::new().await;
    let bot = bot(&db);
    bot.ask(in_general(LEAD, "lead in general")).await;
    bot.ask(in_dm(LEAD, "lead in a dm")).await;
    assert!(
        bot.ask(in_general(STAFF, "staff in general"))
            .await
            .is_empty()
    );
    assert_eq!(
        bot.ask(in_general(LEAD, "lead again")).await,
        ["lead in general"]
    );
}

#[tokio::test]
async fn after_forget_the_follow_up_no_longer_resolves() {
    let db = TestDatabase::new().await;
    let bot = bot(&db);
    bot.ask(in_general(LEAD, FREEZE)).await;
    bot.ask(in_general(STAFF, "someone else's question")).await;
    let everything_here = ForgetRequest {
        requester: person(LEAD),
        location: Some(in_general(LEAD, "").location()),
    };
    let purge = bot.asks.forget(&everything_here).await.unwrap().unwrap();
    assert_eq!(purge.turns, 1);
    assert!(
        bot.ask(in_general(LEAD, "and last month?"))
            .await
            .is_empty()
    );
    let theirs = bot.ask(in_general(STAFF, "and theirs?")).await;
    assert_eq!(theirs, ["someone else's question"]);
}

#[tokio::test]
async fn a_revoked_channel_withholds_the_turn_from_the_next_question() {
    let db = TestDatabase::new().await;
    let words = "what did leadership decide?";
    bot(&db).ask(in_dm(LEAD, words)).await;
    assert_eq!(bot(&db).ask(in_dm(LEAD, "still a lead")).await, [words]);

    let mut demoted = guild_payload();
    demoted["members"][0]["roles"] = json!([]);
    let after = bot_in(&db, &demoted, MemoryPolicy::default());
    assert!(after.ask(in_dm(LEAD, "and after that?")).await.is_empty());
}

#[tokio::test]
async fn an_opted_out_person_is_answered_and_not_remembered() {
    let db = TestDatabase::new().await;
    let bot = bot(&db);
    bot.ask(in_general(LEAD, "before opting out")).await;
    build_opt_out(&db)
        .opt_out(&person(LEAD), "asked")
        .await
        .unwrap();
    bot.ask(in_general(LEAD, "after opting out")).await;
    assert!(bot.ask(in_general(LEAD, "and again")).await.is_empty());
    assert_eq!(db.count("conversation_turn").await, 0);
}

#[tokio::test]
async fn a_long_conversation_is_summarised_in_the_database() {
    let db = TestDatabase::new().await;
    let bot = bot_in(&db, &guild_payload(), MemoryPolicy::new(2, 3).unwrap());
    for number in 0..4 {
        bot.ask(in_general(LEAD, &format!("question {number}")))
            .await;
        // A summary that is still running when the next turn is stored does not cover it.
        bot.memory.drain().await;
    }
    let turns = bot.ask(in_general(LEAD, "and now?")).await;
    assert_eq!(turns, ["question 2", "question 3"]);
    {
        let seen = bot.seen.0.lock();
        let summaries = &seen.last().unwrap().memory.summaries;
        let texts: Vec<_> = summaries.iter().map(|summary| &*summary.text).collect();
        assert_eq!(texts, ["they were asking about the deploy freeze"]);
    }
    let covered: Vec<i64> = db
        .value("SELECT covered_channel_ids FROM conversation_summary")
        .await;
    assert_eq!(covered, [GENERAL]);
}
