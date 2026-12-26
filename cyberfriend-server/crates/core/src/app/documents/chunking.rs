//! Splitting document prose into retrieval units.
//!
//! This is *not* [`windowing`](crate::app::windowing), and the duplication is deliberate. A window
//! is a run of messages bounded by silence and message count, which a report does not have;
//! applied to a PDF it produces units that begin mid-sentence and end mid-clause, and such a unit
//! embeds to roughly the average of two unrelated topics.
//!
//! So documents split on the boundaries prose has: headings first, then paragraphs, then
//! sentences, and only as a last resort inside a sentence. The units overlap, because the answer
//! to a question routinely straddles a paragraph break. Only the token counter is shared, because
//! sizing has to agree with the embedding model's budget either way.
use std::sync::{Arc, LazyLock};

use regex::Regex;

use super::{
    model::{DocumentChunk, TextSegment},
    policy::ChunkingLimits,
};
use crate::{
    app::windowing::{TokenCounter, approximate_tokens},
    pytext,
};

/// Markdown ATX headings. The classes add the separators Python counts as whitespace.
static ATX_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(#{1,6})[\s\x1c-\x1f]+(.*[^\s\x1c-\x1f])\z").expect("valid pattern")
});

/// Numbered section headings: "3.", "3.1.2 Scope".
static NUMBERED_HEADING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(\d+(?:\.\d+)*)\.?[\s\x1c-\x1f]+[^\s\x1c-\x1f].{0,80}\z").expect("valid pattern")
});

const DEEPEST_HEADING: usize = 6;

/// `str.splitlines()`.
pub fn split_lines(text: &str) -> Vec<&str> {
    let is_break = |c: char| matches!(c, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find(is_break) {
        lines.push(&rest[..end]);
        let after = &rest[end..];
        let ending = if after.starts_with("\r\n") {
            2
        } else {
            after.chars().next().map_or(0, char::len_utf8)
        };
        rest = &after[ending..];
    }
    if !rest.is_empty() {
        lines.push(rest);
    }
    lines
}

/// Turns plain lines into segments, marking the ones that are headings.
///
/// For formats that carry no structure of their own; .docx has one and does not come through here.
pub fn detect_headings<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    base_location: &str,
) -> Vec<TextSegment> {
    let prefix = if base_location.is_empty() {
        String::new()
    } else {
        format!("{base_location} ")
    };
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| detect_heading(line, format!("{prefix}line {}", index + 1)))
        .collect()
}

fn detect_heading(line: &str, location: String) -> TextSegment {
    let line = line.trim_end_matches(pytext::is_space);
    if let Some(atx) = ATX_HEADING.captures(line) {
        return TextSegment::heading(&atx[2], location, atx[1].len() as u8);
    }
    if let Some(numbered) = NUMBERED_HEADING.captures(line)
        && pytext::len(line) < 90
        && !line.ends_with('.')
    {
        let level = numbered[1].matches('.').count() + 1;
        return TextSegment::heading(line, location, level.min(DEEPEST_HEADING) as u8);
    }
    TextSegment::body(line, location)
}

/// Splits after `.`, `!` or `?`, dropping the whitespace that follows.
fn sentences(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut previous = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if pytext::is_space(c) && matches!(previous, Some('.' | '!' | '?')) {
            found.push(&text[start..at]);
            while chars.next_if(|(_, c)| pytext::is_space(*c)).is_some() {}
            start = chars.peek().map_or(text.len(), |(at, _)| *at);
        }
        previous = Some(c);
    }
    found.push(&text[start..]);
    found
}

/// Overlapping, heading-aware chunks over a parsed document.
pub struct ProseChunker {
    limits: ChunkingLimits,
    count: TokenCounter,
}

impl Default for ProseChunker {
    fn default() -> Self {
        Self::new(ChunkingLimits::default())
    }
}

/// The segments of the chunk being filled, and their size.
#[derive(Default)]
struct Pending {
    segments: Vec<TextSegment>,
    tokens: usize,
}

impl ProseChunker {
    pub fn new(limits: ChunkingLimits) -> Self {
        Self::with_counter(limits, Arc::new(approximate_tokens))
    }

    pub fn with_counter(limits: ChunkingLimits, count: TokenCounter) -> Self {
        Self { limits, count }
    }

