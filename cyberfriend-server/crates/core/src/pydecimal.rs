//! Python's `Decimal`, for money and for figures read from a chain.
//!
//! `rust_decimal` holds 96 bits and at most 28 places. A token amount computed from a uint256 needs
//! up to 60 digits, and the rounding and the trailing zeros of every step show in the text a person
//! reads. So this keeps what Python keeps: an unbounded coefficient, an exponent and a sign.
//!
//! The operators round to 28 significant digits, halves to even, as Python's default context does;
//! [`Context`] does the same at another precision.
use std::{
    cmp::Ordering,
    fmt,
    iter::Sum,
    ops::{Add, Div, Mul, Neg, Sub},
    str::FromStr,
};

use num_bigint::BigUint;

/// The furthest exponent [`PyDecimal::from_str`] accepts: past it a number is not a figure, and
/// writing it out would take unbounded memory.
const MAX_EXPONENT: i64 = 10_000;

#[derive(Clone, Debug, Default)]
pub struct PyDecimal {
    negative: bool,
    coefficient: BigUint,
    exponent: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a decimal number")]
pub struct NotADecimal;

fn ten_to(power: i64) -> BigUint {
    BigUint::from(10u8).pow(u32::try_from(power.max(0)).unwrap_or(u32::MAX))
}

fn is_zero(value: &BigUint) -> bool {
    value.bits() == 0
}

fn ends_in_multiple_of(value: &BigUint, divisor: u8) -> bool {
    is_zero(&(value % divisor))
}

/// `value / 10^dropped`, halves to the even neighbour.
fn shorten(value: &BigUint, dropped: i64) -> BigUint {
    let unit = ten_to(dropped);
    let quotient = value / &unit;
    let twice = (value % &unit) * 2u8;
    let up = match twice.cmp(&unit) {
        Ordering::Greater => true,
        Ordering::Equal => quotient.bit(0),
        Ordering::Less => false,
    };
    if up { quotient + 1u8 } else { quotient }
}

impl PyDecimal {
    /// `coefficient * 10^exponent`.
    pub fn new(coefficient: i64, exponent: i64) -> Self {
        Self {
            negative: coefficient < 0,
            coefficient: coefficient.unsigned_abs().into(),
            exponent,
        }
    }

    pub fn zero() -> Self {
        Self::default()
    }

    /// An unsigned integer of any width, most significant byte first.
    pub fn from_be_bytes(bytes: &[u8]) -> Self {
        Self::positive(BigUint::from_bytes_be(bytes), 0)
    }

    fn positive(coefficient: BigUint, exponent: i64) -> Self {
        Self {
            negative: false,
            coefficient,
            exponent,
        }
    }

    pub fn is_zero(&self) -> bool {
        is_zero(&self.coefficient)
    }

    /// Below zero. A negative zero is not.
    pub fn is_negative(&self) -> bool {
        self.negative && !self.is_zero()
    }

    pub fn is_positive(&self) -> bool {
        !self.negative && !self.is_zero()
    }

    pub fn abs(&self) -> Self {
        Self {
            negative: false,
            ..Context::DEFAULT.round(self.clone())
        }
    }

    /// The significant digits, without leading zeros.
    fn digits(&self) -> String {
        self.coefficient.to_string()
    }

    fn digit_count(&self) -> i64 {
        i64::try_from(self.digits().len()).unwrap_or(i64::MAX)
    }

    /// `quantize`: the value with exactly this exponent, halves to even. Unlike Python it does not
    /// fail for a value of more than 28 digits.
    pub fn rescale(&self, exponent: i64) -> Self {
        let coefficient = if self.exponent >= exponent {
            &self.coefficient * ten_to(self.exponent - exponent)
        } else {
            shorten(&self.coefficient, exponent - self.exponent)
        };
        Self {
            negative: self.negative,
            coefficient,
            exponent,
        }
    }

    /// `scaleb`: times `10^power`, rounded to 28 digits.
    pub fn scaleb(&self, power: i64) -> Self {
        Context::DEFAULT.round(Self {
            exponent: self.exponent + power,
            ..self.clone()
        })
    }

