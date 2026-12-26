//! Concentrated-liquidity arithmetic, the same for Uniswap v3 and v4.
//!
//! Pure functions over integers read from the chain, so every figure an answer shows can be checked
//! by hand. At 60 digits throughout: a price range reported to four significant figures is a promise
//! that the fifth did not move it.
use cyberfriend_core::pydecimal::{Context, PyDecimal};
use ruint::{
    Uint,
    aliases::{U256, U512},
};

pub const SECONDS_PER_YEAR: i64 = 365 * 24 * 60 * 60;
const PRECISE: Context = Context::new(60);

/// An integer from the chain, exactly.
pub fn integer<const BITS: usize, const LIMBS: usize>(value: Uint<BITS, LIMBS>) -> PyDecimal {
    PyDecimal::from_be_bytes(&value.to_be_bytes_vec())
}

fn ten_to(power: i64) -> PyDecimal {
    PRECISE.powi(&PyDecimal::from(10), power)
}

fn tick_base() -> PyDecimal {
    PyDecimal::new(10_001, -4)
}

/// sqrt(1.0001^tick), the raw square-root price, before decimals.
pub fn sqrt_price_at_tick(tick: i32) -> PyDecimal {
    PRECISE.pow_halves(&tick_base(), i64::from(tick))
}

pub fn sqrt_price_from_x96(sqrt_price_x96: U256) -> PyDecimal {
    PRECISE.div(&integer(sqrt_price_x96), &integer(U256::ONE << 96))
}

/// Raw token0 and token1 amounts a position holds at the current price.
///
/// The three cases of the whitepaper: below the range everything is token0, above it everything is
/// token1, inside it is a mix.
pub fn amounts(
    liquidity: U256,
    sqrt_price_x96: U256,
    tick_lower: i32,
    tick_upper: i32,
) -> (PyDecimal, PyDecimal) {
    let liquidity = integer(liquidity);
    let price = sqrt_price_from_x96(sqrt_price_x96);
    let lower = sqrt_price_at_tick(tick_lower);
    let upper = sqrt_price_at_tick(tick_upper);
    let token0 = |low: &PyDecimal| {
        let held = PRECISE.mul(&liquidity, &PRECISE.sub(&upper, low));
        PRECISE.div(&held, &PRECISE.mul(low, &upper))
    };
    let token1 = |high: &PyDecimal| PRECISE.mul(&liquidity, &PRECISE.sub(high, &lower));
    if price <= lower {
        (token0(&lower), PyDecimal::zero())
    } else if price >= upper {
        (PyDecimal::zero(), token1(&upper))
    } else {
        (token0(&price), token1(&price))
    }
}

/// Token1 per token0 in whole units at a tick.
pub fn price_at_tick(tick: i32, decimals0: i32, decimals1: i32) -> PyDecimal {
    let raw = PRECISE.powi(&tick_base(), i64::from(tick));
    PRECISE.mul(&raw, &ten_to(i64::from(decimals0) - i64::from(decimals1)))
}

/// Token1 per token0 in whole units at the pool's current price.
pub fn price_from_sqrt(sqrt_price_x96: U256, decimals0: i32, decimals1: i32) -> PyDecimal {
    let raw = PRECISE.powi(&sqrt_price_from_x96(sqrt_price_x96), 2);
    PRECISE.mul(&raw, &ten_to(i64::from(decimals0) - i64::from(decimals1)))
}

/// Whether the position is earning. Upper bound exclusive, as in the pool.
pub fn in_range(tick: i32, tick_lower: i32, tick_upper: i32) -> bool {
    (tick_lower..tick_upper).contains(&tick)
}

/// Raw fees accrued since the position was last touched.
///
/// The subtraction wraps modulo 2^256 on purpose: fee growth counters are allowed to overflow in the
/// contracts, and the difference is still right.
pub fn fees_owed(fee_growth_inside: U256, fee_growth_last: U256, liquidity: U256) -> U512 {
    let grown = fee_growth_inside.wrapping_sub(fee_growth_last);
    (U512::from(grown) * U512::from(liquidity)) >> 128
}

/// A raw amount in whole units.
pub fn whole(raw: &PyDecimal, decimals: i32) -> PyDecimal {
    PRECISE.div(raw, &ten_to(i64::from(decimals)))
}

/// Aave's per-year rate (a ray, compounded per second) as an APY fraction.
pub fn apy_from_ray(rate_ray: U256) -> PyDecimal {
    let one = PyDecimal::from(1);
    let apr = PRECISE.div(&integer(rate_ray), &ten_to(27));
    let per_second = PRECISE.div(&apr, &PyDecimal::from(SECONDS_PER_YEAR));
    let compounded = PRECISE.powi(&PRECISE.add(&one, &per_second), SECONDS_PER_YEAR);
    PRECISE.sub(&compounded, &one)
}
