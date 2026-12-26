//! Regular expressions that match what the same pattern matches in Python.
//!
//! The rules about what people type were written against Python's `re`, whose idea of a word
//! character and of whitespace differs from the `regex` crate's: a combining accent is no word
//! character ("você" typed as `e` plus U+0302 ends a word after the `e`), "²" is one, and the ASCII
//! separators are whitespace. [`Pattern`] matches against a copy of the text in which those rare
//! characters are replaced by ordinary ones of the same length, so offsets stay valid and `\w`,
//! `\b` and `\s` mean what they did.
use std::{borrow::Cow, ops::Range, sync::LazyLock};

use regex::Regex;

/// The characters the two engines classify differently: word characters only for `regex`, word
/// characters only for Python, and whitespace only for Python.
static UNLIKE_PYTHON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([\w&&[^\p{L}\p{N}_]])|([[\p{L}\p{N}]&&\W])|[\x1c-\x1f]").expect("valid pattern")
});

/// Same-length stand-ins, by length in bytes, that both engines classify alike.
const NOT_A_WORD: [&str; 5] = ["", "", "¡", "⁂", "🙂"];
const A_LETTER: [&str; 5] = ["", "", "ª", "ⴰ", "𐤀"];

/// Python has no limit; this one only stops a pattern that would never finish.
const BACKTRACK_LIMIT: usize = 50_000_000;

enum Engine {
    Linear(Regex),
    Backtracking(fancy_regex::Regex),
}

/// A compiled pattern. Keep it in a `LazyLock`.
pub struct Pattern {
    engine: Engine,
    names: Vec<Option<String>>,
}

type Spans = Vec<Option<Range<usize>>>;

impl Pattern {
    /// Panics when `source` is not a valid pattern without lookaround.
    pub fn new(source: &str) -> Self {
        let regex = Regex::new(source).expect("valid pattern");
        let names = owned(regex.capture_names());
        Self {
            engine: Engine::Linear(regex),
            names,
        }
    }

    /// For a pattern with lookahead or lookbehind. Panics when `source` is not valid.
    pub fn with_lookaround(source: &str) -> Self {
        let regex = fancy_regex::RegexBuilder::new(source)
            .backtrack_limit(BACKTRACK_LIMIT)
            .build()
            .expect("valid pattern");
        let names = owned(regex.capture_names());
        Self {
            engine: Engine::Backtracking(regex),
            names,
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        let text = as_python_reads(text);
        match &self.engine {
            Engine::Linear(regex) => regex.is_match(&text),
            Engine::Backtracking(regex) => finished(regex.is_match(&text)).unwrap_or(false),
        }
    }

    /// The first match.
    pub fn captures<'a>(&'a self, text: &'a str) -> Option<Captures<'a>> {
        self.captures_from(text, 0)
    }

    /// The first match that starts at or after the byte offset `from`. Lookbehind and `\b` still
    /// see the text before it.
    pub fn captures_from<'a>(&'a self, text: &'a str, from: usize) -> Option<Captures<'a>> {
        let spans = self.spans(&as_python_reads(text), from)?;
        Some(self.found(text, spans))
    }

    /// Every match, left to right, without overlaps.
    pub fn captures_all<'a>(&'a self, text: &'a str) -> Vec<Captures<'a>> {
        let read = as_python_reads(text);
        let mut found = Vec::new();
        let mut from = 0;
        while from <= text.len()
            && let Some(spans) = self.spans(&read, from)
        {
            let captures = self.found(text, spans);
            let Range { start, end } = captures.range();
            // An empty match would be found again.
            let step = read[end..].chars().next().map_or(1, char::len_utf8);
            from = if start == end { end + step } else { end };
            found.push(captures);
        }
        found
    }

    /// The text of every match.
    pub fn find_all<'a>(&'a self, text: &'a str) -> impl Iterator<Item = &'a str> {
        self.captures_all(text)
            .into_iter()
            .map(|found| &text[found.range()])
    }

    /// `text` with every match replaced by `replacement`, taken literally.
    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        let mut replaced = String::with_capacity(text.len());
        let mut kept = 0;
        for found in self.captures_all(text) {
            replaced.push_str(&text[kept..found.start()]);
            replaced.push_str(replacement);
            kept = found.end();
        }
        replaced + &text[kept..]
    }

