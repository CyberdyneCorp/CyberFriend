//! Richer personal facts: address, birth date, several wallets, robust introductions.
//!
//! Written from production: a clause ran to the next recognised starter, and "tenho", "nasci" and
//! "morro" were not starters, so one message saved only the full name. "walet" was not a wallet, and
//! "meu email X" without "é" was not an email.
use cyberfriend_core::{
    app::{
        asker::{AskerFacts, answering_with_facts, render_asker_context},
        fact_replies::{Forgotten, fact_forgotten_reply, possessive, shown_value},
        facts::{FactResult, PersonalFactsService},
        language::Language::{English, Portuguese},
        reasoning::service::WHICH_SAVED_WALLET,
        routing::{AGE, FactAction, WHERE_YOURE_FROM, fact_intent, states_own_contact},
    },
    domain::{
        audience::DeliveryMode,
        chain::{named_by_suffix, suffix_list},
        identity::{Channels, Viewer},
    },
    ports::facts::{FactKind, MAX_WALLETS_PER_KIND},
};
use serde_json::json;

use crate::support::{
    corpus::question_in,
    facts::{Desk, LEO, asker_block, sets},
    front::Recording,
    person,
    routing::{ALL, Stack, WALLET as WALLET_TOOL, asking, calling},
};

const PRODUCTION: &str = "Oi Me chamo Leonardo Araujo dos Santos pode me Chamar de Leo, tenho 45 \
                          anos nasci em 21/06/1981 meu telefone e +5521980703795 morro no Rio de \
                          Janeiro Brasil, Vargem Grande minha walet e \
                          0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0 meu email \
                          leonardoaraujo.santos@gmail.com";
const TYPED: &str = "0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0";
const WALLET: &str = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";
const OTHER: &str = "0xd8da6bf26964af9d7eed9e03e53415d37aa96045";
const BTC: &str = "bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq";
const EMAIL: &str = "leonardoaraujo.santos@gmail.com";
const ADDRESS: &str = "Rio de Janeiro Brasil, Vargem Grande";

fn stated<const N: usize>(facts: [(FactKind, &str); N]) -> Vec<(FactKind, String)> {
    let owned = |(kind, value): (FactKind, &str)| (kind, value.to_owned());
    facts.into_iter().map(owned).collect()
}

fn states_only(text: &str, kind: FactKind, value: &str) {
    assert_eq!(sets(text), stated([(kind, value)]), "{text}");
}

fn action(text: &str) -> Option<FactAction> {
    fact_intent(text).map(|intent| intent.action)
}

/// Leo, with both wallets saved.
async fn two_wallets() -> Desk {
    let desk = Desk::new();
    desk.dm(&format!("minha carteira é {TYPED}")).await;
    desk.dm(&format!("my wallet is {OTHER}")).await;
    assert_eq!(desk.saved(FactKind::EthWallet), [WALLET, OTHER]);
    desk
}

// --- the production message ---------------------------------------------------

#[test]
fn the_production_introduction_is_every_fact_it_states() {
    let intent = fact_intent(PRODUCTION).unwrap();
    assert_eq!(intent.action, FactAction::SetMany);
    assert_eq!(
        intent.sets,
        stated([
            (FactKind::FullName, "Leonardo Araujo dos Santos"),
            (FactKind::PreferredName, "Leo"),
            (FactKind::BirthDate, "21/06/1981"),
            (FactKind::Phone, "+5521980703795"),
            (FactKind::HomeAddress, ADDRESS),
            (FactKind::EthWallet, TYPED),
            (FactKind::Email, EMAIL),
        ])
    );
    assert_eq!(intent.not_kept, [AGE]);
}

