//! Python string semantics the ported text rules depend on.
//!
//! The Python release counts characters, folds case fully and strips a slightly wider set of
//! whitespace than Rust does. Rules about phrases were written against those, so they are
//! reproduced here once rather than approximated in each module.
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

/// `str.isspace` for one character: Rust's set plus the four ASCII separators.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// `str.split()`: on runs of whitespace, without empty parts.
pub fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_space).filter(|part| !part.is_empty())
}

/// `" ".join(text.split())`.
pub fn collapse(text: &str) -> String {
    split(text).collect::<Vec<_>>().join(" ")
}

/// `str.splitlines()`: on every line boundary Python knows, without a trailing empty line.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let Some((at, boundary)) = rest.char_indices().find(|(_, c)| is_line_boundary(*c)) else {
            return Some(std::mem::take(&mut rest));
        };
        let line = &rest[..at];
        rest = &rest[at + boundary.len_utf8()..];
        if boundary == '\r' {
            rest = rest.strip_prefix('\n').unwrap_or(rest);
        }
        Some(line)
    })
}

fn is_line_boundary(c: char) -> bool {
    matches!(
        c,
        '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// `str.casefold()`.
pub fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// `len(text)`.
pub fn len(text: &str) -> usize {
    text.chars().count()
}

/// `text[:count]`.
pub fn head(text: &str, count: usize) -> &str {
    text.char_indices()
        .nth(count)
        .map_or(text, |(at, _)| &text[..at])
}

/// `text[-count:]`, for a positive `count`.
pub fn tail(text: &str, count: usize) -> &str {
    let skip = len(text).saturating_sub(count);
    text.char_indices()
        .nth(skip)
        .map_or("", |(at, _)| &text[at..])
}

/// NFKD with the combining marks removed: "Dólares" becomes "Dolares".
pub fn without_accents(text: &str) -> String {
    text.nfkd()
        .filter(|c| canonical_combining_class(*c) == 0)
        .collect()
}

/// `round(value)`: halves go to the even neighbour.
pub fn round_half_even(value: f64) -> f64 {
    value.round_ties_even()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_count_characters() {
        assert_eq!(head("ação", 3), "açã");
        assert_eq!(head("é", 5), "é");
        assert_eq!(tail("ação", 2), "ão");
        assert_eq!(tail("é", 5), "é");
        assert_eq!(tail("", 2), "");
        assert_eq!(len("não"), 3);
    }

    #[test]
    fn whitespace_follows_python() {
        assert_eq!(strip("\u{1f} a b\u{a0}"), "a b");
        assert_eq!(collapse("  a \n\t b\u{1c}c "), "a b c");
    }

    #[test]
    fn lines_end_where_python_ends_them() {
        let text = "a\r\nb\n\nc\u{b}d\u{1e}e\u{2028}f\r";
        let found: Vec<_> = lines(text).collect();
        assert_eq!(found, ["a", "b", "", "c", "d", "e", "f"]);
        assert_eq!(lines("").count(), 0);
    }

    #[test]
    fn folding_follows_python() {
        assert_eq!(casefold("Straße"), "strasse");
        assert_eq!(without_accents("Dólares ação"), "Dolares acao");
        assert_eq!(round_half_even(2.5), 2.0);
    }
}
