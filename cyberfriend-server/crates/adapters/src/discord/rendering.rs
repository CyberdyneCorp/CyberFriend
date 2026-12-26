//! Answers, listings and voice questions as the messages a person reads.
use cyberfriend_core::{
    app::{
        channel_listing::ChannelListing,
        disclosure::ScopedAnswer,
        reasoning::evidence::{SOURCE_DISCORD, SOURCE_WEB},
        voice::{VoiceClip, declared_type, heard_excerpt, is_audio},
    },
    ports::answers::Citation,
    pytext,
};
use indexmap::IndexMap;

use super::{
    formatting::{escape_markdown, masked_link, sanitize_answer, split_message},
    model::{Attachment, ChatMessage},
};

/// An answer is split across messages rather than cut, but not without bound: a runaway answer
/// should not become a wall of messages in a shared channel.
pub const MAX_ANSWER_CHARS: usize = 6000;
pub const MAX_CITATIONS: usize = 5;
const MAX_EXCERPT_CHARS: usize = 140;

/// Said whether the server archives nothing or only channels this person cannot read. A different
/// wording for each would make the reply a test for whether private archives exist.
pub const NO_CHANNELS_FOR_YOU: &str = "There are no archived channels you can read.\nSomeone with \
    Manage Channels on a channel can archive it with `/index`.";

/// The reply to `/channels`.
pub fn channels_message(listing: &ChannelListing) -> String {
    if listing.is_empty() {
        return NO_CHANNELS_FOR_YOU.to_owned();
    }
    let count = listing.channels.len();
    let mut lines = vec![format!("**Archived channels you can read ({count}):**")];
    lines.extend(
        listing
            .channels
            .iter()
            .map(|c| format!("- <#{}>", c.platform_channel_id)),
    );
    lines.push(String::new());
    lines.push(
        "Everything said in these is stored so people who can read them can search it. `/unindex` \
         stops one and deletes what was archived."
            .to_owned(),
    );
    lines.join("\n")
}

/// Cuts at a word boundary, and says that it was cut. A hard slice ends mid-word, which reads as a
/// fault of the source rather than as an excerpt.
pub fn clip(text: &str, limit: usize) -> String {
    if pytext::len(text) <= limit {
        return text.to_owned();
    }
    let cut = pytext::head(text, limit - 1);
    let spaced = cut.rsplit_once(' ').map_or(cut, |(spaced, _)| spaced);
    // One very long token has no boundary to fall back to; clip it rather than return nothing.
    let kept = if pytext::len(spaced) >= limit / 2 {
        spaced
    } else {
        cut
    };
    format!("{}…", kept.trim_end_matches([' ', ',', '.', ';', ':']))
}

// --- voice questions --------------------------------------------------------------------

/// What was understood of a voice question, quoted small above the answer: the person has to be able
/// to see a mishearing before they trust the answer to it.
pub fn heard_line(transcript: &str) -> String {
    format!("-# 🎤 \"{}\"", escape_markdown(&heard_excerpt(transcript)))
}

/// `body`, under the quoted line of a voice question when there is one.
pub fn with_heard(heard: &str, body: &str) -> String {
    if heard.is_empty() {
        body.to_owned()
    } else {
        format!("{heard}\n{body}")
    }
}

/// An attachment as the voice path sees it. Nothing in it is trusted yet.
pub fn voice_clip(attachment: &Attachment) -> VoiceClip {
    VoiceClip {
        url: attachment.url.clone(),
        content_type: declared_type(attachment.content_type.as_deref()),
        size: usize::try_from(attachment.size).unwrap_or_default(),
        duration_seconds: attachment.duration,
        filename: attachment.filename.clone(),
    }
}

/// A voice message, or any attachment that says it is audio.
pub fn carries_audio(message: &ChatMessage) -> bool {
    let mut attachments = message.attachments.iter();
    message.voice || attachments.any(|a| is_audio(a.content_type.as_deref()))
}

// --- answers --------------------------------------------------------------------------------