    /// The nearest value `rust_decimal` can hold, or `None` when it is too large for one.
    pub fn to_rust_decimal(&self) -> Option<rust_decimal::Decimal> {
        let mut value = Context::DEFAULT.round(self.clone());
        if value.exponent < -28 {
            value = value.rescale(-28);
        } else if value.exponent > 0 {
            value = (value.digit_count() + value.exponent <= 29).then(|| value.rescale(0))?;
        }
        let mantissa = i128::try_from(value.coefficient).ok()?;
        let scale = u32::try_from(-value.exponent).ok()?;
        let mut held = rust_decimal::Decimal::try_from_i128_with_scale(mantissa, scale).ok()?;
        held.set_sign_negative(value.negative && mantissa != 0);
        Some(held)
    }

    // --- writing it out ---------------------------------------------------

    /// `f"{x:.2f}"` for two places.
    pub fn fixed(&self, places: u32) -> String {
        self.rescale(-i64::from(places)).plain()
    }

    /// `f"{x:,.2f}"` for two places.
    pub fn grouped(&self, places: u32) -> String {
        self.rescale(-i64::from(places)).plain_grouped()
    }

    /// `f"{x:f}"`: every digit it has, never an exponent.
    pub fn plain(&self) -> String {
        let (whole, fraction) = self.split(self.exponent + self.digit_count());
        self.signed(&whole, &fraction)
    }

    /// `f"{x:,f}"`.
    pub fn plain_grouped(&self) -> String {
        let (whole, fraction) = self.split(self.exponent + self.digit_count());
        let mut grouped = String::new();
        for (index, digit) in whole.chars().enumerate() {
            if index > 0 && (whole.len() - index).is_multiple_of(3) {
                grouped.push(',');
            }
            grouped.push(digit);
        }
        self.signed(&grouped, &fraction)
    }

    /// `f"{x:.6g}"` for six digits.
    pub fn significant(&self, digits: u32) -> String {
        let digits = i64::from(digits);
        let rounded = if self.digit_count() > digits {
            Context::new(digits).round(self.clone())
        } else {
            self.clone()
        };
        rounded.scientific_when_far('e')
    }

    /// `f"{x:.3e}"` for three places.
    pub fn scientific(&self, places: u32) -> String {
        let wanted = i64::from(places) + 1;
        let mut rounded = Context::new(wanted).round(self.clone());
        if rounded.is_zero() {
            let fraction = "0".repeat(usize::try_from(places).unwrap_or_default());
            let power = rounded.exponent + i64::from(places);
            return format!("{}e{power:+}", rounded.signed("0", &fraction));
        }
        rounded = rounded.rescale(rounded.exponent + rounded.digit_count() - wanted);
        let (whole, fraction) = rounded.split(1);
        let power = rounded.exponent + i64::from(places);
        format!("{}e{power:+}", rounded.signed(&whole, &fraction))
    }

    /// `f"{x:.2%}"` for two places.
    pub fn percent(&self, places: u32) -> String {
        let hundredfold = Self {
            exponent: self.exponent + 2,
            ..self.clone()
        };
        format!("{}%", hundredfold.fixed(places))
    }

    /// The digits before and after a decimal point placed after `point` digits.
    fn split(&self, point: i64) -> (String, String) {
        let digits = self.digits();
        if point <= 0 {
            let zeros = usize::try_from(-point).unwrap_or_default();
            // A zero with places has no digit of its own before the point.
            return ("0".into(), "0".repeat(zeros) + &digits);
        }
        let point = usize::try_from(point).unwrap_or_default();
        if point >= digits.len() {
            let zeros = if self.is_zero() {
                0
            } else {
                point - digits.len()
            };
            return (digits + &"0".repeat(zeros), String::new());
        }
        let (whole, fraction) = digits.split_at(point);
        (whole.into(), fraction.into())
    }

    fn signed(&self, whole: &str, fraction: &str) -> String {
        let sign = if self.negative { "-" } else { "" };
        let point = if fraction.is_empty() { "" } else { "." };
        format!("{sign}{whole}{point}{fraction}")
    }

    /// `str(x)`: an exponent only for a value with one above zero, or below a millionth.
    fn scientific_when_far(&self, letter: char) -> String {
        let point = self.exponent + self.digit_count();
        if self.exponent <= 0 && point > -6 {
            return self.plain();
        }
        let (whole, fraction) = self.split(1);
        let number = self.signed(&whole, &fraction);
        match point - 1 {
            0 => number,
            power => format!("{number}{letter}{power:+}"),
        }
    }

