//! A slow answer says that it is still coming, and the note goes when the answer arrives.
//!
//! From production: a portfolio over three chains took 30 to 90 seconds with only the typing indicator
//! to be seen, which reads as a broken bot.
use std::time::Duration;

use cyberfriend_adapters::discord::bot::answering::PROGRESS_AFTER;

use crate::harness::E2EBot;

const QUESTION: &str = "quando a cafeteira vai ser consertada?";
const NOTE: &str = "⏳ Ainda estou trabalhando nisso — algumas respostas, principalmente consultas \
                    on-chain, levam até um minuto.";

#[tokio::test]
async fn a_slow_answer_shows_a_note_in_the_askers_language_then_removes_it() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let slow = bot.turn(async {
        let holding = bot.chat.hold().await;
        bot.discord.direct_message(ana.id, QUESTION);
        while bot.chat.calls.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        bot.pass_time(PROGRESS_AFTER).await;
        bot.discord.nth(1).await;
        drop(holding);
    });
    let turn = slow.await;

    let notes: Vec<usize> = (0..turn.sent.len())
        .filter(|&at| turn.sent[at].content == NOTE)
        .collect();
    assert_eq!(notes, [0], "{:#?}", turn.sent);
    assert!(bot.discord.deleted().contains(&turn.sent[0].message_id));
    assert!(turn.sent.len() > 1, "the answer itself did not arrive");
}

#[tokio::test]
async fn a_fast_answer_shows_no_note() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot.dm(&ana).say(QUESTION).await;

    turn.assert_hides(&["⏳"]);
    assert_eq!(bot.discord.deleted(), [0_i64; 0]);
}
