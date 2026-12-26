//! A question about positions recalls the address that its first turn stored.
//!
//! In production "what positions does 0x... have" was answered from the chain, but the turn was never
//! remembered: its citation did not pass memory's check of provenance. So "show me the v4 one" arrived
//! with no address, and was answered from a colleague's message about their project.
//!
//! Nothing is seeded here: turn one goes through the real provider over the fake node, and the row it
//! leaves is read by SQL.
use crate::harness::{COLLEAGUE_CRYPTO, E2EBot, Edge};

const ADDRESS: &str = "0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";
const COLLEAGUES_ADDRESS: &str = "0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5";

#[tokio::test]
async fn a_positions_follow_up_uses_the_turn_the_first_one_stored() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let first = dm
        .say(&format!(
            "Que posicoes no Uniswap temos nesse endereco : {ADDRESS}"
        ))
        .await;

    assert_eq!(first.edge(), Edge::Chain);
    assert!(!first.searched);
    assert!(bot.web.read_about(ADDRESS, 0));
    let stored = dm.memory_turns().await;
    assert_eq!(stored.len(), 1, "the turn was not remembered");
    assert!(stored[0].contains(ADDRESS));

    let since = bot.web.count();
    let second = dm
        .say("Show me details of the Uniswap v4 open position")
        .await;

    assert_eq!(second.edge(), Edge::Chain);
    assert!(
        !second.searched,
        "a follow-up about positions must never search the archive"
    );
    assert!(
        bot.web.read_about(ADDRESS, since),
        "the follow-up did not carry the stored address"
    );
    assert!(!bot.web.read_about(COLLEAGUES_ADDRESS, since));
    second.assert_hides(&[COLLEAGUE_CRYPTO]);
    assert!(
        !second
            .text()
            .to_lowercase()
            .contains(&COLLEAGUES_ADDRESS.to_lowercase())
    );
    assert_eq!(dm.memory_turns().await.len(), 2);
}
