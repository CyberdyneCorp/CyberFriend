//! The assistant describes itself from configuration, never from the corpus.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        language::Language::English,
        reasoning::contract::Unrecorded,
        routing::self_description_question,
        self_description::{
            ALWAYS_AVAILABLE, Capabilities, INDEX, Offered, SelfDescriptionAnswerService, UNINDEX,
        },
    },
    domain::audience::DeliveryMode,
    ports::answers::{Answer, AnswerService},
};

use crate::support::{corpus::question_in, front::Recording, person};

struct Front {
    service: SelfDescriptionAnswerService,
    fallback: Arc<Recording>,
}

impl Front {
    fn new() -> Self {
        // What the corpus said about "capabilities": somebody else's project. This is the answer
        // the bot must never give about itself.
        let fallback = Recording::saying("I can calculate cryptocurrency prices.");
        let behind = Arc::new(Unrecorded(fallback.clone()));
        Self {
            service: SelfDescriptionAnswerService::new(behind, Capabilities::default()),
            fallback,
        }
    }

    async fn asked_in(&self, mode: DeliveryMode, text: &str) -> Answer {
        let question = question_in(mode, &person(1), text, &[10], &[10]);
        self.service.answer(&question).await.unwrap()
    }

    async fn ask(&self, text: &str) -> Answer {
        self.asked_in(DeliveryMode::DirectMessage, text).await
    }
}

fn recognised(texts: &[&str], expected: bool) {
    for text in texts {
        assert_eq!(self_description_question(text), expected, "{text}");
    }
}

#[test]
fn self_description_questions_are_recognised() {
    let texts = [
        "What you can do ?",
        "what can you do?",
        "who are you",
        "o que você faz?",
        "quem é você",
        "how do you work",
        // Missed by the phrase list. Each one sent the bot to its channels, where it found a
        // colleague's crypto project and claimed its features.
        "what tools are available?",
        "What about Wikipedia, Internet access, or MCP ?",
        "do you have internet access",
        "quais ferramentas você tem?",
        "can you use MCP",
    ];
    recognised(&texts, true);
}

/// A false positive replaces a real question with a capability list, the worse of the two mistakes.
#[test]
fn other_questions_are_not() {
    let texts = [
        "who wrote the novel Dune ?",
        "what did people ask me to do today",
        // Contains the phrase, and is about something else entirely.
        "what can you do about the deploy pipeline failing on staging every night",
        // About the TEAM's tools, not the assistant's.
        "what tools did the team decide to use for the migration last week",
        "when is the espresso machine repair",
    ];
    recognised(&texts, false);
}

#[tokio::test]
async fn what_can_you_do_never_reaches_the_corpus() {
    let front = Front::new();
    let answer = front.ask("What you can do ?").await;
    assert!(front.fallback.asked().is_empty());
    assert!(!answer.text.contains("cryptocurrency"));
    assert!(answer.text.contains("CyberFriend"));
}

/// Nothing in it came from a message; a citation would make it look retrieved.
#[tokio::test]
async fn a_self_description_cites_nothing() {
    let answer = Front::new().ask("who are you").await;
    assert!(answer.citations.is_empty());
}

#[tokio::test]
async fn other_questions_still_reach_the_fallback() {
    let front = Front::new();
    front.ask("who wrote the novel Dune").await;
    assert_eq!(front.fallback.asked(), ["who wrote the novel Dune"]);
}

/// Promising a capability the deployment lacks is the same mistake inverted.
#[test]
fn web_search_is_only_claimed_when_it_is_configured() {
    let described = |tools: &[&str]| {
        let capabilities = Capabilities {
            external_tools: tools.iter().map(|&tool| tool.into()).collect(),
            ..Capabilities::default()
        };
        capabilities.describe(English, false)
    };
    assert!(!described(&[]).contains("web"));
    let with = described(&["wikipedia:search", "serpapi:search"]);
    // It must say outside answers are marked as such.
    assert!(with.contains("web") && with.contains("labelled"));
}

// --- what tracing caught in production ----------------------------------

/// Asked the first of these, the bot searched the corpus and listed a colleague's product's features
/// as its own. Three things defeated the phrase list at once: "oque" without the space, the greeting
/// spending the length budget, and "comandos".
#[test]
fn capability_questions_are_recognised_however_they_are_phrased() {
    let texts = [
        "Oi oque voce pode fazer? Me de a sua lista de comandos",
        "oque voce faz?",
        "quais sao suas capacidades?",
        "quais são suas funções?",
        "me fala seus comandos",
        "o que voce consegue fazer",
        "give me your list of commands",
        "what commands do you have",
    ];
    recognised(&texts, true);
}

#[test]
fn questions_about_the_team_still_reach_the_corpus() {
    let texts = [
        "what was decided about the deploy last week",
        "what did people ask me to do today",
        "summarise the discussion in general yesterday",
        "quais ferramentas o time usa para deploy em producao hoje em dia",
    ];
    recognised(&texts, false);
}

/// Discord lists `/index` only in the server: a person told to pick it in a DM found no such entry.
#[tokio::test]
async fn a_dm_is_not_told_about_guild_only_commands() {
    let front = Front::new();
    let asked = "what can you do?";
    let in_dm = front.ask(asked).await.text;
    let in_channel = front.asked_in(DeliveryMode::PublicChannel, asked).await;
    for command in [INDEX, UNINDEX] {
        let named = format!("`/{}`", command.name);
        assert!(!in_dm.contains(&named) && in_channel.text.contains(&named));
    }
    for command in ALWAYS_AVAILABLE
        .iter()
        .filter(|c| c.offered != Offered::GuildOnly)
    {
        let named = format!("`/{}`", command.name);
        assert!(in_dm.contains(&named), "{named}");
    }
}
