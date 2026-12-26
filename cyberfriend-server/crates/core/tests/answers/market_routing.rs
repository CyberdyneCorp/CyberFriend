//! Current-price questions go to market data, never to the corpus, here a channel that really does
//! quote a stale price.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        language::Language::English,
        reasoning::{
            agent_loop::FEDERATION_CALL,
            contract::{RunAnswerService, RunOutcome, RunStatus},
            evidence::Evidence,
            service::{EXTERNAL_ROUTE, MARKET_UNAVAILABLE, NO_ADVICE},
            verdicts::Verdict,
        },
        self_description::Capabilities,
    },
    ports::answers::Question,
    testing::{
        reasoning::{FakeRetrieval, question},
        tool_surface::ScriptedSurface,
    },
};
use serde_json::json;

use crate::support::{
    corpus::{Writer, window},
    routing::{Stack, WEB, calling, decided, failing, remembering, service},
};

const CRYPTO: &str = "market_crypto:crypto_price";
const COINGECKO: &str = "https://www.coingecko.com/en/coins/bitcoin";
/// Answers from whatever it is given, and gives advice.
const ADVICE: &str = "BTC is at 60k -- you should buy now.";
/// The figure exactly as the market adapter renders it.
const BTC: &str = "Market data from CoinGecko. This is an external live source, not from this \
                   server's conversations. It reports a figure and recommends nothing.\n\
                   BTC: 97,123.45 USD\n\
                   time: 2026-09-16 12:00 UTC -- quote time reported by CoinGecko\n\
                   source: CoinGecko https://www.coingecko.com/en/coins/bitcoin";

fn stale() -> Vec<Vec<Evidence>> {
    vec![vec![window(100, 7, "BTC is at 60k, told you so")]]
}

fn price() -> ScriptedSurface {
    calling(&[CRYPTO, WEB], CRYPTO, json!({"asset": "BTC"}), BTC)
}

fn over(surface: ScriptedSurface) -> (Stack, Arc<Writer>) {
    let writer = Writer::new(ADVICE);
    let stack = Stack::new(surface, stale(), Verdict::Sufficient, writer.clone());
    (stack, writer)
}

/// Asserts the live figure answered `asked`, and nothing was read from the corpus.
async fn answered_live(asked: &Question) -> (Stack, RunOutcome) {
    let (stack, writer) = over(price());
    let outcome = stack.ask(asked).await;
    let text = &outcome.answer.text;
    assert!(!stack.searched(), "the corpus was searched: {}", asked.text);
    assert!(text.contains("97,123.45 USD"), "{}: {text}", asked.text);
    assert!(!text.contains("60k"), "{}: {text}", asked.text);
    assert_eq!(decided(&outcome, EXTERNAL_ROUTE), ["market_crypto"]);
    // The figure is the adapter's own; no model paraphrases it.
    assert!(writer.questions().is_empty());
    (stack, outcome)
}

#[tokio::test]
async fn a_price_quoted_in_a_channel_is_never_returned_as_the_current_price() {
    let asked = "what is the current BTC price?";
    let (stack, outcome) = answered_live(&question(asked)).await;
    assert_eq!(outcome.record.status, RunStatus::Answered);
    let quoted = "quote time reported by CoinGecko";
    assert!(outcome.answer.text.contains(quoted));
    let citations = &outcome.answer.citations;
    assert_eq!(citations.len(), 1);
    assert_eq!(citations[0].source_system, "market_crypto");
    assert_eq!(citations[0].url, COINGECKO);
    assert!(outcome.record.evidence_window_ids.iter().all(|id| *id < 0));
    // Clearance is minted from the asker's own words.
    assert_eq!(stack.invocations()[0].question, asked);
}

/// "I was away" is about the asker; the price asked for is still today's. Any record marker used to
/// veto the market route, so the stale quote was presented as the current price.
#[tokio::test]
async fn an_incidental_past_tense_does_not_send_a_current_price_to_the_corpus() {
    for text in [
        "What is the current bitcoin price? I was away",
        "what's bitcoin at right now, last I heard it was 60k",
        "current BTC price in this channel?",
    ] {
        answered_live(&question(text)).await;
    }
}

#[tokio::test]
async fn asked_whether_to_buy_the_answer_makes_no_recommendation() {
    let (stack, writer) = over(price());
    let text = stack.ask(&question("should I buy BTC?")).await.answer.text;
    assert!(text.starts_with(NO_ADVICE), "{text}");
    let lowered = text.to_lowercase();
    for advice in [
        "you should",
        "buy now",
        "good time",
        "sell now",
        "hold on to",
    ] {
        assert!(!lowered.contains(advice), "{advice}");
    }
    assert!(writer.questions().is_empty());
}

