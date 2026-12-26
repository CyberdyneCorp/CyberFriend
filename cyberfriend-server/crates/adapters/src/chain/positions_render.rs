//! Positions as Discord markdown, figures only.
//!
//! Shown verbatim, so the first line is a header the citation already carries and is dropped, and
//! everything after it is exactly what the person reads.
//!
//! With a `Conversion`, every dollar value is followed by the same value in the asker's preferred
//! currency; the provider adds the footnote naming the rate, once for the whole answer.
use cyberfriend_core::{
    app::currency::{Conversion, beside},
    pydecimal::PyDecimal,
};

use super::positions::{ChainLending, ChainLiquidity, LendingAsset, LiquidityPosition, TokenInfo};

/// Beyond this either side, a range is the whole curve (the limit is 887272).
const FULL_RANGE_TICK: i32 = 887_000;

/// v4's flag for a pool whose hook sets the fee per swap.
const DYNAMIC_FEE: u32 = 0x80_0000;

/// Health factors below this get a warning.
fn liquidation_watch() -> PyDecimal {
    PyDecimal::new(11, -1)
}

/// One cent: balances worth less are counted, not listed.
pub fn dust_usd() -> PyDecimal {
    PyDecimal::new(1, -2)
}

/// Readable at any magnitude: cents for big figures, significance for dust.
pub fn amount(value: &PyDecimal) -> String {
    let magnitude = value.abs();
    let at_least = |coefficient, exponent| magnitude >= PyDecimal::new(coefficient, exponent);
    if magnitude.is_zero() {
        "0".into()
    } else if at_least(1000, 0) {
        value.grouped(2)
    } else if at_least(1, 0) {
        let figure = value.grouped(4);
        figure.trim_end_matches('0').trim_end_matches('.').into()
    } else if at_least(1, -4) {
        value.significant(6)
    } else if at_least(1, -10) {
        // Fixed point, not "8.805e-5": people read fees in ETH as decimals.
        value.fixed(12).trim_end_matches('0').into()
    } else {
        value.scientific(3)
    }
}

/// " ≈ $1,234.56", or "" for a value nobody knows.
pub fn usd(value: Option<&PyDecimal>, conversion: Option<&Conversion>) -> String {
    value.map_or_else(String::new, |v| format!(" ≈ {}", dollars(v, conversion)))
}

/// A dollar figure that is always shown: "$1,234.56 (R$ 6.740,00)".
pub fn dollars(value: &PyDecimal, conversion: Option<&Conversion>) -> String {
    format!("${}{}", value.grouped(2), beside(conversion, value))
}

pub fn fee_tier(fee: u32) -> String {
    if fee & DYNAMIC_FEE != 0 {
        return "dynamic fee".into();
    }
    let percent = PyDecimal::new(fee.into(), 0) / PyDecimal::new(10_000, 0);
    let figure = percent.plain();
    format!("{}%", figure.trim_end_matches('0').trim_end_matches('.'))
}

/// A price and its range, in quote units per base unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote<'a> {
    pub base: &'a TokenInfo,
    pub quote: &'a TokenInfo,
    pub price: PyDecimal,
    pub low: PyDecimal,
    pub high: PyDecimal,
}

/// The quote in the orientation people read: in the stablecoin when there is one, else in ether,
/// else as the pool orders them, whose own price is token1 per token0.
///
/// Public because a position alert quotes the same range the same way.
pub fn orient<'a>(
    token0: &'a TokenInfo,
    token1: &'a TokenInfo,
    price: PyDecimal,
    low: PyDecimal,
    high: PyDecimal,
) -> Quote<'a> {
    let stable = token0.is_stable() && !token1.is_stable();
    let ether = token0.is_ether() && !token1.is_ether() && !token1.is_stable();
    if !(stable || ether) || price.is_zero() {
        return Quote {
            base: token0,
            quote: token1,
            price,
            low,
            high,
        };
    }
    let inverse = |value: &PyDecimal| &PyDecimal::from(1) / value;
    Quote {
        base: token1,
        quote: token0,
        price: inverse(&price),
        low: inverse(&high),
        high: inverse(&low),
    }
}

fn range_line(p: &LiquidityPosition) -> String {
    let [price, low, high] = [&p.price, &p.price_lower, &p.price_upper].map(Clone::clone);
    let quote = orient(&p.token0, &p.token1, price, low, high);
    let now = if quote.price.is_zero() {
        String::new()
    } else {
        format!(" · now {}", amount(&quote.price))
    };
    let unit = format!("{} per {}", quote.quote.symbol, quote.base.symbol);
    if p.tick_lower <= -FULL_RANGE_TICK && p.tick_upper >= FULL_RANGE_TICK {
        return format!("  Range: full range{now} {unit}");
    }
    let (low, high) = (amount(&quote.low), amount(&quote.high));
    format!("  Range: {low} – {high} {unit}{now}")
}

fn pair(amount0: &PyDecimal, amount1: &PyDecimal, p: &LiquidityPosition) -> String {
    let sides = [(amount0, &p.token0), (amount1, &p.token1)];
    let held = sides.into_iter().filter(|(held, _)| !held.is_zero());
    let parts: Vec<String> = held
        .map(|(held, token)| format!("{} {}", amount(held), token.symbol))
        .collect();
    if parts.is_empty() {
        return "nothing".into();
    }
    parts.join(" + ")
}

