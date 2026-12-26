//! "What did Leo say about the deploy last week", through the assembled bot.
//!
//! Leo and Bea spoke in one conversation in #general last week, Leo in #general just outside last week
//! on both sides, Leo and Lia in #leadership, which only leads read, two Joãos in #general and a third
//! only in #leadership.
//!
//! It is Tuesday 1 September 2026, 12:00 UTC, 09:00 in Sao Paulo, so "semana passada" is Monday 24
//! August to Monday 31 August at local midnight. Leo's lines at 23:30 on the Sunday and 00:30 on the
//! Monday are on the same day in UTC: only a calendar week in Sao Paulo tells them apart. The scripted
//! model quotes whatever evidence it is shown, so a line that reached the prompt would be in the reply.
use chrono::{DateTime, TimeDelta, Utc};

use crate::{
    discord_wire::Via,
    harness::{E2EBot, Edge, GENERAL, GUILD_ID, LEAD, LEADERSHIP, Person, Turn, process::utc},
};

const IN_WEEK: &str = "the deploy is scheduled for friday night";
const BEA_BESIDE_LEO: &str = "the deploy checklist still misses the rollback";
const THIS_WEEK: &str = "deploy freeze starts monday morning";
const WEEK_BEFORE: &str = "the deploy drill happened on sunday";
const LEO_PRIVATE: &str = "the deploy will slip because of the reorg";
const LIA_PRIVATE: &str = "the layoffs plan ships with the deploy";

const OUTSIDE: [&str; 5] = [
    BEA_BESIDE_LEO,
    THIS_WEEK,
    WEEK_BEFORE,
    LEO_PRIVATE,
    LIA_PRIVATE,
];

const QUESTION: &str = "o que o Leo disse sobre o deploy semana passada?";

/// A moment in Sao Paulo in August 2026.
fn local(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    utc(2026, 8, day, hour, minute) + TimeDelta::hours(3)
}

struct People {
    leo: Person,
    bea: Person,
    lia: Person,
}

async fn seed(bot: &E2EBot) -> People {
    let people = People {
        leo: bot.person("Leo").await,
        bea: bot.person("Bea").await,
        lia: bot.person_with("Lia", &[LEAD]).await,
    };
    let (leo, bea, lia) = (people.leo.id, people.bea.id, people.lia.id);
    let together = [
        (leo, "Leo", IN_WEEK, local(30, 23, 30)),
        (bea, "Bea", BEA_BESIDE_LEO, local(30, 23, 31)),
    ];
    bot.seed_conversation(GENERAL, &together).await;
    let alone = [
        (GENERAL, (leo, "Leo", THIS_WEEK, local(31, 0, 30))),
        (GENERAL, (leo, "Leo", WEEK_BEFORE, local(23, 23, 30))),
        (LEADERSHIP, (leo, "Leo", LEO_PRIVATE, local(27, 10, 0))),
        (LEADERSHIP, (lia, "Lia", LIA_PRIVATE, local(27, 11, 0))),
        (
            GENERAL,
            (
                900_101,
                "João Silva",
                "João Silva says hello",
                local(26, 9, 0),
            ),
        ),
        (
            GENERAL,
            (
                900_102,
                "João Pereira",
                "João Pereira says hello",
                local(26, 9, 0),
            ),
        ),
        (
            LEADERSHIP,
            (
                900_103,
                "João Costa",
                "João Costa says hello",
                local(26, 9, 0),
            ),
        ),
    ];
    for (channel_id, line) in alone {
        bot.seed_conversation(channel_id, &[line]).await;
    }
    people
}

fn assert_only_leo_in_week(bot: &E2EBot, turn: &Turn) {
    let said = bot.message_id(IN_WEEK);
    // The citation is of Leo's own message.
    let link = format!("https://discord.com/channels/{GUILD_ID}/{GENERAL}/{said}");
    turn.assert_says(&[IN_WEEK, &link]);
    turn.assert_hides(&OUTSIDE);
    for line in OUTSIDE {
        assert!(!bot.chat.saw(line), "{line:?} reached the model");
    }
}

#[tokio::test]
async fn what_leo_said_last_week_is_his_readable_lines_only() {
    let bot = E2EBot::start().await;
    let people = seed(&bot).await;
    let dm = bot.dm(&people.bea);

    let turn = dm.say(QUESTION).await;

    assert_eq!(turn.edge(), Edge::Corpus);
    assert_only_leo_in_week(&bot, &turn);
    turn.assert_says(&["-# O que Leo disse sobre o deploy de 24/08 a 30/08:"]);

    let english = dm.say("what did Leo say about the deploy last week?").await;
    assert_only_leo_in_week(&bot, &english);
    english.assert_says(&["-# What Leo said about the deploy from 24 Aug to 30 Aug:"]);
}

#[tokio::test]
async fn the_asker_and_a_mention_resolve_without_a_name() {
    let bot = E2EBot::start().await;
    let people = seed(&bot).await;

    let mine = bot
        .dm(&people.leo)
        .say("o que eu falei sobre o deploy semana passada?")
        .await;
    assert_only_leo_in_week(&bot, &mine);
    mine.assert_says(&["-# O que você disse"]);

    let question = format!(
        "<@{}> comentou algo sobre o deploy semana passada?",
        people.leo.id
    );
    let mentioned = bot.dm(&people.bea).say(&question).await;
    assert_only_leo_in_week(&bot, &mentioned);
}

/// Lia may read #leadership and #general may not, so neither may the answer.
#[tokio::test]
async fn a_lead_asking_in_general_is_answered_for_the_room() {
    let bot = E2EBot::start().await;
    let people = seed(&bot).await;

    let turn = bot.channel(GENERAL, &people.lia).say(QUESTION).await;

    assert_only_leo_in_week(&bot, &turn);
    assert!(
        !turn.via().contains(&Via::Dm),
        "a notice that there is more"
    );
}

#[tokio::test]
async fn an_ambiguous_name_asks_which_naming_only_visible_people() {
    let bot = E2EBot::start().await;
    let people = seed(&bot).await;

    let turn = bot.dm(&people.bea).say("o que o João disse?").await;

    turn.assert_says(&["Qual João?", "João Silva", "João Pereira"]);
    // Speaks only in a channel Bea cannot read.
    turn.assert_hides(&["João Costa"]);
    turn.assert_no_reasoning();
}

#[tokio::test]
async fn a_person_only_in_a_private_channel_is_not_revealed() {
    const LAYOFFS: &str = "what did Lia say about the layoffs plan?";
    let bot = E2EBot::start().await;
    let people = seed(&bot).await;

    let turn = bot.dm(&people.bea).say(LAYOFFS).await;

    turn.assert_hides(&[LIA_PRIVATE]);
    assert!(!bot.chat.saw(LIA_PRIVATE));
    let answered = turn.text().replace("what did Lia say", "");
    assert!(!answered.contains("Lia"), "{answered}");

    let control = bot.dm(&people.lia).say(LAYOFFS).await;
    control.assert_says(&[LIA_PRIVATE]);
}
