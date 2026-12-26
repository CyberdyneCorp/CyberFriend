//! Suggestions written as messages: the six forms, and every route outranking them.
//!
//! The cases at the bottom are the routing eval for this step: what a message starting like a
//! suggestion is answered as, through the front door.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

use chrono_tz::Tz;
use cyberfriend_core::{
    app::{
        ask::{AskOptions, AskOutcome, AskService},
        language::Language::{English, Portuguese},
        limits::RateLimiter,
        suggestion_intent::{
            Asked, PROPOSAL_QUOTE_CHARS, ROUTE_CLAIMS, SUGGESTION_FORMS, proposal_text,
            route_claiming, suggestion_intent,
        },
    },
    testing::memory_store::FakeMemoryStore,
};
use regex::Regex;

use crate::support::{
    facts::conversations,
    front::{Recording, Room, front, in_general},
    person, utc,
};

/// The lead, in #general.
const LEAD: i64 = 1;

#[test]
fn each_form_is_recognised() {
    let nice_pt = "seria legal se você tivesse modo escuro";
    let nice_en = "it would be nice if you could use dark mode";
    #[rustfmt::skip]
    let cases = [
        ("tenho uma sugestão: modo escuro", "tenho uma sugestão", "modo escuro", Portuguese),
        ("sugestão: modo escuro", "sugestão:", "modo escuro", Portuguese),
        (nice_pt, "seria legal se você", nice_pt, Portuguese),
        ("I have a feature request: dark mode", "I have a feature request", "dark mode", English),
        ("feature request: dark mode", "feature request:", "dark mode", English),
        (nice_en, "it would be nice if you could", nice_en, English),
    ];
    for (message, form, stored, language) in cases {
        let intent = suggestion_intent(message).unwrap();
        let found = (intent.form, intent.text.as_str(), intent.language);
        assert_eq!(found, (form, stored, language), "{message}");
    }
}

#[test]
fn there_are_exactly_six_forms() {
    let names: BTreeSet<_> = SUGGESTION_FORMS.iter().map(|form| form.name).collect();
    assert_eq!(names.len(), 6);
}

#[test]
fn case_accents_spacing_and_a_leading_mention_do_not_matter() {
    for message in [
        "Tenho uma SUGESTAO - modo escuro",
        "<@123> sugestao : modo escuro",
        "  FEATURE REQUEST: dark mode",
        "Seria legal se voce tivesse modo escuro",
    ] {
        let text = suggestion_intent(message).unwrap().text;
        assert!(text.contains("modo escuro") || text.contains("dark mode"));
    }
}

#[test]
fn no_other_wording_is_a_suggestion() {
    for message in [
        "qual foi a sugestão do João?",
        "you should be able to tell me X",
        "sugestão",
        "sugiro que você tenha modo escuro",
        "você deveria ter modo escuro",
        "a sugestão: modo escuro",
        "eu tenho uma sugestão: modo escuro",
        "what feature request did Ana make?",
        "tenho uma sugestão",
        "feature request: ?!",
        "sugestões: modo escuro",
    ] {
        assert!(suggestion_intent(message).is_none(), "{message}");
    }
}

#[test]
fn the_remainder_is_what_follows_the_form() {
    let message = "it would be nice if you could show my portfolio";
    let intent = suggestion_intent(message).unwrap();
    assert_eq!(intent.remainder, "show my portfolio");
}

/// One message per row of `ROUTE_CLAIMS`: each is claimed, so none could ever be proposed as a
/// suggestion.
const CLAIMED: [(&str, &str); 14] = [
    ("fact", "my name is Leo"),
    ("indexing", "index #design"),
    ("typed_command", "/forget"),
    ("alert", "notify me when BTC hits 100k"),
    ("catch_up", "o que eu perdi no <#123>?"),
    ("said_by", "what did Ana say about the deploy?"),
    ("self_description", "what can you do?"),
    ("obligations", "what did people ask me today?"),
    ("decisions", "what did we decide about the launch?"),
    ("mcp_change", "add the context7 mcp server"),
    ("market", "me diga o preço do BTC"),
    ("time", "what time is it?"),
    ("crypto", "show my portfolio"),
    ("web_search", "search the web for the latest python release"),
];

