//! Wallet activity: the classifier, the explorer cursor, the window and the answer.
//!
//! The fixtures are real rows reduced (`activity_rows`): a week of an EIP-7702 wallet whose relayed
//! actions the address list does not show, and a day of address poisoning Blockscout rated "ok"
//! throughout.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

use chrono::{DateTime, TimeDelta, Utc};
use cyberfriend_adapters::{
    chain::{
        aave::{Wrapper, Wrapping},
        activity::{
            Action, ChainActivity, Hidden, Judged, Kind, Prices, Recognised, Selectors, judge,
            looks_like, needs_selectors, plain_symbol, transactions,
        },
        activity_explorer::{
            MAX_PAGES, Row, Rows, activity_rows, multicall_selectors, next_cursor,
        },
        activity_reader::with_freshness,
        activity_render::{MAX_LINES, render_activity},
        deployments::{DEPLOYMENTS, NATIVE},
        positions::TokenInfo,
        tokens::{ARBITRUM, BASE, ETHEREUM},
    },
    http::Response,
};
use cyberfriend_core::{
    app::{
        currency::Conversion,
        language::Language,
        wallet_activity::{ActivityWindow, MAX_DAYS, activity_window},
    },
    pydecimal::{PyDecimal, dec},
};
use regex::Regex;
use serde_json::{Value, json};

use crate::{
    activity_rows::{
        AUSDC, AWETH, DEBT_USDC, GATEWAY, LOOKALIKE_1, OTHER_WALLET, REAL_PAYEE, RELAYER_FEES,
        USDC, V3_MANAGER, WALLET, WETH, ZERO, ZERO_VALUE_LOOKALIKE, ZERO_VALUE_REAL, base_week,
        debt_usdc_token, erc20, hash, lp_sent_tx, native, nft, poisoned_day, usdc_token, with,
    },
    support::{Sent, client, set},
};

fn known() -> Recognised {
    let usdc = TokenInfo::new(USDC, "USDC", 6);
    let weth = TokenInfo::new(WETH, "WETH", 18);
    let wrapper = |kind, underlying: &TokenInfo| Wrapper {
        kind,
        underlying: underlying.clone(),
    };
    let base = &DEPLOYMENTS[1];
    Recognised {
        wrappers: BTreeMap::from([
            (AWETH.into(), wrapper(Wrapping::Supply, &weth)),
            (AUSDC.into(), wrapper(Wrapping::Supply, &usdc)),
            (DEBT_USDC.into(), wrapper(Wrapping::Debt, &usdc)),
        ]),
        tokens: BTreeMap::from([(USDC.into(), usdc), (WETH.into(), weth)]),
        position_managers: [base.v3_position_manager, base.v4_position_manager]
            .map(str::to_owned)
            .into(),
        weth: WETH.into(),
        native_symbol: "ETH".into(),
        wrappers_known: true,
    }
}

fn prices() -> Prices {
    BTreeMap::from([
        (WETH.into(), dec("4000")),
        (NATIVE.into(), dec("4000")),
        (USDC.into(), dec("1")),
    ])
}

fn judged_with(rows: &[Row], wallet: &str, selectors: &Selectors) -> Judged {
    let known = known();
    let txs = transactions(rows, wallet, &known).unwrap();
    judge(&txs, &known, &prices(), selectors)
}

fn classified(rows: &[Row]) -> Judged {
    judged_with(rows, WALLET, &Selectors::new())
}

fn only(judged: Judged) -> Action {
    let [action] = <[_; 1]>::try_from(judged.actions).unwrap();
    action
}

fn named(action: &Action) -> String {
    match &*action.detail {
        "" => action.kind.as_str().into(),
        detail => format!("{}:{detail}", action.kind.as_str()),
    }
}

fn parts(action: &Action) -> Vec<(&str, PyDecimal, &str)> {
    let part = action.parts.iter();
    part.map(|p| (p.verb, p.amount.clone(), &*p.symbol))
        .collect()
}

// --- the classifier -----------------------------------------------------------------

