//! The stable name of what a run was for, decided where the route is decided.
//!
//! A trace is named by its feature, and usage is counted by it, so the name is set by the router
//! and the answer services and never inferred in an exporter. Renaming an identifier splits its
//! history in two, so a new feature adds a constant rather than changing one.

/// Answered from the team's conversations by the single-lookup path.
pub const CORPUS_FIXED: &str = "corpus.fixed";
/// Answered from the team's conversations by the planning loop.
pub const CORPUS_LOOP: &str = "corpus.loop";
/// A summary of a period of one channel ("what did I miss in #x").
pub const CORPUS_CATCHUP: &str = "corpus.catchup";
/// What one person said, from their own messages ("what did Ana say about X").
pub const CORPUS_SAID_BY: &str = "corpus.said_by";
/// A current crypto or index price, from market data.
pub const MARKET_PRICE: &str = "market.price";
/// Any other current market figure (a currency conversion), from market data.
pub const MARKET_OTHER: &str = "market.other";
pub const WALLET_BALANCE: &str = "wallet.balance";
pub const WALLET_ACTIVITY: &str = "wallet.activity";
pub const PORTFOLIO: &str = "portfolio";
/// Liquidity or lending positions of a wallet.
pub const DEFI_POSITIONS: &str = "defi.positions";
/// An explicit request to search outside the team's conversations.
pub const WEB_SEARCH: &str = "web.search";
pub const TIME: &str = "time";
pub const OBLIGATIONS: &str = "obligations";
pub const DECISIONS: &str = "decisions";
pub const CAPABILITIES: &str = "capabilities";
/// A corpus question answered by escalating to federated tools, or a request to change which MCP
/// servers the assistant reaches.
pub const FEDERATION: &str = "federation";

/// Every feature a run can be named by. A test holds every route to one.
pub const FEATURES: [&str; 16] = [
    CORPUS_FIXED,
    CORPUS_LOOP,
    CORPUS_CATCHUP,
    CORPUS_SAID_BY,
    MARKET_PRICE,
    MARKET_OTHER,
    WALLET_BALANCE,
    WALLET_ACTIVITY,
    PORTFOLIO,
    DEFI_POSITIONS,
    WEB_SEARCH,
    TIME,
    OBLIGATIONS,
    DECISIONS,
    CAPABILITIES,
    FEDERATION,
];