#[tokio::test]
async fn the_production_introduction_is_saved_and_confirmed_in_portuguese() {
    let desk = Desk::new();
    let text = desk.dm(PRODUCTION).await;
    assert!(desk.answers.seen().is_empty());
    for (kind, value) in [
        (FactKind::FullName, "Leonardo Araujo dos Santos"),
        (FactKind::PreferredName, "Leo"),
        (FactKind::Phone, "+5521980703795"),
        (FactKind::HomeAddress, ADDRESS),
        (FactKind::BirthDate, "1981-06-21"),
        (FactKind::Email, EMAIL),
        (FactKind::EthWallet, WALLET),
    ] {
        assert_eq!(desk.saved(kind), [value]);
    }
    let expected = [
        "Aqui está o que salvei:",
        "✓ Nome completo: **Leonardo Araujo dos Santos**",
        "✓ Nome preferido: **Leo**",
        "✓ Data de nascimento: **21 de junho de 1981**",
        "✓ Telefone: **+5521980703795**",
        "✓ Endereço: **Rio de Janeiro Brasil, Vargem Grande**",
        // "Ethereum" keeps its capital.
        "✓ Carteira Ethereum: **0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0**",
        "✓ E-mail: `leonardoaraujo.santos@gmail.com`",
        "✗ Idade: não guardo, ela vem da sua data de nascimento",
    ];
    assert_eq!(text.lines().collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn in_a_channel_nothing_private_from_the_introduction_is_repeated() {
    let desk = Desk::new();
    let text = desk.channel(PRODUCTION).await;
    assert_eq!(desk.saved(FactKind::HomeAddress), [ADDRESS]);
    for private in ["980703795", "Vargem", "1981", WALLET, EMAIL] {
        assert!(!text.contains(private), "{private}");
    }
    assert!(text.contains("✓ Endereço: salvo (mostrado só em mensagem direta)"));
    assert!(text.contains("✓ Data de nascimento: salvo (mostrado só em mensagem direta)"));
    assert!(text.contains("Leonardo Araujo dos Santos"));
}

#[test]
fn the_production_introduction_is_withheld_from_the_corpus() {
    assert!(states_own_contact(PRODUCTION));
}

#[test]
fn an_address_or_birth_date_alone_is_withheld_from_the_corpus() {
    for text in [
        "moro em Vargem Grande, Rio de Janeiro",
        "nasci em 21/06/1981",
        "i live in Lisbon",
    ] {
        assert!(states_own_contact(text), "{text}");
    }
}

// --- value cutting --------------------------------------------------------------

#[test]
fn a_value_stops_where_the_person_moved_on() {
    use FactKind::{BirthDate, FullName, Phone, PreferredName};
    #[rustfmt::skip]
    let cases = [
        ("pode me chamar de Leo, sou dev", PreferredName, "Leo"),
        ("call me Leo and I'm a dev", PreferredName, "Leo"),
        ("me chamo Leo e sou dev", PreferredName, "Leo"),
        ("meu nome é Leonardo Araujo e sou dev", FullName, "Leonardo Araujo"),
        // " e " before a capitalised word is part of a Brazilian surname.
        ("meu nome é Maria Araujo e Silva", FullName, "Maria Araujo e Silva"),
        ("my name is Leonardo A. Santos", FullName, "Leonardo A. Santos"),
        ("meu telefone é +55 (21) 98070-3795 me liga", Phone, "+55 (21) 98070-3795"),
        ("nasci em 21/06/1981 no Rio", BirthDate, "21/06/1981"),
    ];
    for (text, kind, value) in cases {
        states_only(text, kind, value);
    }
}

#[test]
fn an_introduction_clause_does_not_run_the_name_into_the_age() {
    assert_eq!(
        sets("me chamo Leo, tenho 45 anos, meu email é leo@example.com"),
        stated([
            (FactKind::PreferredName, "Leo"),
            (FactKind::Email, "leo@example.com"),
        ])
    );
}

// --- typos and missing verbs --------------------------------------------------------

#[test]
fn every_way_of_giving_a_wallet() {
    for before in [
        "minha walet e",
        "minha wallet é",
        "minha carteira",
        "my walet is",
        "my wallet",
        "add my wallet",
        "adicione a carteira",
    ] {
        states_only(&format!("{before} {TYPED}"), FactKind::EthWallet, TYPED);
    }
}

#[test]
fn a_value_of_the_right_shape_needs_no_verb() {
    for (text, kind, value) in [
        (
            "meu email leo@example.com",
            FactKind::Email,
            "leo@example.com",
        ),
        (
            "my email: leo@example.com",
            FactKind::Email,
            "leo@example.com",
        ),
        (
            "meu telefone +5521980703795",
            FactKind::Phone,
            "+5521980703795",
        ),
        ("my phone 021 98070 3795", FactKind::Phone, "021 98070 3795"),
    ] {
        states_only(text, kind, value);
    }
}

#[test]
fn a_home_address_in_either_language() {
    for (text, value) in [
        ("morro no Rio de Janeiro", "Rio de Janeiro"),
        ("moro em Vargem Grande", "Vargem Grande"),
        ("eu moro na Rua das Flores, 12", "Rua das Flores, 12"),
        (
            "meu endereço é Rua das Flores 12, Rio",
            "Rua das Flores 12, Rio",
        ),
        ("I live in Lisbon, Portugal", "Lisbon, Portugal"),
        (
            "my home address is 10 Downing St, London",
            "10 Downing St, London",
        ),
    ] {
        states_only(text, FactKind::HomeAddress, value);
    }
}

#[test]
fn a_birth_date_in_either_language() {
    for (text, value) in [
        ("nasci em 21/06/1981", "21/06/1981"),
        ("nasci em 21 de junho de 1981", "21 de junho de 1981"),
        ("minha data de nascimento é 1981-06-21", "1981-06-21"),
        ("I was born on June 21 1981", "June 21 1981"),
        ("born on 21 June 1981", "21 June 1981"),
        ("my birthday is 21-06-1981", "21-06-1981"),
    ] {
        states_only(text, FactKind::BirthDate, value);
    }
}

#[test]
fn what_is_not_a_fact_statement() {
    for text in [
        // "morro" is also "I die" and "hill": without "no/na/em" it is neither.
        "morro de medo de aranha",
        "my email bounced",
        "what's my wallet balance?",
        "tenho 45 anos",
        "why does everyone say I live in the office?",
    ] {
        let found = action(text);
        let sets = matches!(found, Some(FactAction::Set | FactAction::SetMany));
        assert!(!sets, "{text}: {found:?}");
    }
}

#[test]
fn where_somebody_is_from_is_not_kept_as_an_address() {
    let intent = fact_intent("me chamo Leo e sou de Recife").unwrap();
    assert_eq!(intent.action, FactAction::SetMany);
    assert_eq!(intent.not_kept, [WHERE_YOURE_FROM]);
}

// --- several wallets -----------------------------------------------------------------

#[tokio::test]
async fn a_second_wallet_is_added_and_both_are_shown() {
    let desk = two_wallets().await;
    let shown = desk.dm("quais são minhas carteiras?").await;
    assert!(shown.contains(WALLET) && shown.contains(OTHER));
}

#[tokio::test]
async fn the_wallet_cap_is_refused_with_how_to_make_room() {
    let desk = Desk::new();
    for id in 1..=MAX_WALLETS_PER_KIND {
        desk.dm(&format!("my wallet is 0x{id:040x}")).await;
    }
    let text = desk.dm(&format!("minha carteira é {TYPED}")).await;
    assert_eq!(desk.saved(FactKind::EthWallet).len(), MAX_WALLETS_PER_KIND);
    assert!(text.contains("você já tem 5 salvas"));
    assert!(text.contains("esqueça minha carteira 0x"));
}

#[tokio::test]
async fn forgetting_one_wallet_by_its_address_keeps_the_other() {
    let desk = two_wallets().await;
    let text = desk
        .channel(&format!("esqueça minha carteira {TYPED}"))
        .await;
    assert_eq!(desk.saved(FactKind::EthWallet), [OTHER]);
    // The address is not repeated: this is a channel.
    assert_eq!(
        text,
        "Pronto. Se essa carteira Ethereum estava salva, não está mais."
    );
}

#[tokio::test]
async fn forgetting_the_wallets_forgets_every_one() {
    for text in ["forget my wallets", "esqueça minhas carteiras"] {
        let desk = two_wallets().await;
        desk.dm("call me Leo").await;
        desk.dm(text).await;
        assert!(desk.saved(FactKind::EthWallet).is_empty(), "{text}");
        assert_eq!(desk.saved(FactKind::PreferredName), ["Leo"]);
    }
}

#[test]
fn the_forget_replies_name_the_wallets_in_the_plural() {
    let reply = |language| fact_forgotten_reply(Forgotten::Kind(FactKind::EthWallet), language);
    assert_eq!(
        reply(Portuguese),
        "Pronto. Não tenho mais suas carteiras Ethereum."
    );
    assert_eq!(
        reply(English),
        "Done. I don't have your Ethereum wallets any more."
    );
}

#[test]
fn portuguese_possessives_agree() {
    for (kind, expected) in [
        (FactKind::HomeAddress, "seu endereço"),
        (FactKind::BirthDate, "sua data de nascimento"),
        (FactKind::EthWallet, "sua carteira Ethereum"),
    ] {
        assert_eq!(possessive(kind, Portuguese), expected);
    }
}

#[test]
fn a_birth_date_is_shown_spelled_out() {
    let shown = |language| shown_value(FactKind::BirthDate, "1981-06-21", language);
    assert_eq!(shown(English), "21 June 1981");
    assert_eq!(shown(Portuguese), "21 de junho de 1981");
}

#[test]
fn each_kind_can_be_forgotten_by_name() {
    for (text, kind) in [
        ("forget my address", FactKind::HomeAddress),
        ("esqueça minha data de nascimento", FactKind::BirthDate),
        ("forget my phone number", FactKind::Phone),
        ("esqueça meu nome completo", FactKind::FullName),
    ] {
        let intent = fact_intent(text).unwrap();
        let found = (intent.action, intent.kind, intent.value);
        assert_eq!(found, (FactAction::Forget, Some(kind), None), "{text}");
    }
}

// --- the prompt, and whoever reads the saved wallets -------------------------------------

#[tokio::test]
async fn every_wallet_reaches_a_direct_message_prompt_whole() {
    let wallets: Vec<_> = (1..=MAX_WALLETS_PER_KIND)
        .map(|id| format!("0x{id:040x}"))
        .collect();
    let facts = AskerFacts {
        home_address: Some(ADDRESS.into()),
        birth_date: Some("1981-06-21".into()),
        eth_wallets: wallets.clone(),
        ..AskerFacts::new(person(LEO))
    };
    let question = question_in(DeliveryMode::DirectMessage, &person(LEO), "hi", &[], &[]);
    let block = answering_with_facts(Some(facts), async { render_asker_context(&question) }).await;
    let block = asker_block(&block);
    assert_eq!(block["eth_wallets"], json!(wallets));
    assert_eq!(block["home_address"], ADDRESS);
    assert_eq!(block["birth_date"], "1981-06-21");
}

const ORDINARY: &str = "what did the team decide yesterday?";

#[tokio::test]
async fn a_channel_prompt_holds_no_address_birth_date_or_wallet() {
    let desk = Desk::new();
    desk.dm(PRODUCTION).await;
    desk.channel(ORDINARY).await;
    let (system, user) = desk.answers.last_prompt();
    assert!(user.contains("Leo"));
    for private in ["Vargem", "1981", WALLET, EMAIL, "980703795"] {
        assert!(
            !system.contains(private) && !user.contains(private),
            "{private}"
        );
    }
}

#[tokio::test]
async fn a_direct_message_prompt_holds_every_saved_fact() {
    let desk = Desk::new();
    desk.dm(PRODUCTION).await;
    desk.dm(&format!("my wallet is {OTHER}")).await;
    desk.dm(ORDINARY).await;
    let (_, user) = desk.answers.last_prompt();
    for private in [ADDRESS, "1981-06-21", WALLET, OTHER, EMAIL] {
        assert!(user.contains(private), "{private}");
    }
}

/// Only the first wallet of each kind was once an authorised value, so a lookup of the second was
/// refused by the egress guard.
#[tokio::test]
async fn egress_values_hold_every_saved_wallet() {
    let desk = two_wallets().await;
    desk.dm(ORDINARY).await;
    let values = desk.answers.seen().pop().unwrap().asker_values;
    assert!(values.contains(WALLET) && values.contains(OTHER));
}

/// What the one chain tool was asked to read, or the reply when nothing was read.
async fn lookup(text: &str, saved: &[&str]) -> Result<String, String> {
    const TOTAL: &str = "defi_positions:portfolio_summary";
    let tools: Vec<_> = ALL.into_iter().chain([TOTAL]).collect();
    let name = if text.contains("total") {
        TOTAL
    } else if text.contains("aave") {
        "defi_positions:lending_positions"
    } else {
        WALLET_TOOL
    };
    let surface = calling(&tools, name, json!({}), "1.5 ETH");
    let stack = Stack::over(surface);
    let outcome = stack.ask(&asking(text, saved)).await;
    assert!(!stack.searched());
    match &stack.invocations()[..] {
        [request] => Ok(request.question.clone()),
        [] => Err(outcome.answer.text),
        more => panic!("{} calls", more.len()),
    }
}

async fn reads(text: &str, saved: &[&str], read: &[&str]) {
    let question = lookup(text, saved).await.unwrap();
    for wallet in saved {
        assert_eq!(question.contains(wallet), read.contains(wallet), "{text}");
    }
}

#[tokio::test]
async fn a_portfolio_sums_every_saved_wallet() {
    reads(
        "quanto eu tenho no total?",
        &[WALLET, OTHER],
        &[WALLET, OTHER],
    )
    .await;
}

#[tokio::test]
async fn a_balance_with_several_saved_wallets_asks_which() {
    let asked = lookup("qual o saldo da minha carteira?", &[WALLET, OTHER]).await;
    let which = format!("{WHICH_SAVED_WALLET}\n`…75e0`, `…6045`");
    assert_eq!(asked, Err(which));
}

#[tokio::test]
async fn a_balance_names_one_of_several_by_its_last_characters() {
    let saved = [WALLET, OTHER];
    reads("qual o saldo da minha carteira …75e0?", &saved, &[WALLET]).await;
    let ending = "what's my aave health factor on the one ending 6045?";
    reads(ending, &saved, &[OTHER]).await;
}

#[tokio::test]
async fn one_saved_wallet_is_used_as_before() {
    reads("qual o saldo da minha carteira?", &[WALLET], &[WALLET]).await;
}

#[test]
fn a_suffix_never_introduces_an_address() {
    let cafe = [format!("0x{}cafe", "0".repeat(36))];
    let none: [&str; 0] = [];
    assert_eq!(
        named_by_suffix("the one ending 75e0", &[OTHER.into()]),
        none
    );
    // A bare hex word with no digit is a word, not a suffix.
    assert_eq!(named_by_suffix("my cafe wallet", &cafe), none);
    assert_eq!(named_by_suffix("…cafe", &cafe), cafe);
    let both = [WALLET.into(), OTHER.into()];
    assert_eq!(suffix_list(&both), "`…75e0`, `…6045`");
}

#[tokio::test]
async fn the_which_wallet_reply_lists_the_suffixes_and_reads_nothing() {
    let surface = calling(&ALL, WALLET_TOOL, json!({}), "1.5 ETH");
    let stack = Stack::over(surface);
    let asked = asking("what is my wallet balance?", &[WALLET, OTHER]);
    let text = stack.ask(&asked).await.answer.text;
    assert_eq!(text, format!("{WHICH_SAVED_WALLET}\n`…75e0`, `…6045`"));
    assert!(stack.invocations().is_empty() && !stack.searched());
}

#[tokio::test]
async fn a_stored_fact_result_for_a_new_wallet_is_stored() {
    let service = PersonalFactsService::new(Desk::new().store);
    let leo = Viewer {
        person: person(LEO),
        visible_channels: Channels::new(),
    };
    let result = service.remember(&leo, FactKind::EthWallet, TYPED).await;
    let FactResult::Stored(fact) = result.unwrap() else {
        panic!("not stored");
    };
    assert_eq!(fact.value(), WALLET);
}

// --- review findings ----------------------------------------------------------------------

/// "I'm 45, " is 8 characters, and a starter that close to the previous one was once dropped: the
/// email clause merged into the age and the message was archived.
#[test]
fn a_short_age_does_not_hide_the_contact_after_it() {
    for text in [
        "I'm 45, my email is a@b.com",
        "I'm 45 my email is a@b.com",
        "I'm 45, my phone is +55 21 98070-3795",
        "i am 30, my phone is +55 21 98070-3795",
    ] {
        assert!(states_own_contact(text), "{text}");
    }
}

#[test]
fn a_birthplace_alone_is_not_a_birth_date() {
    for text in ["nasci em São Paulo", "I was born in London"] {
        assert_eq!(fact_intent(text), None, "{text}");
    }
}

#[test]
fn a_birthplace_in_an_introduction_is_named_as_not_kept() {
    let intent = fact_intent("Me chamo Leo, nasci em São Paulo e moro no Rio").unwrap();
    assert_eq!(intent.action, FactAction::SetMany);
    let kept = [
        (FactKind::PreferredName, "Leo"),
        (FactKind::HomeAddress, "Rio"),
    ];
    assert_eq!(intent.sets, stated(kept));
    assert_eq!(intent.not_kept, [WHERE_YOURE_FROM]);
}

/// A crypto user's "my address" is as often a wallet; the direct-message answer path has both.
#[test]
fn a_bare_my_address_question_is_answered_not_read_as_the_home_address() {
    for text in ["what is my address?", "qual é o meu endereço?"] {
        assert_eq!(fact_intent(text), None, "{text}");
    }
}

#[test]
fn the_home_address_is_still_shown_when_asked_for_by_name() {
    for text in [
        "what's my home address?",
        "qual é o meu endereço residencial?",
        "onde eu moro?",
    ] {
        let intent = fact_intent(text).unwrap();
        let found = (intent.action, intent.kind);
        assert_eq!(
            found,
            (FactAction::Show, Some(FactKind::HomeAddress)),
            "{text}"
        );
    }
}

#[test]
fn a_verbless_value_asked_as_a_question_is_not_saved() {
    for text in [
        "minha carteira 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0?",
        "my wallet 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0?",
        "my email x@y.com?",
        "meu telefone 21980703795?",
    ] {
        assert_ne!(action(text), Some(FactAction::Set), "{text}");
    }
}

#[test]
fn loose_phrases_are_not_an_address_or_an_age() {
    for text in [
        "I live in fear of liquidation",
        "Subi o morro no domingo, meu email é a@b.com",
        "I'm 100% sure my wallet is 0xB26B933a075fBB3D4E8b0925CAd4f2bc345475e0",
        "I'm 5 minutes away, my email is a@b.com",
    ] {
        let Some(intent) = fact_intent(text) else {
            continue;
        };
        let mut kinds = intent.sets.iter().map(|(kind, _)| *kind).chain(intent.kind);
        assert!(!kinds.any(|kind| kind == FactKind::HomeAddress), "{text}");
        assert!(!intent.not_kept.contains(&AGE), "{text}");
    }
}

#[test]
fn a_contact_after_a_hill_is_still_withheld() {
    let text = "Subi o morro no domingo, meu email é a@b.com";
    assert!(states_own_contact(text));
}

#[tokio::test]
async fn forgetting_the_wallet_with_several_saved_asks_which() {
    for text in ["forget my wallet", "esqueça minha carteira"] {
        let desk = two_wallets().await;
        let asked = desk.dm(text).await;
        // Nothing deleted.
        assert_eq!(desk.saved(FactKind::EthWallet), [WALLET, OTHER]);
        assert!(asked.contains("`…75e0`") && asked.contains("`…6045`"));
        assert!(!asked.to_lowercase().contains(WALLET) && !asked.contains(OTHER));
    }
}

#[tokio::test]
async fn forgetting_one_of_several_wallets_by_its_last_characters() {
    let desk = two_wallets().await;
    let text = desk.dm("esqueça minha carteira …75e0").await;
    assert_eq!(desk.saved(FactKind::EthWallet), [OTHER]);
    assert_eq!(
        text,
        "Pronto. Se essa carteira Ethereum estava salva, não está mais."
    );
}

#[tokio::test]
async fn a_suffix_that_matches_no_saved_wallet_forgets_nothing() {
    let desk = Desk::new();
    desk.dm(&format!("my wallet is {TYPED}")).await;
    desk.dm("forget my wallet …1a2b").await;
    assert_eq!(desk.saved(FactKind::EthWallet), [WALLET]);
}

#[tokio::test]
async fn forgetting_the_only_wallet_needs_no_choice() {
    let desk = Desk::new();
    desk.dm(&format!("my wallet is {TYPED}")).await;
    desk.dm("forget my wallet").await;
    assert!(desk.rows().is_empty());
}

#[tokio::test]
async fn forgetting_the_wallets_covers_bitcoin_too() {
    for (text, expected) in [
        (
            "forget my wallets",
            "Done. I don't have any of your wallets any more.",
        ),
        (
            "esqueça todas as minhas carteiras",
            "Pronto. Não tenho mais nenhuma das suas carteiras.",
        ),
    ] {
        let desk = Desk::answering(Recording::new());
        desk.dm(&format!("my wallet is {TYPED}")).await;
        desk.dm(&format!("my btc wallet is {BTC}")).await;
        assert_eq!(desk.saved(FactKind::BtcWallet), [BTC]);
        assert_eq!(desk.dm(text).await, expected);
        assert!(desk.rows().is_empty());
    }
}
