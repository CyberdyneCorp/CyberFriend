//! Blockscout advanced-filters rows, reduced from live reads of real wallets.
//!
//! The week on Base holds the finding that chose the endpoint: an EIP-7702 account whose Aave supply
//! and LP withdrawal were submitted by a relayer, so neither is in its list of transactions. The day
//! of 10 August holds the poisoning: homoglyph "USDC" tokens sent from the wallet to lookalikes of a
//! real counterparty, and a dust deposit from one of them.
use cyberfriend_adapters::chain::activity_explorer::Row;
use serde_json::{Value, json};

pub const WALLET: &str = "0xdd8ac30cb0a219af4963eab5e30ed065b5e63d68";
pub const OTHER_WALLET: &str = "0xb26b933a075fbb3d4e8b0925cad4f2bc345475e0";

pub const ZERO: &str = "0x0000000000000000000000000000000000000000";
pub const USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
pub const WETH: &str = "0x4200000000000000000000000000000000000006";
pub const AWETH: &str = "0xd4a0e0b9149bcee3c920d2e00b5de09138fd8bb7";
pub const DEBT_USDC: &str = "0x59dca05b6c26dbd64b5381374aaac5cd05644c28";
pub const AUSDC: &str = "0x4e65fe4dba92790696d040ac24aa414708f5c0ab";
pub const V3_MANAGER: &str = "0x03a520b32c04bf3beef7beb72e919cf822ed34f1";
pub const GATEWAY: &str = "0xa0d9c1e9e48ca30c8d8c3b5d69ff5dc1f6dffc24";
const DELEGATION_MANAGER: &str = "0xdb9b1e94b5b69df7e401ddbede43491141047db3";
pub const RELAYER_FEES: &str = "0xe3478b0bb1a5084567c319096437924948be1964";
const ROUTER: &str = "0x9dda6ef3d919c9bc8885d5560999a3640431e8e6";
const SWAP_POOL: &str = "0x0a2854fbbd9b3ef66f17d47284e7f899b9509330";
const AIRDROPPER: &str = "0x397d17bfcb8145e6bfbb4d1168c1b65de52c3445";
const AI_TOKEN: &str = "0x486f662020286e17e7469df4e5f2cf2415f36662";

pub const REAL_PAYEE: &str = "0xc4b3f1f29024742ca57b1667fb99fa0399eda52d";
pub const LOOKALIKE_1: &str = "0xc4b371e86c33d9dc8912f29f60cbe409ed4da52d";
const LOOKALIKE_2: &str = "0xc4b3a60d1f0c0eb91cb07a9d06a8e88495ada52d";
const FAKE_USDC_1: &str = "0xecb66345cc206b252fa8e54cfdd78c60f655ce51";
const FAKE_USDC_2: &str = "0x6c9458b7e1c1742c68d2662ea6a41ac5de43d28c";
/// The zero-value `transferFrom` pair, shaped like the one seen live: the lookalike shares the real
/// payee's first and last four characters.
pub const ZERO_VALUE_LOOKALIKE: &str = "0x09dbc2aa4c1e5d0f0e5d5f7c3b2a1908f7e6ab12";
pub const ZERO_VALUE_REAL: &str = "0x09dbc0bb2f3e4d5c6b7a8998a7b6c5d4e3f2ab12";

/// A transaction hash starting with `start`.
pub fn hash(start: &str) -> String {
    format!("0x{start:0<64}")
}

fn party(address: &str, contract: bool) -> Value {
    json!({
        "hash": address,
        "is_contract": contract,
        "is_scam": false,
        "reputation": "ok",
        "name": null,
    })
}

/// Blockscout's reputation is "ok" on every poisoned token seen live, so the fixtures say so too:
/// nothing may rely on it.
fn token(address: &str, symbol: &str, decimals: u32) -> Value {
    json!({
        "address_hash": address,
        "symbol": symbol,
        "decimals": decimals.to_string(),
        "reputation": "ok",
        "type": "ERC-20",
    })
}

pub fn usdc_token() -> Value {
    token(USDC, "USDC", 6)
}