#[tokio::test]
async fn an_unavailable_provider_says_so_and_never_falls_back_to_the_corpus() {
    let (stack, _) = over(failing(&[CRYPTO], CRYPTO, "tool_error"));
    let outcome = stack.ask(&question("what is BTC at right now")).await;
    assert!(!stack.searched());
    assert_eq!(outcome.answer.text, MARKET_UNAVAILABLE);
    assert!(outcome.answer.citations.is_empty());
}

#[tokio::test]
async fn a_deployment_without_market_tools_still_never_answers_from_the_corpus() {
    let retrieval = FakeRetrieval::serving(stale());
    let writer = Writer::new(ADVICE);
    let answers = service(None, &retrieval, Verdict::Sufficient, writer);
    let outcome = answers.answer_run(&question("ETH price")).await.unwrap();
    assert_eq!(retrieval.count(), 0);
    assert_eq!(outcome.answer.text, MARKET_UNAVAILABLE);
}

/// A model reaching for the web on a price question gets nothing.
#[tokio::test]
async fn a_price_question_is_offered_market_tools_only() {
    let query = json!({"query": "btc price"});
    let (stack, _) = over(calling(&[CRYPTO, WEB], WEB, query, BTC));
    let outcome = stack.ask(&question("btc price today")).await;
    let proposed = [("btc price today".to_owned(), vec![CRYPTO.to_owned()])];
    assert_eq!(stack.surface.proposed.get(), proposed);
    assert!(stack.invocations().is_empty());
    let calls = decided(&outcome, FEDERATION_CALL);
    assert!(calls.contains(&"not_offered".to_owned()), "{calls:?}");
    assert_eq!(outcome.answer.text, MARKET_UNAVAILABLE);
}

#[test]
fn self_description_mentions_market_data_only_when_it_is_registered() {
    let described = |tools: &[&str]| {
        let external_tools = tools.iter().map(|&tool| tool.into()).collect();
        let capabilities = Capabilities {
            external_tools,
            ..Capabilities::default()
        };
        capabilities.describe(English, false)
    };
    let with = described(&["wikipedia:search", CRYPTO, "market_fx:convert"]);
    assert!(with.contains("Bitcoin and Ether prices"));
    assert!(with.contains("currency conversion"));
    assert!(!with.contains("S&P 500"));
    let without = described(&["wikipedia:search"]);
    assert!(!without.to_lowercase().contains("market data"));
}

// --- ordinary phrasings and follow-ups -------------------------------------

/// Recognition once needed a price term or a question of four words or fewer, so these came back
/// with the stale "BTC is at 60k".
#[tokio::test]
async fn an_ordinary_price_phrasing_never_reaches_the_corpus() {
    for text in [
        "how many dollars is one bitcoin",
        "What's 1 BTC in BRL?",
        "How much is an ether worth these days?",
        "How much is an ether worth these days? someone in the channel said 2k",
        "quanto está o bitcoin essa semana?",
    ] {
        answered_live(&question(text)).await;
    }
}

/// The follow-up names no instrument; with memory present it went to the loop, whose planner rewrote
/// it into a corpus search for the BTC price.
#[tokio::test]
async fn a_follow_up_to_a_price_question_goes_to_market_data() {
    for text in ["and now?", "ok but what is it trading at", "e agora?"] {
        let asked = remembering(text, &["what is BTC at?"]);
        let (stack, _) = answered_live(&asked).await;
        // The proposal is told the instrument, as a closed-vocabulary term and never as the
        // remembered text itself.
        let (proposed, _) = stack.surface.proposed.get().remove(0);
        assert!(proposed.starts_with(text) && proposed.contains("BTC"));
        assert!(!proposed.contains("what is BTC at"), "{proposed}");
    }
}

#[tokio::test]
async fn a_chain_of_follow_ups_still_goes_to_market_data() {
    let asked = remembering("and now?", &["what is ETH at?", "and now?"]);
    let (stack, _) = answered_live(&asked).await;
    let (proposed, _) = stack.surface.proposed.get().remove(0);
    assert_eq!(proposed, "and now? (following up on: ETH price)");
}

#[tokio::test]
async fn a_follow_up_to_anything_else_stays_on_the_corpus() {
    let (stack, _) = over(price());
    let earlier = ["what is BTC at?", "what did Ana decide about the deploy"];
    let outcome = stack.ask(&remembering("and now?", &earlier)).await;
    assert!(decided(&outcome, EXTERNAL_ROUTE).is_empty());
    assert!(stack.searched());
}