    /// Splits a document in reading order.
    ///
    /// A heading starts a new chunk and is carried into it, so the unit that gets embedded says
    /// what section it is from. It is a hard boundary: nothing carries across it, because the text
    /// on either side is about a different thing.
    pub fn chunk(&self, segments: &[TextSegment]) -> Vec<DocumentChunk> {
        let mut chunks = Vec::new();
        let mut heading: Option<String> = None;
        let mut pending = Pending::default();
        for segment in segments {
            let text = pytext::strip(&segment.text);
            if text.is_empty() {
                continue;
            }
            if segment.is_heading() {
                close(&mut chunks, &pending.segments, heading.as_deref());
                heading = Some(text.to_owned());
                pending = self.pending(vec![segment.clone()]);
                continue;
            }
            for piece in self.fit(segment) {
                self.add(&mut chunks, &mut pending, piece, heading.as_deref());
            }
        }
        close(&mut chunks, &pending.segments, heading.as_deref());
        chunks
    }

    /// Adds a piece to the pending chunk, closing that one first if the piece does not fit.
    fn add(
        &self,
        chunks: &mut Vec<DocumentChunk>,
        pending: &mut Pending,
        piece: TextSegment,
        heading: Option<&str>,
    ) {
        let size = (self.count)(&piece.text);
        let overflows = |pending: &Pending| pending.tokens + size > self.limits.max_tokens;
        if !pending.segments.is_empty() && overflows(pending) {
            chunks.push(make(chunks.len(), &pending.segments, heading));
            *pending = self.pending(self.carry_over(&pending.segments));
            if overflows(pending) {
                // The overlap leaves no room for what follows. A chunk that repeats its
                // predecessor and adds nothing new is worse than dropping the overlap here.
                *pending = Pending::default();
            }
        }
        pending.segments.push(piece);
        pending.tokens += size;
    }

    fn pending(&self, segments: Vec<TextSegment>) -> Pending {
        let tokens = segments.iter().map(|s| (self.count)(&s.text)).sum();
        Pending { segments, tokens }
    }

    /// Breaks one segment down if it alone exceeds the budget.
    fn fit(&self, segment: &TextSegment) -> Vec<TextSegment> {
        if (self.count)(&segment.text) <= self.limits.max_tokens {
            return vec![segment.clone()];
        }
        sentences(&segment.text)
            .into_iter()
            .flat_map(|sentence| self.split_sentence(sentence))
            .filter(|piece| !pytext::strip(piece).is_empty())
            .map(|piece| TextSegment::body(piece, &segment.location))
            .collect()
    }

    /// A sentence larger than the budget is minified content, a table rendered as one line, or an
    /// attempt to defeat chunking. It is split on whitespace, so it is embeddable rather than
    /// dropped.
    fn split_sentence(&self, sentence: &str) -> Vec<String> {
        if (self.count)(sentence) <= self.limits.max_tokens {
            return vec![sentence.to_owned()];
        }
        let mut pieces = Vec::new();
        let mut current = String::new();
        for word in pytext::split(sentence) {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
            if (self.count)(&current) >= self.limits.max_tokens {
                pieces.push(std::mem::take(&mut current));
            }
        }
        pieces.push(current);
        pieces
    }

    /// The tail of a chunk, repeated at the head of the next one.
    ///
    /// Taken whole segments at a time, so the repeated text is always readable.
    fn carry_over(&self, segments: &[TextSegment]) -> Vec<TextSegment> {
        if self.limits.overlap_tokens == 0 {
            return Vec::new();
        }
        let mut total = 0;
        let mut start = segments.len();
        for (index, segment) in segments.iter().enumerate().rev() {
            total += (self.count)(&segment.text);
            if total > self.limits.overlap_tokens && start < segments.len() {
                break;
            }
            start = index;
        }
        segments[start..].to_vec()
    }
}

/// Emits the pending chunk, unless it is empty or a heading with nothing under it.
fn close(chunks: &mut Vec<DocumentChunk>, segments: &[TextSegment], heading: Option<&str>) {
    if segments.iter().any(|segment| !segment.is_heading()) {
        chunks.push(make(chunks.len(), segments, heading));
    }
}

fn make(ordinal: usize, segments: &[TextSegment], heading: Option<&str>) -> DocumentChunk {
    let texts: Vec<_> = segments.iter().map(|s| s.text.as_str()).collect();
    DocumentChunk {
        ordinal,
        text: pytext::strip(&texts.join("\n")).to_owned(),
        // Where a reader opening the document should start looking.
        location: segments[0].location.clone(),
        heading: heading.map(str::to_owned),
        chunk_id: None,
    }
}