fn aweth_token() -> Value {
    token(AWETH, "AWETH", 18)
}

pub fn debt_usdc_token() -> Value {
    token(DEBT_USDC, "variableDebtBasUSDC", 6)
}

fn row(fields: Value) -> Row {
    match fields {
        Value::Object(row) => row,
        other => panic!("not a row: {other}"),
    }
}

/// One field of a row changed.
pub fn with(mut row: Row, path: &[&str], value: Value) -> Row {
    let mut place = row.get_mut(path[0]).unwrap();
    for key in &path[1..] {
        place = &mut place[*key];
    }
    *place = value;
    row
}

/// Ether moved, by a call of `method` if there was one.
pub fn native(tx: &str, parties: [&str; 2], value: u128, at: &str, call: (&str, u64)) -> Row {
    let (method, fee) = call;
    let named = !method.is_empty();
    row(json!({
        "hash": tx,
        "timestamp": at,
        "type": if named { "contract_interaction" } else { "coin_transfer" },
        "method": if named { method.into() } else { Value::Null },
        "from": party(parties[0], true),
        "to": party(parties[1], true),
        "value": value.to_string(),
        "total": null,
        "token": null,
        "fee": fee.to_string(),
        "internal_transaction_index": null,
    }))
}

pub fn erc20(tx: &str, parties: [&str; 2], raw: u128, coin: &Value, at: &str) -> Row {
    row(json!({
        "hash": tx,
        "timestamp": at,
        "type": "ERC-20",
        "method": "0xcef6d209",
        "from": party(parties[0], true),
        "to": party(parties[1], true),
        "value": null,
        "total": {"value": raw.to_string(), "decimals": coin["decimals"]},
        "token": coin,
        "fee": "0",
        "internal_transaction_index": null,
    }))
}

pub fn nft(tx: &str, parties: [&str; 2], manager: &str, token_id: &str, at: &str) -> Row {
    row(json!({
        "hash": tx,
        "timestamp": at,
        "type": "ERC-721",
        "method": "0xac9650d8",
        "from": party(parties[0], true),
        "to": party(parties[1], true),
        "value": null,
        "total": {"token_id": token_id, "decimals": null, "value": null},
        "token": {"address_hash": manager, "symbol": "UNI-V3-POS", "type": "ERC-721"},
        "fee": "0",
        "internal_transaction_index": null,
    }))
}

fn called(row: Row, method: &str) -> Row {
    with(row, &["method"], method.into())
}

fn internal(row: Row, index: u32) -> Row {
    with(row, &["internal_transaction_index"], index.into())
}

/// The receiver is a plain address.
fn to_person(row: Row) -> Row {
    with(row, &["to", "is_contract"], false.into())
}

fn from_person(row: Row) -> Row {
    with(row, &["from", "is_contract"], false.into())
}

pub fn lp_sent_tx() -> String {
    hash("e7dde074")
}

