//! `json.dumps`, for text that ends up in a prompt or on a wire the Python release also writes.
//!
//! Python separates with `", "` and `": "` and writes floats as `repr` does; `serde_json` does
//! neither.
use std::io::{self, Write};

use serde::Serialize;
use serde_json::{
    Value,
    ser::{Formatter, Serializer},
};

struct PythonFormatter {
    ascii: bool,
    comma: &'static str,
    colon: &'static str,
}

/// As `json.dumps` writes unless told otherwise.
const SPACED: PythonFormatter = PythonFormatter {
    ascii: true,
    comma: ", ",
    colon: ": ",
};

impl PythonFormatter {
    fn separate<W: ?Sized + Write>(&self, writer: &mut W, first: bool) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(self.comma.as_bytes())
        }
    }
}

impl Formatter for PythonFormatter {
    fn write_f64<W: ?Sized + Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(float(value).as_bytes())
    }

    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        if !self.ascii {
            return writer.write_all(fragment.as_bytes());
        }
        for c in fragment.chars() {
            if matches!(c, ' '..='~') {
                write!(writer, "{c}")?;
                continue;
            }
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(writer, "\\u{unit:04x}")?;
            }
        }
        Ok(())
    }

    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.separate(writer, first)
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.separate(writer, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(self.colon.as_bytes())
    }
}

/// `repr(value)`: the shortest digits, with an exponent below 1e-4 and from 1e16 on.
pub fn float(value: f64) -> String {
    let scientific = format!("{value:e}");
    let (digits, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if (-4..16).contains(&exponent) {
        return format!("{value:?}");
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{digits}e{sign}{:02}", exponent.unsigned_abs())
}

fn write(value: &impl Serialize, formatter: PythonFormatter) -> String {
    let mut out = Vec::new();
    let mut serializer = Serializer::with_formatter(&mut out, formatter);
    value
        .serialize(&mut serializer)
        .expect("JSON values serialize into memory");
    String::from_utf8(out).expect("the formatter writes text")
}

/// `json.dumps(value)`.
pub fn dumps(value: &impl Serialize) -> String {
    write(value, SPACED)
}

/// `json.dumps(value, sort_keys=True, separators=(",", ":"))`.
pub fn dumps_canonical(mut value: Value) -> String {
    // Bytes of UTF-8 sort as Python's code points do.
    value.sort_all_objects();
    let formatter = PythonFormatter {
        comma: ",",
        colon: ":",
        ..SPACED
    };
    write(&value, formatter)
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps_unicode(value: &impl Serialize) -> String {
    let formatter = PythonFormatter {
        ascii: false,
        ..SPACED
    };
    write(value, formatter)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn writes_what_python_writes() {
        let value = json!({"a": [1, 2.0, 1e-6, 2e16, null, true], "é\"\n\u{7f}": "😀\u{1}", "o": {}, "l": []});
        assert_eq!(
            dumps(&value),
            r#"{"a": [1, 2.0, 1e-06, 2e+16, null, true], "\u00e9\"\n\u007f": "\ud83d\ude00\u0001", "o": {}, "l": []}"#
        );
        assert_eq!(
            dumps_unicode(&value),
            "{\"a\": [1, 2.0, 1e-06, 2e+16, null, true], \"é\\\"\\n\u{7f}\": \"😀\\u0001\", \"o\": {}, \"l\": []}"
        );
    }
}