/// The two relayed actions are exactly what the address's own list leaves out; here they are
/// listed, each relayer cut as its own transfer.
#[test]
fn a_relayed_eip7702_week_is_read_in_full() {
    let judged = classified(&base_week());

    let kinds: Vec<_> = judged.actions.iter().map(named).collect();
    let expected = [
        "swap",
        "liquidity:withdrawal",
        "sent",
        "lending",
        "sent",
        "liquidity:withdrawal",
    ];
    assert_eq!(kinds, expected);
    assert_eq!(judged.relayed, 2);
    let hidden = Hidden {
        unsolicited: 1,
        ..Hidden::default()
    };
    assert_eq!(judged.hidden, hidden);
}

/// The aWETH mint (0.0310) carries accrued interest; 0.0222 ETH was supplied.
#[test]
fn an_aave_supply_is_reported_in_the_underlying_not_the_atoken() {
    let judged = classified(&base_week());
    let lending = judged.actions.iter().find(|a| a.kind == Kind::Lending);

    let supplied = ("supplied", dec("0.022208970712454581"), "ETH");
    assert_eq!(parts(lending.unwrap()), [supplied]);
}

#[test]
fn a_relayer_cut_is_a_transfer_never_a_fee() {
    let judged = classified(&base_week());
    let sent = judged.actions.iter().filter(|a| a.kind == Kind::Sent);

    let cuts: Vec<_> = sent
        .map(|a| (&*a.legs[0].counterparty, a.legs[0].amount.clone()))
        .collect();
    let expected = ["-0.009589", "-0.007447"].map(|cut| (RELAYER_FEES, dec(cut)));
    assert_eq!(cuts, expected);
}

#[test]
fn an_unverified_router_is_classified_by_its_flows() {
    let judged = classified(&base_week());
    let swap = &judged.actions[0];

    assert_eq!(swap.kind, Kind::Swap);
    let legs: BTreeMap<_, _> = swap
        .legs
        .iter()
        .map(|leg| (&*leg.symbol, leg.amount.clone()))
        .collect();
    let expected = [("ETH", "-0.003996970724818315"), ("USDC", "10.280442")];
    assert_eq!(
        legs,
        expected
            .map(|(symbol, amount)| (symbol, dec(amount)))
            .into()
    );
}

/// The relayed rows carry fees too: the relayer's gas, not the wallet's.
#[test]
fn gas_is_only_what_the_wallet_sent() {
    let judged = classified(&base_week());

    assert_eq!(judged.gas_transactions, 2);
    assert_eq!(judged.gas, dec("0.000005415410097856"));
}

#[test]
fn a_multicall_is_named_by_its_inner_calls() {
    let known = known();
    let txs = transactions(&base_week(), WALLET, &known).unwrap();
    assert!(needs_selectors(&txs, &known));

    let cases: [(&[&str], &str); 3] = [
        (&["0x0c49ccbe", "0xfc6f7865", "0x49404b7c"], "remove"),
        (&["0xfc6f7865", "0x49404b7c"], "collect"),
        (&["0x219f5d17", "0x12210e8a"], "add"),
    ];
    for (inner, detail) in cases {
        let inner: BTreeSet<String> = inner.iter().map(|s| (*s).to_owned()).collect();
        let selectors = BTreeMap::from([(lp_sent_tx(), inner)]);
        let judged = judged_with(&base_week(), WALLET, &selectors);
        assert_eq!(judged.actions.last().unwrap().detail, detail);
    }
}

#[test]
fn a_minted_position_nft_is_an_opened_position() {
    let (tx, at) = (hash("1ba03d64"), "2026-06-15T20:37:00.000000Z");
    let pool = "0xc6962004f452be9203591991d15f6b388e09e8d0";
    let rows = [
        native(
            &tx,
            [WALLET, V3_MANAGER],
            741_827_735_562_873_106,
            at,
            ("multicall", 1),
        ),
        nft(&tx, [ZERO, WALLET], V3_MANAGER, "5548681", at),
        erc20(&tx, [WALLET, pool], 26_000_000, &usdc_token(), at),
    ];

    let action = only(classified(&rows));

    assert_eq!(action.kind, Kind::Liquidity);
    assert_eq!((&*action.detail, &*action.token_id), ("open", "5548681"));
}