    fn exact_sum(&self, other: &Self) -> Self {
        let exponent = self.exponent.min(other.exponent);
        let left = &self.coefficient * ten_to(self.exponent - exponent);
        let right = &other.coefficient * ten_to(other.exponent - exponent);
        let (negative, coefficient) = if self.negative == other.negative {
            (self.negative, left + right)
        } else {
            match left.cmp(&right) {
                Ordering::Greater => (self.negative, left - right),
                Ordering::Less => (other.negative, right - left),
                Ordering::Equal => (false, BigUint::default()),
            }
        };
        Self {
            negative,
            coefficient,
            exponent,
        }
    }

    fn flipped(&self) -> Self {
        Self {
            negative: !self.negative,
            ..self.clone()
        }
    }
}

/// Arithmetic at a chosen number of significant digits, as under `localcontext`.
#[derive(Clone, Copy, Debug)]
pub struct Context {
    precision: i64,
}

impl Context {
    pub const DEFAULT: Self = Self::new(28);

    pub const fn new(precision: i64) -> Self {
        Self { precision }
    }

    pub fn round(self, value: PyDecimal) -> PyDecimal {
        let excess = value.digit_count() - self.precision;
        if excess <= 0 {
            return value;
        }
        let rounded = value.rescale(value.exponent + excess);
        // 9.99 rounds up to one digit too many.
        if rounded.digit_count() > self.precision {
            return rounded.rescale(rounded.exponent + 1);
        }
        rounded
    }

    pub fn add(self, a: &PyDecimal, b: &PyDecimal) -> PyDecimal {
        self.round(a.exact_sum(b))
    }

    pub fn sub(self, a: &PyDecimal, b: &PyDecimal) -> PyDecimal {
        self.round(a.exact_sum(&b.flipped()))
    }

    pub fn mul(self, a: &PyDecimal, b: &PyDecimal) -> PyDecimal {
        self.round(PyDecimal {
            negative: a.negative != b.negative,
            coefficient: &a.coefficient * &b.coefficient,
            exponent: a.exponent + b.exponent,
        })
    }

    /// `a / b`. Panics when `b` is zero, as division of integers does.
    pub fn div(self, a: &PyDecimal, b: &PyDecimal) -> PyDecimal {
        assert!(!b.is_zero(), "division by zero");
        let negative = a.negative != b.negative;
        let ideal = a.exponent - b.exponent;
        if a.is_zero() {
            return PyDecimal {
                negative,
                coefficient: BigUint::default(),
                exponent: ideal,
            };
        }
        let shift = b.digit_count() - a.digit_count() + self.precision + 1;
        let numerator = &a.coefficient * ten_to(shift);
        let denominator = &b.coefficient * ten_to(-shift);
        let mut coefficient = &numerator / &denominator;
        let mut exponent = ideal - shift;
        if is_zero(&(numerator % denominator)) {
            while exponent < ideal && ends_in_multiple_of(&coefficient, 10) {
                coefficient /= 10u8;
                exponent += 1;
            }
        } else if ends_in_multiple_of(&coefficient, 5) {
            // The rest is not zero, so this is not a half that rounds to even.
            coefficient += 1u8;
        }
        self.round(PyDecimal {
            negative,
            coefficient,
            exponent,
        })
    }

    /// `base ** power`, by the same steps and at the same working precision as CPython.
    pub fn powi(self, base: &PyDecimal, power: i64) -> PyDecimal {
        if power == 0 {
            return PyDecimal::from(1);
        }
        let digits = i64::from(power.unsigned_abs().ilog10()) + 1;
        let mut work = Self::new(self.precision + digits + 2);
        let mut factor = base.clone();
        if power < 0 {
            work.precision += 1;
            factor = work.div(&PyDecimal::from(1), base);
        }
        let mut result = factor.clone();
        let exponent = power.unsigned_abs();
        for bit in (0..exponent.ilog2()).rev() {
            result = work.mul(&result, &result);
            if exponent >> bit & 1 == 1 {
                result = work.mul(&result, &factor);
            }
        }
        self.round(result)
    }

    /// `base ** (halves / 2)`, for a positive `base`.
    pub fn pow_halves(self, base: &PyDecimal, halves: i64) -> PyDecimal {
        if halves % 2 == 0 {
            return self.powi(base, halves / 2);
        }
        let wide = Self::new(self.precision + 20);
        let root = wide.sqrt(&wide.powi(base, halves.abs()));
        if halves < 0 {
            return self.div(&PyDecimal::from(1), &root);
        }
        self.round(root)
    }

