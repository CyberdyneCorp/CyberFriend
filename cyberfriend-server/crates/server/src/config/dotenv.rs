//! Reads a `.env` file the way the Python release did.
//!
//! The usual Rust crates refuse unquoted values with spaces (`INDEXED_CHANNEL_IDS=1 2 3`), which
//! existing files have, so the grammar of python-dotenv is followed here: `export`, quotes, inline
//! comments, `${NAME}` and `${NAME:-default}`.
use std::{collections::HashMap, path::Path, sync::LazyLock};

use regex::{Captures, Regex};

/// The variables of the file, or none if there is no such file.
///
/// `environment` answers `${NAME}` for names the file has not set above.
pub fn read(
    path: &Path,
    environment: &HashMap<String, String>,
) -> std::io::Result<HashMap<String, String>> {
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    Ok(parse(&std::fs::read_to_string(path)?, environment))
}

pub fn parse(text: &str, environment: &HashMap<String, String>) -> HashMap<String, String> {
    let mut reader = Reader {
        rest: text.strip_prefix('\u{feff}').unwrap_or(text),
    };
    let mut variables: HashMap<String, Option<String>> = HashMap::new();
    while !reader.rest.is_empty() {
        let statement = reader.rest;
        match reader.binding() {
            Some(Some((key, value))) => {
                let value = value.map(|v| interpolate(&v, &variables, environment));
                variables.insert(key, value);
            }
            Some(None) => {}
            None => {
                reader.take(&REST_OF_LINE);
                let line = 1 + lines(text) - lines(statement);
                // The line number only: the line may hold a secret.
                tracing::warn!(line, "config.env_file_line_ignored");
            }
        }
    }
    let set = |(key, value): (String, Option<String>)| Some((key, value?));
    variables.into_iter().filter_map(set).collect()
}

fn lines(text: &str) -> usize {
    text.matches('\n').count()
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("valid pattern"));)*
    };
}

patterns! {
    WHITESPACE = r"\A\s*";
    INLINE_SPACE = r"\A[^\S\r\n]*";
    EXPORT = r"\A(?:export[^\S\r\n]+)?";
    QUOTED_KEY = r"\A'([^']+)'";
    PLAIN_KEY = r"\A([^=\#\s]+)";
    EQUAL_SIGN = r"\A(=[^\S\r\n]*)";
    SINGLE_QUOTED = r"(?s)\A'((?:\\.|[^'\\])*)'";
    DOUBLE_QUOTED = r#"(?s)\A"((?:\\.|[^"\\])*)""#;
    PLAIN_VALUE = r"\A([^\r\n]*)";
    COMMENT = r"\A(?:[^\S\r\n]*#[^\r\n]*)?";
    END_OF_LINE = r"\A[^\S\r\n]*(?:\r\n|\n|\r|\z)";
    REST_OF_LINE = r"\A[^\r\n]*(?:\r\n|\r|\n)?";
    INLINE_COMMENT = r"\s+#.*";
    SINGLE_QUOTE_ESCAPE = r"\\([\\'])";
    DOUBLE_QUOTE_ESCAPE = r#"\\([\\'"abfnrtv])"#;
    VARIABLE = r"\$\{([^\}:]*)(?::-([^\}]*))?\}";
}

type Binding = (String, Option<String>);

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// Consumes what `pattern` matches here; returns its group, or the whole match.
    fn take(&mut self, pattern: &Regex) -> Option<&'a str> {
        let found = pattern.captures(self.rest)?;
        let whole = found.get(0)?;
        let taken = found.get(1).unwrap_or(whole).as_str();
        self.rest = &self.rest[whole.end()..];
        Some(taken)
    }

    /// One statement: `Some(None)` for a comment or the end, `None` if it is malformed.
    fn binding(&mut self) -> Option<Option<Binding>> {
        self.take(&WHITESPACE)?;
        if self.rest.is_empty() {
            return Some(None);
        }
        self.take(&EXPORT)?;
        let key = match self.rest.chars().next() {
            Some('#') => None,
            Some('\'') => Some(self.take(&QUOTED_KEY)?),
            _ => Some(self.take(&PLAIN_KEY)?),
        };
        self.take(&INLINE_SPACE)?;
        let value = match self.take(&EQUAL_SIGN) {
            // `KEY= # comment` is empty, while `KEY=#value` is not.
            Some(sign) if sign.len() > 1 && self.rest.starts_with('#') => Some(String::new()),
            Some(_) => Some(self.value()?),
            None => None,
        };
        self.take(&COMMENT)?;
        self.take(&END_OF_LINE)?;
        Some(key.map(|key| (key.to_owned(), value)))
    }

    fn value(&mut self) -> Option<String> {
        match self.rest.chars().next() {
            Some('\'') => {
                let raw = self.take(&SINGLE_QUOTED)?;
                Some(SINGLE_QUOTE_ESCAPE.replace_all(raw, "$1").into_owned())
            }
            Some('"') => {
                let raw = self.take(&DOUBLE_QUOTED)?;
                Some(DOUBLE_QUOTE_ESCAPE.replace_all(raw, unescape).into_owned())
            }
            _ => {
                let raw = self.take(&PLAIN_VALUE)?;
                let value = INLINE_COMMENT.replace_all(raw, "");
                Some(value.trim_end().to_owned())
            }
        }
    }
}

fn unescape(found: &Captures<'_>) -> String {
    match &found[1] {
        "a" => "\u{7}",
        "b" => "\u{8}",
        "f" => "\u{c}",
        "n" => "\n",
        "r" => "\r",
        "t" => "\t",
        "v" => "\u{b}",
        itself => itself,
    }
    .to_owned()
}

fn interpolate(
    value: &str,
    above: &HashMap<String, Option<String>>,
    environment: &HashMap<String, String>,
) -> String {
    let resolve = |found: &Captures<'_>| {
        let name = &found[1];
        let default = found.get(2).map_or("", |d| d.as_str());
        match above.get(name) {
            Some(value) => value.clone().unwrap_or_default(),
            None => environment
                .get(name)
                .map_or(default, String::as_str)
                .to_owned(),
        }
    };
    VARIABLE.replace_all(value, resolve).into_owned()
}
