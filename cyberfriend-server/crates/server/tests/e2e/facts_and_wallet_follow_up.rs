//! A direct message from production, replayed: facts said loosely, and the wallet just given.
//!
//! ```text
//! Guarde na sua memoria que eu quero os meus valores em reais brasileiro
//! Oque vide sabe sobre mim ?
//! Você sabe qual é a moeda do meu país ?
//! verifique as pools de liquidez nesta wallet 0xa11C…75e0
//! Porque você não respondeu o valor ... na minha moeda de base?  -> "Qual carteira?"
//! A carteira que eu acabei de passar                              -> search of the archive
//! ```
//!
//! Each line about a fact was looked for in the archive, and the follow-ups asked for an address typed
//! two turns before. The address a follow-up may use is the asker's own, typed in the same
//! conversation: never somebody else's message, never retrieved content, never from another place.
use chrono::TimeDelta;

use crate::harness::{COLLEAGUE_CRYPTO, E2EBot, Edge, GENERAL, NOW, Person, Turn};

const ADDRESS: &str = "0xa11Ce5d0C4F27B9E6308d1f5a2E4B7C96D0875e0";
const COLLEAGUES_ADDRESS: &str = "0xD5C95aF87F6e1E83507AC96b2eE4484B9AFEbDd5";
const ANAS_ADDRESS: &str = "0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";

const WHY_NOT_IN_MY_CURRENCY: &str =
    "Porque você não respondeu o valor das pools na minha moeda de base?";
const JUST_GAVE: &str = "A carteira que eu acabei de passar";

fn pools(address: &str) -> String {
    format!("verifique as pools de liquidez nesta wallet {address}")
}

fn assert_no_foreign_reads(bot: &E2EBot, since: usize) {
    for address in [COLLEAGUES_ADDRESS, ANAS_ADDRESS] {
        assert!(
            !bot.web.read_about(address, since),
            "read {address}, which the asker never typed"
        );
    }
}

fn assert_from_the_chain(turn: &Turn) {
    assert_eq!(turn.edge(), Edge::Chain, "{}", turn.text());
    assert!(!turn.searched, "the follow-up searched the archive");
}

/// Neither an edge nor the archive.
fn assert_from_nothing(turn: &Turn) {
    assert_eq!(turn.edge(), Edge::None, "{}", turn.text());
}

// --- the facts -----------------------------------------------------------------------------

#[tokio::test]
async fn a_currency_kept_in_memory_is_saved_and_shown() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);

    let wish = "Guarde na sua memoria que eu quero os meus valores em reais brasileiro";
    let saved = dm.say(wish).await;

    assert_from_nothing(&saved);
    saved.assert_says(&["também em **real brasileiro (BRL)**"]);
    assert_eq!(bot.facts_of(&leo).await["preferred_currency"], "BRL");

    let shown = dm.say("Oque vide sabe sobre mim ?").await;

    assert!(!shown.searched);
    shown.assert_says(&["• Moeda preferida: **real brasileiro (BRL)**"]);
    shown.assert_portuguese();

    let currency = dm.say("Você sabe qual é a moeda do meu país ?").await;

    assert!(!currency.searched);
    currency.assert_says(&["Moeda preferida: **real brasileiro (BRL)**"]);
}

#[tokio::test]
async fn the_currency_asked_for_with_none_saved_says_how_to_save_it() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;

    let turn = bot
        .dm(&leo)
        .say("Você sabe qual é a moeda do meu país ?")
        .await;

    assert_from_nothing(&turn);
    turn.assert_says(&[
        "Não tenho uma moeda preferida salva para você",
        "`minha moeda é o real`",
    ]);
    turn.assert_portuguese();
}

// --- the wallet just given --------------------------------------------------------------------

#[tokio::test]
async fn in_a_dm_the_follow_ups_read_the_wallet_the_asker_just_typed() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    let first = dm.say(&pools(ADDRESS)).await;
    assert_eq!(first.edge(), Edge::Chain);
    assert!(bot.web.read_about(ADDRESS, 0));

    let since = bot.web.count();
    let why = dm.say(WHY_NOT_IN_MY_CURRENCY).await;

    assert_from_the_chain(&why);
    assert!(
        bot.web.read_about(ADDRESS, since),
        "asked which wallet, about the one just given"
    );
    why.assert_hides(&["Qual carteira", "Which wallet"]);
    assert_no_foreign_reads(&bot, since);

    let since = bot.web.count();
    let again = dm.say(JUST_GAVE).await;

    assert_from_the_chain(&again);
    assert!(bot.web.read_about(ADDRESS, since));
    again.assert_hides(&[COLLEAGUE_CRYPTO]);
    assert_no_foreign_reads(&bot, since);
}

/// The order of production: the address typed, a question the route could not place, then "the wallet
/// I just gave you", which is that question asked again.
#[tokio::test]
async fn the_bare_follow_up_re_asks_the_question_that_got_which_wallet() {
    let bot = E2EBot::start().await;
    let leo = bot.person("Leo").await;
    let dm = bot.dm(&leo);
    dm.say(&format!("qual o saldo de {ADDRESS}?")).await;
    for between in ["obrigado", "que dia é hoje?", "e o bitcoin, como está?"] {
        dm.say(between).await;
    }

    let since = bot.web.count();
    let turn = dm.say("the wallet I just gave you").await;

    assert_from_the_chain(&turn);
    assert!(bot.web.read_about(ADDRESS, since));
}

/// Ana's address, asked about and mentioned in #general.
async fn ana_talks_about_hers(bot: &E2EBot, ana: &Person) {
    bot.channel(GENERAL, ana).say(&pools(ANAS_ADDRESS)).await;
    let said = format!("minha carteira nova é {ANAS_ADDRESS}");
    bot.chatter(GENERAL, ana, &said, &[], NOW - TimeDelta::minutes(5))
        .await;
}

#[tokio::test]
async fn in_a_channel_only_the_address_the_asker_typed_there_is_used() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    ana_talks_about_hers(&bot, &ana).await;
    let general = bot.channel(GENERAL, &leo);
    general.say(&pools(ADDRESS)).await;

    let since = bot.web.count();
    let why = general.say(WHY_NOT_IN_MY_CURRENCY).await;
    let again = general.say(JUST_GAVE).await;

    assert_from_the_chain(&why);
    assert_from_the_chain(&again);
    assert!(bot.web.read_about(ADDRESS, since));
    assert_no_foreign_reads(&bot, since);
}

#[tokio::test]
async fn an_address_only_somebody_else_typed_or_the_corpus_holds_is_never_used() {
    let bot = E2EBot::start().await;
    let (leo, ana) = (bot.person("Leo").await, bot.person("Ana").await);
    ana_talks_about_hers(&bot, &ana).await;
    // Leo's own address, but typed in a direct message: another place, not this one.
    bot.dm(&leo)
        .say(&format!("qual o saldo de {ADDRESS}?"))
        .await;
    let general = bot.channel(GENERAL, &leo);

    let since = bot.web.count();
    let mine = general.say("quais as minhas pools de liquidez?").await;
    let again = general.say(JUST_GAVE).await;

    for turn in [&mine, &again] {
        assert_from_nothing(turn);
        turn.assert_says(&["0x"]); // It asks for the address.
        turn.assert_hides(&[COLLEAGUE_CRYPTO]);
    }
    assert_no_foreign_reads(&bot, since);
    assert!(
        !bot.web.read_about(ADDRESS, since),
        "an address from the DM leaked into the channel"
    );
}