    /// `text` up to the first match, or all of it.
    pub fn before_match<'a>(&self, text: &'a str) -> &'a str {
        let end = self
            .captures(text)
            .map_or(text.len(), |found| found.start());
        &text[..end]
    }

    fn found<'a>(&'a self, text: &'a str, spans: Spans) -> Captures<'a> {
        Captures {
            text,
            names: &self.names,
            spans,
        }
    }

    fn spans(&self, text: &str, from: usize) -> Option<Spans> {
        match &self.engine {
            Engine::Linear(regex) => {
                let found = regex.captures_at(text, from)?;
                Some(found.iter().map(|g| g.map(|g| g.range())).collect())
            }
            Engine::Backtracking(regex) => {
                let found = finished(regex.captures_from_pos(text, from))??;
                Some(found.iter().map(|g| g.map(|g| g.range())).collect())
            }
        }
    }
}

fn owned<'a>(names: impl Iterator<Item = Option<&'a str>>) -> Vec<Option<String>> {
    names.map(|name| name.map(str::to_owned)).collect()
}

/// A search given up at the limit counts as no match, which every rule treats as the common case.
fn finished<T>(result: fancy_regex::Result<T>) -> Option<T> {
    result
        .inspect_err(|error| tracing::warn!(%error, "pyregex.gave_up"))
        .ok()
}

fn as_python_reads(text: &str) -> Cow<'_, str> {
    if text.is_ascii() && !text.bytes().any(|b| (0x1c..=0x1f).contains(&b)) {
        return Cow::Borrowed(text);
    }
    UNLIKE_PYTHON.replace_all(text, |found: &regex::Captures| {
        let length = found[0].len();
        match (found.get(1), found.get(2)) {
            (Some(_), _) => NOT_A_WORD[length],
            (_, Some(_)) => A_LETTER[length],
            _ => "\t",
        }
    })
}

/// One match, with offsets in bytes of the text that was searched.
pub struct Captures<'a> {
    text: &'a str,
    names: &'a [Option<String>],
    spans: Spans,
}

impl<'a> Captures<'a> {
    pub fn range(&self) -> Range<usize> {
        self.spans[0].clone().expect("a match has a range")
    }

    pub fn start(&self) -> usize {
        self.range().start
    }

    pub fn end(&self) -> usize {
        self.range().end
    }

    pub fn as_str(&self) -> &'a str {
        &self.text[self.range()]
    }

    /// The text before the match.
    pub fn before(&self) -> &'a str {
        &self.text[..self.start()]
    }

    /// The text after the match.
    pub fn after(&self) -> &'a str {
        &self.text[self.end()..]
    }

    /// Where the named group matched; `None` when it did not, or when the pattern has no such
    /// group.
    pub fn range_of(&self, name: &str) -> Option<Range<usize>> {
        let index = self.names.iter().position(|n| n.as_deref() == Some(name))?;
        self.spans[index].clone()
    }

    pub fn name(&self, name: &str) -> Option<&'a str> {
        self.range_of(name).map(|range| &self.text[range])
    }
}

/// `text` with every decimal digit of another script ("٣", "３") as the ASCII digit of its value:
/// `\d` matches them, and Python's `int` and `Decimal` read them.
pub fn ascii_digits(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    let digit = |c: char| Some(c).filter(|c| !c.is_ascii()).and_then(digit_value);
    text.chars()
        .map(|c| digit(c).unwrap_or(c))
        .collect::<String>()
        .into()
}

/// Digits are encoded in runs from zero to nine, so a digit's value is how many precede it.
fn digit_value(c: char) -> Option<char> {
    static DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d\z").expect("valid pattern"));
    let is_digit = |c: char| DIGIT.is_match(c.encode_utf8(&mut [0; 4]));
    if !is_digit(c) {
        return None;
    }
    let preceding = (0..u32::from(c))
        .rev()
        .map_while(char::from_u32)
        .take_while(|c| is_digit(*c));
    char::from_digit(preceding.count() as u32 % 10, 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_combining_accent_ends_a_word() {
        assert!(Pattern::new(r"\bvoce\b").is_match("voce\u{302}"));
        assert!(!Pattern::new(r"\bx\b").is_match("x²"));
        assert!(Pattern::new(r"a\sb").is_match("a\u{1c}b"));
    }

    #[test]
    fn matches_are_slices_of_the_original_text() {
        let word = Pattern::new(r"[^\W\d_]+");
        let found: Vec<_> = word.find_all("e\u{301}t² 12").collect();
        assert_eq!(found, ["e", "t²"]);
    }

    #[test]
    fn searching_from_an_offset_still_sees_what_precedes_it() {
        let number = Pattern::with_lookaround(r"(?<!\d)\d+");
        let found = number.captures_from("123 45", 1).unwrap();
        assert_eq!((found.as_str(), found.start()), ("45", 4));
    }

    #[test]
    fn digits_of_other_scripts_have_values() {
        assert_eq!(ascii_digits("٣४９ and 𝟘𝟡"), "349 and 09");
    }
}
