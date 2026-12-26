//! Rows as Python's `csv.reader` splits them in its default dialect.
//!
//! Written out because the row number is part of a citation and the `csv` crate skips empty lines
//! without counting them. A field that is too long and a bare carriage return inside a row are
//! errors, as in Python.

/// Longest field accepted, in characters.
const MAX_FIELD: usize = 131_072;

#[derive(Clone, Copy, PartialEq)]
enum State {
    StartRecord,
    StartField,
    InField,
    InQuoted,
    QuoteInQuoted,
    /// After the carriage return or newline that ended a row.
    AfterRow,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MalformedCsv;

struct Reader {
    state: State,
    row: Vec<String>,
    field: String,
    field_chars: usize,
}

/// Every row, empty ones included.
pub fn rows(text: &str) -> Result<Vec<Vec<String>>, MalformedCsv> {
    let mut reader = Reader {
        state: State::StartRecord,
        row: Vec::new(),
        field: String::new(),
        field_chars: 0,
    };
    let mut rows = Vec::new();
    for line in text.split_inclusive('\n') {
        for c in line.chars() {
            reader.read(c)?;
        }
        reader.end_line();
        if reader.state == State::StartRecord {
            rows.push(std::mem::take(&mut reader.row));
        }
    }
    if reader.state != State::StartRecord {
        // The text ended inside a quoted field.
        reader.save_field();
        rows.push(reader.row);
    }
    Ok(rows)
}

impl Reader {
    fn read(&mut self, c: char) -> Result<(), MalformedCsv> {
        match (self.state, c) {
            (State::AfterRow, '\n' | '\r') => {}
            (State::AfterRow, _) => return Err(MalformedCsv),
            (State::StartRecord, '\n' | '\r') => self.state = State::AfterRow,
            (State::InQuoted, '"') => self.state = State::QuoteInQuoted,
            (State::InQuoted, _) => self.push(c)?,
            (State::QuoteInQuoted, '"') => {
                self.push(c)?;
                self.state = State::InQuoted;
            }
            (State::StartRecord | State::StartField, '"') => self.state = State::InQuoted,
            (_, '\n' | '\r') => {
                self.save_field();
                self.state = State::AfterRow;
            }
            (_, ',') => {
                self.save_field();
                self.state = State::StartField;
            }
            _ => {
                self.push(c)?;
                self.state = State::InField;
            }
        }
        Ok(())
    }

    /// The end of a line of input, which ends the row unless a quoted field is open.
    fn end_line(&mut self) {
        match self.state {
            State::InQuoted => return,
            State::StartField | State::InField | State::QuoteInQuoted => self.save_field(),
            State::StartRecord | State::AfterRow => {}
        }
        self.state = State::StartRecord;
    }

    fn push(&mut self, c: char) -> Result<(), MalformedCsv> {
        if self.field_chars >= MAX_FIELD {
            return Err(MalformedCsv);
        }
        self.field.push(c);
        self.field_chars += 1;
        Ok(())
    }

    fn save_field(&mut self) {
        self.row.push(std::mem::take(&mut self.field));
        self.field_chars = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers of `list(csv.reader(io.StringIO(text)))` in Python 3.11.
    #[test]
    fn rows_are_split_as_in_python() {
        let cases: [(&str, &[&[&str]]); 12] = [
            ("", &[]),
            ("a,b\n1,2\n", &[&["a", "b"], &["1", "2"]]),
            ("a\n\nb", &[&["a"], &[], &["b"]]),
            ("a,\n,", &[&["a", ""], &["", ""]]),
            ("a,b\r\n1,2\r\n", &[&["a", "b"], &["1", "2"]]),
            ("\"a,\"\"b\"\"\nc\",d", &[&["a,\"b\"\nc", "d"]]),
            ("\"a\"b\"c\",d", &[&["ab\"c\"", "d"]]),
            ("a\"b\",c", &[&["a\"b\"", "c"]]),
            ("\"open\nnever closed", &[&["open\nnever closed"]]),
            ("\"", &[&[""]]),
            (" \"a\" ,b", &[&[" \"a\" ", "b"]]),
            ("a\r", &[&["a"]]),
        ];
        for (text, expected) in cases {
            assert_eq!(rows(text).unwrap(), expected, "{text:?}");
        }
        assert_eq!(rows("a\rb"), Err(MalformedCsv));
        assert!(rows(&"x".repeat(MAX_FIELD)).is_ok());
        assert_eq!(rows(&"x".repeat(MAX_FIELD + 1)), Err(MalformedCsv));
    }
}