    /// The square root of a positive value.
    fn sqrt(self, value: &PyDecimal) -> PyDecimal {
        let mut shift = (2 * (self.precision + 1) - value.digit_count()).max(0);
        if (value.exponent - shift) % 2 != 0 {
            shift += 1;
        }
        let scaled = &value.coefficient * ten_to(shift);
        let mut root = scaled.sqrt();
        if &root * &root != scaled && ends_in_multiple_of(&root, 5) {
            root += 1u8;
        }
        self.round(PyDecimal::positive(root, (value.exponent - shift) / 2))
    }
}

macro_rules! operator {
    ($trait:ident, $method:ident) => {
        impl $trait<&PyDecimal> for &PyDecimal {
            type Output = PyDecimal;
            fn $method(self, other: &PyDecimal) -> PyDecimal {
                Context::DEFAULT.$method(self, other)
            }
        }
        impl $trait<PyDecimal> for PyDecimal {
            type Output = PyDecimal;
            fn $method(self, other: PyDecimal) -> PyDecimal {
                Context::DEFAULT.$method(&self, &other)
            }
        }
        impl $trait<&PyDecimal> for PyDecimal {
            type Output = PyDecimal;
            fn $method(self, other: &PyDecimal) -> PyDecimal {
                Context::DEFAULT.$method(&self, other)
            }
        }
    };
}
operator!(Add, add);
operator!(Sub, sub);
operator!(Mul, mul);
operator!(Div, div);

impl Neg for &PyDecimal {
    type Output = PyDecimal;
    fn neg(self) -> PyDecimal {
        let rounded = Context::DEFAULT.round(self.clone());
        PyDecimal {
            negative: !rounded.negative && !rounded.is_zero(),
            ..rounded
        }
    }
}

impl Sum for PyDecimal {
    fn sum<I: Iterator<Item = Self>>(values: I) -> Self {
        values.fold(Self::zero(), |total, value| total + value)
    }
}

impl Ord for PyDecimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_negative(), other.is_negative()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (negative, _) => {
                let exponent = self.exponent.min(other.exponent);
                let left = &self.coefficient * ten_to(self.exponent - exponent);
                let right = &other.coefficient * ten_to(other.exponent - exponent);
                let magnitude = left.cmp(&right);
                if negative {
                    magnitude.reverse()
                } else {
                    magnitude
                }
            }
        }
    }
}

impl PartialOrd for PyDecimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// By value, as in Python: 1.50 equals 1.5.
impl PartialEq for PyDecimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for PyDecimal {}

impl From<i64> for PyDecimal {
    fn from(value: i64) -> Self {
        Self::new(value, 0)
    }
}

impl From<rust_decimal::Decimal> for PyDecimal {
    fn from(value: rust_decimal::Decimal) -> Self {
        Self {
            negative: value.is_sign_negative(),
            coefficient: value.mantissa().unsigned_abs().into(),
            exponent: -i64::from(value.scale()),
        }
    }
}

/// `str(x)`.
impl fmt::Display for PyDecimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.scientific_when_far('E'))
    }
}

/// `Decimal(text)`, exact: a sign, digits with an optional point, an optional exponent. No
/// infinities, no NaN.
impl FromStr for PyDecimal {
    type Err = NotADecimal;

    fn from_str(text: &str) -> Result<Self, NotADecimal> {
        let (mantissa, exponent) = match text.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, exponent.parse().map_err(|_| NotADecimal)?),
            None => (text, 0i64),
        };
        let unsigned = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let digits = [whole, fraction].concat();
        let places = i64::try_from(fraction.len()).map_err(|_| NotADecimal)?;
        let in_bounds = exponent.unsigned_abs() <= MAX_EXPONENT.unsigned_abs();
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || !in_bounds {
            return Err(NotADecimal);
        }
        Ok(Self {
            negative: mantissa.starts_with('-'),
            coefficient: digits.parse().map_err(|_| NotADecimal)?,
            exponent: exponent - places,
        })
    }
}

/// Writes a decimal constant. Panics on anything else, so only for literals.
pub fn dec(literal: &str) -> PyDecimal {
    literal.parse().expect("a decimal literal")
}
