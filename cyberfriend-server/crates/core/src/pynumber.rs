//! Numbers as Python's `int` and `float` read them.
//!
//! Both accept surrounding whitespace, a sign, digits of any script and single underscores between
//! digits. What an operator stored and what a model answered were read this way.
use crate::{pyregex::ascii_digits, pytext};

/// `int(text)`. `None` when it is no integer, or one that does not fit 64 bits.
pub fn int(text: &str) -> Option<i64> {
    let digits = plain(text)?;
    let unsigned = digits.strip_prefix(['+', '-']).unwrap_or(&digits);
    let is_number = !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| digits.parse().ok()).flatten()
}

/// `float(text)`, including "inf" and "nan".
pub fn float(text: &str) -> Option<f64> {
    plain(text)?.parse().ok()
}

/// `text` stripped, in ASCII digits and without separators; `None` when one is misplaced.
fn plain(text: &str) -> Option<String> {
    let text = ascii_digits(pytext::strip(text));
    let bytes = text.as_bytes();
    let is_digit = |at: Option<usize>| {
        let byte = at.and_then(|at| bytes.get(at));
        byte.is_some_and(u8::is_ascii_digit)
    };
    let misplaced = text
        .match_indices('_')
        .any(|(at, _)| !is_digit(at.checked_sub(1)) || !is_digit(Some(at + 1)));
    (!misplaced).then(|| text.replace('_', ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_are_read_as_python_reads_them() {
        for (text, value) in [("1_000", 1000), (" +7\n", 7), ("-03", -3), ("٣", 3)] {
            assert_eq!(int(text), Some(value), "{text:?}");
        }
        for text in ["", "-", "1.0", "_1", "1_", "1__0", "0x1", "²", "1 2"] {
            assert_eq!(int(text), None, "{text:?}");
        }
    }

    #[test]
    fn floats_are_read_as_python_reads_them() {
        for (text, value) in [
            ("1_0.5", 10.5),
            (" .5", 0.5),
            ("1.", 1.0),
            ("-1e3", -1000.0),
        ] {
            assert_eq!(float(text), Some(value), "{text:?}");
        }
        assert_eq!(float("-Infinity"), Some(f64::NEG_INFINITY));
        assert!(float("NaN").is_some_and(f64::is_nan));
        for text in ["", ".", "1_.5", "1e", "0.5 or so"] {
            assert_eq!(float(text), None, "{text:?}");
        }
    }
}
