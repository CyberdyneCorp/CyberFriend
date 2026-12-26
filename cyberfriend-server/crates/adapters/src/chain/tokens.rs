//! The tokens this deployment can see, and the honest limit that implies.
//!
//! JSON-RPC cannot enumerate what an address holds: everything but the native balance requires
//! knowing a contract to call `balanceOf` on. So the set is named here, per chain, and that limit is
//! stated in the answer rather than hidden: a token nobody listed reads as absent.
//!
//! Chosen for what wallets on these chains actually hold: the dollar stablecoins, and wrapped ether,
//! which is invisible to `eth_getBalance` and the one omission somebody would notice immediately.

/// One chain this deployment can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chain {
    pub key: &'static str,
    pub name: &'static str,
    /// The Infura host segment. The endpoint is built from this and the key, so an endpoint is never
    /// written down with a secret in it.
    pub infura_host: &'static str,
    pub native_symbol: &'static str,
    /// What the native asset is called to the price source, or "" when it has no price we look up.
    pub price_symbol: &'static str,
    pub explorer: &'static str,
}

impl Chain {
    /// Its Infura endpoint. Holds the key, so it must not be logged.
    pub fn endpoint(&self, api_key: &str) -> String {
        format!("https://{}.infura.io/v3/{api_key}", self.infura_host)
    }
}

pub const ETHEREUM: Chain = Chain {
    key: "ethereum",
    name: "Ethereum",
    infura_host: "mainnet",
    native_symbol: "ETH",
    price_symbol: "ETH",
    explorer: "https://etherscan.io/address/",
};

pub const BASE: Chain = Chain {
    key: "base",
    name: "Base",
    infura_host: "base-mainnet",
    native_symbol: "ETH",
    // Base's native asset is ether, so it is priced as ether.
    price_symbol: "ETH",
    explorer: "https://basescan.org/address/",
};

pub const ARBITRUM: Chain = Chain {
    key: "arbitrum",
    name: "Arbitrum",
    infura_host: "arbitrum-mainnet",
    native_symbol: "ETH",
    price_symbol: "ETH",
    explorer: "https://arbiscan.io/address/",
};

pub const CHAINS: [Chain; 3] = [ETHEREUM, BASE, ARBITRUM];

/// An ERC-20 this deployment knows how to ask about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub symbol: &'static str,
    pub contract: &'static str,
    pub decimals: i32,
    /// A stablecoin is worth a dollar closely enough to say so without a price lookup. Anything else
    /// needs one, and says so.
    pub dollar_pegged: bool,
}

const fn pegged(symbol: &'static str, contract: &'static str, decimals: i32) -> Token {
    Token {
        symbol,
        contract,
        decimals,
        dollar_pegged: true,
    }
}

const fn weth(contract: &'static str) -> Token {
    Token {
        symbol: "WETH",
        contract,
        decimals: 18,
        dollar_pegged: false,
    }
}

const ON_ETHEREUM: [Token; 4] = [
    pegged("USDC", "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48", 6),
    pegged("USDT", "0xdac17f958d2ee523a2206206994597c13d831ec7", 6),
    pegged("DAI", "0x6b175474e89094c44da98b954eedeac495271d0f", 18),
    weth("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"),
];

const ON_BASE: [Token; 3] = [
    pegged("USDC", "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913", 6),
    pegged("DAI", "0x50c5725949a6f0c72e6c4a641f24049a917db0cb", 18),
    weth("0x4200000000000000000000000000000000000006"),
];

const ON_ARBITRUM: [Token; 4] = [
    pegged("USDC", "0xaf88d065e77c8cc2239327c5edb3a432268e5831", 6),
    pegged("USDT", "0xfd086bc7cd5c481dcc9c85ebe478a1c0b69fcbb9", 6),
    pegged("DAI", "0xda10009cbd5d07dd0cecc66161fc93d7c9000da1", 18),
    weth("0x82af49447d8a07e3bd95bd0d56f35241523fbab1"),
];

pub fn tokens_for(chain: &Chain) -> &'static [Token] {
    match chain.key {
        "ethereum" => &ON_ETHEREUM,
        "base" => &ON_BASE,
        "arbitrum" => &ON_ARBITRUM,
        _ => &[],
    }
}