fn heading(source: &str) -> String {
    match source {
        // Sources are subtext: present on every answer, and quieter than it.
        SOURCE_DISCORD => "-# **From this server:**".to_owned(),
        SOURCE_WEB => "-# **From the web:**".to_owned(),
        _ => format!("**From {source}:**"),
    }
}

/// A URL that survives being the target of a markdown link. Discord ends a target at the first `)`,
/// so `Dune_(novel)` would open a working-looking link to the wrong page.
fn link_target(url: &str) -> String {
    pytext::strip(url)
        .replace(' ', "%20")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('<', "%3C")
        .replace('>', "%3E")
}

fn citation_label(citation: &Citation) -> &str {
    // Never an empty label: markdown renders `[](url)` as a bare URL.
    match (
        pytext::strip(&citation.author_display),
        citation.source_system.as_str(),
    ) {
        ("", SOURCE_DISCORD) => "jump to message",
        ("", SOURCE_WEB) => "open result",
        ("", source) => source,
        (author, _) => author,
    }
}

/// One source under an answer, without its line break.
pub fn citation_line(number: usize, citation: &Citation) -> String {
    let (source, label) = (&citation.source_system, citation_label(citation));
    // Clipped before escaping, so the cut never lands between a backslash and the character it
    // escapes.
    let excerpt = clip(&pytext::collapse(&citation.excerpt), MAX_EXCERPT_CHARS);
    let excerpt = escape_markdown(&excerpt);
    // The heading already says where this came from; the tag repeats it for every line from outside,
    // because a line quoted or read on its own loses the heading and keeps the claim.
    let tag = if source == SOURCE_DISCORD {
        String::new()
    } else {
        format!("({source}) ")
    };
    let target = link_target(&citation.url);
    // `[label]()` reads as a broken link rather than as a source that has none.
    let label = if target.is_empty() {
        escape_markdown(label)
    } else {
        masked_link(label, &target)
    };
    format!("-# {number}. {tag}{label} — {excerpt}")
}

/// Citations by source, corpus first, trimmed to `limit` by taking a turn from each source in
/// rotation. Trimming the flat list could publish a reply that cites only the channel while its prose
/// rests partly on the web.
fn capped(citations: &[Citation], limit: usize) -> Vec<(&str, Vec<&Citation>)> {
    let mut groups: IndexMap<&str, Vec<&Citation>> = IndexMap::new();
    for citation in citations {
        groups
            .entry(&citation.source_system)
            .or_default()
            .push(citation);
    }
    // Stable, so the other sources keep the order they appeared in.
    groups.sort_by_cached_key(|source, _| *source != SOURCE_DISCORD);

    let mut keep = vec![0; groups.len()];
    let mut remaining = limit;
    let longest = groups.values().map(Vec::len).max().unwrap_or_default();
    for turn in 0..longest {
        for (kept, group) in keep.iter_mut().zip(groups.values()) {
            if turn < group.len() && remaining > 0 {
                *kept += 1;
                remaining -= 1;
            }
        }
    }
    for (kept, group) in keep.iter().zip(groups.values_mut()) {
        group.truncate(*kept);
    }
    groups
        .into_iter()
        .filter(|(_, group)| !group.is_empty())
        .collect()
}

/// The whole reply as markdown, before it is split into messages. The answer is model output written
/// after reading channel messages and web pages, so its links are unmasked; only the citation lines
/// may carry a masked link.
pub fn render_answer(scoped: &ScopedAnswer) -> String {
    let answer = &scoped.answer;
    let mut lines = vec![sanitize_answer(pytext::head(
        &answer.text,
        MAX_ANSWER_CHARS,
    ))];
    let mut number = 1;
    for (source, group) in capped(&answer.citations, MAX_CITATIONS) {
        lines.extend([String::new(), heading(source)]);
        for citation in group {
            lines.push(citation_line(number, citation));
            number += 1;
        }
    }
    if !scoped.notice.is_empty() {
        // Last, after the sources: it is about the conversation, not the answer.
        lines.extend([String::new(), scoped.notice.clone()]);
    }
    lines.join("\n")
}

/// The reply as Discord messages, split outside code blocks.
pub fn answer_messages(scoped: &ScopedAnswer) -> Vec<String> {
    split_message(&render_answer(scoped))
}
