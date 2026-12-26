//! A whole introduction, as it was sent in production, through the assembled bot.
//!
//! The message once saved the full name and nothing else, and said that the phone number was "too
//! long". Every fact it states is looked up by SQL, and the reply is the text Discord received.

use crate::harness::{E2EBot, GENERAL, NOW};

pub const INTRODUCTION: &str = "Oi Me chamo Leonardo Araujo dos Santos pode me Chamar de Leo, tenho 45 anos \
     nasci em 21/06/1981 meu telefone e +5521980703795 morro no Rio de Janeiro \
     Brasil, Vargem Grande minha walet e 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0 \
     meu email leonardoaraujo.santos@gmail.com";
pub const EMAIL: &str = "leonardoaraujo.santos@gmail.com";
const WALLET: &str = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";
const OTHER_WALLET: &str = "0xd8da6bf26964af9d7eed9e03e53415d37aa96045";
const PHONE: &str = "+5521980703795";
const ADDRESS: &str = "Rio de Janeiro Brasil, Vargem Grande";
const STORED: [(&str, &str); 7] = [
    ("full_name", "Leonardo Araujo dos Santos"),
    ("preferred_name", "Leo"),
    ("birth_date", "1981-06-21"),
    ("phone", PHONE),
    ("home_address", ADDRESS),
    ("eth_wallet", WALLET),
    ("email", EMAIL),
];
const PRIVATE: [&str; 6] = ["980703795", "Vargem", "1981", "junho", WALLET, EMAIL];

fn owned(facts: &[(&str, &str)]) -> Vec<(String, String)> {
    facts
        .iter()
        .map(|(kind, value)| ((*kind).to_owned(), (*value).to_owned()))
        .collect()
}

#[tokio::test]
async fn the_production_introduction_in_a_dm_stores_every_fact() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let turn = dm.say(INTRODUCTION).await;

    assert_eq!(bot.fact_rows(&leo).await, owned(&STORED));
    assert!(
        !turn.searched,
        "the introduction was answered from the archive"
    );
    let text = turn.text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        [
            "Aqui está o que salvei:",
            "✓ Nome completo: **Leonardo Araujo dos Santos**",
            "✓ Nome preferido: **Leo**",
            "✓ Data de nascimento: **21 de junho de 1981**",
            &format!("✓ Telefone: **{PHONE}**"),
            &format!("✓ Endereço: **{ADDRESS}**"),
            &format!("✓ Carteira Ethereum: **{WALLET}**"),
            &format!("✓ E-mail: `{EMAIL}`"),
            "✗ Idade: não guardo, ela vem da sua data de nascimento",
        ]
    );
    turn.assert_portuguese();
    // Nothing of it was kept as a turn of the conversation either.
    assert!(dm.memory_turns().await.is_empty());
}

#[tokio::test]
async fn what_do_you_know_about_me_lists_everything_in_a_dm() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(INTRODUCTION).await;
    dm.say("minha carteira é 0xd8dA6BF26964aF9D7eEd9e03E53415d37aA96045")
        .await;

    let turn = dm.say("o que você sabe sobre mim?").await;

    assert!(
        turn.text()
            .starts_with("Aqui está o que você me pediu para guardar:")
    );
    turn.assert_says(&[
        "Leonardo Araujo dos Santos",
        "**Leo**",
        "21 de junho de 1981",
        PHONE,
        ADDRESS,
        WALLET,
        OTHER_WALLET,
        EMAIL,
    ]);
    turn.assert_portuguese();
}

#[tokio::test]
async fn in_a_channel_it_is_stored_but_nothing_private_is_shown() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let general = bot.channel(GENERAL, &leo);

    let turn = general.say(INTRODUCTION).await;

    assert_eq!(bot.fact_rows(&leo).await, owned(&STORED));
    turn.assert_hides(&PRIVATE);
    for hidden in [
        "Telefone",
        "Endereço",
        "Data de nascimento",
        "Carteira Ethereum",
        "E-mail",
    ] {
        turn.assert_says(&[&format!(
            "✓ {hidden}: salvo (mostrado só em mensagem direta)"
        )]);
    }
    turn.assert_says(&["Leonardo Araujo dos Santos"]);

    let shown = general.say("o que você sabe sobre mim?").await;
    shown.assert_hides(&PRIVATE);
}

/// Whether ingest stores what somebody says in #general, through its own gateway listener.
async fn archived(bot: &E2EBot, said: &str) -> bool {
    let leo = bot.person("Leo").await;
    bot.ingest
        .deliver(bot.discord.chatter(&leo, GENERAL, said, &[], NOW))
        .await
}

#[tokio::test]
async fn the_channel_message_is_withheld_from_the_corpus() {
    let bot = E2EBot::start().await;

    assert!(!archived(&bot, INTRODUCTION).await);
    assert!(archived(&bot, "the deploy is done, ship it").await);

    let kept: i64 = bot
        .database()
        .value("SELECT count(*) FROM message WHERE content LIKE '%Vargem%'")
        .await;
    assert_eq!(kept, 0);
}

#[tokio::test]
async fn forget_my_wallet_with_two_saved_asks_which_before_deleting() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("minha carteira é {WALLET}")).await;
    dm.say(&format!("minha carteira é {OTHER_WALLET}")).await;

    let asked = dm.say("esqueça minha carteira").await;

    asked.assert_says(&["`…75e0`", "`…6045`"]);
    let both = owned(&[("eth_wallet", WALLET), ("eth_wallet", OTHER_WALLET)]);
    assert_eq!(bot.fact_rows(&leo).await, both);

    dm.say("esqueça minha carteira …6045").await;

    assert_eq!(bot.fact_rows(&leo).await, owned(&[("eth_wallet", WALLET)]));
}

#[tokio::test]
async fn an_age_before_an_email_in_a_channel_is_withheld_from_the_corpus() {
    let bot = E2EBot::start().await;
    assert!(!archived(&bot, "I'm 45, my email is a@b.com").await);
}