#[test]
fn a_borrow_and_a_repay_are_read_from_the_debt_token() {
    let at = "2026-08-10T15:00:00.000000Z";
    let (borrow, repay) = (hash("b0"), hash("b1"));
    let pool = "0xa238dd80c259a72e81d7e4664a9801593f98d1c5";
    let (usdc, debt) = (usdc_token(), debt_usdc_token());
    let rows = [
        erc20(&repay, [WALLET, ZERO], 100_000_000, &debt, at),
        erc20(&repay, [WALLET, AUSDC], 100_000_000, &usdc, at),
        erc20(&borrow, [ZERO, WALLET], 250_000_000, &debt, at),
        erc20(&borrow, [AUSDC, WALLET], 250_000_000, &usdc, at),
        native(&borrow, [WALLET, pool], 0, at, ("borrow", 1)),
    ];

    let [repaid, borrowed] = <[_; 2]>::try_from(classified(&rows).actions).unwrap();

    assert_eq!(parts(&borrowed), [("borrowed", dec("250"), "USDC")]);
    assert_eq!(parts(&repaid), [("repaid", dec("100"), "USDC")]);
}

/// Homoglyph tokens and a zero-value transferFrom 'from' the wallet to lookalikes, and dust from
/// one: none is shown, every one is counted, and each imitates a real counterparty.
#[test]
fn poisoning_is_hidden_counted_and_flagged() {
    let judged = judged_with(&poisoned_day(), OTHER_WALLET, &Selectors::new());

    let actions = judged.actions.iter();
    let shown: Vec<_> = actions
        .map(|a| (a.kind, &*a.legs[0].counterparty))
        .collect();
    let expected = [(Kind::Sent, REAL_PAYEE), (Kind::Received, ZERO_VALUE_REAL)];
    assert_eq!(shown, expected);
    let hidden = Hidden {
        unsolicited: 2,
        zero_value: 1,
        dust: 1,
        lookalike: 4,
    };
    assert_eq!(judged.hidden, hidden);
}

#[test]
fn a_lookalike_shares_both_ends_and_nothing_else_does() {
    assert!(looks_like(LOOKALIKE_1, REAL_PAYEE));
    assert!(!looks_like(REAL_PAYEE, REAL_PAYEE));
    assert!(!looks_like(ZERO_VALUE_LOOKALIKE, REAL_PAYEE));
}

/// The wallet's own swap into a token with this symbol.
fn own_swap(symbol: &Value) -> [Row; 2] {
    let (tx, at) = (hash("c0"), "2026-09-18T10:00:00.000000Z");
    let address = format!("0x{}", "ab".repeat(20));
    let odd = json!({"address_hash": address, "symbol": symbol, "decimals": "18"});
    let pool = format!("0x{}", "cd".repeat(20));
    [
        native(&tx, [WALLET, GATEWAY], 10_u128.pow(17), at, ("swap", 1)),
        erc20(&tx, [&pool, WALLET], 5 * 10_u128.pow(18), &odd, at),
    ]
}

/// The allowlist is for what others send: a wallet's own swap into a token nobody listed is still
/// its own action.
#[test]
fn an_unlisted_token_in_the_wallets_own_transaction_is_shown() {
    let action = only(classified(&own_swap(&"ODD".into())));

    assert_eq!(action.kind, Kind::Swap);
    assert_eq!(action.legs[1].symbol, "ODD");
}

/// The classifier's half of the Python test `an_explorer_symbol_is_quoted_only_when_plain`, which
/// checks the rendered answer.
#[test]
fn an_explorer_symbol_is_kept_only_when_plain() {
    let cases = [
        (json!("[click](https://evil.example)"), ""),
        (Value::Null, ""),
        (json!("ODD"), "ODD"),
    ];
    for (symbol, kept) in cases {
        let action = only(classified(&own_swap(&symbol)));
        assert_eq!(action.legs[1].symbol, kept, "{symbol}");
    }
    assert_eq!(plain_symbol("ODD\n"), "");
}

#[test]
fn an_explorer_method_is_quoted_only_when_plain() {
    let (tx, at) = (hash("c2"), "2026-09-18T10:00:00.000000Z");
    let call = ("a`](https://evil.example)", 1);
    let rows = [native(&tx, [WALLET, GATEWAY], 0, at, call)];

    let action = only(classified(&rows));

    assert_eq!((action.kind, &*action.detail), (Kind::Other, ""));
}

// --- the explorer cursor ----------------------------------------------------------------

fn item(number: usize) -> Value {
    let hash = format!("0x{number:064x}");
    json!({"hash": hash, "timestamp": "2026-09-18T00:00:00Z", "type": "coin_transfer"})
}

