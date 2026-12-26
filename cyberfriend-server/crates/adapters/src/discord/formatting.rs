//! Discord markdown that quoted content cannot turn against the reader.
//!
//! Answers are rendered as markdown. The renderer that makes the model's formatting readable would
//! also make a reproduced `[your account](https://evil.example)` a disguised, clickable link, and
//! the text is written by a model that has just read channel messages and web pages. So:
//!
//! - Answer text never carries a masked link: every `[text](url)` is unmasked. Masked links exist
//!   only in the citation lines this adapter builds from structured citations.
//! - Excerpts and labels quoted from messages are escaped.
//! - Long answers are split at paragraph or line boundaries and never inside a fenced code block: a
//!   split fence swallows everything after it, the source lines included, into code.
//! - `@everyone` and `@here` are defanged in the text. Every send already says that it mentions
//!   nobody; this is the second lock.
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use cyberfriend_core::pytext;
use regex::{Captures, Regex};

/// Discord rejects a longer message outright.
pub const DISCORD_MESSAGE_LIMIT: usize = 2000;

const FENCE: &str = "```";
const MAX_LANGUAGE_CHARS: usize = 20;

#[expect(clippy::expect_used, reason = "the patterns are constants")]
fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

// The start of a link target: an optional `<`, then a URL scheme and its colon. Discord's link
// grammar drops a backslash before punctuation, so `https\://` and `\<https://` render like the
// unescaped forms; any of these characters may have a backslash in front and still count.
const ANGLE: &str = r"(?:\\?<)?";
const SCHEME: &str = r"\\?[a-zA-Z](?:\\?[a-zA-Z0-9+.\-])*\\?:";

/// A masked link in its plain form. The target must carry a URL scheme because Discord renders a
/// masked link only for one; requiring it keeps indexing in code (`items[i](x)`) as it is.
static MASKED_LINK: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r#"\[(?P<label>[^\[\]\n]*)\]\(\s*{ANGLE}(?P<url>{SCHEME}[^\s()<>]*)>?(?:\s+"[^"\n]*")?\s*\)"#
    ))
});

/// The residue the plain form misses: nested brackets in the label, a target with parentheses.
/// Discord needs `](` with nothing in between, so a space there stops it being a link at all.
static LINK_JOINT: LazyLock<Regex> = LazyLock::new(|| regex(&format!(r"\]\(\s*{ANGLE}{SCHEME}")));

/// What discord.py escapes, and the links it leaves as they are.
static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r#"(?m)(?:(?P<url><[^: >]+:/[^ >]+>|(?:https?|steam)://[^\s<]+[^<.,:;"'\]\s])"#,
        r"|(?P<markdown>[_\\~|*`]|^>(?:>>)?\s|\[.+\]\(.+\)|^\#{1,3}|^\s*-))",
    ))
});

static MASS_MENTION: LazyLock<Regex> = LazyLock::new(|| regex("@(everyone|here)"));

/// Everything Discord's markdown gives meaning to. `#`, `-` and `>` only matter at a line start, but
/// escaping them everywhere is the simple rule that cannot be wrong.
static MARKDOWN_SPECIALS: LazyLock<Regex> = LazyLock::new(|| regex(r"[\\*_~|`>#\-\[\]()<]"));

/// Shows the destination of every masked link in `text`: `[label](url)` becomes `label (url)`, and
/// Discord links the bare address to itself, the only place it can then lead.
pub fn unmask_links(text: &str) -> String {
    let mut text = text.to_owned();
    // Unmasking an inner link can expose an outer one (`[[a](u)](v)`), so run to a fixed point.
    // Each pass removes at least one `](`, so it terminates.
    loop {
        let unmasked = MASKED_LINK
            .replace_all(&text, "${label} (${url})")
            .into_owned();
        if unmasked == text {
            break;
        }
        text = unmasked;
    }
    LINK_JOINT
        .replace_all(&text, |joint: &Captures<'_>| {
            format!("] {}", &joint[0][1..])
        })
        .into_owned()
}

/// Neutralises markdown in text quoted from a message. Never used for the answer itself, whose
/// formatting is wanted.
pub fn escape_markdown(text: &str) -> String {
    defang_mentions(&MARKDOWN_SPECIALS.replace_all(text, r"\${0}"))
}

/// Escapes markdown and leaves links alone, as `discord.utils.escape_markdown` does.
pub fn escape_keeping_links(text: &str) -> String {
    let escape = |found: &Captures<'_>| match found.name("markdown") {
        Some(markdown) => format!("\\{}", markdown.as_str()),
        None => found[0].to_owned(),
    };
    MARKDOWN.replace_all(text, escape).into_owned()
}

/// Stops `@everyone` and `@here` from reading as mentions in the text itself.
pub fn defang_mentions(text: &str) -> String {
    let defang = |mention: &Captures<'_>| {
        let end = mention.get(0).map_or(0, |all| all.end());
        let word_goes_on = text[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if word_goes_on {
            mention[0].to_owned()
        } else {
            format!("@\u{200b}{}", &mention[1])
        }
    };
    MASS_MENTION.replace_all(text, defang).into_owned()
}

/// The model's answer, made safe to render as markdown.
pub fn sanitize_answer(text: &str) -> String {
    close_open_fence(&defang_mentions(&unmask_links(text)))
}

/// A masked link for a citation this adapter generated, the only producer of one in a reply. The
/// label is escaped so an author called `x](https://evil.example) [y` cannot rewrite the link.
pub fn masked_link(label: &str, target: &str) -> String {
    format!("[{}]({target})", escape_markdown(label))
}

/// A moment as each reader's client shows it: "in 3 hours".
pub fn relative_time(at: DateTime<Utc>) -> String {
    format!("<t:{}:R>", at.timestamp())
}

