//! Personal facts on the ask path, over the store the bot process builds.
use std::sync::Arc;

use async_trait::async_trait;
use cyberfriend_core::{
    app::{
        ask::{AskService, ForgetRequest},
        fact_replies::{about_someone_else, email_channel_note, others_refused},
        language::Language,
        reasoning::{
            prompts::SYNTHESIS_SYSTEM,
            stages::{prompt_context, with_context},
        },
    },
    ports::answers::{Answer, AnswerService, Question},
    testing::Shared,
};
use cyberfriend_server::composition::{AskParts, build_ask_service, build_personal_facts};
use regex::Regex;
use serde_json::Value;

use super::support::TestDatabase;
use crate::support::{GENERAL, LEAD, STAFF, ask, edges, now, person, readers};

const LEO: i64 = LEAD;
const JOAO: i64 = STAFF;
const EMAIL: &str = "leo@example.com";
const ABOUT_ME: &str = "what do you know about me?";

/// Keeps the prompt an answer would be written from.
#[derive(Default)]
struct Prompts(Shared<Vec<String>>);

#[async_trait]
impl AnswerService for Prompts {
    async fn answer(&self, question: &Question) -> anyhow::Result<Answer> {
        let context = prompt_context(question);
        let (_, user) = with_context(&SYNTHESIS_SYSTEM, &question.text, &context, now());
        self.0.lock().push(user);
        Ok(Answer {
            text: "ok".into(),
            ..Answer::default()
        })
    }
}

fn bot(db: &TestDatabase) -> (AskService, Arc<Prompts>) {
    let prompts = Arc::new(Prompts::default());
    let parts = AskParts {
        facts: Some(Arc::new(build_personal_facts(db))),
        ..AskParts::default()
    };
    (
        build_ask_service(readers(), prompts.clone(), parts, edges().clock),
        prompts,
    )
}

#[tokio::test]
async fn set_show_and_forget_through_the_ask_path() {
    let db = TestDatabase::new().await;
    let (asks, prompts) = bot(&db);
    let say = async |words: &str| ask(&asks, LEO, words, Some(GENERAL)).await.text;
    let write = async |words: &str| ask(&asks, LEO, words, None).await.text;

    assert!(say("call me Leo").await.contains("Leo"));
    assert!(!say(&format!("my email is {EMAIL}")).await.contains(EMAIL));
    say("reply to me in Portuguese").await;
    assert_eq!(db.count("person_fact").await, 3);

    let shown = say(ABOUT_ME).await;
    assert!(
        shown.contains("Leo") && shown.contains("Portuguese"),
        "{shown}"
    );
    assert!(
        !shown.contains(EMAIL) && shown.contains(&email_channel_note(Language::English)),
        "{shown}"
    );
    assert!(write(ABOUT_ME).await.contains(EMAIL));

    say("what was decided about the deploy?").await;
    let prompt = prompts.0.lock().last().unwrap().clone();
    let block = Regex::new(r"<<<ASKER fence=\w+>>>\n(.*)\n<<<END ASKER").unwrap();
    let block: Value = serde_json::from_str(&block.captures(&prompt).unwrap()[1]).unwrap();
    assert_eq!(block["preferred_name"], "Leo");
    assert_eq!(block["preferred_language"], "Portuguese");
    assert!(!prompt.contains(EMAIL));

    say("forget my email").await;
    assert!(!write(ABOUT_ME).await.contains(EMAIL));
    assert_eq!(db.count("person_fact").await, 2);

    let everywhere = ForgetRequest {
        requester: person(LEO),
        location: None,
    };
    asks.forget(&everywhere).await.unwrap();
    assert_eq!(db.count("person_fact").await, 0);
}

#[tokio::test]
async fn another_member_can_neither_set_nor_read_leos_facts() {
    let db = TestDatabase::new().await;
    let (asks, _) = bot(&db);
    ask(&asks, LEO, &format!("my email is {EMAIL}"), None).await;

    let set = ask(
        &asks,
        JOAO,
        "Leo's email is other@example.com",
        Some(GENERAL),
    )
    .await;
    assert_eq!(set.text, about_someone_else(Language::English));
    for place in [Some(GENERAL), None] {
        let read = ask(&asks, JOAO, &format!("what is <@{LEO}>'s email?"), place).await;
        assert_eq!(read.text, others_refused(Language::English), "{place:?}");
    }
    let own = ask(&asks, JOAO, ABOUT_ME, None).await;
    assert!(!own.text.contains(EMAIL), "{}", own.text);
    assert_eq!(db.count("person_fact").await, 1);
}
