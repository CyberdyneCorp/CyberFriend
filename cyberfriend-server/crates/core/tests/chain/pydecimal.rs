//! Written against what Python answers. Drawn values are replayed in the adapters'
//! `python_answers`; here are the zeros, the exponents and the limits a draw misses.
use cyberfriend_core::pydecimal::{Context, PyDecimal, dec};
use rust_decimal::Decimal;

#[test]
fn figures_are_written_as_in_python() {
    // The value, then `f`, `,f`, `.2f`, `,.2f`, `.6g`, `.3e`, `.2%`.
    let cases = [
        ("0", ["0", "0", "0.00", "0.00", "0", "0.000e+3", "0.00%"]),
        (
            "0.00000",
            [
                "0.00000", "0.00000", "0.00", "0.00", "0.00000", "0.000e-2", "0.00%",
            ],
        ),
        (
            "-0.001",
            [
                "-0.001",
                "-0.001",
                "-0.00",
                "-0.00",
                "-0.001",
                "-1.000e-3",
                "-0.10%",
            ],
        ),
        (
            "1E+3",
            [
                "1000",
                "1,000",
                "1000.00",
                "1,000.00",
                "1e+3",
                "1.000e+3",
                "100000.00%",
            ],
        ),
        (
            "0E+3",
            ["0", "0", "0.00", "0.00", "0e+3", "0.000e+6", "0.00%"],
        ),
        (
            "123456.789",
            [
                "123456.789",
                "123,456.789",
                "123456.79",
                "123,456.79",
                "123457",
                "1.235e+5",
                "12345678.90%",
            ],
        ),
        (
            "-1234.5",
            [
                "-1234.5",
                "-1,234.5",
                "-1234.50",
                "-1,234.50",
                "-1234.5",
                "-1.234e+3",
                "-123450.00%",
            ],
        ),
    ];
    for (text, expected) in cases {
        let value = dec(text);
        let written = [
            value.plain(),
            value.plain_grouped(),
            value.fixed(2),
            value.grouped(2),
            value.significant(6),
            value.scientific(3),
            value.percent(2),
        ];
        assert_eq!(written, expected, "{text}");
        assert_eq!(value.to_string(), text);
    }
}

#[test]
fn a_result_is_rounded_to_the_digits_of_its_context() {
    let (one, three) = (dec("1"), dec("3"));
    assert_eq!((&one / &three).to_string(), format!("0.{}", "3".repeat(28)));
    let precise = Context::new(60).div(&one, &three);
    assert_eq!(precise.to_string(), format!("0.{}", "3".repeat(60)));
    // Half to even, and nothing is lost before the last digit.
    assert_eq!(dec("2.5").rescale(0).to_string(), "2");
    assert_eq!(dec("3.5").rescale(0).to_string(), "4");
}

#[test]
fn values_are_equal_whatever_their_exponent() {
    assert_eq!(dec("1.50"), dec("1.5"));
    assert!(dec("-2") < dec("0E+3") && dec("1E+3") > dec("999.99"));
}

#[test]
fn text_that_is_no_finite_number_is_refused() {
    for text in ["", "abc", "1e", "NaN", "Infinity", "1.2.3", "0x10"] {
        assert!(text.parse::<PyDecimal>().is_err(), "{text:?}");
    }
}

#[test]
fn a_value_too_large_for_a_stored_decimal_is_none() {
    assert_eq!(dec("1.43").to_rust_decimal(), Some(Decimal::new(143, 2)));
    assert_eq!(dec("1E+40").to_rust_decimal(), None);
    // Past 28 places it is rounded, as a column would.
    assert_eq!(dec("1E-40").to_rust_decimal(), Some(Decimal::ZERO));
}