/// Whether this line opens or closes a code block: it has an odd number of fences, wherever they
/// sit. "```print(x)```" on one line is a complete block and changes nothing.
fn is_fence(line: &str) -> bool {
    line.matches(FENCE).count() % 2 == 1
}

/// Closes a code block the model left open. Otherwise the sources appended after the answer would
/// render as code.
pub fn close_open_fence(text: &str) -> String {
    let fences = text.split('\n').filter(|line| is_fence(line)).count();
    if fences % 2 == 0 {
        text.to_owned()
    } else {
        format!("{text}\n{FENCE}")
    }
}

fn close<'a>(blocks: &mut Vec<Vec<&'a str>>, current: &mut Vec<&'a str>) {
    if !current.is_empty() {
        blocks.push(std::mem::take(current));
    }
}

/// Paragraphs and fenced code blocks, as lists of lines. A code block is always one block of its own
/// even without blank lines around it, so it is never packed half with the prose next to it.
fn blocks(text: &str) -> Vec<Vec<&str>> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let mut in_code = false;
    for line in text.split('\n') {
        if is_fence(line) {
            if !in_code {
                close(&mut blocks, &mut current);
            }
            current.push(line);
            if in_code {
                close(&mut blocks, &mut current);
            }
            in_code = !in_code;
        } else if in_code || !pytext::strip(line).is_empty() {
            current.push(line);
        } else {
            close(&mut blocks, &mut current);
        }
    }
    close(&mut blocks, &mut current);
    blocks
}

fn hard_cut(line: &str, limit: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars
        .chunks(limit)
        .map(|cut| cut.iter().collect())
        .collect()
}

fn around_last_fence(line: &str) -> (&str, &str) {
    line.rsplit_once(FENCE).unwrap_or(("", line))
}

/// An oversized code block as several whole ones. Each reopens the fence with its language tag and
/// closes it.
fn code_pieces(block: &[&str], limit: usize) -> Vec<String> {
    let (Some(first), Some(last)) = (block.first(), block.last()) else {
        return Vec::new();
    };
    // Continuations reopen with the language tag only; repeating any prose that shared the opening
    // line would say it twice.
    let language = pytext::strip(around_last_fence(first).1);
    let reopen = format!("{FENCE}{}", pytext::head(language, MAX_LANGUAGE_CHARS));
    let (before_closing, trailer) = around_last_fence(last);
    let mut body = block.get(1..block.len() - 1).unwrap_or_default().to_vec();
    if !pytext::strip(before_closing).is_empty() {
        body.push(before_closing);
    }
    // Room for the longest opening line plus the closing fence and trailer.
    let opening = pytext::len(first).max(pytext::len(&reopen));
    let taken = opening + FENCE.len() + pytext::len(trailer) + 2;
    let room = limit.saturating_sub(taken).max(1);

    let mut pieces: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0;
    let piece = |lines: &[String], opened: bool, end: &str| {
        let opening = if opened { reopen.as_str() } else { *first };
        let inner = lines.iter().map(String::as_str);
        let all: Vec<&str> = std::iter::once(opening).chain(inner).chain([end]).collect();
        all.join("\n")
    };
    for line in body.iter().flat_map(|raw| hard_cut(raw, room)) {
        let length = pytext::len(&line);
        if !lines.is_empty() && used + 1 + length > room {
            pieces.push(piece(&lines, !pieces.is_empty(), FENCE));
            lines.clear();
        }
        used = if lines.is_empty() {
            length
        } else {
            used + 1 + length
        };
        lines.push(line);
    }
    pieces.push(piece(
        &lines,
        !pieces.is_empty(),
        &format!("{FENCE}{trailer}"),
    ));
    pieces
}

/// A block as `(joiner, text)` pieces, each within `limit`. The joiner goes before the piece when it
/// shares a message with the one before.
fn pieces(block: &[&str], limit: usize) -> Vec<(&'static str, String)> {
    const PARAGRAPH: &str = "\n\n";
    let whole = block.join("\n");
    if pytext::len(&whole) <= limit {
        return vec![(PARAGRAPH, whole)];
    }
    if block.first().is_some_and(|line| is_fence(line)) {
        let pieces = code_pieces(block, limit).into_iter();
        return pieces.map(|piece| (PARAGRAPH, piece)).collect();
    }
    let lines = block
        .iter()
        .flat_map(|line| hard_cut(line, limit))
        .enumerate();
    lines
        .map(|(i, line)| (if i == 0 { PARAGRAPH } else { "\n" }, line))
        .collect()
}

/// Splits `text` into messages Discord accepts, at paragraph boundaries first, then at line
/// boundaries, and never inside a fenced code block.
pub fn split_message(text: &str) -> Vec<String> {
    split_at(text, DISCORD_MESSAGE_LIMIT)
}

/// [`split_message`] with another limit.
pub fn split_at(text: &str, limit: usize) -> Vec<String> {
    let mut messages = Vec::new();
    let mut current = String::new();
    let closed = close_open_fence(text);
    for (joiner, piece) in blocks(&closed)
        .iter()
        .flat_map(|block| pieces(block, limit))
    {
        let joined = pytext::len(&current) + joiner.len() + pytext::len(&piece);
        if !current.is_empty() && joined <= limit {
            current.push_str(joiner);
            current.push_str(&piece);
        } else {
            let full = std::mem::replace(&mut current, piece);
            messages.extend((!full.is_empty()).then_some(full));
        }
    }
    messages.extend((!current.is_empty()).then_some(current));
    // Cuts only after a pathological opening line longer than a message. Discord rejects an
    // oversized message outright, so a cut fence is still better than no reply.
    messages
        .iter()
        .flat_map(|message| hard_cut(message, limit))
        .collect()
}
