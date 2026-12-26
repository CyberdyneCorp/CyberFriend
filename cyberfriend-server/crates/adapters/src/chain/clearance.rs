//! The address check every chain tool runs before it reaches the network.
//!
//! Shared rather than copied because it is the security boundary of the whole package. In order, all
//! before any request:
//!
//! 1. the clearance exists and is for this provider;
//! 2. the cleared text is rooted in the asker's own words, or their saved facts;
//! 3. the cleared text is an address -- refused, never trimmed;
//! 4. the budget per question and the rate limit.
//!
//! Rooting is what stops the assistant being turned into a way to sweep the addresses mentioned across
//! everything somebody can read: an address is a word, so it survives exactly when the person asking
//! wrote it. It admits any other word they wrote too, hence the structural check. That one refuses
//! where the web path trims: an address cut to whichever part of it was valid hex is a different
//! address, belonging to somebody else.
use cyberfriend_core::{
    app::egress::current_authorization,
    domain::chain::{is_address, normalise},
    ports::facts::MAX_WALLETS_PER_KIND,
    pytext,
};
use indexmap::IndexSet;

use crate::{
    mcp_client::session::ToolResult,
    web::{
        limits::{CallBudget, RateLimiter},
        local::refusal,
        query::check_query,
    },
};

/// Wallets one portfolio call may cover: every wallet a person may save. More than that is a sweep,
/// not a question about one's own money.
pub const MAX_ADDRESSES: usize = MAX_WALLETS_PER_KIND;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cleared {
    /// At least one, in lower case.
    pub addresses: Vec<String>,
    /// The asker's own question, as the clearance carries it: what the answer's language is taken
    /// from. Never the model's arguments.
    pub question: String,
    /// Whether only the asker reads the answer, from the clearance's audience.
    pub private: bool,
}

/// What the budget is charged to, besides the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetPer {
    Address,
    /// Asking for pools and then loans about one wallet is two questions, not one asked twice.
    ToolAndAddress,
}

/// One tool's way in.
pub struct Gate<'a> {
    pub server: &'a str,
    pub tool: &'a str,
    pub budget: &'a CallBudget,
    pub limiter: &'a RateLimiter,
}

impl Gate<'_> {
    /// The address this call may look up, or the refusal to return instead.
    pub async fn clear_address(&self, budget: BudgetPer) -> Result<Cleared, ToolResult> {
        let (text, cleared) = self.rooted()?;
        if !is_address(&text) {
            return Err(self.not_an_address());
        }
        let address = normalise(&text);
        let key = match budget {
            BudgetPer::Address => address.clone(),
            BudgetPer::ToolAndAddress => format!("{}:{address}", self.tool),
        };
        let addresses = vec![address];
        let cleared = Cleared {
            addresses,
            ..cleared
        };
        self.admit(&key, cleared).await
    }

    /// One or more addresses, separated by spaces or commas, each checked whole.
    ///
    /// A text with one address and one word is refused, not trimmed to the address. The budget is
    /// charged per tool and set of addresses.
    pub async fn clear_addresses(&self, limit: usize) -> Result<Cleared, ToolResult> {
        let (text, cleared) = self.rooted()?;
        let pieces = text.split(|c| pytext::is_space(c) || [',', ';'].contains(&c));
        let pieces: Vec<&str> = pieces.filter(|piece| !piece.is_empty()).collect();
        if pieces.is_empty() || !pieces.iter().all(|piece| is_address(piece)) {
            return Err(self.not_an_address());
        }
        let addresses: IndexSet<String> = pieces.into_iter().map(normalise).collect();
        if addresses.len() > limit {
            let count = addresses.len();
            tracing::warn!(tool = self.tool, count, "chain.too_many_addresses");
            return Err(self.refuse("too_many_addresses"));
        }
        let addresses: Vec<String> = addresses.into_iter().collect();
        let mut sorted = addresses.clone();
        sorted.sort_unstable();
        let key = format!("{}:{}", self.tool, sorted.join(","));
        let cleared = Cleared {
            addresses,
            ..cleared
        };
        self.admit(&key, cleared).await
    }

    /// The cleared text, and what else the clearance says. From the clearance and never the
    /// arguments, which are model output.
    fn rooted(&self) -> Result<(String, Cleared), ToolResult> {
        let tool = self.tool;
        let clearance = current_authorization(self.server).map_err(|refused| {
            let reason = refused.reason.as_str();
            tracing::warn!(tool, reason, "chain.egress_refused");
            self.refuse("egress_refused")
        })?;
        let checked = check_query(clearance.question(), clearance.text());
        let text = checked.map_err(|refused| {
            let reason = refused.refusal.as_str();
            // Only how many: they are somebody's words, or a wallet address.
            let foreign_terms = refused.foreign.len();
            tracing::warn!(tool, reason, foreign_terms, "chain.query_refused");
            self.refuse(reason)
        })?;
        let cleared = Cleared {
            addresses: Vec::new(),
            question: clearance.question().to_owned(),
            private: clearance.private(),
        };
        Ok((text, cleared))
    }

    /// The budget, then the rate limit.
    ///
    /// Charged per question as well as per address: a follow-up that reads the wallet the asker just
    /// gave is a new question, not the same run calling again. The rate limit still spaces every call.
    async fn admit(&self, key: &str, cleared: Cleared) -> Result<Cleared, ToolResult> {
        let tool = self.tool;
        if !self.budget.spend(&format!("{}\n{key}", cleared.question)) {
            tracing::warn!(tool, "chain.budget_exhausted");
            return Err(self.refuse("calls_per_run_exhausted"));
        }
        if !self.limiter.acquire().await {
            tracing::warn!(tool, "chain.rate_limited");
            return Err(self.refuse("rate_limited"));
        }
        Ok(cleared)
    }

    fn not_an_address(&self) -> ToolResult {
        tracing::warn!(tool = self.tool, "chain.not_an_address");
        self.refuse("not_an_address")
    }

    fn refuse(&self, reason: &str) -> ToolResult {
        refusal(self.server, self.tool, reason)
    }
}