fn claiming(text: &str) -> Option<&'static str> {
    route_claiming(&Asked {
        text,
        previous: &[],
        now: utc("2026-09-25T15:00:00Z"),
        tz: Tz::UTC,
    })
}

#[test]
fn every_route_has_a_case() {
    let cases = CLAIMED.map(|(route, _)| route);
    let routes = ROUTE_CLAIMS.map(|(route, _)| route);
    assert_eq!(BTreeSet::from(cases), BTreeSet::from(routes));
}

/// The functions a source file imports from the modules whose predicates pick a route.
fn imported_predicates(source: &str) -> BTreeSet<String> {
    let modules = "routing|routing_crypto|alert_intent|catchup|said_by|self_description";
    let imports = Regex::new(&format!(r"\b(?:{modules})::(?:\{{([^}}]*)\}}|(\w+))")).unwrap();
    let mut found = BTreeSet::new();
    for import in imports.captures_iter(source) {
        let names = import.get(1).or(import.get(2)).unwrap().as_str();
        let names = names.split(',').map(str::trim);
        // Types and constants are not predicates.
        let functions = names.filter(|name| name.starts_with(|c: char| c.is_ascii_lowercase()));
        found.extend(functions.map(str::to_owned));
    }
    found
}

/// Not the list checked against itself: a route predicate the ask service or the reasoning service
/// starts reading must be added to `ROUTE_CLAIMS`, or a suggestion would be proposed over what that
/// route can answer.
#[test]
fn every_route_the_pipeline_dispatches_on_is_in_route_claims() {
    /// Imported by a dispatcher, and not a route away from the corpus answer.
    const NOT_A_ROUTE: [&str; 3] = [
        // Fixed path or loop, both the corpus answer.
        "classify",
        // The reply to a typed command, not the check for one.
        "typed_command_reply",
        // Where a chain route's address comes from, not a route.
        "asker_typed_address",
    ];
    let dispatched = &imported_predicates(include_str!("../../src/app/ask.rs"))
        | &imported_predicates(include_str!("../../src/app/reasoning/service.rs"));
    for excluded in NOT_A_ROUTE {
        assert!(
            dispatched.contains(excluded),
            "no dispatcher uses {excluded}"
        );
    }
    // The table itself, not the imports above it.
    let source = include_str!("../../src/app/suggestion_intent.rs");
    let (_, table) = source.split_once("pub const ROUTE_CLAIMS").unwrap();
    let (table, _) = table.split_once("\n];").unwrap();
    let mut routes = dispatched;
    routes.retain(|name| !NOT_A_ROUTE.contains(&name.as_str()));
    assert!(routes.len() > 5, "the imports were not read: {routes:?}");
    for route in routes {
        assert!(table.contains(&format!("{route}(")), "{route} is missing");
    }
}

#[test]
fn each_route_claims_its_own_message() {
    for (route, message) in CLAIMED {
        assert_eq!(claiming(message), Some(route), "{message}");
    }
}

#[test]
fn a_genuine_suggestion_is_claimed_by_nothing() {
    for remainder in [
        "avisar quando alguém me marcar",
        "dark mode",
        "a weekly digest of our decisions",
    ] {
        assert_eq!(claiming(remainder), None, "{remainder}");
    }
}

#[test]
fn the_proposal_quotes_the_suggestion_on_one_line() {
    let long = "x ".repeat(PROPOSAL_QUOTE_CHARS);
    let text = proposal_text(&format!("modo\nescuro {long}"), Portuguese);
    assert!(text.contains("> modo escuro x"), "{text}");
    assert_eq!(text.matches('\n').count(), 2);
    assert!(text.contains('…'));
    assert!(text.contains("Quer que eu registre para a equipe?"));
    let english = proposal_text("dark mode", English);
    assert!(english.contains("Shall I record it for the team?"));
}

// --- the eval: what the front door does with each ---------------------------------

const SUGGESTING: AskOptions = AskOptions {
    confirm: None,
    metered: true,
    suggest: true,
};

async fn say(asks: &AskService, text: &str) -> AskOutcome {
    asks.ask(&in_general(LEAD, text), SUGGESTING).await.unwrap()
}

