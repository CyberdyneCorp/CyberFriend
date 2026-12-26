//! The few pieces of the Solidity ABI this package needs, and no more.
//!
//! Written out rather than taken from a web3 library: the whole surface is static words, one dynamic
//! array and a string, and a dependency that can also build and sign transactions is a capability
//! this package is deliberately without.
//!
//! Reading past the end of an answer reads nothing, as a slice in Python does: a truncated answer
//! gives zeros here and is refused by whoever needed the words.
use ruint::aliases::U256;
use sha3::{Digest, Keccak256};

pub const WORD: usize = 32;

/// Every function selector with its signature. A test recomputes each, so a typo cannot survive.
macro_rules! selectors {
    ($($name:ident = $value:literal, $signature:literal;)+) => {
        $(#[doc = concat!("`", $signature, "`")] pub const $name: &str = $value;)+
        pub const SELECTORS: &[(&str, &str)] = &[$(($value, $signature)),+];
    };
}

selectors! {
    // ERC-20 and ERC-721
    BALANCE_OF = "0x70a08231", "balanceOf(address)";
    DECIMALS = "0x313ce567", "decimals()";
    SYMBOL = "0x95d89b41", "symbol()";
    OWNER_OF = "0x6352211e", "ownerOf(uint256)";
    TOKEN_OF_OWNER_BY_INDEX = "0x2f745c59", "tokenOfOwnerByIndex(address,uint256)";
    // Multicall3
    AGGREGATE3 = "0x82ad56cb", "aggregate3((address,bool,bytes)[])";
    // Uniswap v3
    V3_POSITIONS = "0x99fbab88", "positions(uint256)";
    V3_GET_POOL = "0x1698ee82", "getPool(address,address,uint24)";
    V3_SLOT0 = "0x3850c7bd", "slot0()";
    V3_COLLECT = "0xfc6f7865", "collect((uint256,address,uint128,uint128))";
    // Uniswap v4
    V4_POOL_AND_POSITION = "0x7ba03aad", "getPoolAndPositionInfo(uint256)";
    V4_POSITION_LIQUIDITY = "0x1efeed33", "getPositionLiquidity(uint256)";
    V4_SLOT0 = "0xc815641c", "getSlot0(bytes32)";
    V4_POSITION_INFO = "0xdacf1d2f", "getPositionInfo(bytes32,address,int24,int24,bytes32)";
    V4_FEE_GROWTH_INSIDE = "0x53e9c1fb", "getFeeGrowthInside(bytes32,int24,int24)";
    // Aave v3
    AAVE_GET_POOL = "0x026b1d5f", "getPool()";
    AAVE_GET_DATA_PROVIDER = "0xe860accb", "getPoolDataProvider()";
    AAVE_GET_ORACLE = "0xfca513a8", "getPriceOracle()";
    AAVE_ACCOUNT_DATA = "0xbf92857c", "getUserAccountData(address)";
    AAVE_RESERVES_LIST = "0xd1946dbc", "getReservesList()";
    AAVE_USER_RESERVE = "0x28dd2d01", "getUserReserveData(address,address)";
    AAVE_RESERVE_DATA = "0x35ea6a75", "getReserveData(address)";
    AAVE_ASSET_PRICE = "0xb3596f07", "getAssetPrice(address)";
    // Chainlink AggregatorV3Interface
    FEED_DESCRIPTION = "0x7284e416", "description()";
    FEED_LATEST_ROUND = "0xfeaf968c", "latestRoundData()";
}

/// `keccak256("Transfer(address,address,uint256)")`, the ERC-721 event.
pub const TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AbiError {
    #[error("not a hexadecimal value")]
    Hex,
    #[error("the answer is shorter than its type")]
    Short,
    #[error("the answer claims more results than it can hold")]
    Count,
}

/// The 4-byte selector of a function signature. For tests and one-offs.
pub fn selector(signature: &str) -> String {
    format!("0x{}", hex::encode(&keccak256(signature.as_bytes())[..4]))
}

pub fn keccak256(data: &[u8]) -> [u8; WORD] {
    Keccak256::digest(data).into()
}

// --- encoding -------------------------------------------------------------

/// One word, as hex without a prefix.
pub fn uint(value: impl Into<U256>) -> String {
    hex::encode(value.into().to_be_bytes::<WORD>())
}

/// A tick as one word; a negative one wraps, as an `int24` does.
pub fn int(value: i32) -> String {
    let magnitude = U256::from(value.unsigned_abs());
    uint(if value < 0 {
        magnitude.wrapping_neg()
    } else {
        magnitude
    })
}

pub fn address(value: &str) -> String {
    let lowered = value.to_lowercase();
    format!("{:0>64}", bare(&lowered))
}

pub fn call(selector: &str, words: &[String]) -> String {
    format!("{selector}{}", words.concat())
}

/// `aggregate3` over (target, calldata) pairs, every call allowed to fail: one reverting call, such
/// as a token with no `symbol()`, must cost that one figure and not the whole chunk.
pub fn aggregate3(calls: &[(&str, &str)]) -> Result<String, AbiError> {
    let mut offsets = String::new();
    let mut elements = String::new();
    for (target, data) in calls {
        let raw = to_bytes(data)?;
        let padding = raw.len().next_multiple_of(WORD) - raw.len();
        offsets += &size(WORD * calls.len() + elements.len() / 2);
        elements += &address(target);
        elements += &size(1);
        elements += &size(3 * WORD);
        elements += &size(raw.len());
        elements += &hex::encode(&raw);
        elements += &"00".repeat(padding);
    }
    let count = size(calls.len());
    Ok(format!(
        "{AGGREGATE3}{}{count}{offsets}{elements}",
        size(WORD)
    ))
}

fn size(value: usize) -> String {
    uint(U256::from(value))
}

// --- decoding -------------------------------------------------------------

fn bare(hex_value: &str) -> &str {
    hex_value.strip_prefix("0x").unwrap_or(hex_value)
}

pub fn to_bytes(hex_value: &str) -> Result<Vec<u8>, AbiError> {
    hex::decode(bare(hex_value)).map_err(|_| AbiError::Hex)
}

/// A JSON-RPC quantity, such as a balance or a block number.
pub fn quantity(hex_value: &str) -> Result<U256, AbiError> {
    let digits = bare(hex_value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AbiError::Hex);
    }
    U256::from_str_radix(digits, 16).map_err(|_| AbiError::Hex)
}

