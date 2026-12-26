//! "O que você pode fazer?" lists what this deployment runs, and nothing else.
//!
//! From the settings through the registered tools to the answer Discord receives.
use crate::harness::{Deployment, E2EBot, Edge};

const DISCORD_MESSAGE_LIMIT: usize = 2000;
const QUESTION: &str = "o que você pode fazer?";

/// Wallet tools, alerts and voice are on; schedules and market data are off.
#[tokio::test]
async fn a_portuguese_dm_is_told_everything_that_is_on() {
    let changes = [
        ("ALERTS_ENABLED", "true"),
        ("VOICE_QUESTIONS_ENABLED", "true"),
        ("MEDIA_API_KEY", "e2e-media"),
    ];
    let bot = Deployment::with(&changes).start().await;
    let ana = bot.person("Ana").await;

    let turn = bot.dm(&ana).say(QUESTION).await;

    assert_eq!(turn.edge(), Edge::None);
    let short = |text: &str| text.encode_utf16().count() <= DISCORD_MESSAGE_LIMIT;
    assert!(turn.sent.iter().all(|sent| short(&sent.content)));
    turn.assert_says(&[
        "o que decidimos sobre o deploy?",
        "o que eu perdi no #general?",
        // From the registered wallet tools.
        "**Cripto**",
        "quanto eu tenho no total?",
        "o que minha carteira fez essa semana?",
        // Asked in words and confirmed.
        "**Alertas**",
        "me avisa quando meu LP ficar fora do range",
        "`/alert list`",
        "me mande um áudio",
    ]);
    // What this deployment does not run.
    turn.assert_hides(&["/schedule", "**Mercado**", "Bitcoin"]);
    turn.assert_portuguese();
}

#[tokio::test]
async fn a_switched_off_feature_is_not_mentioned() {
    let bot = E2EBot::start().await;
    let ana = bot.person("Ana").await;

    let turn = bot.dm(&ana).say(QUESTION).await;

    turn.assert_says(&["**Cripto**"]);
    turn.assert_hides(&["**Alertas**", "/alert", "áudio"]);
    turn.assert_portuguese();
}
