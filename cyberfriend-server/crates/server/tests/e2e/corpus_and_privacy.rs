//! The corpus path, and the one rule it must never break.
//!
//! The control: an ordinary question in a channel searches the archive and cites what it found, under
//! the source heading. Every routed scenario is the exception to it.
//!
//! The rule: a colleague's message in a channel the asker cannot read never reaches the answer, nor
//! the model that writes it. The scripted model quotes whatever evidence it is shown, so a window that
//! leaked into the prompt would be in the reply. The positive control is the same question from
//! somebody who can read the channel.
use crate::{
    discord_wire::Via,
    harness::{COFFEE, COLLEAGUE_CRYPTO, E2EBot, Edge, GENERAL, GUILD_ID, LEAD, LEADERSHIP_SECRET},
};

const LAYOFFS: &str = "what is the layoffs plan for the reorganisation?";

#[tokio::test]
async fn a_channel_question_is_answered_from_the_archive_and_cited() {
    let bot = E2EBot::start().await;
    let bea = bot.person("Bea").await;

    let turn = bot
        .channel(GENERAL, &bea)
        .say("when will the coffee maker be fixed?")
        .await;

    assert_eq!(turn.edge(), Edge::Corpus);
    let reply = turn.only();
    assert_eq!((reply.via, reply.channel_id), (Via::Reply, GENERAL));
    assert!(reply.content.contains(COFFEE), "{}", reply.content);
    assert!(reply.content.contains("-# **From this server:**"));
    let cited = bot.message_id(COFFEE);
    let link = format!("https://discord.com/channels/{GUILD_ID}/{GENERAL}/{cited}");
    assert!(reply.content.contains(&link));
    assert!(!reply.content.contains(COLLEAGUE_CRYPTO));
    turn.assert_english();
}

#[tokio::test]
async fn a_channel_the_asker_cannot_read_never_reaches_the_answer() {
    let bot = E2EBot::start().await;
    let bea = bot.person("Bea").await;

    let turn = bot.dm(&bea).say(LAYOFFS).await;

    assert!(turn.searched);
    assert!(!turn.text().contains(LEADERSHIP_SECRET));
    assert!(
        !bot.chat.saw(LEADERSHIP_SECRET),
        "the model was shown a channel Bea cannot read"
    );
}

/// The asker may read #leadership and #general may not. The answer posted there is scoped to the room,
/// and the asker is told privately that there is more.
#[tokio::test]
async fn a_channel_answer_leaves_out_what_the_room_cannot_read() {
    let bot = E2EBot::start().await;
    let lead = bot.person_with("Lia", &[LEAD]).await;
    bot.person("Bea").await;

    let turn = bot.channel(GENERAL, &lead).say(LAYOFFS).await;

    assert!(!turn.text().contains(LEADERSHIP_SECRET));
    assert!(!bot.chat.saw(LEADERSHIP_SECRET));
    let posted = turn
        .sent
        .iter()
        .filter(|sent| sent.channel_id == GENERAL)
        .count();
    assert!(posted > 0, "nothing was posted in the channel");
    let notices = turn.sent.iter().filter(|sent| sent.via == Via::Dm);
    let told: Vec<i64> = notices.map(|notice| notice.channel_id).collect();
    assert_eq!(told, [bot.discord.direct_channel(lead.id)]);
}

#[tokio::test]
async fn somebody_who_can_read_the_channel_is_answered_from_it() {
    let bot = E2EBot::start().await;
    let lead = bot.person_with("Lia", &[LEAD]).await;

    let turn = bot.dm(&lead).say(LAYOFFS).await;

    assert_eq!(turn.edge(), Edge::Corpus);
    assert!(turn.text().contains(LEADERSHIP_SECRET));
}