fn day(number: u32) -> DateTime<Utc> {
    format!("2026-09-{number:02}T00:00:00Z").parse().unwrap()
}

/// Regression: a null `internal_transaction_index` left out of the next request returned page one
/// again, forever. Sent as "" it pages on.
#[tokio::test]
async fn a_null_cursor_field_is_sent_empty_and_paging_ends() {
    let sent = Sent::default();
    let explorer = sent.recording(client(|request| {
        let body = if request.param("block_number").is_none() {
            let next = json!({
                "block_number": 51_538_002, "transaction_index": 136,
                "internal_transaction_index": null, "token_transfer_index": 789,
                "token_transfer_batch_index": null,
            });
            json!({"items": [item(1), item(2)], "next_page_params": next})
        } else if request.param("internal_transaction_index").is_none() {
            let trap = json!({"block_number": 51_538_002});
            json!({"items": [item(1), item(2)], "next_page_params": trap})
        } else {
            json!({"items": [item(3)], "next_page_params": null})
        };
        Ok(Response::json(200, &body))
    }));

    let base = "https://base.blockscout.com";
    let rows = activity_rows(&*explorer, base, WALLET, day(17), day(24), MAX_PAGES).await;

    let rows = rows.unwrap();
    let found: Vec<_> = rows.items.iter().map(|row| &row["hash"]).collect();
    assert_eq!(
        found,
        [1, 2, 3]
            .map(|n| item(n)["hash"].clone())
            .iter()
            .collect::<Vec<_>>()
    );
    assert!(!rows.truncated);
    let seen = sent.all();
    for (request, name, value) in [
        (1, "internal_transaction_index", ""),
        (1, "token_transfer_batch_index", ""),
        (1, "from_address_hashes_to_include", WALLET),
        (0, "age_from", "2026-09-17T00:00:00Z"),
    ] {
        assert_eq!(seen[request].param(name).as_deref(), Some(value), "{name}");
    }
}

#[tokio::test]
async fn a_cursor_that_repeats_ends_the_read_as_truncated() {
    let sent = Sent::default();
    let explorer = sent.recording(client(|_| {
        let body = json!({"items": [item(1)], "next_page_params": {"block_number": 1}});
        Ok(Response::json(200, &body))
    }));

    let rows = activity_rows(&*explorer, "https://x", WALLET, day(1), day(2), MAX_PAGES).await;

    assert!(rows.unwrap().truncated);
    assert_eq!(sent.len(), 2);
}

#[tokio::test]
async fn pages_stop_at_the_cap_and_say_so() {
    let page = Mutex::new(0..100);
    let explorer = client(move |_| {
        let number = page.lock().unwrap().next().unwrap();
        let body = json!({"items": [item(number)], "next_page_params": {"block_number": number}});
        Ok(Response::json(200, &body))
    });

    let rows = activity_rows(&*explorer, "https://x", WALLET, day(1), day(2), 4)
        .await
        .unwrap();

    assert_eq!(rows.items.len(), 4);
    assert!(rows.truncated);
}

#[test]
fn every_null_becomes_an_empty_string() {
    let following = json!({"a": null, "b": 7, "c": "x"});
    let pairs = [("a", ""), ("b", "7"), ("c", "x")];
    let expected = pairs.map(|(key, value)| (key.to_owned(), value.to_owned()));
    assert_eq!(next_cursor(following.as_object().unwrap()), expected);
}

#[tokio::test]
async fn inner_selectors_come_from_the_decoded_multicall() {
    let explorer = client(|request| {
        assert_eq!(request.param("filter").as_deref(), Some("from"));
        let first = format!("0x0c49ccbe{}", "00".repeat(32));
        let decoded = json!({
            "method_id": "ac9650d8",
            "parameters": [{"name": "data", "value": [first, "0xfc6f7865"]}],
        });
        let sent = json!({"hash": lp_sent_tx().to_uppercase(), "decoded_input": decoded});
        Ok(Response::json(
            200,
            &json!({"items": [sent, {"hash": "0x1"}]}),
        ))
    });

    let found = multicall_selectors(&*explorer, "https://x", WALLET)
        .await
        .unwrap();

    let selectors = set(&["0x0c49ccbe".to_owned(), "0xfc6f7865".to_owned()]);
    assert_eq!(found, BTreeMap::from([(lp_sent_tx(), selectors)]));
}

