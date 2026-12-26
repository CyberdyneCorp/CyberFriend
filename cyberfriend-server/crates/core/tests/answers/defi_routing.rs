//! A question about somebody's pools or loans goes to the chain, never the corpus: an answer built
//! from a channel message would present a colleague's range as yours.
use std::sync::Arc;

use cyberfriend_core::{
    app::{
        egress::{DEFI_POSITIONS_PROVIDER, closed_vocabulary_for},
        memory::{ConversationMemory, Provenance},
        reasoning::service::{EXTERNAL_ROUTE, WALLET_ADDRESS_MISSING},
        routing::defi_question,
    },
    domain::identity::{ChannelRef, Channels, Viewer},
    ports::{
        answers::{Answer, Citation},
        memory::{ConversationLocation, Recollection},
    },
    testing::{memory_store::FakeMemoryStore, reasoning::question, tool_surface::ScriptedSurface},
};
use serde_json::json;

use crate::support::{
    person,
    routing::{
        ADDRESS, ALL, BOTH, LENDING, LIQUIDITY, PARAPHRASE, SAVED, Stack, asking, calling, decided,
        remembering,
    },
};

const REPORT: &str = "Liquidity positions for `0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0`\n\n\
                      **Base**\n• Uniswap v3 #4558505 · WETH/USDC 0.05% · 🟢 in range\n  \
                      Range: 2,156.02 – 4,500.67 USDC per WETH · now 2,720.99";
const FOLLOW_UP: &str = "Show me details of the Uniswap v4 open position";

fn asked_first() -> String {
    format!("Que posicoes no Uniswap temos nesse endereco : {ADDRESS}")
}

fn positions(tool: &str, address: &str) -> ScriptedSurface {
    calling(&ALL, tool, json!({"address": address}), REPORT)
}

#[test]
fn the_positions_provider_is_held_to_rooting() {
    assert!(closed_vocabulary_for(DEFI_POSITIONS_PROVIDER).is_none());
}

#[tokio::test]
async fn a_positions_question_never_reaches_the_corpus() {
    for (before, tool) in [
        ("what are the liquidity pools of", LIQUIDITY),
        ("aave borrow and supply of", LENDING),
        ("defi positions of", BOTH),
    ] {
        let stack = Stack::over(positions(tool, ADDRESS));
        let outcome = stack.ask(&question(&format!("{before} {ADDRESS}"))).await;
        assert!(!stack.searched(), "{before}");
        // The route decided what is read, not the model.
        assert_eq!(stack.offered(), [[tool]]);
        assert!(stack.invocations()[0].question.contains(ADDRESS));
        let text = outcome.answer.text.as_str();
        assert!(text.contains("WETH/USDC") && !text.contains(PARAPHRASE));
        assert!(decided(&outcome, EXTERNAL_ROUTE)[0].starts_with("defi_"));
    }
}

#[tokio::test]
async fn a_saved_wallet_is_used_when_none_is_written() {
    let stack = Stack::over(positions(LIQUIDITY, SAVED));
    stack.ask(&asking("show my LP positions", &[SAVED])).await;
    assert!(!stack.searched());
    let request = &stack.invocations()[0];
    assert!(request.question.contains(SAVED) && request.asker_values.contains(SAVED));
}

#[tokio::test]
async fn without_any_wallet_an_address_is_asked_for() {
    let stack = Stack::over(positions(LENDING, ADDRESS));
    let outcome = stack.ask(&question("what's my health factor?")).await;
    assert!(!stack.searched() && stack.invocations().is_empty());
    assert_eq!(outcome.answer.text, WALLET_ADDRESS_MISSING);
}

/// From production: a follow-up that named no address and no "my" was answered from a colleague's
/// message linking a *different* position.
#[tokio::test]
async fn the_production_follow_up_never_reaches_the_corpus() {
    let stack = Stack::over(positions(LIQUIDITY, ADDRESS));
    let asked = remembering(FOLLOW_UP, &[&asked_first()]);
    let outcome = stack.ask(&asked).await;
    assert!(!stack.searched(), "the corpus answered a wallet follow-up");
    assert_eq!(stack.offered(), [[LIQUIDITY]]);
    // Spelled out for the proposal and rooted in the question it is held to.
    let spelled = stack.invocations()[0].question.to_lowercase();
    assert!(spelled.contains(&ADDRESS.to_lowercase()));
    assert!(outcome.answer.text.contains("WETH/USDC"));
}

/// The test above builds memory by hand; in production the positions turn was never stored
/// ("unverifiable_provenance"), so the follow-up still went to the corpus.
#[tokio::test]
async fn a_positions_turn_is_remembered_so_the_follow_up_can_use_it() {
    let store = Arc::new(FakeMemoryStore::default());
    let memory = ConversationMemory::new(store, 5, None).unwrap();
    let me = Viewer {
        person: person(7),
        visible_channels: Channels::new(),
    };
    let dm = ConversationLocation {
        platform: "discord".into(),
        platform_location_id: 7,
        direct: true,
    };
    let source = ChannelRef::new(DEFI_POSITIONS_PROVIDER, 0);
    let consulted = Channels::from([source.clone()]);
    let citation = Citation {
        channel: source,
        message_id: -1,
        author_display: "chain".into(),
        excerpt: "Liquidity positions".into(),
        url: String::new(),
        source_system: DEFI_POSITIONS_PROVIDER.into(),
    };
    let answer = Answer {
        citations: vec![citation],
        consulted_channels: Some(consulted.clone()),
        ..Answer::new(REPORT)
    };
    let read = Provenance {
        consulted: &consulted,
        informed_by: &Recollection::default(),
    };
    let asked = asked_first();
    let stored = memory.remember(&me, &dm, &asked, &answer, read).await;
    assert!(stored.unwrap(), "the positions turn was not remembered");

    let recalled = memory.recall(&me, &dm).await.unwrap();
    let earlier: Vec<_> = recalled.turns.into_iter().map(|t| t.question).collect();
    let found = defi_question(FOLLOW_UP, &earlier).unwrap();
    assert_eq!(found.address, Some(ADDRESS.to_lowercase()));
}