pub fn position_lines(p: &LiquidityPosition, conversion: Option<&Conversion>) -> Vec<String> {
    let status = if p.in_range() {
        "🟢 in range"
    } else {
        "🔴 out of range"
    };
    let line = |label, amount0, amount1, value: Option<PyDecimal>| {
        let worth = usd(value.as_ref(), conversion);
        format!("  {label}: {}{worth}", pair(amount0, amount1, p))
    };
    let mut lines = vec![
        format!(
            "• {} #{} · {}/{} {} · {status}",
            p.protocol,
            p.token_id,
            p.token0.symbol,
            p.token1.symbol,
            fee_tier(p.fee),
        ),
        range_line(p),
        line("Holds", &p.amount0, &p.amount1, p.value_usd()),
        line("Uncollected", &p.fees0, &p.fees1, p.fees_usd()),
    ];
    if p.pool_priced {
        lines.push("  (one token has no oracle price; valued at this pool's own price)".into());
    }
    lines
}

pub fn render_liquidity(
    address: &str,
    chains: &[ChainLiquidity],
    conversion: Option<&Conversion>,
) -> String {
    let mut lines = vec![format!("Liquidity positions for `{address}`")];
    for chain in chains {
        let name = chain.chain.name;
        lines.push(String::new());
        if !chain.unreachable.is_empty() {
            let reason = &chain.unreachable;
            lines.push(format!("**{name}** — could not be read ({reason})"));
            continue;
        }
        if chain.positions.is_empty() {
            lines.push(format!("**{name}** — no open Uniswap positions"));
        } else {
            lines.push(format!("**{name}**"));
            let positions = chain.positions.iter();
            lines.extend(positions.flat_map(|p| position_lines(p, conversion)));
        }
        lines.extend(chain.notes.iter().map(|note| format!("_{note}._")));
    }
    lines.push(String::new());
    lines.push("_Open Uniswap v3 and v4 positions only; other exchanges are not read._".into());
    lines.join("\n")
}

/// One side of an Aave account: what an asset has there, and at which rate.
struct Side {
    heading: &'static str,
    held: fn(&LendingAsset) -> &PyDecimal,
    apy: fn(&LendingAsset) -> &PyDecimal,
    supply: bool,
}

const SIDES: [Side; 2] = [
    Side {
        heading: "Supplied:",
        held: |a| &a.supplied,
        apy: |a| &a.supply_apy,
        supply: true,
    },
    Side {
        heading: "Borrowed:",
        held: |a| &a.borrowed,
        apy: |a| &a.borrow_apy,
        supply: false,
    },
];

fn asset_line(asset: &LendingAsset, side: &Side, conversion: Option<&Conversion>) -> String {
    let held = (side.held)(asset);
    let value = asset.usd_price.as_ref().map(|price| held * price);
    let tail = if side.supply && asset.collateral {
        " · collateral"
    } else {
        ""
    };
    format!(
        "  • {} {}{} · {} APY{tail}",
        amount(held),
        asset.token.symbol,
        usd(value.as_ref(), conversion),
        (side.apy)(asset).percent(2),
    )
}

/// Worth less than a cent. Only when priced: unpriced is not the same as tiny.
fn is_dust(asset: &LendingAsset, held: &PyDecimal) -> bool {
    let price = asset.usd_price.as_ref();
    !held.is_zero() && price.is_some_and(|price| held * price < dust_usd())
}

fn health(chain: &ChainLending) -> String {
    let Some(factor) = &chain.health_factor else {
        return "Health factor: n/a (no debt)".into();
    };
    let warning = if *factor < liquidation_watch() {
        " ⚠️ (liquidation happens below 1.00)"
    } else {
        ""
    };
    format!("Health factor: {}{warning}", factor.fixed(2))
}

fn lending_lines(chain: &ChainLending, conversion: Option<&Conversion>) -> Vec<String> {
    let name = chain.chain.name;
    if !chain.unreachable.is_empty() {
        let reason = &chain.unreachable;
        return vec![format!("**{name}** — could not be read ({reason})")];
    }
    if chain.is_empty() {
        return vec![format!("**{name}** — no Aave position")];
    }
    let mut lines = vec![
        format!("**{name}** · Aave v3"),
        format!(
            "Collateral {} · Debt {} · {}",
            dollars(&chain.collateral_usd, conversion),
            dollars(&chain.debt_usd, conversion),
            health(chain),
        ),
    ];
    for side in &SIDES {
        let shown = |a: &&LendingAsset| {
            let held = (side.held)(a);
            !held.is_zero() && !is_dust(a, held)
        };
        let mut assets = chain.assets.iter().filter(shown).peekable();
        if assets.peek().is_some() {
            lines.push(side.heading.into());
            lines.extend(assets.map(|a| asset_line(a, side, conversion)));
        }
    }
    let dusty = |a: &&LendingAsset| is_dust(a, &a.supplied) || is_dust(a, &a.borrowed);
    let dust = chain.assets.iter().filter(dusty).count();
    if dust > 0 {
        lines.push(format!("_{dust} balance(s) under $0.01 not shown._"));
    }
    lines
}

pub fn render_lending(
    address: &str,
    chains: &[ChainLending],
    conversion: Option<&Conversion>,
) -> String {
    let mut lines = vec![format!("Aave positions for `{address}`")];
    for chain in chains {
        lines.push(String::new());
        lines.extend(lending_lines(chain, conversion));
    }
    lines.push(String::new());
    lines.push("_Aave v3 main market on each chain; other markets are not read._".into());
    lines.join("\n")
}