/// The whole words of `data`; a rest shorter than one is dropped.
pub fn words(data: &[u8]) -> Vec<U256> {
    let (words, _) = data.as_chunks::<WORD>();
    words.iter().map(|w| U256::from_be_bytes(*w)).collect()
}

/// The first `N` words of an answer that has to have them.
pub fn first_words<const N: usize>(data: &[u8]) -> Result<[U256; N], AbiError> {
    let words = words(data);
    words.first_chunk().copied().ok_or(AbiError::Short)
}

pub fn first_word(data: &[u8]) -> Result<U256, AbiError> {
    first_words(data).map(|[word]| word)
}

/// The lowest 24 bits as an `int24`, sign-extended: a tick.
pub fn int24(value: U256) -> i32 {
    (uint24(value) << 8).cast_signed() >> 8
}

/// The lowest 24 bits: a pool's fee.
pub fn uint24(value: U256) -> u32 {
    // Cannot fail: the value has 24 bits.
    u32::try_from(value.as_limbs()[0] & 0xff_ffff).unwrap_or_default()
}

pub fn as_address(word: U256) -> String {
    format!("0x{}", hex::encode(&word.to_be_bytes::<WORD>()[12..]))
}

/// `data[start..start + length]`, as much of it as there is.
fn slice(data: &[u8], start: U256, length: U256) -> &[u8] {
    let index = |at: U256| usize::try_from(at).unwrap_or(usize::MAX).min(data.len());
    &data[index(start)..index(start.saturating_add(length))]
}

/// The big-endian number in the word at `offset`; past the end it is made of what is there.
fn number_at(data: &[u8], offset: U256) -> U256 {
    U256::try_from_be_slice(slice(data, offset, U256::from(WORD))).unwrap_or_default()
}

/// Each call's return data, or `None` where that call reverted.
pub fn decode_aggregate3(data: &[u8]) -> Result<Vec<Option<Vec<u8>>>, AbiError> {
    let word = U256::from(WORD);
    let base = number_at(data, U256::ZERO);
    let count = usize::try_from(number_at(data, base)).map_err(|_| AbiError::Count)?;
    if count > data.len() {
        return Err(AbiError::Count);
    }
    let table = base.saturating_add(word);
    let element_at = |index: usize| {
        let offset = table.saturating_add(U256::from(WORD * index));
        let element = table.saturating_add(number_at(data, offset));
        if number_at(data, element).is_zero() {
            return None;
        }
        let start = element.saturating_add(number_at(data, element.saturating_add(word)));
        let length = number_at(data, start);
        Some(slice(data, start.saturating_add(word), length).to_vec())
    };
    Ok((0..count).map(element_at).collect())
}

/// What a call returned, unless it reverted or returned nothing.
pub fn answered(result: &Option<Vec<u8>>) -> Option<&[u8]> {
    result.as_deref().filter(|data| !data.is_empty())
}

/// A returned `address[]`.
pub fn decode_address_array(data: &[u8]) -> Result<Vec<String>, AbiError> {
    let values = words(data);
    if values.len() < 2 {
        return Ok(Vec::new());
    }
    let start = usize::try_from(values[0] / U256::from(WORD)).map_err(|_| AbiError::Short)?;
    let (count, rest) = values
        .get(start..)
        .and_then(<[U256]>::split_first)
        .ok_or(AbiError::Short)?;
    let count = usize::try_from(*count).unwrap_or(usize::MAX);
    Ok(rest.iter().take(count).map(|w| as_address(*w)).collect())
}

/// A returned `string`, or a `bytes32` for the tokens that predate one.
pub fn decode_string(data: &[u8]) -> String {
    let text = if data.len() == WORD {
        let end = data.iter().rposition(|b| *b != 0).map_or(0, |at| at + 1);
        &data[..end]
    } else if data.len() < 2 * WORD {
        &[]
    } else {
        let offset = number_at(data, U256::ZERO);
        let length = number_at(data, offset);
        slice(data, offset.saturating_add(U256::from(WORD)), length)
    };
    String::from_utf8_lossy(text).into_owned()
}