// --- the window ----------------------------------------------------------------------------

fn now() -> DateTime<Utc> {
    "2026-09-24T14:05:00Z".parse().unwrap()
}

#[test]
fn the_window_is_the_questions() {
    let august = "2026-08-25T00:00:00Z".parse().unwrap();
    for (question, start, end, named) in [
        ("show my wallet activity", day(17), now(), false),
        ("o que essa carteira fez essa semana?", day(17), now(), true),
        ("what did this wallet do this week?", day(17), now(), true),
        ("minhas transações de ontem", day(23), day(24), true),
        (
            "o que minha carteira fez nos últimos 30 dias?",
            august,
            now(),
            true,
        ),
        ("my wallet transactions today", day(24), now(), true),
    ] {
        let window = activity_window(question, now());
        let found = (window.start, window.end, window.named, window.clamped);
        assert_eq!(found, (start, end, named, false), "{question}");
    }
}

#[test]
fn a_window_wider_than_a_month_is_cut_and_says_so() {
    let window = activity_window("my wallet activity in the last 90 days", now());
    assert!(window.clamped);
    assert_eq!(
        (window.end - window.start).num_days().unsigned_abs(),
        MAX_DAYS
    );
}

#[test]
fn a_window_never_runs_past_now() {
    let window = activity_window("what did my wallet do this month?", now());
    assert_eq!(window.end, now());
}

// --- the answer --------------------------------------------------------------------------------

fn named_week() -> ActivityWindow {
    ActivityWindow {
        start: day(17),
        end: now(),
        named: true,
        clamped: false,
    }
}

/// Nothing on Ethereum, these rows on Base, and an Arbitrum that timed out.
fn render_with(
    rows: &[Row],
    wallet: &str,
    language: Language,
    private: bool,
    conversion: Option<&Conversion>,
) -> String {
    let judged = judged_with(rows, wallet, &Selectors::new());
    let base = ChainActivity {
        actions: judged.actions,
        gas: judged.gas,
        gas_transactions: judged.gas_transactions,
        relayed: judged.relayed,
        hidden: judged.hidden,
        prices: prices(),
        ..ChainActivity::new(BASE)
    };
    let arbitrum = ChainActivity {
        unreachable: Some("timed out".into()),
        ..ChainActivity::new(ARBITRUM)
    };
    let chains = [ChainActivity::new(ETHEREUM), base, arbitrum];
    let recognised = chains.iter().map(|c| (c.chain.key, known())).collect();
    let window = named_week();
    render_activity(
        wallet,
        &window,
        &chains,
        &recognised,
        language,
        private,
        conversion,
    )
}

pub fn render_week(language: Language, private: bool, conversion: Option<&Conversion>) -> String {
    render_with(&base_week(), WALLET, language, private, conversion)
}

fn in_a_dm(rows: &[Row], wallet: &str) -> String {
    render_with(rows, wallet, Language::English, true, None)
}

fn full_addresses(text: &str) -> Vec<&str> {
    let address = Regex::new("0x[0-9a-fA-F]+").unwrap();
    address
        .find_iter(text)
        .map(|found| found.as_str())
        .collect()
}