/// 16-23 Sep 2026 on Base: newest first, as the explorer lists them.
pub fn base_week() -> Vec<Row> {
    let (swap, lp, supply) = (hash("091ae620"), hash("92367040"), hash("f9f8223e"));
    let (sent, airdrop) = (lp_sent_tx(), hash("ef323813"));
    let (swap_at, lp_at) = ("2026-09-18T16:22:05.000000Z", "2026-09-18T16:21:41.000000Z");
    let (supply_at, sent_at) = ("2026-09-18T16:20:33.000000Z", "2026-09-18T16:16:07.000000Z");
    let airdrop_at = "2026-09-20T00:49:11.000000Z";
    let usdc = usdc_token();
    let ai = token(AI_TOKEN, "AI", 18);
    let one = 10_u128.pow(18);
    vec![
        // An airdropped "AI" token nobody listed: hidden, counted.
        from_person(called(
            erc20(&airdrop, [AIRDROPPER, WALLET], one, &ai, airdrop_at),
            "0x67243482",
        )),
        // ETH -> USDC through the MetaMask router, an unverified selector: the flows say swap, the
        // method name cannot.
        native(
            &swap,
            [WALLET, ROUTER],
            3_996_970_724_818_315,
            swap_at,
            ("0x5f575529", 1_196_567_534_093),
        ),
        erc20(&swap, [SWAP_POOL, WALLET], 10_280_442, &usdc, swap_at),
        // A relayed LP withdrawal: the wallet sent nothing, a relayer did, and took a USDC cut to a
        // plain address.
        to_person(erc20(&lp, [WALLET, RELAYER_FEES], 9589, &usdc, lp_at)),
        erc20(&lp, [V3_MANAGER, WALLET], 10_502_686, &usdc, lp_at),
        // A relayed Aave supply of ETH through the gateway: the aWETH minted (0.0310) includes
        // interest; the ETH that left (0.0222) is the supply.
        internal(
            native(
                &supply,
                [WALLET, GATEWAY],
                22_208_970_712_454_581,
                supply_at,
                ("0x474cf53d", 835_326_139_221),
            ),
            8,
        ),
        internal(
            native(
                &supply,
                [DELEGATION_MANAGER, WALLET],
                0,
                supply_at,
                ("0xd691c964", 1_071_822_178_637),
            ),
            7,
        ),
        to_person(erc20(
            &supply,
            [WALLET, RELAYER_FEES],
            7447,
            &usdc,
            supply_at,
        )),
        erc20(
            &supply,
            [ZERO, WALLET],
            31_002_276_126_759_381,
            &aweth_token(),
            supply_at,
        ),
        // An LP withdrawal the wallet sent itself, through a multicall.
        native(
            &sent,
            [WALLET, V3_MANAGER],
            0,
            sent_at,
            ("multicall", 4_218_842_563_763),
        ),
        called(
            erc20(&sent, [V3_MANAGER, WALLET], 48_367_021, &usdc, sent_at),
            "0xac9650d8",
        ),
    ]
}

/// 10 Aug 2026 on Base: one real payment and the poisoning after it.
pub fn poisoned_day() -> Vec<Row> {
    let at = |minute: u32| format!("2026-08-10T16:{minute:02}:00.000000Z");
    let usdc = usdc_token();
    let amount = 991_238_129;
    let paid = hash("a05fc00d");
    let transfer = |row| called(row, "0xa9059cbb");
    let armenian = token(FAKE_USDC_1, "ՍՏDС", 6);
    let dotted = token(FAKE_USDC_2, "UṢDC", 6);
    vec![
        // A fake "USDC" (Armenian letters) "sent" from the wallet to a lookalike of the real payee,
        // by the poisoner's contract: the wallet sent nothing.
        transfer(erc20(
            &hash("acdebe53"),
            [OTHER_WALLET, LOOKALIKE_1],
            amount,
            &armenian,
            &at(56),
        )),
        // Real USDC dust, from a lookalike.
        transfer(erc20(
            &hash("d330714a"),
            [LOOKALIKE_1, OTHER_WALLET],
            99,
            &usdc,
            &at(35),
        )),
        called(
            erc20(
                &hash("4750c114"),
                [OTHER_WALLET, LOOKALIKE_2],
                amount,
                &dotted,
                &at(29),
            ),
            "0x7111a994",
        ),
        // A zero-value real-USDC transferFrom out of the wallet, to a lookalike.
        called(
            erc20(
                &hash("5d1e0b7a"),
                [OTHER_WALLET, ZERO_VALUE_LOOKALIKE],
                0,
                &usdc,
                &at(27),
            ),
            "0x23b872dd",
        ),
        // The real payment, sent by the wallet itself.
        native(
            &paid,
            [OTHER_WALLET, USDC],
            0,
            &at(25),
            ("transfer", 579_010_223_403),
        ),
        to_person(transfer(erc20(
            &paid,
            [OTHER_WALLET, REAL_PAYEE],
            amount,
            &usdc,
            &at(25),
        ))),
        from_person(transfer(erc20(
            &hash("6f00aa11"),
            [ZERO_VALUE_REAL, OTHER_WALLET],
            5_000_000,
            &usdc,
            &at(20),
        ))),
    ]
}