/// The outcome, and what the answer services were asked.
async fn ask(text: &str) -> (AskOutcome, Vec<String>) {
    let answers = Recording::new();
    let asks = front(&Room::with_leadership(), answers.clone());
    (say(&asks, text).await, answers.asked())
}

#[tokio::test]
async fn a_genuine_suggestion_is_proposed_and_nothing_is_answered() {
    let suggested = "avisar quando alguém me marcar";
    let (outcome, asked) = ask(&format!("tenho uma sugestão: {suggested}")).await;
    let proposal = outcome.suggestion.unwrap();
    assert_eq!(proposal.text, suggested);
    assert_eq!(proposal.language, Portuguese);
    assert_eq!(proposal.person, person(LEAD));
    let shown = outcome.scoped.unwrap().answer.text;
    assert_eq!(shown, proposal_text(suggested, Portuguese));
    assert!(asked.is_empty(), "a proposal reaches no answer service");
}

#[tokio::test]
async fn questions_with_suggestion_words_are_answered() {
    for message in [
        "qual foi a sugestão do João?",
        "you should be able to tell me X",
    ] {
        let (outcome, asked) = ask(message).await;
        assert!(outcome.suggestion.is_none());
        assert_eq!(asked, [message]);
    }
}

/// The answer services see the whole message, and the market route reads it.
#[tokio::test]
async fn a_price_question_after_the_form_is_a_price_question() {
    let message = "sugestão: me diga o preço do BTC";
    let (outcome, asked) = ask(message).await;
    assert!(outcome.suggestion.is_none());
    assert_eq!(asked, [message]);
    assert_eq!(claiming(message), Some("market"));
}

/// "e em euros?" is the market route only after a price question, so the asker's earlier questions
/// must reach the check, not an empty history.
#[tokio::test]
async fn a_follow_up_after_the_form_is_read_with_the_earlier_questions() {
    let answers = Recording::new();
    let memory = Arc::new(FakeMemoryStore::default());
    let asks =
        front(&Room::with_leadership(), answers.clone()).with_conversations(conversations(&memory));
    say(&asks, "qual o preço do BTC?").await;

    let outcome = say(&asks, "sugestão: e em euros?").await;

    // Claimed only because of what came before.
    assert_eq!(claiming("e em euros?"), None);
    assert!(outcome.suggestion.is_none());
    let asked = ["qual o preço do BTC?", "e em euros?"];
    assert_eq!(answers.asked(), asked);
}

#[tokio::test]
async fn a_portfolio_request_after_the_form_is_asked_as_those_words() {
    let message = "it would be nice if you could show my portfolio";
    let (outcome, asked) = ask(message).await;
    assert!(outcome.suggestion.is_none());
    assert_eq!(asked, ["show my portfolio"]);
}

/// Without alerts wired it is answered that alerts are unavailable, and still never proposed as a
/// suggestion or searched.
#[tokio::test]
async fn an_alert_request_after_the_form_is_the_alert_route() {
    let message = "feature request: notify me when BTC hits 100k";
    let (outcome, asked) = ask(message).await;
    assert!(outcome.suggestion.is_none());
    assert!(asked.is_empty());
}

#[tokio::test]
async fn without_suggest_the_message_is_answered_as_before() {
    let message = "tenho uma sugestão: modo escuro";
    let answers = Recording::new();
    let asks = front(&Room::with_leadership(), answers.clone());
    let request = in_general(LEAD, message);
    let outcome = asks.ask(&request, AskOptions::default()).await.unwrap();
    assert!(outcome.suggestion.is_none());
    assert_eq!(answers.asked(), [message]);
}

#[tokio::test]
async fn answering_a_declined_proposal_spends_no_second_question() {
    let (room, answers) = (Room::with_leadership(), Recording::new());
    let limiter = Arc::new(RateLimiter::new(1, Duration::from_secs(60)));
    let asks = AskService::new(room.clone(), room, answers.clone(), limiter);
    let request = in_general(LEAD, "sugestão: modo escuro");

    let proposed = asks.ask(&request, SUGGESTING).await.unwrap();
    let answered = asks.answer_without_suggestion(&request, None).await;
    let answered = answered.unwrap();

    assert!(proposed.suggestion.is_some());
    assert!(answered.suggestion.is_none() && !answered.rate_limited());
    assert_eq!(answers.asked(), ["sugestão: modo escuro"]);
}