#[test]
fn a_dm_names_every_counterparty_in_full() {
    let text = in_a_dm(&base_week(), WALLET);

    for shown in [
        &*format!("`{RELAYER_FEES}`"),
        "swapped 0.00399697 ETH → 10.2804 USDC (≈ $15.99)",
        "Aave: supplied 0.0222090 ETH (≈ $88.84)",
        "Uniswap: LP withdrawal (liquidity and/or fees) — +10.5027 USDC",
        "_Period: 17 Sep 2026 00:00 – 24 Sep 2026 14:05 UTC._",
        "**Base** — 6 actions",
        "; 2 more submitted by a relayer",
        "**Arbitrum** — could not be read (timed out)",
        "**Ethereum** — no activity",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    let addresses = full_addresses(&text);
    assert!(!addresses.is_empty());
    for address in addresses {
        assert_eq!(address.len(), 42, "an address is never shortened in a DM");
    }
}

#[test]
fn a_channel_redacts_counterparties_and_the_wallet() {
    let text = render_week(Language::English, false, None);

    assert!(
        text.contains("sent 0.009589 USDC (≈ $0.01) to an external address"),
        "{text}"
    );
    assert!(text.lines().next().unwrap().contains("…3d68"));
    assert!(
        full_addresses(&text).is_empty(),
        "no address is posted to a channel: {text}"
    );
}

#[test]
fn a_channel_in_portuguese_says_um_endereco_externo() {
    let text = render_week(Language::Portuguese, false, None);
    for shown in [
        "para um endereço externo",
        "_Período: 17/09/2026 00:00 – 24/09/2026 14:05 UTC._",
        "**Arbitrum** — não foi possível ler (tempo esgotado)",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
}

#[test]
fn hidden_lookalikes_are_a_warning_line() {
    let text = in_a_dm(&poisoned_day(), OTHER_WALLET);
    for shown in [
        "Hidden: 2 unsolicited token transfer(s), 1 zero-value transfer(s), 1 dust",
        "⚠️ 4 of the hidden transfers used an address imitating one",
        &format!("`{REAL_PAYEE}`"),
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(
        !text.contains(LOOKALIKE_1),
        "a lookalike is never printed, even in a DM"
    );
}

#[test]
fn long_weeks_are_bounded_with_a_count_of_the_rest() {
    let payment = |number: usize| {
        let (tx, at) = (
            format!("0x{number:064x}"),
            format!("2026-09-18T10:{number:02}:00.000000Z"),
        );
        let row = erc20(&tx, [WALLET, REAL_PAYEE], 1_000_000, &usdc_token(), &at);
        with(row, &["to", "is_contract"], json!(false))
    };
    let rows: Vec<Row> = (0..MAX_LINES + 3).map(payment).collect();

    let text = in_a_dm(&rows, WALLET);

    assert!(text.contains("…and 3 more."), "{text}");
    assert_eq!(text.matches(&format!("`{REAL_PAYEE}`")).count(), MAX_LINES);
}

/// Regression: a token's own symbol went verbatim into the reply, so a token joining the wallet's
/// transaction could post a masked link, and a missing symbol printed as "None".
#[test]
fn an_explorer_symbol_is_quoted_only_when_plain() {
    for (symbol, shown) in [
        (json!("[click](https://evil.example)"), "5 unlisted token"),
        (Value::Null, "5 unlisted token"),
        (json!("ODD"), "5 ODD"),
    ] {
        let text = in_a_dm(&own_swap(&symbol), WALLET);
        assert!(text.contains(shown), "{symbol}: {text}");
        assert!(
            !text.contains("evil.example") && !text.contains("null"),
            "{text}"
        );
    }
}

#[test]
fn the_footer_says_unlisted_tokens_appear_in_the_wallets_own_transactions() {
    let english = render_week(Language::English, true, None);
    assert!(english.contains("only in the wallet's own transactions"));
    let portuguese = render_week(Language::Portuguese, true, None);
    assert!(portuguese.contains("transações da própria carteira"));
}

/// Regression, from production: Arbitrum's explorer stopped two days before the window's end while
/// reporting "finished indexing", and a position minted the next day read as "nenhuma atividade".
#[test]
fn a_stale_explorer_is_reported_not_read_as_no_activity() {
    let end = "2026-09-24T20:00:00Z".parse().unwrap();
    let window = ActivityWindow {
        end,
        named: false,
        ..named_week()
    };
    let marked = |indexed_until| {
        let rows = Rows {
            items: vec![],
            truncated: false,
            indexed_until: Some(indexed_until),
        };
        with_freshness(ChainActivity::new(ARBITRUM), &rows, &window)
    };
    let stopped = "2026-09-22T21:41:00Z".parse().unwrap();
    assert_eq!(marked(end).stale_until, None);
    assert_eq!(marked(end - TimeDelta::minutes(30)).stale_until, None);
    let stale = marked(stopped);
    assert_eq!(stale.stale_until, Some(stopped));

    let text = render_activity(
        OTHER_WALLET,
        &window,
        &[stale],
        &BTreeMap::new(),
        Language::Portuguese,
        true,
        None,
    );
    assert!(
        text.contains("o explorador só indexou até 22/09/2026 21:41 UTC"),
        "{text}"
    );
    assert!(!text.contains("nenhuma atividade"));
}
